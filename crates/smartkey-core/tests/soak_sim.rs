use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use smartkey_core::{
    apply_key_to_buffer, simulate_lotus_word_with_options, KeyInput, LangId, Preset, RuleStore,
    SessionAction, SmartKeyEngine, SmartKeySession,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.gen_range(items.len())]
    }
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let base = if cfg!(target_os = "linux") && PathBuf::from("/dev/shm").is_dir() {
            PathBuf::from("/dev/shm")
        } else {
            std::env::temp_dir()
        };
        let dir = base.join(format!(
            "smartkey_soak_{label}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).expect("create 0700 soak temp dir");
        Self(dir)
    }

    fn rules_path(&self) -> PathBuf {
        self.0.join("rules.toml")
    }

    fn state_path(&self) -> PathBuf {
        self.0.join("learner_state.json")
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn load_engine(tmp: &TempDirGuard) -> SmartKeyEngine {
    let store = RuleStore::load_or_init(tmp.rules_path(), tmp.state_path(), Preset::Balanced)
        .expect("load_or_init soak store");
    SmartKeyEngine::new_bundled(store).expect("new_bundled soak engine")
}

fn apply_checked(
    client_buf: &mut String,
    key: KeyInput,
    action: &SessionAction,
    context: &str,
) {
    if let SessionAction::Replace {
        delete_chars,
        insert,
    } = action
    {
        let before_chars = client_buf.chars().count();
        assert!(
            *delete_chars <= before_chars,
            "{context}: delete_chars={delete_chars} > client_buf char len={before_chars} ({client_buf:?})"
        );
        let _ = insert.as_bytes();
    }
    apply_key_to_buffer(client_buf, key, action);
    let _ = std::str::from_utf8(client_buf.as_bytes()).expect("valid UTF-8 client buffer");
}

fn type_en_word(
    session: &mut SmartKeySession,
    engine: &mut SmartKeyEngine,
    client_buf: &mut String,
    word: &str,
    boundary: char,
    now_ms: &mut u64,
    context: &str,
) {
    for ch in word.chars() {
        *now_ms += 25;
        let key = KeyInput::Char(ch);
        let out = session.process_key(engine, key, *now_ms);
        apply_checked(client_buf, key, &out.action, context);
    }
    *now_ms += 25;
    let bkey = KeyInput::Char(boundary);
    let out = session.process_key(engine, bkey, *now_ms);
    apply_checked(client_buf, bkey, &out.action, context);
}

fn type_lotus_word(
    session: &mut SmartKeySession,
    engine: &mut SmartKeyEngine,
    client_buf: &mut String,
    raw_word: &str,
    boundary: char,
    now_ms: &mut u64,
    context: &str,
) {
    let opts = engine.store().lotus_options();
    for ch in raw_word.chars() {
        *now_ms += 30;
        let out = session.process_key(engine, KeyInput::Char(ch), *now_ms);
        assert_eq!(
            out.action,
            SessionAction::PassThrough,
            "{context}: non-boundary Lotus key {ch:?} must pass through"
        );
    }

    *now_ms += 30;
    let sim = simulate_lotus_word_with_options(raw_word, opts);
    if sim.needs_uinput_restore_on_break {
        client_buf.push_str(&sim.committed_at_break);
        client_buf.push(boundary);
        let common_prefix = sim
            .preedit_before_break
            .chars()
            .zip(sim.committed_at_break.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum::<usize>();
        let mut diff_added = sim.committed_at_break[common_prefix..].to_string();
        diff_added.push(boundary);
        let out = session.on_lotus_boundary_commit(engine, boundary, &diff_added, *now_ms);
        if let SessionAction::Replace {
            delete_chars,
            insert,
        } = &out.action
        {
            let before_chars = client_buf.chars().count();
            assert!(
                *delete_chars <= before_chars,
                "{context}: lotus delete_chars={delete_chars} > client_buf char len={before_chars} ({client_buf:?})"
            );
            for _ in 0..*delete_chars {
                client_buf.pop();
            }
            client_buf.push_str(insert);
            let _ = std::str::from_utf8(client_buf.as_bytes()).expect("valid UTF-8 after lotus");
        }
    } else {
        if sim.is_composed_vietnamese {
            client_buf.push_str(&sim.committed_at_break);
        } else {
            client_buf.push_str(&sim.preedit_before_break);
        }
        let bkey = KeyInput::Char(boundary);
        let out = session.process_key(engine, bkey, *now_ms);
        apply_checked(client_buf, bkey, &out.action, context);
    }
}

fn check_store_invariants(
    engine: &SmartKeyEngine,
    forbidden_personal: &[&str],
    protected_en_words: &BTreeSet<&str>,
    context: &str,
) {
    let compiled = engine.store().compiled();
    for bad in forbidden_personal {
        assert!(
            !compiled.personal_dict.contains(*bad),
            "{context}: personal_dict poisoned with {bad:?}"
        );
    }
    for word in compiled.corrections.keys() {
        assert!(
            !protected_en_words.contains(word.as_str()),
            "{context}: valid standalone English word {word:?} graduated into [corrections]"
        );
    }
}

fn assert_rules_snapshot_eq(before: &RuleStore, after: &RuleStore, context: &str) {
    let b = before.compiled();
    let a = after.compiled();
    assert_eq!(
        b.personal_dict, a.personal_dict,
        "{context}: personal_dict drifted across reload"
    );
    assert_eq!(
        b.blocklist, a.blocklist,
        "{context}: blocklist drifted across reload"
    );
    assert_eq!(
        b.corrections, a.corrections,
        "{context}: corrections drifted across reload"
    );
    assert_eq!(
        b.lang_corrections, a.lang_corrections,
        "{context}: lang_corrections drifted across reload"
    );
    assert_eq!(
        b.context_corrections, a.context_corrections,
        "{context}: context_corrections drifted across reload"
    );
    assert_eq!(
        b.snippets, a.snippets,
        "{context}: snippets drifted across reload"
    );
    assert_eq!(
        b.pinned, a.pinned,
        "{context}: pinned drifted across reload"
    );
}

fn fresh_store(tmp: &TempDirGuard) -> RuleStore {
    RuleStore::load_or_init(tmp.rules_path(), tmp.state_path(), Preset::Balanced)
        .expect("load_or_init soak store")
}

fn run_seeded_soak(engine: &mut SmartKeyEngine, seed: u64, word_budget: usize) {
    const EN_PROSE: &[&str] = &[
        "hello", "world", "system", "update", "please", "check", "after", "before", "meeting",
        "project", "branch", "build", "works", "great", "today", "notes", "clear", "speed",
        "issue", "focus",
    ];
    const EN_CONTRACTIONS: &[&str] = &["dont", "cant", "wont", "im", "its", "youre", "theyre"];
    const EN_TITLECASE_STARTERS: &[&str] = &[
        "The", "When", "Simple", "After", "Before", "Please", "Every", "Maybe", "Still", "While",
    ];
    const EN_ACRONYMS: &[&str] = &["API", "HTTP", "JSON", "CPU", "GPU", "USB", "SQL", "CLI"];
    const EN_SLANG: &[&str] = &["bruh", "idk", "tbh", "ngl", "afaik"];
    const EN_DEV_TERMS: &[&str] = &["FastAPI", "textbox", "github", "serde", "tokio", "rustc"];
    const EN_LITERALS: &[&str] = &["`foo_bar`", "https://example.com", "`cargo`"];
    const EN_TYPOS: &[(&str, &str)] = &[
        ("teh", "the"),
        ("chagnes", "changes"),
        ("recieve", "receive"),
    ];
    const RAW_TELEX_IN_EN: &[&str] = &[
        "chuwa", "chawcs", "nguowif", "tieengs", "vieetj", "khoong",
    ];
    const VI_TONED: &[&str] = &[
        "tieengs", "vieetj", "khoong", "duowcj", "ngayf", "nhuwng",
    ];
    const VI_TONELESS: &[&str] = &["nha", "anh", "con", "cho", "mai", "lan"];
    const VI_BROKEN_RESCUE: &[&str] = &["nuowcss", "hoagfn", "ttieengs", "dddi", "khooong"];
    const EN_IN_VI: &[&str] = &["If", "textbox", "github", "feel", "book", "class", "need"];
    const BOUNDARIES: &[char] = &[' ', ' ', ' ', ' ', '.', ','];

    const FORBIDDEN_PERSONAL: &[&str] = &[
        "teh", "chagnes", "recieve", "chuwa", "chawcs", "nguowif", "tieengs", "vieetj", "khoong",
        "nha", "anh", "con", "cho", "mai", "lan", "the", "when", "simple", "after", "before",
        "please", "every", "maybe", "still", "while",
    ];
    let protected_en_words: BTreeSet<&str> = EN_PROSE
        .iter()
        .chain(EN_TITLECASE_STARTERS.iter())
        .map(|s| {
            if s.chars().all(|c| c.is_ascii_lowercase()) {
                *s
            } else {
                ""
            }
        })
        .filter(|s| !s.is_empty())
        .collect();

    let tmp = TempDirGuard::new(&format!("seed_{seed}"));
    *engine.store_mut() = fresh_store(&tmp);
    engine
        .store_mut()
        .set_user_correction(&LangId::en(), "soakzz", "soakfixed")
        .expect("seed sentinel en rule");
    let mut session = SmartKeySession::new();
    session.set_lang(LangId::en());

    let mut rng = SplitMix64::new(seed);
    let mut client_buf = String::new();
    let mut now_ms = 1_000u64;
    let mut block_toggle = false;

    let mut words_typed = 0usize;
    let mut last_reload_bucket = 0usize;
    let mut block_toggle_done = false;
    while words_typed < word_budget {
        words_typed += 1;
        let i = words_typed;
        let roll = rng.gen_range(100);

        if client_buf.chars().count() > 240 {
            client_buf.clear();
            let _ = session.process_key(engine, KeyInput::NavOrClick, now_ms);
        }

        if roll < 80 {
            if session.lang() != &LangId::en() {
                session.set_lang(LangId::en());
            }
            let b = *rng.pick(BOUNDARIES);
            let sub = rng.gen_range(100);
            if sub < 28 {
                let w = rng.pick(EN_PROSE);
                type_en_word(&mut session, engine, &mut client_buf, w, b, &mut now_ms, "en_prose");
            } else if sub < 38 {
                let w = rng.pick(EN_CONTRACTIONS);
                type_en_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "en_contr");
            } else if sub < 46 {
                let w = rng.pick(EN_TITLECASE_STARTERS);
                type_en_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "en_title");
            } else if sub < 52 {
                let w = rng.pick(EN_ACRONYMS);
                type_en_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "en_acron");
            } else if sub < 58 {
                let w = rng.pick(EN_SLANG);
                type_en_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "en_slang");
            } else if sub < 64 {
                let w = rng.pick(EN_DEV_TERMS);
                type_en_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "en_dev");
            } else if sub < 69 {
                let w = rng.pick(EN_LITERALS);
                type_en_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "en_lit");
            } else if sub < 79 {
                let (typo, _) = *rng.pick(EN_TYPOS);
                type_en_word(&mut session, engine, &mut client_buf, typo, ' ', &mut now_ms, "en_typo");
            } else if sub < 86 {
                let raw = rng.pick(RAW_TELEX_IN_EN);
                type_en_word(&mut session, engine, &mut client_buf, raw, ' ', &mut now_ms, "en_raw_telex");
            } else if sub < 90 {
                type_en_word(&mut session, engine, &mut client_buf, "adn", ' ', &mut now_ms, "en_undo_next");
                now_ms += 60;
                let bs1 = session.process_key(engine, KeyInput::BackSpace, now_ms);
                apply_checked(&mut client_buf, KeyInput::BackSpace, &bs1.action, "en_undo_next_bs1");
                now_ms += 30;
                let bs2 = session.process_key(engine, KeyInput::BackSpace, now_ms);
                apply_checked(&mut client_buf, KeyInput::BackSpace, &bs2.action, "en_undo_next_bs2");
                now_ms += 30;
                let sp = session.process_key(engine, KeyInput::Char(' '), now_ms);
                apply_checked(&mut client_buf, KeyInput::Char(' '), &sp.action, "en_undo_next_sp");
                if words_typed < word_budget {
                    words_typed += 1;
                    type_en_word(&mut session, engine, &mut client_buf, "next", ' ', &mut now_ms, "en_undo_next_after");
                }
            } else if sub < 94 {
                let (typo, _) = *rng.pick(EN_TYPOS);
                type_en_word(&mut session, engine, &mut client_buf, typo, ' ', &mut now_ms, "en_undo_edit");
                now_ms += 60;
                let bs1 = session.process_key(engine, KeyInput::BackSpace, now_ms);
                apply_checked(&mut client_buf, KeyInput::BackSpace, &bs1.action, "en_undo_edit_bs1");
                now_ms += 30;
                let bs2 = session.process_key(engine, KeyInput::BackSpace, now_ms);
                apply_checked(&mut client_buf, KeyInput::BackSpace, &bs2.action, "en_undo_edit_bs2");
                now_ms += 30;
                let edit = session.process_key(engine, KeyInput::Char('z'), now_ms);
                apply_checked(&mut client_buf, KeyInput::Char('z'), &edit.action, "en_undo_edit_z");
                now_ms += 30;
                let sp = session.process_key(engine, KeyInput::Char(' '), now_ms);
                apply_checked(&mut client_buf, KeyInput::Char(' '), &sp.action, "en_undo_edit_sp");
            } else if sub < 97 {
                type_en_word(&mut session, engine, &mut client_buf, "adn", ' ', &mut now_ms, "en_undo_keep");
                now_ms += 60;
                let bs1 = session.process_key(engine, KeyInput::BackSpace, now_ms);
                apply_checked(&mut client_buf, KeyInput::BackSpace, &bs1.action, "en_undo_keep_bs1");
                now_ms += 30;
                let bs2 = session.process_key(engine, KeyInput::BackSpace, now_ms);
                apply_checked(&mut client_buf, KeyInput::BackSpace, &bs2.action, "en_undo_keep_bs2");
                now_ms += 30;
                let sp = session.process_key(engine, KeyInput::Char(' '), now_ms);
                apply_checked(&mut client_buf, KeyInput::Char(' '), &sp.action, "en_undo_keep_sp");
            } else {
                client_buf.clear();
                let _ = session.process_key(engine, KeyInput::NavOrClick, now_ms);
                for _ in 0..4 {
                    now_ms += 20;
                    let out = session.process_key(engine, KeyInput::BackSpace, now_ms);
                    apply_checked(&mut client_buf, KeyInput::BackSpace, &out.action, "en_clause_erase");
                }
            }

            if i.is_multiple_of(97) {
                for _ in 0..2 {
                    if words_typed + 2 > word_budget {
                        break;
                    }
                    words_typed += 2;
                    type_en_word(&mut session, engine, &mut client_buf, "adn", ' ', &mut now_ms, "en_repair_adn");
                    for _ in 0..4 {
                        now_ms += 25;
                        let bs = session.process_key(engine, KeyInput::BackSpace, now_ms);
                        apply_checked(&mut client_buf, KeyInput::BackSpace, &bs.action, "en_repair_bs");
                    }
                    type_en_word(&mut session, engine, &mut client_buf, "and", ' ', &mut now_ms, "en_repair_and");
                }
            }
        } else {
            if session.lang() != &LangId::vi() {
                session.set_lang(LangId::vi());
            }
            let sub = rng.gen_range(100);
            if sub < 40 {
                let w = rng.pick(VI_TONED);
                type_lotus_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "vi_toned");
            } else if sub < 60 {
                let w = rng.pick(VI_TONELESS);
                type_lotus_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "vi_toneless");
            } else if sub < 80 {
                let w = rng.pick(VI_BROKEN_RESCUE);
                type_lotus_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "vi_broken");
            } else if sub < 95 {
                let w = rng.pick(EN_IN_VI);
                type_lotus_word(&mut session, engine, &mut client_buf, w, ' ', &mut now_ms, "en_in_vi");
            } else {
                let mut probe_buf = String::new();
                type_lotus_word(&mut session, engine, &mut probe_buf, "soakzz", ' ', &mut now_ms, "vi_scope");
                assert_eq!(
                    probe_buf, "soakzz ",
                    "seed={seed} word={i}: top-level EN [corrections] fired while lang == vi"
                );
            }
        }

        if i.is_multiple_of(63) {
            let key = if (i / 63).is_multiple_of(2) {
                KeyInput::FocusLost
            } else {
                KeyInput::NavOrClick
            };
            now_ms += 20;
            let out = session.process_key(engine, key, now_ms);
            apply_checked(&mut client_buf, key, &out.action, "session_nav");
        }

        if i % 500 >= 125 && !block_toggle_done {
            if !block_toggle {
                engine
                    .store_mut()
                    .add_user_blocklist_pair("recieve", "receive")
                    .expect("blocklist mutation");
            } else {
                engine
                    .store_mut()
                    .remove_blocklist_pair("recieve", "receive")
                    .expect("blocklist mutation");
                assert!(
                    !engine
                        .store()
                        .state()
                        .staged_undo_keep
                        .keys()
                        .any(|k| k.ends_with(":recieve->receive")),
                    "seed={seed} word={i}: ghost shield survived blocklist removal"
                );
            }
            block_toggle = !block_toggle;
            block_toggle_done = true;
        }
        if words_typed % 500 < 125 {
            block_toggle_done = false;
        }

        let reload_bucket = words_typed / 250;
        if reload_bucket > last_reload_bucket {
            last_reload_bucket = reload_bucket;
            let ctx = format!("seed={seed} word={i}");
            check_store_invariants(engine, FORBIDDEN_PERSONAL, &protected_en_words, &ctx);
            engine.store_mut().flush_dirty_state().expect("flush dirty state before reload");
            let reloaded = RuleStore::load_or_init(
                tmp.rules_path(),
                tmp.state_path(),
                Preset::Balanced,
            )
            .expect("reload store from disk");
            assert_rules_snapshot_eq(engine.store(), &reloaded, &ctx);

            *engine.store_mut() = reloaded;
            let active_lang = session.lang().clone();
            session = SmartKeySession::new();
            session.set_lang(active_lang);
            client_buf.clear();
        }
    }

    check_store_invariants(
        engine,
        FORBIDDEN_PERSONAL,
        &protected_en_words,
        &format!("seed={seed} final"),
    );
}

#[test]
fn bilingual_5000_word_soak_invariants() {
    let boot_tmp = TempDirGuard::new("boot_lexicon");
    let mut engine = load_engine(&boot_tmp);
    let start = Instant::now();
    let seeds = [0x51A7_E001u64, 0x51A7_E002u64, 0x51A7_E003u64, 0x51A7_E004u64];
    for seed in seeds {
        run_seeded_soak(&mut engine, seed, 1_250);
    }
    let elapsed = start.elapsed();
    eprintln!("bilingual_5000_word_soak_invariants elapsed: {elapsed:?}");
    if !cfg!(debug_assertions) {
        assert!(
            elapsed.as_secs_f64() < 1.0,
            "release soak exceeded 1.0s regression ceiling: {elapsed:?}"
        );
    }
}

#[test]
fn blocklist_removal_clears_ghost_undo_shield_across_reload() {
    let tmp = TempDirGuard::new("rf1_ghost_shield");
    let mut now_ms = 1_000u64;

    {
        let mut engine = load_engine(&tmp);
        let mut session = SmartKeySession::new();
        session.set_lang(LangId::en());
        let mut buf = String::new();

        type_en_word(&mut session, &mut engine, &mut buf, "teh", ' ', &mut now_ms, "rf1 initial");
        assert_eq!(buf, "the ", "baseline typo `teh ` must autocorrect to `the `");

        now_ms += 60;
        let bs1 = session.process_key(&mut engine, KeyInput::BackSpace, now_ms);
        apply_checked(&mut buf, KeyInput::BackSpace, &bs1.action, "rf1 peel space");
        assert_eq!(buf, "the", "1st BackSpace in step mode peels trailing space");

        now_ms += 30;
        let bs2 = session.process_key(&mut engine, KeyInput::BackSpace, now_ms);
        apply_checked(&mut buf, KeyInput::BackSpace, &bs2.action, "rf1 revert");
        assert_eq!(buf, "teh", "2nd BackSpace in step mode reverts `the` to `teh`");

        now_ms += 30;
        let sp = session.process_key(&mut engine, KeyInput::Char(' '), now_ms);
        apply_checked(&mut buf, KeyInput::Char(' '), &sp.action, "rf1 confirm space");
        assert_eq!(buf, "teh ");

        type_en_word(&mut session, &mut engine, &mut buf, "word", ' ', &mut now_ms, "rf1 keep");
        engine
            .store_mut()
            .add_user_blocklist_pair("teh", "the")
            .expect("ensure blocklist pair present");
        engine
            .store_mut()
            .flush_rules()
            .expect("flush rules blocked state");
        engine
            .store_mut()
            .flush_state()
            .expect("flush state blocked state");

        let mut blocked_buf = String::new();
        type_en_word(
            &mut session,
            &mut engine,
            &mut blocked_buf,
            "teh",
            ' ',
            &mut now_ms,
            "rf1 blocked check",
        );
        assert_eq!(blocked_buf, "teh ", "blocked pair must stay uncorrected");

        let removed = engine
            .store_mut()
            .remove_blocklist_pair("teh", "the")
            .expect("remove_blocklist_pair");
        assert!(removed, "remove_blocklist_pair must report removal");
        engine
            .store_mut()
            .flush_rules()
            .expect("flush rules after removal");
        engine
            .store_mut()
            .flush_state()
            .expect("flush state after removal");
    }

    let mut engine = load_engine(&tmp);
    let mut session = SmartKeySession::new();
    session.set_lang(LangId::en());

    assert!(
        !engine
            .store()
            .compiled()
            .blocklist
            .contains(&("teh".to_string(), "the".to_string())),
        "blocklist must not retain (teh, the) after reload"
    );
    assert!(
        !engine
            .store()
            .state()
            .staged_undo_keep
            .keys()
            .any(|k| k.ends_with(":teh->the")),
        "staged_undo_keep must not retain residual :teh->the ghost shield after reload"
    );

    let mut after_buf = String::new();
    type_en_word(
        &mut session,
        &mut engine,
        &mut after_buf,
        "teh",
        ' ',
        &mut now_ms,
        "rf1 after reload",
    );
    assert_eq!(
        after_buf, "the ",
        "after blocklist removal + reload, `teh ` must autocorrect to `the ` again"
    );
}
