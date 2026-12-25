use std::sync::atomic::{AtomicU64, Ordering};

use fst::MapBuilder;

use super::*;
use crate::learner::LearnEvent;
use crate::lexicon::PackLexicon;
use crate::store::RuleStore;
use crate::traits::{EvalContext, UserRuleView};
use crate::types::{AppProfile, Candidate, EvalOutcome, LangId, MatchKind};
#[cfg(feature = "lang-latin")]
use crate::scorer::LatinScorer;
use crate::event_log::EventLog;
use crate::lexicon::{
    serialize_skdict_v3, CliticRules, LanguageRules, PackHeader, PackTier, SkdictV3Payload,
    WordMeta,
};
use crate::store::{DiagnosticEvent, Preset};

fn unique_tmp_dir(tag: &str) -> std::path::PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "smartkey_session_test_{tag}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_synthetic_v3_bytes(
    lang: &str,
    version: [u8; 3],
    words: &[(&str, WordMeta)],
    shorthand: &[(&str, &str)],
    rules: LanguageRules,
) -> Vec<u8> {
    let mut sorted_words = words.to_vec();
    sorted_words.sort_by(|a, b| a.0.cmp(b.0));
    let mut wb = MapBuilder::memory();
    for (w, meta) in sorted_words {
        wb.insert(w.as_bytes(), meta.pack()).unwrap();
    }
    let mut sorted_short: Vec<(String, String)> = shorthand
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    sorted_short.sort_by(|a, b| a.0.cmp(&b.0));

    let header = PackHeader {
        lang: lang.to_string(),
        pack_version: version,
        tier: PackTier::Data,
        variants: vec![format!("{lang}_{}", lang.to_uppercase())],
        freq_slots: vec![0x01],
        default_variant_idx: 0,
        feature_flags: 0,
    };
    serialize_skdict_v3(&SkdictV3Payload {
        header: &header,
        words_fst: &wb.into_inner().unwrap(),
        shorthand: &sorted_short,
        rules: Some(&rules),
        ..Default::default()
    })
}

fn feed_text(session: &mut SmartKeySession, engine: &mut SmartKeyEngine, text: &str) -> String {
    let mut buf = String::new();
    for (idx, ch) in text.chars().enumerate() {
        let out = session.process_key(engine, KeyInput::Char(ch), (idx as u64 + 1) * 10);
        apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
    }
    buf
}

#[test]
fn lexicon_registry_ignores_legacy_skdict02_emits_one_time_pack_notice_and_falls_back() {
    let dict_dir = unique_tmp_dir("legacy_reg");
    let log_dir = unique_tmp_dir("legacy_log");

    std::fs::write(dict_dir.join("en.skdict"), b"SKDICT02legacy_payload").unwrap();
    std::fs::write(dict_dir.join("fr.skdict"), b"NOT_A_PACK").unwrap();

    let store = RuleStore::in_memory(Preset::Balanced);
    let mut engine =
        SmartKeyEngine::new_from_dirs(std::slice::from_ref(&dict_dir), true, store);

    // Fallback to bundled-en succeeds; invalid fr pack is ignored.
    let en = engine.lexicon().expect("bundled en fallback");
    assert!(en.contains_valid("the", crate::types::Dialect::Mixed));
    assert!(engine.lexicon_for("fr").is_none());

    // PackNotice must NEVER pollute learner_state.json::recent_events.
    assert!(engine.store().state().recent_events.is_empty());

    // Emitting again with the same notice/detail deduplicates (one-time PackNotice).
    let (_, dup_notices) = LexiconRegistry::scan_dirs(std::slice::from_ref(&dict_dir), true);
    engine.emit_notices(dup_notices);

    // Simulates Fcitx5 startup order: set_log_dir arrives after SmartKeyEngine::new_auto.
    engine.store_mut().set_log_dir(Some(log_dir.clone()));

    let records = EventLog::read_records_in_range(&log_dir, None, None).unwrap();
    let legacy_count = records
        .iter()
        .filter(|r| {
            matches!(
                &r.event,
                DiagnosticEvent::PackNotice { notice, detail }
                    if notice == "legacy_pack_ignored" && detail.contains("skdict v2")
            )
        })
        .count();
    let invalid_count = records
        .iter()
        .filter(|r| {
            matches!(
                &r.event,
                DiagnosticEvent::PackNotice { notice, .. } if notice == "invalid_pack_ignored"
            )
        })
        .count();
    assert_eq!(legacy_count, 1, "records={records:?}");
    assert_eq!(invalid_count, 1, "records={records:?}");

    let _ = std::fs::remove_dir_all(&dict_dir);
    let _ = std::fs::remove_dir_all(&log_dir);
}

#[test]
fn lexicon_registry_user_dir_overrides_system_dir() {
    let user_dir = unique_tmp_dir("user_prio");
    let sys_dir = unique_tmp_dir("sys_prio");

    let user_es = build_synthetic_v3_bytes(
        "es",
        [0, 3, 2],
        &[(
            "hola",
            WordMeta {
                freq0: 210,
                freq1: 0,
                variant_mask: 0x01,
                flags: 0,
                word_id: 1,
            },
        )],
        &[],
        LanguageRules::default(),
    );
    let sys_es = build_synthetic_v3_bytes(
        "es",
        [0, 3, 0],
        &[(
            "adios",
            WordMeta {
                freq0: 200,
                freq1: 0,
                variant_mask: 0x01,
                flags: 0,
                word_id: 1,
            },
        )],
        &[],
        LanguageRules::default(),
    );
    std::fs::write(user_dir.join("es.skdict"), user_es).unwrap();
    std::fs::write(sys_dir.join("es.skdict"), sys_es).unwrap();

    let (reg, notices) =
        LexiconRegistry::scan_dirs(&[user_dir.clone(), sys_dir.clone()], false);
    assert!(notices.is_empty());
    let es = reg.lexicon("es").expect("es pack loaded");
    assert_eq!(es.header().pack_version, [0, 3, 2]);
    assert!(es.contains_valid("hola", crate::types::Dialect::Mixed));
    assert!(!es.contains_valid("adios", crate::types::Dialect::Mixed));

    let _ = std::fs::remove_dir_all(&user_dir);
    let _ = std::fs::remove_dir_all(&sys_dir);
}

#[test]
fn multilang_session_routes_es_and_fr_packs_and_guards_learner() {
    let es_lex = PackLexicon::from_owned_bytes(build_synthetic_v3_bytes(
        "es",
        [0, 3, 0],
        &[
            (
                "hola",
                WordMeta {
                    freq0: 210,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            ),
            (
                "porque",
                WordMeta {
                    freq0: 215,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 2,
                },
            ),
        ],
        &[("xq", "porque")],
        LanguageRules {
            capitalize_standalone_i: false,
            ..LanguageRules::default()
        },
    ))
    .unwrap();

    let fr_lex = PackLexicon::from_owned_bytes(build_synthetic_v3_bytes(
        "fr",
        [0, 3, 0],
        &[(
            "homme",
            WordMeta {
                freq0: 220,
                freq1: 0,
                variant_mask: 0x01,
                flags: 0,
                word_id: 1,
            },
        )],
        &[],
        LanguageRules {
            clitics: CliticRules {
                suffixes: Vec::new(),
                prefixes: vec!["l".to_string()],
            },
            ..LanguageRules::default()
        },
    ))
    .unwrap();

    let mut reg = LexiconRegistry::new();
    reg.insert("es", LatinScorer::new(es_lex));
    reg.insert("fr", LatinScorer::new(fr_lex));

    let mut engine = SmartKeyEngine::from_registry(reg, RuleStore::in_memory(Preset::Balanced));
    let mut session = SmartKeySession::new();
    session.set_lang(LangId("es".to_string()));

    // Spanish shorthand expansion + capitalize_standalone_i=false routing:
    assert_eq!(feed_text(&mut session, &mut engine, "xq i "), "porque i ");

    // `explain_token` inspects active_lang ("es"):
    engine.store_mut().set_active_lang(LangId("es".to_string()));
    let exp = engine.explain_token("xq", &EvalContext::default());
    assert!(matches!(
        exp.outcome,
        EvalOutcome::Autocorrect {
            ref replacement,
            kind: MatchKind::ShorthandExpansion,
            ..
        } if replacement == "porque"
    ));

    // Valid Spanish word untouched 3x must NOT graduate into `[lang.es].personal_dict`:
    for _ in 0..3 {
        let ev = session.on_mobile_untouched_commit(&mut engine, "hola");
        assert_eq!(ev, LearnEvent::None);
    }

    // Non-ASCII accented edit in "es" (`cafe -> café`) MUST stay in `es`, never hijack to `vi`:
    session.on_mobile_manual_fix(&mut engine, "cafe", "café");
    let second = session.on_mobile_manual_fix(&mut engine, "cafe", "café");
    assert!(
        matches!(
            second.as_slice(),
            [LearnEvent::GraduatedCorrection { lang, orig, fixed }]
                if lang == "es" && orig == "cafe" && fixed == "café"
        ),
        "got {second:?}"
    );

    // Switching to "fr" activates French clitic prefix elision shielding:
    session.set_lang(LangId("fr".to_string()));
    assert_eq!(feed_text(&mut session, &mut engine, "l'homme "), "l'homme ");
}

#[test]
fn installed_vi_skdict_overrides_bundled_vi_and_legacy_vi_falls_back() {
    let dict_dir = unique_tmp_dir("vi_override");
    let header = PackHeader {
        lang: "vi".to_string(),
        pack_version: [0, 9, 0],
        tier: PackTier::ImeBridge,
        variants: vec!["vi".to_string()],
        freq_slots: vec![0x01],
        default_variant_idx: 0,
        feature_flags: 0,
    };
    let bytes = serialize_skdict_v3(&SkdictV3Payload {
        header: &header,
        shorthand: &[("zzz".to_string(), "dạ vâng".to_string())],
        slang_set: &["customvi".to_string()],
        syllable_dict: &["tiếng".to_string()],
        ..Default::default()
    });
    std::fs::write(dict_dir.join("vi.skdict"), bytes).unwrap();

    let engine = SmartKeyEngine::new_from_dirs(
        std::slice::from_ref(&dict_dir),
        true,
        RuleStore::in_memory(Preset::Balanced),
    );
    assert!(
        engine.scorer_for("vi").is_none(),
        "ImeBridge pack must not expose LatinScorer"
    );
    assert_eq!(engine.lookup_vi_shorthand("zzz"), Some("dạ vâng"));
    assert!(engine.is_vi_slang_word("customvi"));
    assert_eq!(engine.lookup_vi_shorthand("ko"), None);

    // Legacy v2 vi.skdict is ignored with PackNotice and falls back to bundled-vi.
    let legacy_dir = unique_tmp_dir("vi_legacy");
    let log_dir = unique_tmp_dir("vi_legacy_log");
    std::fs::write(legacy_dir.join("vi.skdict"), b"SKDICT02oldvi").unwrap();
    let mut store = RuleStore::in_memory(Preset::Balanced);
    store.set_log_dir(Some(log_dir.clone()));
    let legacy_eng =
        SmartKeyEngine::new_from_dirs(std::slice::from_ref(&legacy_dir), true, store);
    assert_eq!(legacy_eng.lookup_vi_shorthand("ko"), Some("không"));
    let records = EventLog::read_records_in_range(&log_dir, None, None).unwrap();
    assert!(records.iter().any(|r| matches!(
        &r.event,
        DiagnosticEvent::PackNotice { notice, detail }
            if notice == "legacy_pack_ignored" && detail.contains("skdict v2")
    )));

    let _ = std::fs::remove_dir_all(&dict_dir);
    let _ = std::fs::remove_dir_all(&legacy_dir);
    let _ = std::fs::remove_dir_all(&log_dir);
}

#[cfg(feature = "bundled-en")]
#[test]
fn mobile_double_space_period_and_auto_cap_sentence_override() {
    fn feed_at(
        session: &mut SmartKeySession,
        engine: &mut SmartKeyEngine,
        buf: &mut String,
        text: &str,
        mut t_ms: u64,
    ) -> u64 {
        for ch in text.chars() {
            t_ms += 40;
            let out = session.process_key(engine, KeyInput::Char(ch), t_ms);
            apply_key_to_buffer(buf, KeyInput::Char(ch), &out.action);
        }
        t_ms
    }

    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    session.set_mobile_options(Some(true), true);

    let mut buf = String::new();
    let mut t = feed_at(&mut session, &mut engine, &mut buf, "hello  world ", 100);
    assert_eq!(buf, "Hello. World ");

    // Triple space must NOT emit a second period (`hello   ` -> `Hello.  `).
    buf.clear();
    session.reset(&mut engine);
    session.set_mobile_options(Some(true), true);
    t = feed_at(&mut session, &mut engine, &mut buf, "hello   ", t + 100);
    assert_eq!(buf, "Hello.  ");

    // Double space right after autocorrected word: `teh  ` -> `The. `
    buf.clear();
    session.reset(&mut engine);
    session.set_mobile_options(Some(true), true);
    t = feed_at(&mut session, &mut engine, &mut buf, "teh  next ", t + 100);
    assert_eq!(buf, "The. Next ");

    // Abbreviation suppresses sentence auto-cap after double-space period (`e.g  foo `).
    buf.clear();
    session.reset(&mut engine);
    session.set_mobile_options(Some(true), true);
    let _ = feed_at(&mut session, &mut engine, &mut buf, "e.g  foo ", t + 100);
    assert_eq!(buf, "e.g. foo ");
}

#[cfg(feature = "bundled-en")]
#[test]
fn mobile_pending_dot_preserves_domains_and_fixes_sentence_dot() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();

    assert_eq!(feed_text(&mut session, &mut engine, "teh.com "), "teh.com ");

    let mut buf = String::new();
    for (idx, ch) in "chagnes.".chars().enumerate() {
        let out = session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 10);
        apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
        assert_eq!(out.action, SessionAction::PassThrough);
    }
    let space_out = session.process_key(&mut engine, KeyInput::Char(' '), 500);
    assert_eq!(
        space_out.action,
        SessionAction::Replace {
            delete_chars: 8,
            insert: "changes. ".to_string(),
        }
    );
    apply_key_to_buffer(&mut buf, KeyInput::Char(' '), &space_out.action);
    assert_eq!(buf, "changes. ");
}

#[cfg(feature = "bundled-en")]
#[test]
fn mobile_candidate_suggestions_and_chip_selection_shield_and_undo() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();

    for (idx, ch) in "teh".chars().enumerate() {
        let out = session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 20);
        assert_eq!(out.action, SessionAction::PassThrough);
    }
    let cands = session.suggest_composing_candidates(&engine, 4);
    assert_eq!(cands.first().map(String::as_str), Some("the"));

    // Selecting Chip 0 (`"teh"` verbatim) immediately shields `teh -> the` in this session.
    let (del0, committed0) = session
        .select_composing_candidate(&mut engine, "teh", true, 200)
        .expect("selected chip 0");
    assert_eq!(del0, 0);
    assert_eq!(committed0, "teh ");
    assert_eq!(feed_text(&mut session, &mut engine, "teh "), "teh ");

    // Selecting Chip 1 (`"the"` for `"tge"`) supports immediate Step undo back to `"tge"`.
    for (idx, ch) in "tge".chars().enumerate() {
        let out =
            session.process_key(&mut engine, KeyInput::Char(ch), 300 + idx as u64 * 20);
        assert_eq!(out.action, SessionAction::PassThrough);
    }
    let cands2 = session.suggest_composing_candidates(&engine, 4);
    assert!(cands2.iter().any(|c| c == "the"));
    let (del1, committed1) = session
        .select_composing_candidate(&mut engine, "the", true, 400)
        .expect("selected chip 1");
    assert_eq!(del1, 0);
    assert_eq!(committed1, "the ");

    let bs1 = session.process_key(&mut engine, KeyInput::BackSpace, 450);
    assert_eq!(bs1.action, SessionAction::PassThrough);
    let bs2 = session.process_key(&mut engine, KeyInput::BackSpace, 470);
    assert_eq!(
        bs2.action,
        SessionAction::Replace {
            delete_chars: 3,
            insert: "tge".to_string(),
        }
    );
}

#[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
#[test]
fn mobile_self_composed_vi_typing_rescue_backspace_and_chips() {
    fn feed_vi(
        session: &mut SmartKeySession,
        engine: &mut SmartKeyEngine,
        committed: &mut String,
        preedit: &mut String,
        keys: &[KeyInput],
        t_ms: &mut u64,
    ) {
        for &k in keys {
            *t_ms += 30;
            if preedit.is_empty() {
                let out = session.process_key(engine, k, *t_ms);
                match &out.action {
                    SessionAction::Replace {
                        delete_chars,
                        insert,
                    } => {
                        for _ in 0..*delete_chars {
                            committed.pop();
                        }
                        committed.push_str(insert);
                    }
                    SessionAction::PassThrough => {
                        if let Some(p) = session.composing_preedit(engine) {
                            *preedit = p;
                        } else {
                            apply_key_to_buffer(committed, k, &SessionAction::PassThrough);
                        }
                    }
                }
                continue;
            }

            let pre_chars = preedit.chars().count();
            if k == KeyInput::BackSpace {
                let _ = session.process_key(engine, k, *t_ms);
                *preedit = session.composing_preedit(engine).unwrap_or_default();
                continue;
            }
            let out = session.process_key(engine, k, *t_ms);
            match &out.action {
                SessionAction::Replace {
                    delete_chars,
                    insert,
                } => {
                    if *delete_chars == pre_chars {
                        preedit.clear();
                        committed.push_str(insert);
                    } else if *delete_chars < pre_chars {
                        let keep = pre_chars - *delete_chars;
                        let head: String = preedit.chars().take(keep).collect();
                        preedit.clear();
                        committed.push_str(&head);
                        committed.push_str(insert);
                    } else {
                        let extra = *delete_chars - pre_chars;
                        preedit.clear();
                        for _ in 0..extra {
                            committed.pop();
                        }
                        committed.push_str(insert);
                    }
                }
                SessionAction::PassThrough => {
                    if let Some(p) = session.composing_preedit(engine) {
                        *preedit = p;
                    } else if let KeyInput::Char(ch) = k {
                        committed.push_str(preedit);
                        preedit.clear();
                        committed.push(ch);
                    }
                }
            }
        }
    }

    let char_keys = |s: &str| -> Vec<KeyInput> { s.chars().map(KeyInput::Char).collect() };

    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    session.set_lang(LangId::vi());
    session.set_mobile_vi_composing(true);
    session.set_mobile_options(Some(false), true);

    let mut committed = String::new();
    let mut preedit = String::new();
    let mut t = 100u64;

    // 1. Live Vietnamese Telex composition in preedit + Space commit:
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("vieetj"),
        &mut t,
    );
    assert_eq!(preedit, "việt");
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys(" "),
        &mut t,
    );
    assert_eq!(preedit, "");
    assert_eq!(committed, "việt ");

    // 2. Sentence-start auto-cap on Vietnamese word + 2x BackSpace undo preserves accents:
    session.reset(&mut engine);
    session.set_mobile_vi_composing(true);
    session.set_mobile_options(Some(true), true);
    committed.clear();
    preedit.clear();
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("chaof "),
        &mut t,
    );
    assert_eq!(committed, "Chào ");
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &[KeyInput::BackSpace, KeyInput::BackSpace],
        &mut t,
    );
    assert_eq!(committed, "chào");

    // 3. Double-space period + next-word auto-cap in Vietnamese mode:
    session.reset(&mut engine);
    session.set_mobile_vi_composing(true);
    session.set_mobile_options(Some(true), true);
    committed.clear();
    preedit.clear();
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("vieetj  nam "),
        &mut t,
    );
    assert_eq!(committed, "Việt. Nam ");

    // 4. Restore-class rescue, shorthand, non-VN auto-restore, URL shield, sentence dot:
    session.reset(&mut engine);
    session.set_mobile_vi_composing(true);
    session.set_mobile_options(Some(false), true);
    committed.clear();
    preedit.clear();
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("tienf tieeengs hoagfn ko duonxg issue "),
        &mut t,
    );
    assert_eq!(committed, "tiền tiếng hoàng không duonxg issue ");

    committed.clear();
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("vieetj.com tienf. "),
        &mut t,
    );
    assert_eq!(committed, "vieetj.com tiền. ");

    // 5. Mid-word BackSpace re-composition preserves tone/mark:
    committed.clear();
    preedit.clear();
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &[
            KeyInput::Char('v'),
            KeyInput::Char('i'),
            KeyInput::Char('e'),
            KeyInput::Char('e'),
            KeyInput::Char('t'),
            KeyInput::Char('j'),
            KeyInput::BackSpace,
            KeyInput::Char('c'),
            KeyInput::Char(' '),
        ],
        &mut t,
    );
    assert_eq!(committed, "việc ");

    // 6. Bilingual English-sentence momentum (`"hello is "` -> `"hello is "`, not `"hello í "`),
    //    raw-ASCII escape chip (`"of"` on `"ò"`), and Chip 0 composed pick (`"việt"` on `"vieetj"`):
    session.reset(&mut engine);
    session.set_mobile_vi_composing(true);
    session.set_mobile_options(Some(false), true);
    committed.clear();
    preedit.clear();
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("hello is "),
        &mut t,
    );
    assert_eq!(committed, "hello is ");

    // Standalone `"of"` composes `"ò"`, offers `"of"` escape chip, and commits `"of "`:
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("of"),
        &mut t,
    );
    assert_eq!(preedit, "ò");
    let cands = session.suggest_composing_candidates(&engine, 5);
    assert!(
        cands.iter().any(|c| c == "of"),
        "expected raw ASCII 'of' escape chip in {cands:?}"
    );
    let (del_of, picked) = session
        .select_composing_candidate(&mut engine, "of", true, t + 50)
        .expect("select of chip");
    assert_eq!(del_of, 0);
    assert_eq!(picked, "of ");

    // Selecting Chip 0 (`"việt"` for `"vieetj"`) commits `"việt "` and does not undo on BackSpace:
    preedit.clear();
    feed_vi(
        &mut session,
        &mut engine,
        &mut committed,
        &mut preedit,
        &char_keys("vieetj"),
        &mut t,
    );
    assert_eq!(preedit, "việt");
    let (del_vi, picked_vi) = session
        .select_composing_candidate(&mut engine, "việt", true, t + 80)
        .expect("select việt chip");
    assert_eq!(del_vi, 0);
    assert_eq!(picked_vi, "việt ");
    assert!(matches!(
        session.debug_snapshot().mode,
        "AfterWord"
    ));
}

#[cfg(feature = "bundled-en")]
#[test]
fn reconcile_surrounding_disarms_pending_dot_and_semicolon_on_cursor_jump() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    let mut t = 100u64;
    for ch in "chagnes.".chars() {
        t += 20;
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), t);
    }
    assert_eq!(session.debug_snapshot().mode, "PendingDot");

    // User clicked elsewhere where surrounding text does not end with `chagnes.`:
    session.reconcile_surrounding(&mut engine, "unrelated text", 14, t + 200);
    assert_eq!(session.debug_snapshot().mode, "Idle");

    let out = session.process_key(&mut engine, KeyInput::Char(' '), t + 240);
    assert_eq!(out.action, SessionAction::PassThrough);

    // Same for PendingSemicolon:
    for ch in "don;".chars() {
        t += 20;
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), t);
    }
    assert_eq!(session.debug_snapshot().mode, "PendingSemi");
    session.reconcile_surrounding(&mut engine, "other place", 11, t + 200);
    assert_eq!(session.debug_snapshot().mode, "Idle");
}

#[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
#[test]
fn pending_dot_snapshots_lotus_composing_across_fcitx5_dot_reset() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    session.set_lang(LangId::vi());

    // Type `issue` while Lotus composed mid-word (`isue` on screen), then `.` arrives
    // (consuming Lotus activity so `lotus_composing` is cleared to `false` before Space).
    let mut t = 100u64;
    for ch in "issue".chars() {
        t += 20;
        session.set_lotus_composing(true);
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), t);
    }
    t += 20;
    session.set_lotus_composing(true);
    let dot_out = session.process_key(&mut engine, KeyInput::Char('.'), t);
    assert_eq!(dot_out.action, SessionAction::PassThrough);
    assert_eq!(session.debug_snapshot().mode, "PendingDot");

    // Space arrives after Fcitx5 cleared `lotus_composing = false`:
    t += 20;
    session.set_lotus_composing(false);
    let space_out = session.process_key(&mut engine, KeyInput::Char(' '), t);
    assert_eq!(
        space_out.action,
        SessionAction::Replace {
            delete_chars: 5,
            insert: "issue. ".to_string(),
        }
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn bypass_and_disabled_gate_mobile_hooks_candidate_select_and_reset() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();

    // Bypass profile blocks mobile hooks and candidate selection:
    session.set_profile(AppProfile::Bypass);
    session.on_mobile_auto_commit("teh", "the");
    assert!(matches!(
        session.on_mobile_undo_keep(&mut engine, "teh", "the"),
        LearnEvent::None
    ));
    assert!(session
        .on_mobile_manual_fix(&mut engine, "fomr", "from")
        .is_empty());
    assert!(matches!(
        session.on_mobile_untouched_commit(&mut engine, "secretpw"),
        LearnEvent::None
    ));
    assert!(session
        .select_composing_candidate(&mut engine, "the", true, 100)
        .is_none());
    assert!(!engine.store().is_pair_blocked("teh", "the"));
    assert!(!engine.store().state().untouched_unknowns.contains_key("en:secretpw"));

    // Disabled engine blocks reset flushes and mobile hooks:
    session.set_profile(AppProfile::Prose);
    let _ = feed_text(&mut session, &mut engine, "customtok ");
    engine.store_mut().set_settings_batch(&[("settings.enabled", "false")]).unwrap();
    let evs = session.reset(&mut engine);
    assert!(evs.is_empty());
    assert!(
        !engine
            .store()
            .state()
            .untouched_unknowns
            .contains_key("en:customtok"),
        "reset() with enabled=false must not flush pending_unknown: {:?}",
        engine.store().state().untouched_unknowns
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn markdown_inline_code_shields_manual_edits_and_select_candidate_returns_delete_chars() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();

    // Manual edit inside backtick inline code must not learn or stage:
    let _ = feed_text(&mut session, &mut engine, "`fomr <CBS>from` ");
    assert!(engine.store().state().staged_corrections.is_empty());

    // Post-backspace EditingPrevious candidate selection returns non-zero delete_chars:
    let _ = feed_text(&mut session, &mut engine, "form ");
    for k in 0..5u64 {
        let _ = session.process_key(&mut engine, KeyInput::BackSpace, 300 + k * 20);
    }
    let _ = session.process_key(&mut engine, KeyInput::Char('t'), 420);
    let _ = session.process_key(&mut engine, KeyInput::Char('g'), 440);
    let _ = session.process_key(&mut engine, KeyInput::Char('e'), 460);
    let (del, insert) = session
        .select_composing_candidate(&mut engine, "the", true, 480)
        .expect("should select candidate in EditingPrevious");
    assert_eq!(del, 3);
    assert_eq!(insert, "the ");
}

#[cfg(feature = "bundled-en")]
#[test]
fn multi_lang_session_views_isolate_rules_and_bilingual_vi_stages_contractions() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    engine
        .store_mut()
        .add_correction(&LangId::en(), "teh", "the");
    engine
        .store_mut()
        .add_correction(&LangId("es".into()), "qeu", "que");
    engine.store_mut().set_active_lang(LangId("es".into()));

    // English session still sees `teh -> the` even though `engine.store.active_lang` is `"es"`:
    let mut en_session = SmartKeySession::new();
    en_session.set_lang(LangId::en());
    let mut cands = Vec::new();
    en_session.filter_and_rerank_candidates(&engine, "teh", &mut cands);
    assert_eq!(cands.first().map(|c| c.replacement.as_str()), Some("the"));

    // Bilingual `vi` mode requires 2x undo-keep for curated English contractions (`dont -> don't`):
    let mut vi_session = SmartKeySession::new();
    vi_session.set_lang(LangId::vi());
    vi_session.on_mobile_auto_commit("dont", "don't");
    let ev1 = vi_session.on_mobile_undo_keep(&mut engine, "dont", "don't");
    assert_eq!(
        ev1,
        LearnEvent::ShieldedWordSession {
            word: "dont".to_string()
        }
    );
    assert!(!engine.store().compiled().blocklist.contains(&("dont".to_string(), "don't".to_string())));
}

#[cfg(feature = "bundled-en")]
#[test]
fn after_word_punctuation_clears_context_ring_and_sentence_momentum() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    session.set_lang(LangId::vi());
    let mut buf = String::new();
    // Build positive EN momentum and context words via AfterWord, then hit `,` and `.` from AfterWord:
    for ch in "the quick ".chars() {
        let out = session.process_key(&mut engine, KeyInput::Char(ch), 100);
        apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
    }
    assert_eq!(session.context_ring().prev_pair(), (Some("the"), Some("quick")));
    assert!(session.clause_log_odds() > 0.0);

    let comma_out = session.process_key(&mut engine, KeyInput::Char(','), 120);
    apply_key_to_buffer(&mut buf, KeyInput::Char(','), &comma_out.action);
    assert!(
        session.context_ring().is_empty(),
        "AfterWord + `,` must clear context_ring"
    );
    assert!(
        session.clause_log_odds() > 0.0,
        "non-sentence `,` preserves clause momentum"
    );

    for ch in " brown ".chars() {
        let out = session.process_key(&mut engine, KeyInput::Char(ch), 140);
        apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
    }
    assert_eq!(session.context_ring().prev_pair(), (None, Some("brown")));

    let period_out = session.process_key(&mut engine, KeyInput::Char('.'), 160);
    apply_key_to_buffer(&mut buf, KeyInput::Char('.'), &period_out.action);
    assert!(
        session.context_ring().is_empty(),
        "AfterWord + `.` must clear context_ring"
    );
    assert_eq!(
        session.clause_log_odds(),
        0.0,
        "AfterWord + `.` must clear lang_momentum"
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn ctrl_backspace_on_just_autocorrected_cancels_pending_recent_word() {
    // 1. UndoMode::Off: CtrlBackSpace on JustAutocorrected must cancel pending_recent_word.
    let mut store_off = RuleStore::in_memory(crate::store::Preset::Balanced);
    store_off.set_setting("settings.undo_mode", "off").unwrap();
    let mut engine_off = SmartKeyEngine::new_bundled(store_off).unwrap();
    let mut sess_off = SmartKeySession::new();
    let _ = feed_text(&mut sess_off, &mut engine_off, "teh ");
    let _ = sess_off.process_key(&mut engine_off, KeyInput::CtrlBackSpace, 200);
    let _ = sess_off.reset(&mut engine_off);
    assert!(
        !engine_off.store().is_recent_word_for("en", "the"),
        "CtrlBackSpace under UndoMode::Off must cancel pending_recent_word"
    );

    // 2. Multi-word autocorrect (`a lot`): CtrlBackSpace must cancel pending_recent_word.
    let mut engine_multi = SmartKeyEngine::in_memory_default().unwrap();
    let mut sess_multi = SmartKeySession::new();
    let _ = feed_text(&mut sess_multi, &mut engine_multi, "alot ");
    let _ = sess_multi.process_key(&mut engine_multi, KeyInput::CtrlBackSpace, 200);
    let _ = sess_multi.reset(&mut engine_multi);
    assert!(
        !engine_multi.store().is_recent_word_for("en", "a"),
        "CtrlBackSpace on multi-word autocorrect must cancel pending_recent_word"
    );
    assert!(
        !engine_multi.store().is_recent_word_for("en", "lot"),
        "CtrlBackSpace on multi-word autocorrect must cancel pending_recent_word"
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn article_phonology_is_en_only_and_skips_french_and_unix_j_glide() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut fr_session = SmartKeySession::new();
    fr_session.set_lang(LangId("fr".into()));
    let mut fr_buf = String::new();
    for (idx, ch) in "il a un ".chars().enumerate() {
        let out = fr_session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 20);
        apply_key_to_buffer(&mut fr_buf, KeyInput::Char(ch), &out.action);
    }
    assert_eq!(fr_buf, "il a un ", "French `il a un` must never rewrite to `an`");

    let mut en_session = SmartKeySession::new();
    en_session.set_lang(LangId::en());
    assert_eq!(feed_text(&mut en_session, &mut engine, "a unix "), "a unix ");
    assert_eq!(feed_text(&mut en_session, &mut engine, "a url "), "a url ");
    assert_eq!(feed_text(&mut en_session, &mut engine, "an unix "), "a unix ");
}

#[cfg(feature = "bundled-en")]
#[test]
fn undo_step_first_backspace_space_and_edit_do_not_leak_context_ring() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();

    // 1. `"united staets "` -> 1x BS (pops `' '`) -> `' '` (re-adds `' '`) -> `"postl "`
    //    must NOT push a duplicate `"states"` onto `context_ring`.
    let mut s1 = SmartKeySession::new();
    let mut b1 = String::new();
    let _ = feed_text(&mut s1, &mut engine, "united staets ");
    b1.push_str("united states ");
    assert_eq!(s1.context_ring().prev_pair(), (Some("united"), Some("states")));
    let bs = s1.process_key(&mut engine, KeyInput::BackSpace, 200);
    apply_key_to_buffer(&mut b1, KeyInput::BackSpace, &bs.action);
    let sp = s1.process_key(&mut engine, KeyInput::Char(' '), 220);
    apply_key_to_buffer(&mut b1, KeyInput::Char(' '), &sp.action);
    assert_eq!(
        s1.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["united", "states"],
        "re-inserting space after 1x Step BS must not duplicate `states` in context_ring"
    );
    let after = feed_text(&mut s1, &mut engine, "postl ");
    assert_eq!(after, "postal ");
    assert_eq!(
        s1.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["united", "states", "postal"]
    );

    // 2. `"united staets "` -> 1x BS -> `"man "` (`"statesman"`) must pop abandoned `"states"` from `context_ring`.
    let mut s2 = SmartKeySession::new();
    let _ = feed_text(&mut s2, &mut engine, "united staets ");
    let _ = s2.process_key(&mut engine, KeyInput::BackSpace, 300);
    let _ = feed_text(&mut s2, &mut engine, "man ");
    assert_eq!(
        s2.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["united", "statesman"],
        "editing un-undone autocorrect after 1x Step BS must not retain abandoned `states`"
    );

    // 3. `"in the fomr "` -> 1x BS -> `"s "` yields `["in", "the", "forms"]`.
    let mut s3 = SmartKeySession::new();
    let _ = feed_text(&mut s3, &mut engine, "in the fomr ");
    let _ = s3.process_key(&mut engine, KeyInput::BackSpace, 400);
    let _ = feed_text(&mut s3, &mut engine, "s ");
    assert_eq!(
        s3.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["in", "the", "forms"]
    );
}

#[test]
fn context_ring_buffer_fill_slice_chronological_and_zero_alloc_wrap() {
    let mut ring = ContextRingBuffer::new();
    {
        let mut buf = [""; ContextRingBuffer::CAPACITY];
        assert_eq!(ring.fill_slice(&mut buf), 0);
    }

    ring.push("The");
    ring.push("Quick");
    ring.push("brown,");
    {
        let mut buf = [""; ContextRingBuffer::CAPACITY];
        let n = ring.fill_slice(&mut buf);
        assert_eq!(n, 3);
        assert_eq!(&buf[..n], &["the", "quick", "brown"]);
    }

    let extras = [
        "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India",
        "Juliet",
    ];
    for w in extras {
        ring.push(w);
    }
    {
        let mut buf = [""; ContextRingBuffer::CAPACITY];
        let n2 = ring.fill_slice(&mut buf);
        assert_eq!(n2, ContextRingBuffer::CAPACITY);
        assert_eq!(
            &buf[..n2],
            &[
                "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
                "india", "juliet"
            ]
        );
    }
}

#[cfg(feature = "bundled-en")]
#[test]
fn editing_previous_and_after_word_reflect_context_before_edited_token() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    let mut buf = String::new();
    for (idx, ch) in "the quick brown ".chars().enumerate() {
        let out = session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 20);
        apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
    }
    assert_eq!(session.debug_snapshot().mode, "AfterWord");

    {
        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let n_after = session.context_ring().fill_slice(&mut ctx_buf);
        assert_eq!(&ctx_buf[..n_after], &["the", "quick", "brown"]);
    }

    // BackSpace across Space into `EditingPrevious` pops `brown` so context reflects
    // strictly the tokens BEFORE the edited word (`["the", "quick"]`).
    let bs = session.process_key(&mut engine, KeyInput::BackSpace, 500);
    apply_key_to_buffer(&mut buf, KeyInput::BackSpace, &bs.action);
    assert_eq!(session.debug_snapshot().mode, "EditingPrevious");
    {
        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let n_edit = session.context_ring().fill_slice(&mut ctx_buf);
        assert_eq!(&ctx_buf[..n_edit], &["the", "quick"]);
    }

    // Mobile candidate suggestion while in EditingPrevious sees context before edited token:
    let cands = session.suggest_composing_candidates(&engine, 3);
    assert!(!cands.contains(&"brown".to_string()));

    // Re-commit edited token with Space pushes it back onto the ring.
    let sp = session.process_key(&mut engine, KeyInput::Char(' '), 540);
    apply_key_to_buffer(&mut buf, KeyInput::Char(' '), &sp.action);
    assert_eq!(session.debug_snapshot().mode, "AfterWord");
    {
        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let n_recommit = session.context_ring().fill_slice(&mut ctx_buf);
        assert_eq!(&ctx_buf[..n_recommit], &["the", "quick", "brown"]);
    }
}

#[cfg(feature = "bundled-en")]
#[test]
fn reload_dicts_preserves_explicit_in_memory_and_succeeds_with_bundled_auto() {
    // 1. ExplicitInMemory via `from_registry` / `new` preserves custom packs on reload_dicts().
    let es_lex = PackLexicon::from_owned_bytes(build_synthetic_v3_bytes(
        "zz",
        [0, 3, 0],
        &[(
            "zork",
            WordMeta {
                freq0: 210,
                freq1: 0,
                variant_mask: 0x01,
                flags: 0,
                word_id: 1,
            },
        )],
        &[],
        LanguageRules::default(),
    ))
    .unwrap();
    let mut reg = LexiconRegistry::new();
    reg.insert("zz", LatinScorer::new(es_lex));
    let mut explicit_eng =
        SmartKeyEngine::from_registry(reg, RuleStore::in_memory(Preset::Balanced));
    assert!(explicit_eng.reload_dicts());
    assert!(
        explicit_eng.lexicon_for("zz").is_some(),
        "ExplicitInMemory must not overwrite caller-provided registry on reload_dicts"
    );
    assert!(
        explicit_eng.lexicon_for("en").is_none(),
        "ExplicitInMemory must not swap in load_default packs"
    );

    let mut empty_eng = SmartKeyEngine::new(None, RuleStore::in_memory(Preset::Balanced));
    assert!(
        !empty_eng.reload_dicts(),
        "empty ExplicitInMemory returns false when zero packs exist"
    );

    // 2. CustomDirs with empty dir + bundled_fallback=true returns true (bundled packs active).
    let empty_dir = unique_tmp_dir("reload_empty_custom");
    let mut custom_eng = SmartKeyEngine::new_from_dirs(
        std::slice::from_ref(&empty_dir),
        true,
        RuleStore::in_memory(Preset::Balanced),
    );
    assert!(custom_eng.reload_dicts());
    assert!(custom_eng.lexicon_for("en").is_some());

    // 3. CustomDirs with empty dir + bundled_fallback=false returns false (zero packs).
    let mut no_fallback_eng = SmartKeyEngine::new_from_dirs(
        std::slice::from_ref(&empty_dir),
        false,
        RuleStore::in_memory(Preset::Balanced),
    );
    assert!(!no_fallback_eng.reload_dicts());

    let _ = std::fs::remove_dir_all(&empty_dir);
}

#[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
#[test]
fn lang_switch_preserves_just_autocorrected_undo_and_sentence_code_state() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();

    // 1. Mid-sentence autocorrect (`hello teh ` -> `hello the `), then switch en -> vi.
    let mut out_buf = feed_text(&mut session, &mut engine, "hello teh ");
    assert_eq!(out_buf, "hello the ");
    assert_eq!(session.debug_snapshot().mode, "JustAutocorrected");
    assert!(!session.at_sentence_start);

    session.set_lang(LangId::vi());
    let _ = session.reset_for_lang_switch(&mut engine);

    assert_eq!(session.debug_snapshot().mode, "JustAutocorrected");
    assert!(
        !session.at_sentence_start,
        "mid-sentence lang switch must preserve at_sentence_start = false"
    );

    // 2x BackSpace undo after lang switch still restores `teh`, and confirming with Space
    // shields/blocks `teh -> the` under original language `"en"`.
    let bs1 = session.process_key(&mut engine, KeyInput::BackSpace, 200);
    apply_key_to_buffer(&mut out_buf, KeyInput::BackSpace, &bs1.action);
    assert_eq!(bs1.action, SessionAction::PassThrough);
    let bs2 = session.process_key(&mut engine, KeyInput::BackSpace, 220);
    apply_key_to_buffer(&mut out_buf, KeyInput::BackSpace, &bs2.action);
    assert_eq!(out_buf, "hello teh");
    assert_eq!(session.debug_snapshot().mode, "EditingRestored");

    let sp = session.process_key(&mut engine, KeyInput::Char(' '), 240);
    apply_key_to_buffer(&mut out_buf, KeyInput::Char(' '), &sp.action);
    assert_eq!(out_buf, "hello teh ");
    assert!(
        engine.store().is_pair_blocked("teh", "the"),
        "undo resolution after en->vi switch must block pair in original language"
    );

    // 2. Abbreviation `e.g. ` suppresses sentence cap across lang switch, and markdown code stays active.
    let mut s2 = SmartKeySession::new();
    let _ = feed_text(&mut s2, &mut engine, "use e.g. `foo");
    assert!(s2.at_sentence_start);
    assert!(s2.suppress_sentence_cap);
    assert!(s2.in_markdown_code());

    s2.set_lang(LangId::vi());
    let _ = s2.reset_for_lang_switch(&mut engine);
    assert!(s2.at_sentence_start);
    assert!(s2.suppress_sentence_cap);
    assert!(s2.in_markdown_code());
}

#[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
#[test]
fn select_composing_candidate_commits_and_disarms_pending_dot_and_semicolon() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();

    // 1. PendingTrailingDot Chip 0 selection on Latin word (`"chagnes."`).
    for (i, ch) in "chagnes.".chars().enumerate() {
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), (i as u64 + 1) * 20);
    }
    assert_eq!(session.debug_snapshot().mode, "PendingDot");
    let (del, committed) = session
        .select_composing_candidate(&mut engine, "chagnes.", true, 500)
        .expect("PendingTrailingDot Chip 0 should commit");
    assert_eq!(del, 0);
    assert_eq!(committed, "chagnes. ");
    assert_eq!(session.debug_snapshot().mode, "Idle");
    assert!(engine.store().is_pair_blocked("chagnes", "changes"));

    // 2. PendingSemicolon Chip 0 selection (`"hello;"`).
    for (i, ch) in "hello;".chars().enumerate() {
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), 600 + i as u64 * 20);
    }
    assert_eq!(session.debug_snapshot().mode, "PendingSemi");
    let (del2, committed2) = session
        .select_composing_candidate(&mut engine, "hello;", true, 900)
        .expect("PendingSemicolon Chip 0 should commit");
    assert_eq!(del2, 0);
    assert_eq!(committed2, "hello; ");
    assert_eq!(session.debug_snapshot().mode, "Idle");

    // 3. Self-composed Vietnamese PendingTrailingDot Chip 0 selection (`"tieenf."` -> `"tiền."`).
    session.set_lang(LangId::vi());
    session.set_mobile_vi_composing(true);
    for (i, ch) in "tieenf.".chars().enumerate() {
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), 1000 + i as u64 * 20);
    }
    assert_eq!(session.debug_snapshot().mode, "PendingDot");
    let (del3, committed3) = session
        .select_composing_candidate(&mut engine, "tiền.", true, 1300)
        .expect("Vi PendingTrailingDot Chip 0 should commit");
    assert_eq!(del3, 0);
    assert_eq!(committed3, "tiền. ");
    assert_eq!(session.debug_snapshot().mode, "Idle");

    // 4. Selecting a rescue replacement chip (`"tienf."` -> `"tiền."`) disarms PendingDot into JustAutocorrected.
    for (i, ch) in "tienf.".chars().enumerate() {
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), 1400 + i as u64 * 20);
    }
    assert_eq!(session.debug_snapshot().mode, "PendingDot");
    let (del4, committed4) = session
        .select_composing_candidate(&mut engine, "tiền.", true, 1700)
        .expect("Vi PendingTrailingDot rescue chip should commit");
    assert_eq!(del4, 0);
    assert_eq!(committed4, "tiền. ");
    assert_eq!(session.debug_snapshot().mode, "JustAutocorrected");
}

#[cfg(feature = "bundled-en")]
#[test]
fn stage_pending_recent_word_flushes_pre_backtick_word_before_markdown_check() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    let _ = feed_text(&mut session, &mut engine, "alpha `beta` gamma ");
    let _ = session.reset(&mut engine);
    assert!(
        engine.store().is_recent_word_for("en", "alpha"),
        "pre-backtick word must flush into RecentWordCache instead of being wiped by closing backtick"
    );
    assert!(
        !engine.store().is_recent_word_for("en", "beta"),
        "inline markdown code token must remain shielded from RecentWordCache"
    );
    assert!(engine.store().is_recent_word_for("en", "gamma"));
}

#[test]
fn f01_reconcile_whitespace_jump_handles_multibyte_unicode_whitespace() {
    let mut ring = ContextRingBuffer::new();

    // Single NBSP (2-byte UTF-8), em-space (3-byte UTF-8), and ideographic space (3-byte UTF-8)
    // followed by a mid-word partial token.
    ring.reconcile_whitespace_jump("hello\u{00A0}wor");
    assert_eq!(ring.prev_pair().1, Some("hello"));

    ring.reconcile_whitespace_jump("alpha\u{2003}beta\u{3000}gam");
    assert_eq!(ring.prev_pair(), (Some("alpha"), Some("beta")));

    // Multiple consecutive mixed Unicode spaces before partial token.
    ring.reconcile_whitespace_jump("one\u{00A0}\u{2003}\u{3000}two\u{00A0}\u{00A0}thr");
    assert_eq!(ring.prev_pair(), (Some("one"), Some("two")));

    // End-to-end via reconcile_surrounding (active Composing token mismatches jumped text).
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    let _ = feed_text(&mut session, &mut engine, "old");
    let text = "foo\u{3000}\u{00A0}bar\u{2003}baz";
    let cursor_chars = text.chars().count();
    session.reconcile_surrounding(&mut engine, text, cursor_chars, 500);
    assert_eq!(session.debug_snapshot().prev_word, "bar");
    let mut buf = [""; ContextRingBuffer::CAPACITY];
    let n = session.context_ring.fill_slice(&mut buf);
    assert_eq!(&buf[..n], &["foo", "bar"]);
}

#[cfg(feature = "bundled-en")]
#[test]
fn f02_tab_in_editing_restored_commits_third_word_and_handles_empty_buf() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();

    // Trigger autocorrect "teh " -> "the", undo with BackSpace, edit to a 3rd word "tea", press Tab.
    let _ = feed_text(&mut session, &mut engine, "teh ");
    let _ = session.process_key(&mut engine, KeyInput::BackSpace, 200);
    let _ = session.process_key(&mut engine, KeyInput::BackSpace, 220);
    let _ = session.process_key(&mut engine, KeyInput::Char('a'), 240);
    assert_eq!(session.debug_snapshot().mode, "EditingRestored");

    let out = session.process_key(&mut engine, KeyInput::Tab, 260);
    assert_eq!(session.debug_snapshot().mode, "Idle");
    assert!(
        out.learn_events.iter().any(|e| !matches!(e, LearnEvent::None)),
        "Tab in EditingRestored with a 3rd-word buf must commit and resolve the edit, got {:?}",
        out.learn_events
    );

    // Empty buf in EditingRestored on Tab resets cleanly to Idle without panicking or recording.
    let _ = feed_text(&mut session, &mut engine, "adn ");
    let _ = session.process_key(&mut engine, KeyInput::BackSpace, 380);
    let _ = session.process_key(&mut engine, KeyInput::CtrlBackSpace, 400);
    assert_eq!(session.debug_snapshot().mode, "EditingRestored");
    let empty_out = session.process_key(&mut engine, KeyInput::Tab, 420);
    assert_eq!(session.debug_snapshot().mode, "Idle");
    assert!(empty_out.learn_events.is_empty());

    // Mode::Composing on Tab stays excluded so completion prefixes are not learned as unknown.
    let _ = feed_text(&mut session, &mut engine, "zzzprefix");
    assert_eq!(session.debug_snapshot().mode, "Composing");
    let tab_comp = session.process_key(&mut engine, KeyInput::Tab, 500);
    assert_eq!(session.debug_snapshot().mode, "Idle");
    assert!(tab_comp.learn_events.is_empty());
}

#[cfg(feature = "bundled-en")]
#[test]
fn f03_explain_token_fallback_uses_explicit_lang_not_active_lang() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    engine.store_mut().set_active_lang(LangId::en());
    engine
        .store_mut()
        .add_correction(&LangId("fr".to_string()), "bonjr", "bonjour");
    let ctx = EvalContext::default();
    let cfg = crate::types::ScorerConfig::default();

    // "fr" has no Data scorer, so explain_token_for_lang_with_config hits the fallback path.
    // active_lang is "en", so passing "fr" must still return the "fr" correction rule.
    let exp = engine.explain_token_for_lang_with_config("fr", "bonjr", &ctx, &cfg);
    assert!(
        matches!(
            exp.outcome,
            EvalOutcome::Autocorrect {
                ref replacement,
                kind: MatchKind::UserCorrectionRule,
                ..
            } if replacement == "bonjour"
        ),
        "expected fr correction 'bonjour', got {:?}",
        exp.outcome
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn f04_select_composing_candidate_respects_markdown_code_guard() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let mut session = SmartKeySession::new();
    {
        let lc = engine.store_mut().learning_config_mut();
        lc.unknown_threshold = 1;
    }

    // Latin branch inside markdown code (`...`).
    let _ = feed_text(&mut session, &mut engine, "`xyzcodetok");
    assert!(session.in_markdown_code);
    let _ = session.select_composing_candidate(&mut engine, "xyzcodetok", true, 200);
    assert!(
        !engine.store().view_for("en").is_personal_word("xyzcodetok"),
        "Latin markdown code token must not enter personal_dict via select_composing_candidate"
    );

    // Close code span, switch to self-composed Vietnamese, open code span again.
    let _ = session.process_key(&mut engine, KeyInput::Char('`'), 220);
    session.set_lang(LangId::vi());
    session.set_mobile_vi_composing(true);
    let _ = feed_text(&mut session, &mut engine, "`xyzvitok");
    assert!(session.in_markdown_code);
    let _ = session.select_composing_candidate(&mut engine, "xyzvitok", true, 400);
    assert!(
        !engine.store().view_for("vi").is_personal_word("xyzvitok"),
        "Vietnamese markdown code token must not enter personal_dict via select_composing_candidate"
    );
}

#[test]
fn f05_filter_and_rerank_candidates_dedups_personal_word_case_variants() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    let session = SmartKeySession::new();
    engine
        .store_mut()
        .add_personal_word(&LangId::en(), "myterm");

    let mut candidates = vec![
        Candidate {
            replacement: "other".to_string(),
            score: 1.0,
            edit_cost: 0.5,
            freq: 100,
            bigram_boost: 0.0,
            kind: MatchKind::ValidWord,
        },
        Candidate {
            replacement: "myterm".to_string(),
            score: 0.8,
            edit_cost: 0.0,
            freq: 80,
            bigram_boost: 0.0,
            kind: MatchKind::ValidWord,
        },
        Candidate {
            replacement: "MYTERM".to_string(),
            score: 0.7,
            edit_cost: 0.0,
            freq: 70,
            bigram_boost: 0.0,
            kind: MatchKind::ValidWord,
        },
    ];

    session.filter_and_rerank_candidates(&engine, "MyTerm", &mut candidates);
    let matching_count = candidates
        .iter()
        .filter(|c| c.replacement.to_lowercase() == "myterm")
        .count();
    assert_eq!(matching_count, 1, "expected deduplicated personal word entry");
    assert_eq!(candidates[0].replacement, "MyTerm");
    assert_eq!(candidates[0].score, 100.0);
    assert_eq!(candidates[0].kind, MatchKind::ValidWord);
    assert_eq!(candidates.len(), 2);
}

#[cfg(feature = "bundled-en")]
#[test]
fn mobile_filter_and_rerank_orders_context_before_correction_and_respects_blocks() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    engine
        .store_mut()
        .add_correction(&LangId::en(), "teh", "thecorr");
    engine
        .store_mut()
        .add_context_correction("in", "teh", "thectx");

    let mut session = SmartKeySession::new();
    for (idx, ch) in "in ".chars().enumerate() {
        session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 10);
    }
    let mut candidates = Vec::new();
    session.filter_and_rerank_candidates(&engine, "teh", &mut candidates);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].replacement, "thectx");
    assert_eq!(candidates[0].kind, MatchKind::UserContextRule);
    assert_eq!(candidates[0].score, 9.0);
    assert_eq!(candidates[1].replacement, "thecorr");
    assert_eq!(candidates[1].kind, MatchKind::UserCorrectionRule);
    assert_eq!(candidates[1].score, 8.5);

    engine.store_mut().add_permanent_block("teh", "thectx");
    let mut after_ctx_block = Vec::new();
    session.filter_and_rerank_candidates(&engine, "teh", &mut after_ctx_block);
    assert_eq!(after_ctx_block.len(), 1);
    assert_eq!(after_ctx_block[0].replacement, "thecorr");
    assert_eq!(after_ctx_block[0].kind, MatchKind::UserCorrectionRule);

    engine.store_mut().add_permanent_block("teh", "thecorr");
    let mut after_both_blocked = Vec::new();
    session.filter_and_rerank_candidates(&engine, "teh", &mut after_both_blocked);
    assert!(after_both_blocked.is_empty());
}

#[cfg(feature = "bundled-en")]
#[test]
fn set_profile_resets_markdown_code_and_sentence_flags() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();
    engine
        .store_mut()
        .set_setting("settings.auto_capitalize_sentence", "true")
        .unwrap();
    let mut session = SmartKeySession::new();
    session.set_profile(AppProfile::Chat);
    for (idx, ch) in "`code ".chars().enumerate() {
        session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 10);
    }
    assert!(session.in_markdown_code());
    session.suppress_sentence_cap = true;
    session.last_space_ms = Some(150);

    session.set_profile(AppProfile::Prose);
    assert!(!session.in_markdown_code());
    assert!(session.at_sentence_start);
    assert!(!session.suppress_sentence_cap);
    assert_eq!(session.last_space_ms, None);

    let mut buf = String::new();
    for (idx, ch) in "teh ".chars().enumerate() {
        let out = session.process_key(&mut engine, KeyInput::Char(ch), 500 + idx as u64 * 10);
        apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
    }
    assert_eq!(buf, "The ");
}
