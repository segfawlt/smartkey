use std::sync::atomic::Ordering;

use crate::traits::UserRuleView;
use crate::types::{
    Aggressiveness, AppProfile, LearningMode, MatchKind, PassiveLearningScope, UndoMode,
};

use super::state::TMP_NONCE;
use super::*;
use crate::session::{KeyInput, SmartKeyEngine, SmartKeySession};

fn temp_store_dir(tag: &str) -> PathBuf {
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "smartkey_store_test_{tag}_{}_{nonce}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn atomic_writes_leave_no_tmp_files_and_quarantine_corrupt_state() {
    let dir = temp_store_dir("atomic_quarantine");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    store.add_correction(&LangId::en(), "fomr", "from");
    store.log_autocorrect_applied("fomr", "from", MatchKind::UserCorrectionRule);

    let leftovers: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

    // Write truncated JSON to `learner_state.json` -> reload quarantines it instead of silent loss
    let broken_json = b"{\"staged_corrections\": {\"en:fomr->from\": ";
    fs::write(&state_path, broken_json).unwrap();

    let reloaded =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    assert!(reloaded.state().applied_counts.is_empty());

    let quarantined: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with("learner_state.json.corrupt-"))
        })
        .collect();
    assert_eq!(quarantined.len(), 1);
    assert_eq!(fs::read(&quarantined[0]).unwrap(), broken_json);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn broken_rules_toml_preserves_disabled_flags_and_surfaces_parse_lock_error() {
    let dir = temp_store_dir("parse_locked");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let broken_toml = "\
version = 1
[settings]
enabled = false
[plugins]
vi_lotus = false
[corrections
fomr = \"from\"
";
    fs::write(&rules_path, broken_toml).unwrap();

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    assert!(store.is_parse_locked());
    assert!(store.parse_error().is_some());
    assert!(
        !store.compiled().enabled,
        "broken rules.toml with enabled = false must NOT silently re-enable SmartKey"
    );
    assert!(
        !store.compiled().vi_lotus_enabled,
        "broken rules.toml with vi_lotus = false must NOT silently re-enable vi_lotus"
    );

    // Mutating setters must return InvalidData error instead of claiming success while no-oping
    let err = store.set_enabled(true).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        fs::read_to_string(&rules_path).unwrap(),
        broken_toml,
        "user's broken rules.toml must remain untouched in place"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn session_reset_and_learner_sync_external_edits_before_flushing() {
    let dir = temp_store_dir("sync_ordering");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let store_addon =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    let mut engine = SmartKeyEngine::new_bundled(store_addon).unwrap();
    let mut session = SmartKeySession::new();

    // Addon types an unknown word ("qwfp ") and applies a fix so `applied_counts` is populated
    for ch in "teh qwfp ".chars() {
        session.process_key(&mut engine, KeyInput::Char(ch), 100);
    }
    assert_eq!(
        engine.store().state().applied_counts.get("teh->the"),
        Some(&1)
    );

    // Simulate CLI running `smartkey disable` + `smartkey log --clear` in another process
    let mut store_cli =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    store_cli.set_enabled(false).unwrap();
    store_cli.clear_diagnostic_logs().unwrap();

    // Focus loss triggers `session.reset(&mut engine)`: must reload external edits BEFORE
    // flushing `pending_unknown`, so `applied_counts` stays cleared and `enabled` becomes false!
    let _ = session.reset(&mut engine);
    assert!(!engine.store().compiled().enabled);
    assert!(
        engine.store().state().applied_counts.is_empty(),
        "session.reset must not clobber external CLI log --clear"
    );

    let on_disk: LearnerState =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(on_disk.applied_counts.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn confidence_tiers_and_prune_lifecycle() {
    let dir = temp_store_dir("confidence_prune");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    {
        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        store.add_correction(&LangId::en(), "teh", "the");
        store.add_correction(&LangId::en(), "oldfix", "fixed");
        store.add_personal_word_with_stage(&LangId::en(), "domixi", "untouched_3x");
        store.add_personal_word_with_stage(&LangId::en(), "hypr", "case_fix_2x");
        store
            .set_user_correction(&LangId::en(), "adn", "and")
            .unwrap();

        assert_eq!(
            store.classify_rule_confidence("word:en:domixi").0,
            ConfidenceTier::Suspect
        );
        assert_eq!(
            store.classify_rule_confidence("fix:en:teh").0,
            ConfidenceTier::Provisional
        );
        assert_eq!(
            store.classify_rule_confidence("word:en:hypr").0,
            ConfidenceTier::Provisional
        );
        assert_eq!(
            store.classify_rule_confidence("fix:en:adn").0,
            ConfidenceTier::Manual
        );

        for _ in 0..3 {
            store.log_autocorrect_applied("teh", "the", MatchKind::UserCorrectionRule);
        }
        assert_eq!(
            store.classify_rule_confidence("fix:en:teh").0,
            ConfidenceTier::Confirmed
        );

        store.log_backspace_undo("teh", "the", UndoResolution::Triggered);
        assert_eq!(
            store.classify_rule_confidence("fix:en:teh").0,
            ConfidenceTier::Suspect
        );

        // Clearing logs must preserve `rule_stats` (hit counts and origin).
        store.clear_diagnostic_logs().unwrap();
        let (tier_dom, stat_dom, _, _) = store.classify_rule_confidence("word:en:domixi");
        assert_eq!(tier_dom, ConfidenceTier::Suspect);
        assert_eq!(stat_dom.map(|s| s.origin), Some(RuleOrigin::Untouched3x));
        assert_eq!(store.classify_rule_confidence("fix:en:teh").2, 3);
    }

    // Append an untracked rule directly in TOML and test dry-run + live prune.
    let mut toml_raw = fs::read_to_string(&rules_path).unwrap();
    toml_raw.push_str("\n# manual raw entry\nrawtypo = \"fixed\"\n");
    let patched =
        toml_raw.replacen("[corrections]", "[corrections]\nhandedited = \"clean\"", 1);
    fs::write(&rules_path, patched).unwrap();

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    assert_eq!(
        store.classify_rule_confidence("fix:en:handedited").0,
        ConfidenceTier::Manual
    );

    let future_ms = current_epoch_ms() + 40 * 86_400_000;
    let dry_report = store
        .prune_rules(
            future_ms,
            &PruneOptions {
                older_than_ms: 30 * 86_400_000,
                max_hits: 0,
                kinds: PruneKinds::default(),
                include_manual: false,
                dry_run: true,
            },
        )
        .unwrap();
    assert_eq!(dry_report.removed_count, 0);
    assert_eq!(dry_report.skipped_untracked, 1);
    assert_eq!(dry_report.matched.len(), 1);
    assert_eq!(dry_report.matched[0].key, "fix:en:oldfix");
    assert!(store.compiled().corrections.contains_key("oldfix"));

    let real_report = store
        .prune_rules(
            future_ms,
            &PruneOptions {
                older_than_ms: 30 * 86_400_000,
                max_hits: 0,
                kinds: PruneKinds::default(),
                include_manual: false,
                dry_run: false,
            },
        )
        .unwrap();
    assert_eq!(real_report.removed_count, 1);
    assert!(!store.compiled().corrections.contains_key("oldfix"));
    assert!(store.compiled().corrections.contains_key("teh"));
    assert!(store.compiled().corrections.contains_key("adn"));
    assert!(store.compiled().corrections.contains_key("handedited"));
    assert!(!store.state().rule_stats.contains_key("fix:en:oldfix"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn app_profile_classifier_unifies_builtins_overrides_unknown_policy_and_crud() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_app_profiles_{}_{}",
        std::process::id(),
        current_epoch_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("state.json");
    fs::write(
        &rules_path,
        "# keep user header\n[app_profiles]\nunknown_app_policy = \"default\"\nbypass = [\"/usr/bin/CustomTerm\"]\n",
    )
    .unwrap();

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();

    assert_eq!(normalize_program_id("/usr/bin/ZCode"), "zcode");
    assert_eq!(
        store.compiled().app_profiles.unknown_app_policy,
        None,
        "unknown_app_policy = \"default\" must clear override rather than coercing to Prose"
    );
    assert_eq!(
        store.compiled().app_profiles.classify_app("zcode"),
        (AppProfile::Bypass, "program-list")
    );
    assert_eq!(
        store
            .compiled()
            .app_profiles
            .classify_app("/opt/CustomTerm"),
        (AppProfile::Bypass, "user-app-override")
    );
    assert_eq!(
        store
            .compiled()
            .app_profiles
            .classify_app("org.mozilla.firefox"),
        (AppProfile::Browser, "browser")
    );
    assert_eq!(
        store.compiled().app_profiles.classify_app("vesktop"),
        (AppProfile::Chat, "chat")
    );
    assert_eq!(
        store.compiled().app_profiles.classify_app("obsidian"),
        (AppProfile::Prose, "prose")
    );

    // Switching unknown_app_policy to bypass applies both to empty IDs and unknown named apps,
    // while built-in Browser/Chat and explicit Prose overrides keep their intended profiles.
    store
        .set_setting("app_profiles.unknown_app_policy", "bypass")
        .unwrap();
    assert_eq!(
        store.compiled().app_profiles.classify_app(""),
        (AppProfile::Bypass, "unknown-app-policy")
    );
    assert_eq!(
        store
            .compiled()
            .app_profiles
            .classify_app("my-custom-editor"),
        (AppProfile::Bypass, "unknown-app-policy")
    );
    assert_eq!(
        store
            .compiled()
            .app_profiles
            .classify_override("my-custom-editor"),
        Some(AppProfile::Bypass)
    );
    assert_eq!(
        store.compiled().app_profiles.classify_app("firefox"),
        (AppProfile::Browser, "browser")
    );

    // Explicit CRUD moves across buckets cleanly and preserves TOML comments.
    assert!(store
        .add_app_profile_override(AppProfile::Prose, "obsidian")
        .unwrap());
    assert!(!store
        .add_app_profile_override(AppProfile::Prose, "obsidian")
        .unwrap());
    assert_eq!(
        store.compiled().app_profiles.classify_app("obsidian"),
        (AppProfile::Prose, "user-app-override")
    );

    assert!(store
        .add_app_profile_override(AppProfile::Bypass, "/usr/bin/Obsidian")
        .unwrap());
    assert_eq!(
        store.compiled().app_profiles.classify_app("obsidian"),
        (AppProfile::Bypass, "user-app-override")
    );
    assert!(!store.compiled().app_profiles.prose.contains("obsidian"));

    assert!(store.remove_app_profile_override(None, "obsidian").unwrap());
    assert!(!store
        .remove_app_profile_override(Some(AppProfile::Bypass), "obsidian")
        .unwrap());
    assert_eq!(
        store.compiled().app_profiles.classify_app("obsidian"),
        (AppProfile::Bypass, "unknown-app-policy")
    );

    let raw = fs::read_to_string(&rules_path).unwrap();
    assert!(raw.contains("# keep user header"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lookup_correction_scopes_top_level_table_to_en_and_keeps_snippets_global() {
    let mut store = RuleStore::in_memory(Preset::Balanced);
    store.add_correction(&LangId::en(), "r", "or");
    store.add_correction(&LangId::vi(), "dak", "Đắk");
    store.add_correction(&LangId("es".to_string()), "xqtypo", "porque");
    store.set_snippet(";sig", "Best regards").unwrap();

    // Active lang "en" sees top-level [corrections], not [lang.vi.corrections] / [lang.es.corrections]
    let en_view = store.view_for("en");
    assert_eq!(en_view.lookup_correction("r"), Some("or"));
    assert_eq!(en_view.lookup_correction("dak"), None);
    assert_eq!(en_view.lookup_correction("xqtypo"), None);
    assert_eq!(en_view.lookup_snippet(";sig"), Some("Best regards"));

    // Empty lang falls back to top-level [corrections]
    let empty_view = store.view_for("");
    assert_eq!(empty_view.lookup_correction("r"), Some("or"));
    assert_eq!(empty_view.lookup_correction("dak"), None);
    assert_eq!(empty_view.lookup_snippet(";sig"), Some("Best regards"));

    // Active lang "vi" sees [lang.vi.corrections] ONLY, never top-level English [corrections]
    let vi_view = store.view_for("vi");
    assert_eq!(vi_view.lookup_correction("r"), None);
    assert_eq!(vi_view.lookup_correction("dak"), Some("Đắk"));
    assert_eq!(vi_view.lookup_correction("xqtypo"), None);
    assert_eq!(vi_view.lookup_snippet(";sig"), Some("Best regards"));

    // Active lang "es" sees [lang.es.corrections] ONLY
    let es_view = store.view_for("es");
    assert_eq!(es_view.lookup_correction("r"), None);
    assert_eq!(es_view.lookup_correction("dak"), None);
    assert_eq!(es_view.lookup_correction("xqtypo"), Some("porque"));
    assert_eq!(es_view.lookup_snippet(";sig"), Some("Best regards"));
}

#[test]
fn undo_mode_setting_round_trips_and_validates() {
    let dir = temp_store_dir("undo_mode_setting");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    {
        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert_eq!(store.compiled().undo_mode, UndoMode::Step);
        assert_eq!(
            store.get_setting("undo_mode").as_deref(),
            Some("step")
        );
        assert!(store
            .list_settings()
            .iter()
            .any(|(k, v)| *k == "settings.undo_mode" && v == "step"));

        let (canon, val) = store.set_setting("undo_mode", "immediate").unwrap();
        assert_eq!(canon, "settings.undo_mode");
        assert_eq!(val, "immediate");
        assert_eq!(store.compiled().undo_mode, UndoMode::Immediate);

        let (_, val2) = store.set_setting("settings.undo_mode", "off").unwrap();
        assert_eq!(val2, "off");
        assert_eq!(store.compiled().undo_mode, UndoMode::Off);

        let err = store.set_setting("undo_mode", "bogus").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    // Verify persisted value reloads cleanly and bool fallback works too.
    let reloaded =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    assert_eq!(reloaded.compiled().undo_mode, UndoMode::Off);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_store_writers_preserve_all_updates_under_file_lock() {
    let dir = temp_store_dir("concurrent_file_lock");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut handles = Vec::new();
    for tid in 0..2 {
        let rp = rules_path.clone();
        let sp = state_path.clone();
        handles.push(std::thread::spawn(move || {
            let mut store = RuleStore::load_or_init(rp, sp, Preset::Balanced).unwrap();
            for i in 0..15 {
                let word = format!("CustomWord{tid}_{i}");
                store.add_user_personal_word(&LangId::en(), &word).unwrap();
                let typed = format!("t{tid}_{i}");
                let fixed = format!("f{tid}_{i}");
                store
                    .set_user_correction(&LangId::en(), &typed, &fixed)
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let reloaded =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    for tid in 0..2 {
        for i in 0..15 {
            let word = format!("customword{tid}_{i}");
            assert!(
                reloaded.compiled().personal_dict.contains(&word),
                "missing concurrent personal word {word}"
            );
            let typed = format!("t{tid}_{i}");
            assert_eq!(
                reloaded.compiled().corrections.get(&typed).map(String::as_str),
                Some(format!("f{tid}_{i}").as_str()),
                "missing concurrent correction {typed}"
            );
            assert!(
                reloaded
                    .state()
                    .rule_stats
                    .contains_key(&RuleStore::stat_key_fix("en", &typed)),
                "missing concurrent rule_stats for {typed}"
            );
        }
    }

    for entry in fs::read_dir(&dir).unwrap().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        assert!(!name.contains(".tmp."), "leftover tmp file: {name}");
        assert!(!name.contains(".corrupt-"), "unexpected corrupt file: {name}");
    }
    assert!(dir.join(".smartkey.lock").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dismiss_staged_entry_removes_each_queue_and_persists() {
    let dir = temp_store_dir("dismiss_staged");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    {
        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        let st = store.state_mut();
        st.staged_corrections
            .insert("en:teh->the".to_string(), 1);
        st.staged_corrections
            .insert("case:en:github".to_string(), 1);
        st.staged_context
            .insert("over|ther->there".to_string(), 1);
        st.untouched_unknowns
            .insert("en:hyprland".to_string(), 2);
        st.staged_personal_canonical
            .insert("en:hyprland".to_string(), "Hyprland".to_string());
        st.staged_telex_passthrough.insert("aur".to_string(), 1);
        st.staged_telex_repairs.insert("was".to_string(), 1);
        store.flush_state().unwrap();

        assert!(store.dismiss_staged_entry("fix", "en:teh->the").unwrap());
        assert!(store
            .dismiss_staged_entry("case_fix", "case:en:github")
            .unwrap());
        assert!(store
            .dismiss_staged_entry("context", "over|ther->there")
            .unwrap());
        assert!(store
            .dismiss_staged_entry("untouched_word", "en:hyprland")
            .unwrap());
        assert!(store
            .dismiss_staged_entry("telex_passthrough", "aur")
            .unwrap());
        assert!(store
            .dismiss_staged_entry("telex_passthrough", "was")
            .unwrap());
        assert!(!store.dismiss_staged_entry("fix", "missing").unwrap());
        assert!(!store.dismiss_staged_entry("unknown_queue", "k").unwrap());
    }

    let reloaded =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    let st = reloaded.state();
    assert!(st.staged_corrections.is_empty());
    assert!(st.staged_context.is_empty());
    assert!(st.untouched_unknowns.is_empty());
    assert!(st.staged_personal_canonical.is_empty());
    assert!(st.staged_telex_passthrough.is_empty());
    assert!(st.staged_telex_repairs.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn windows_exe_paths_normalize_and_classify_correctly() {
    assert_eq!(
        normalize_program_id(r"C:\Program Files\Microsoft VS Code\Code.exe"),
        "code"
    );
    assert_eq!(normalize_program_id(r"C:\Windows\System32\cmd.exe"), "cmd");
    assert_eq!(normalize_program_id("UniKeyNT.exe"), "unikeynt");
    assert_eq!(normalize_program_id("Zalo.exe"), "zalo");
    assert_eq!(normalize_program_id("brave.exe"), "brave");
    assert_eq!(normalize_program_id("notepad.exe"), "notepad");
    assert_eq!(
        normalize_program_id("org.gnome.Console"),
        "org.gnome.console"
    );

    let store = RuleStore::in_memory(Preset::Balanced);
    let apps = &store.compiled().app_profiles;
    assert_eq!(
        apps.classify_app(r"C:\Program Files\Microsoft VS Code\Code.exe"),
        (AppProfile::Bypass, "program-list")
    );
    assert_eq!(
        apps.classify_app(r"C:\Windows\System32\cmd.exe"),
        (AppProfile::Bypass, "program-list")
    );
    assert_eq!(
        apps.classify_app("UniKeyNT.exe"),
        (AppProfile::Bypass, "program-list")
    );
    assert_eq!(apps.classify_app("Zalo.exe"), (AppProfile::Chat, "chat"));
    assert_eq!(
        apps.classify_app("brave.exe"),
        (AppProfile::Browser, "browser")
    );
    assert_eq!(
        apps.classify_app("notepad.exe"),
        (AppProfile::Prose, "prose")
    );
    assert_eq!(
        apps.classify_app("org.gnome.Console"),
        (AppProfile::Bypass, "program-list")
    );
}

#[test]
fn multi_engine_concurrent_learner_graduates_all_rules_without_clobber() {
    use crate::learner::{record_manual_edit, record_undo_keep_verbatim, LearnEvent};
    use crate::lexicon::PackLexicon;

    let dir = temp_store_dir("concurrent_learner_lock");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    // Seed initial files before spawning workers.
    let _seed =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    drop(_seed);

    let lex = PackLexicon::from_word_list(&[("form", 200), ("from", 200), ("time", 200)], &[], &[])
        .unwrap();

    std::thread::scope(|scope| {
        let rp1 = rules_path.clone();
        let sp1 = state_path.clone();
        let lex_ref = &lex;
        let t1 = scope.spawn(move || {
            let mut store = RuleStore::load_or_init(rp1, sp1, Preset::Balanced).unwrap();
            let ev1 = record_manual_edit(
                &mut store,
                Some(lex_ref),
                &LangId::en(),
                None,
                "fomr",
                "form",
            );
            let ev2 = record_manual_edit(
                &mut store,
                Some(lex_ref),
                &LangId::en(),
                None,
                "fomr",
                "form",
            );
            assert!(matches!(
                ev1,
                LearnEvent::StagedCorrection { count: 1, .. }
            ));
            assert!(matches!(ev2, LearnEvent::GraduatedCorrection { .. }));
        });

        let rp2 = rules_path.clone();
        let sp2 = state_path.clone();
        let t2 = scope.spawn(move || {
            let mut store = RuleStore::load_or_init(rp2, sp2, Preset::Balanced).unwrap();
            let ev1 = record_undo_keep_verbatim(
                &mut store,
                Some(lex_ref),
                &LangId::en(),
                "customkeep",
                "time",
            );
            let ev2 = record_undo_keep_verbatim(
                &mut store,
                Some(lex_ref),
                &LangId::en(),
                "customkeep",
                "time",
            );
            assert!(matches!(ev1, LearnEvent::ShieldedWordSession { .. }));
            assert!(matches!(ev2, LearnEvent::GraduatedUndoKeep { .. }));
        });

        t1.join().unwrap();
        t2.join().unwrap();
    });

    let reloaded = RuleStore::load_or_init(rules_path, state_path, Preset::Balanced).unwrap();
    assert_eq!(
        reloaded.compiled().corrections.get("fomr").map(String::as_str),
        Some("form"),
        "concurrent manual edit graduation must survive sibling writer"
    );
    assert!(
        reloaded.compiled().personal_dict.contains("customkeep"),
        "concurrent undo-keep graduation must survive sibling writer"
    );
    assert!(reloaded
        .compiled()
        .blocklist
        .contains(&("customkeep".to_string(), "time".to_string())));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn set_settings_batch_updates_atomically_and_preserves_comments() {
    let dir = temp_store_dir("settings_batch_atomic");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    fs::write(
        &rules_path,
        "# user header comment\n[settings]\n# keep enabled comment\nenabled = true\n",
    )
    .unwrap();

    let mut store = RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced).unwrap();
    store
        .set_settings_batch(&[
            ("settings.enabled", "false"),
            ("settings.aggressiveness", "aggressive"),
            ("settings.undo_window_ms", "2500"),
            ("plugins.vi_lotus", "false"),
            ("diagnostics.keep_days", "30"),
            ("diagnostics.near_miss_band", "0.25"),
            ("app_profiles.unknown_app_policy", "chat"),
        ])
        .unwrap();

    let raw = fs::read_to_string(&rules_path).unwrap();
    assert!(raw.contains("# user header comment"));
    assert!(raw.contains("# keep enabled comment"));
    assert!(!store.compiled().enabled);
    assert_eq!(
        store.compiled().scorer_config.aggressiveness,
        Aggressiveness::Aggressive
    );
    assert_eq!(store.compiled().undo_window_ms, 2500);
    assert!(!store.compiled().vi_lotus_enabled);
    assert_eq!(store.compiled().diagnostics.keep_days, 30);
    assert!((store.compiled().diagnostics.near_miss_band - 0.25).abs() < 1e-6);
    assert_eq!(
        store.compiled().app_profiles.unknown_app_policy,
        Some(AppProfile::Chat)
    );

    let reloaded = RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
    assert_eq!(reloaded.get_setting("settings.enabled").as_deref(), Some("false"));
    assert_eq!(
        reloaded
            .get_setting("app_profiles.unknown_app_policy")
            .as_deref(),
        Some("chat")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn set_setting_preserves_header_and_inline_comments() {
    let dir = temp_store_dir("setting_preserves_inline_comment");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    fs::write(
        &rules_path,
        "# header\n[settings]\naggressiveness = \"balanced\" # inline note\n",
    )
    .unwrap();

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
    store
        .set_setting("settings.aggressiveness", "aggressive")
        .unwrap();

    let raw = fs::read_to_string(&rules_path).unwrap();
    assert!(raw.contains("# header"), "raw TOML lost header: {raw}");
    assert!(
        raw.contains("# inline note"),
        "raw TOML lost inline comment: {raw}"
    );
    assert!(
        raw.contains("aggressiveness = \"aggressive\" # inline note"),
        "raw TOML did not preserve inline comment on updated line: {raw}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn set_settings_batch_rejects_invalid_without_partial_writes() {
    let dir = temp_store_dir("settings_batch_invalid");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut store = RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
    let before = fs::read_to_string(&rules_path).unwrap();

    let err = store
        .set_settings_batch(&[
            ("settings.enabled", "false"),
            ("settings.undo_window_ms", "50"),
        ])
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(store.compiled().enabled);
    assert_eq!(fs::read_to_string(&rules_path).unwrap(), before);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn set_settings_batch_refuses_when_parse_locked() {
    let dir = temp_store_dir("settings_batch_parse_locked");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    let broken = "[settings\nenabled = true\n";
    fs::write(&rules_path, broken).unwrap();

    let mut store = RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
    assert!(store.is_parse_locked());

    let err = store
        .set_settings_batch(&[("settings.enabled", "false")])
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(fs::read_to_string(&rules_path).unwrap(), broken);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn learning_settings_round_trip_privacy_gate_and_unix_0600_permissions() {
    let dir = temp_store_dir("learning_settings_privacy");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    {
        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert_eq!(store.get_setting("learning.mode").as_deref(), Some("full"));
        assert_eq!(
            store.get_setting("learning.unknown_words_scope").as_deref(),
            Some("skip_browsers")
        );
        assert_eq!(store.get_setting("learning.fix_threshold").as_deref(), Some("2"));
        assert_eq!(store.get_setting("learning.unknown_threshold").as_deref(), Some("3"));
        assert_eq!(store.get_setting("learning.block_threshold").as_deref(), Some("1"));
        assert_eq!(store.get_setting("learning.staged_ttl_days").as_deref(), Some("14"));

        store
            .set_settings_batch(&[
                ("learning.mode", "fixes_only"),
                ("learning.unknown_words_scope", "prose_only"),
                ("learning.fix_threshold", "4"),
                ("learning.unknown_threshold", "5"),
                ("learning.block_threshold", "2"),
                ("learning.staged_ttl_days", "30"),
                ("diagnostics.event_log", "false"),
            ])
            .unwrap();

        // When event_log = false, log_unfixed_unknown and record_skipped_if_logging must not
        // persist diagnostic plaintext into learner_state.json.
        store.log_unfixed_unknown("SecretToken123", None, 0.0, 0.14);
        store.record_skipped_if_logging("en", None, "secrta", "secret", "mind_change_distance");
        assert!(store.state().untouched_unknowns.is_empty());
        assert!(store.state().unfixed_unknown_counts.is_empty());
        assert!(store.state().recent_events.is_empty());
        assert!(store.state().skipped_edits.is_empty());

        // Seed one expired and one fresh staged entry to verify startup TTL sweep on reload.
        let now_ms = current_epoch_ms();
        let old_ms = now_ms.saturating_sub(45 * 86_400_000);
        {
            let st = store.state_mut();
            LearnerState::bump_staged_with_ttl(
                &mut st.staged_corrections,
                &mut st.staged_timestamps_ms,
                "en:oldtypo->oldfix",
                "corr",
                1,
                old_ms,
                30,
            );
            LearnerState::bump_staged_with_ttl(
                &mut st.staged_corrections,
                &mut st.staged_timestamps_ms,
                "en:newtypo->newfix",
                "corr",
                1,
                now_ms,
                30,
            );
        }
        store.flush_state().unwrap();
    }

    let reloaded =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    assert!(!reloaded.state().staged_corrections.contains_key("en:oldtypo->oldfix"));
    assert_eq!(
        reloaded.state().staged_corrections.get("en:newtypo->newfix").copied(),
        Some(1)
    );
    assert_eq!(reloaded.learning_config().mode, LearningMode::FixesOnly);
    assert_eq!(
        reloaded.learning_config().unknown_words_scope,
        PassiveLearningScope::ProseOnly
    );
    assert_eq!(reloaded.learning_config().fix_threshold, 4);
    assert_eq!(reloaded.learning_config().unknown_threshold, 5);
    assert_eq!(reloaded.learning_config().block_threshold, 2);
    assert_eq!(reloaded.learning_config().staged_ttl_days, 30);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let rules_mode = fs::metadata(&rules_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(rules_mode, 0o600);
        if state_path.exists() {
            let state_mode = fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(state_mode, 0o600);
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_table_toml_sections_do_not_panic_or_desync_in_memory_state() {
    let dir = temp_store_dir("non_table_sections");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    let broken_sections = concat!(
        "settings = 123\n",
        "plugins = \"bad\"\n",
        "corrections = []\n",
        "context_corrections = 42\n",
        "snippets = false\n",
        "lang = \"bad\"\n",
    );
    fs::write(&rules_path, broken_sections).unwrap();

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();

    // Error-returning mutators must return InvalidData without panicking or mutating compiled state.
    let prev_enabled = store.compiled().enabled;
    assert_eq!(
        store.set_enabled(!prev_enabled).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(store.compiled().enabled, prev_enabled);

    let prev_vi = store.compiled().vi_lotus_enabled;
    assert_eq!(
        store.set_plugin_enabled("vi_lotus", !prev_vi).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(store.compiled().vi_lotus_enabled, prev_vi);

    assert_eq!(
        store
            .set_user_correction(&LangId::en(), "teh", "the")
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert!(store.lookup_correction("teh").is_none());

    assert_eq!(
        store
            .set_user_correction(&LangId("es".into()), "qeu", "que")
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert!(!store.compiled().lang_corrections.contains_key("es"));

    assert_eq!(
        store
            .set_user_context_correction("in", "teh", "the")
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert!(store.compiled().context_corrections.is_empty());

    assert_eq!(
        store.set_snippet(";sig", "Best").unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(store.compiled().snippets.is_empty());

    assert_eq!(
        store
            .add_user_personal_word(&LangId("es".into()), "hola")
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert!(!store.compiled().lang_personal_dict.contains_key("es"));

    // `()`-returning mutators must pre-validate TOML tables before mutating compiled or rule_stats.
    store.add_personal_word(&LangId("es".into()), "hola");
    assert!(!store.compiled().lang_personal_dict.contains_key("es"));
    assert!(!store
        .state()
        .rule_stats
        .contains_key(&RuleStore::stat_key_word("es", "hola")));

    store.add_correction(&LangId::en(), "teh", "the");
    assert!(!store.compiled().corrections.contains_key("teh"));
    assert!(!store
        .state()
        .rule_stats
        .contains_key(&RuleStore::stat_key_fix("en", "teh")));

    store.add_correction(&LangId("es".into()), "qeu", "que");
    assert!(!store.compiled().lang_corrections.contains_key("es"));
    assert!(!store
        .state()
        .rule_stats
        .contains_key(&RuleStore::stat_key_fix("es", "qeu")));

    store.add_context_correction("in", "teh", "the");
    assert!(store.compiled().context_corrections.is_empty());
    assert!(!store
        .state()
        .rule_stats
        .contains_key(&RuleStore::stat_key_ctx("in", "teh")));

    // `set_settings_batch` must pre-validate ALL patches before mutating `doc` or `compiled`.
    let err = store
        .set_settings_batch(&[("diagnostics.event_log", "false"), ("settings.enabled", "false")])
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(store.compiled().diagnostics.event_log);
    assert_eq!(fs::read_to_string(&rules_path).unwrap(), broken_sections);

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn acquire_lock_file_at_sets_0600_and_refuses_symlinks() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = temp_store_dir("lock_sec");
    let lock_dir = dir.join("cfg");
    let lock_path = lock_dir.join(".smartkey.lock");

    let lock_file = RuleStore::acquire_lock_file_at(&lock_path).expect("create lock file");
    drop(lock_file);
    assert_eq!(
        fs::metadata(&lock_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let decoy = dir.join("decoy.txt");
    fs::write(&decoy, "decoy").unwrap();
    let sym_lock = dir.join("sym.lock");
    symlink(&decoy, &sym_lock).unwrap();
    assert!(
        RuleStore::acquire_lock_file_at(&sym_lock).is_none(),
        "symlink lockfile must be refused"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn record_skipped_if_logging_preserves_external_state() {
    let dir = temp_store_dir("f12_skipped_sync");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut writer_a =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    let mut writer_b =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();

    writer_a.state_mut().applied_counts.insert("teh->the".into(), 7);
    writer_a.flush_state().unwrap();

    writer_b.record_skipped_if_logging("en", None, "foo", "bar", "shielded");

    let reloaded =
        RuleStore::load_or_init(rules_path, state_path, Preset::Balanced).unwrap();
    assert_eq!(reloaded.state().applied_counts.get("teh->the"), Some(&7));
    assert!(
        reloaded.state().skipped_edits.iter().any(|e| e.orig == "foo" && e.fixed == "bar"),
        "skipped record should be persisted alongside external state"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parse_locked_mutators_do_not_diverge_and_preserve_session_guards() {
    let dir = temp_store_dir("f14_parse_locked");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    fs::write(&rules_path, "[settings\nbroken = true").unwrap();

    let en = LangId::en();
    store.add_permanent_block_with_origin("teh", "the", RuleOrigin::UndoReject);
    assert!(store.is_pair_blocked("teh", "the"));
    assert!(!store.compiled.blocklist.contains(&("teh".into(), "the".into())));

    store.add_personal_word_with_stage(&en, "Hyprland", "manual_fix_2x");
    assert!(store.is_lang_only_personal_word("en", "hyprland"));
    assert!(!store.compiled.personal_dict.contains("hyprland"));

    assert!(!store.downgrade_personal_word_case(&en, "hyprland"));
    assert!(!store.remove_personal_word(&en, "hyprland"));
    store.add_correction(&en, "recieve", "receive");
    assert!(!store.compiled.corrections.contains_key("recieve"));
    store.add_context_correction("i", "teh", "the");
    assert!(store.compiled.context_corrections.is_empty());
    store.add_telex_passthrough_with_origin("case", RuleOrigin::ManualFix2x);
    assert!(!store.compiled.telex_passthrough.contains("case"));
    assert!(!store.remove_telex_passthrough_if_machine_learned("case"));

    assert!(store.add_user_personal_word(&en, "Neovim").is_err());
    assert!(store.add_user_blocklist_pair("foo", "bar").is_err());
    assert!(store.add_user_telex_passthrough("rust").is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn blocklist_array_of_tables_loads_and_removes() {
    let dir = temp_store_dir("f15_aot_blocklist");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    fs::create_dir_all(&dir).unwrap();
    fs::write(
        &rules_path,
        "[settings]\nenabled = true\n\n[[blocklist]]\ntyped = \"Foo\"\nrejected = \"Bar\"\n\n[[blocklist]]\ntyped = \"keep\"\nrejected = \"me\"\n",
    )
    .unwrap();

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
            .unwrap();
    assert!(store.is_pair_blocked("foo", "bar"));
    assert!(store.is_pair_blocked("keep", "me"));

    assert!(store.remove_blocklist_pair("foo", "bar").unwrap());
    assert!(!store.is_pair_blocked("foo", "bar"));
    assert!(store.is_pair_blocked("keep", "me"));

    store.add_user_blocklist_pair("newt", "newr").unwrap();
    let reloaded =
        RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
    assert!(reloaded.is_pair_blocked("newt", "newr"));

    let saved = fs::read_to_string(&rules_path).unwrap();
    assert!(!saved.contains("Foo"));
    assert!(saved.contains("keep"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn with_file_lock_restores_lock_depth_on_unwind() {
    let dir = temp_store_dir("f15_lock_unwind");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut store =
        RuleStore::load_or_init(rules_path, state_path, Preset::Balanced).unwrap();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.with_file_lock(|this| {
            assert_eq!(this.lock_depth, 1);
            panic!("simulated panic inside lock");
        });
    }));
    assert!(res.is_err());
    assert_eq!(store.lock_depth, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn atomic_write_bytes_creates_parent_dir_with_0700() {
    use std::os::unix::fs::PermissionsExt;

    let base = temp_store_dir("f15_atomic_dir_mode");
    let nested = base.join("new_cfg");
    let target = nested.join("rules.toml");
    atomic_write_bytes(&target, b"[settings]\nenabled = true\n").unwrap();
    assert_eq!(
        fs::metadata(&nested).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn overwrite_rules_preset_is_atomic_and_respects_lock_symlink_guard() {
    let base = temp_store_dir("overwrite_rules_preset");
    let cfg_dir = base.join("cfg");
    let rules_path = cfg_dir.join("rules.toml");

    RuleStore::overwrite_rules_preset(&rules_path, Preset::Balanced).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&cfg_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(
        fs::read_to_string(&rules_path).unwrap(),
        Preset::Balanced.initial_toml()
    );

    fs::write(&rules_path, "corrupt = [[\n").unwrap();
    RuleStore::overwrite_rules_preset(&rules_path, Preset::DeveloperStrict).unwrap();
    assert_eq!(
        fs::read_to_string(&rules_path).unwrap(),
        Preset::DeveloperStrict.initial_toml()
    );

    let leftovers: Vec<_> = fs::read_dir(&cfg_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty());

    #[cfg(unix)]
    {
        let lock_path = cfg_dir.join(".smartkey.lock");
        let decoy = base.join("decoy");
        fs::write(&decoy, b"x").unwrap();
        let _ = fs::remove_file(&lock_path);
        std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
        let err = RuleStore::overwrite_rules_preset(&rules_path, Preset::ChatCasual).unwrap_err();
        assert!(err.to_string().contains(".smartkey.lock"));
        assert_eq!(
            fs::read_to_string(&rules_path).unwrap(),
            Preset::DeveloperStrict.initial_toml()
        );
    }

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn d1_deferred_coalesced_flush_drain_never_deadlocks_or_reverts() {
    let base = temp_store_dir("d1_coalesced_flush_drain");
    let rules_path = base.join("rules.toml");
    let state_path = base.join("learner_state.json");
    let lock_path = base.join(".smartkey.lock");
    let _ = fs::create_dir_all(&base);

    // 1) Directly verify coalesced dirty_gen jump (g -> g+2) drained while .smartkey.lock is held
    //    advances flushed_gen/last_written_gen and never hangs flush_now().
    {
        let worker = FlushWorker::spawn(state_path.clone(), Some(lock_path.clone())).unwrap();
        let flock = RuleStore::acquire_lock_file_at(&lock_path).unwrap();
        let base_state = Arc::new(LearnerState::default());
        let mut s1 = LearnerState::default();
        s1.trouble_words.insert("alpha".to_string(), 1);
        let mut s2 = s1.clone();
        s2.trouble_words.insert("beta".to_string(), 2);
        let _ = worker.enqueue(Arc::clone(&base_state), Arc::new(s1));
        let _ = worker.enqueue(base_state, Arc::new(s2));
        let drained = worker.drain_pending_unlocked(&state_path).unwrap();
        assert!(drained.is_some());
        drop(flock);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = worker.flush_now().is_ok();
            drop(worker);
            let _ = tx.send(res);
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("flush_now/drop must not deadlock after coalesced drain")
        );
        let on_disk: LearnerState =
            serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        assert_eq!(on_disk.trouble_words.get("beta"), Some(&2));
    }

    // 2) Verify RuleStore under FlushPolicy::Deferred with multiple mutations + with_file_lock
    //    + flush_now() + drop() completes promptly and preserves latest state on disk.
    let (tx, rx) = std::sync::mpsc::channel();
    let rules_p = rules_path.clone();
    let state_p = state_path.clone();
    std::thread::spawn(move || {
        let mut store =
            RuleStore::load_or_init(rules_p, state_p.clone(), Preset::Balanced).unwrap();
        store.set_flush_policy(FlushPolicy::Deferred);
        store.state_mut().trouble_words.insert("gamma".to_string(), 1);
        let _ = store.flush_state();
        store.state_mut().trouble_words.insert("delta".to_string(), 3);
        let _ = store.flush_state();
        let _ = store.with_file_lock(|s| {
            s.state_mut().trouble_words.insert("epsilon".to_string(), 5);
            s.flush_state()
        });
        let _ = store.flush_now();
        drop(store);
        let on_disk: LearnerState =
            serde_json::from_slice(&fs::read(&state_p).unwrap()).unwrap();
        let _ = tx.send((
            on_disk.trouble_words.get("gamma").copied(),
            on_disk.trouble_words.get("delta").copied(),
            on_disk.trouble_words.get("epsilon").copied(),
        ));
    });
    let (g, d, e) = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("RuleStore deferred flush/drop must not hang");
    assert_eq!((g, d, e), (Some(1), Some(3), Some(5)));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn d1_err_drain_failure_with_in_flight_gen_never_hangs_or_clears_error() {
    let base = temp_store_dir("d1_err_drain_inflight");
    let _ = fs::create_dir_all(&base);
    let state_path = base.join("learner_state.json");
    let blocker_file = base.join("not_a_dir");
    fs::write(&blocker_file, b"x").unwrap();
    let bad_state_path = blocker_file.join("learner_state.json");

    let worker = FlushWorker::spawn(state_path, None).unwrap();
    // Simulate an active worker generation g=1 and a newer queued generation g=2.
    {
        let (lock, _) = &*worker.shared;
        let mut guard = lock.lock().unwrap();
        guard.dirty_gen = 2;
        guard.in_flight_gen = Some(1);
        guard.pending_snapshot = Some((
            Arc::new(LearnerState::default()),
            Arc::new(LearnerState::default()),
        ));
    }

    // Draining g=2 fails because `not_a_dir` is a regular file.
    let drain_err = worker.drain_pending_unlocked(&bad_state_path);
    assert!(drain_err.is_err());

    {
        let (lock, _) = &*worker.shared;
        let mut guard = lock.lock().unwrap();
        assert_eq!(guard.last_drained_gen, 2);
        assert!(guard.last_error.is_some());
        // When older in-flight g=1 completes Ok(Ok(Some(_))), flushed_gen must reach 2
        // and the error from g=2 must NOT be cleared.
        guard.finish_flush_generation(1, None, Ok(Ok(Some((LearnerState::default(), None)))));
        assert_eq!(guard.flushed_gen, 2);
        assert!(guard.last_error.is_some());
    }

    // flush_now() must return promptly with Err(...) instead of hanging on flushed_gen < 2.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let res = worker.flush_now();
        drop(worker);
        let _ = tx.send(res.is_err());
    });
    assert!(rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("flush_now/drop must not hang after drain error with in_flight_gen"));

    let _ = fs::remove_dir_all(&base);
}
