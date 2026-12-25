use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use smartkey_adapter_kit::{
    classify_field_and_app, classify_field_and_app_with_reason, ensure_private_dir, resolve_xdg_dir_from_value, verify_pre_cursor_utf8,
    verify_pre_cursor_utf16, verify_pre_cursor_utf16_len, AdapterTurn, AdapterTurnRunner,
    FieldHintFlags, FlightRecorder, HostCapabilities, MAX_FLIGHT_LOG_BYTES,
};
use smartkey_core::{AppProfile, KeyInput, LexiconRegistry, Preset, RuleStore, SmartKeyEngine, SmartKeySession};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("sk-interrogate-kit-{label}-{}-{nanos}", std::process::id()))
}

#[test]
fn probe_field_hint_flags_unknown_and_mixed_bits_fail_closed() {
    let store = RuleStore::in_memory(Preset::Balanced);

    // Every single unknown bit in 16..32 must force Bypass even when CHAT or PROSE is set.
    for bit in 16..32 {
        let hints = FieldHintFlags::from_bits_preserve((1u32 << bit) | FieldHintFlags::PROSE.0);
        assert!(hints.has_unknown_bits(), "bit {bit} should be unknown");
        assert!(hints.forces_bypass(), "bit {bit} must force bypass");
        assert_eq!(
            classify_field_and_app(hints, Some("libreoffice"), None, Some(&store)),
            AppProfile::Bypass,
            "bit {bit} leaked past bypass"
        );
    }

    // Store Bypass (kitty) overrides CHAT/PROSE hints.
    assert_eq!(
        classify_field_and_app(FieldHintFlags::CHAT, Some("kitty"), None, Some(&store)),
        AppProfile::Bypass
    );
    assert_eq!(
        classify_field_and_app(FieldHintFlags::PROSE, Some("kitty"), None, Some(&store)),
        AppProfile::Bypass
    );

    // None store always fails closed to Bypass even with PROSE hint.
    assert_eq!(
        classify_field_and_app(FieldHintFlags::PROSE, Some("libreoffice"), None, None),
        AppProfile::Bypass
    );

    // CODE always fails closed to Bypass even with PROSE hint.
    assert_eq!(
        classify_field_and_app(
            FieldHintFlags(FieldHintFlags::CODE.0 | FieldHintFlags::PROSE.0),
            Some("libreoffice"),
            None,
            Some(&store)
        ),
        AppProfile::Bypass
    );
}

#[test]
fn probe_verify_pre_cursor_utf8_and_utf16_boundaries() {
    // Astral plane + BMP + combining + punctuation boundaries.
    assert!(verify_pre_cursor_utf8("foo bar", "bar"));
    assert!(verify_pre_cursor_utf8("“teh", "teh"));
    assert!(!verify_pre_cursor_utf8("abteh", "teh"));
    assert!(!verify_pre_cursor_utf8("foo\nteh", "foo\nteh"));
    assert!(!verify_pre_cursor_utf8("foo\rteh", "foo\rteh"));
    assert!(!verify_pre_cursor_utf8("foo\tteh", "foo\tteh"));
    assert!(verify_pre_cursor_utf8("foo\nteh", "teh"));

    // UTF-16 unpaired high surrogate anywhere in prefix.
    let high_only = [b'h' as u16, 0xD83D, b' ' as u16, b't' as u16, b'e' as u16, b'h' as u16];
    assert!(!verify_pre_cursor_utf16(&high_only, "teh"));
    assert_eq!(verify_pre_cursor_utf16_len(&high_only, 3, Some("teh")), None);

    // UTF-16 unpaired low surrogate.
    let low_only = [0xDE00, b't' as u16, b'e' as u16, b'h' as u16];
    assert!(!verify_pre_cursor_utf16(&low_only, "teh"));
    assert_eq!(verify_pre_cursor_utf16_len(&low_only, 3, Some("teh")), None);

    // Valid emoji pair followed by word.
    let valid_emoji: Vec<u16> = "😀 teh".encode_utf16().collect();
    assert!(verify_pre_cursor_utf16(&valid_emoji, "teh"));
    assert_eq!(verify_pre_cursor_utf16_len(&valid_emoji, 3, Some("teh")), Some(3));
    assert_eq!(verify_pre_cursor_utf16_len(&valid_emoji, 5, None), Some(6)); // 3 + 1 + 2(emoji)
    assert_eq!(verify_pre_cursor_utf16_len(&valid_emoji, 6, None), None); // too short
    assert_eq!(verify_pre_cursor_utf16_len(&valid_emoji, 0, Some("anything")), Some(0));
}

#[cfg(unix)]
#[test]
fn probe_paths_and_flight_recorder_symlinks_dangling_and_rotation() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let base = unique_temp_dir("sym");
    fs::create_dir_all(&base).unwrap();

    // Dangling symlink directory must be rejected by ensure_private_dir.
    let dangling_dir = base.join("dangling-dir");
    symlink(base.join("does-not-exist"), &dangling_dir).unwrap();
    let err = ensure_private_dir(&dangling_dir).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // Regular file passed to ensure_private_dir must be rejected.
    let reg_file = base.join("regular-file");
    fs::write(&reg_file, b"hi").unwrap();
    let err = ensure_private_dir(&reg_file).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // Empty dir path rejected.
    assert_eq!(ensure_private_dir(std::path::Path::new("")).unwrap_err().kind(), io::ErrorKind::InvalidInput);

    // Relative XDG rejected.
    let fb = PathBuf::from("/fallback/smartkey");
    assert_eq!(resolve_xdg_dir_from_value(Some("rel/dir"), fb.clone()), fb);
    assert_eq!(resolve_xdg_dir_from_value(Some("./dir"), fb.clone()), fb);
    assert_eq!(resolve_xdg_dir_from_value(Some("../dir"), fb.clone()), fb);

    // FlightRecorder dangling symlink target file must be rejected.
    let log_dir = base.join("logs");
    ensure_private_dir(&log_dir).unwrap();
    let dangling_log = log_dir.join("dangling.jsonl");
    symlink(log_dir.join("missing.jsonl"), &dangling_log).unwrap();
    let mut rec_dangling = FlightRecorder::new(&dangling_log);
    assert_eq!(rec_dangling.record_line("{\"ok\":1}").unwrap_err().kind(), io::ErrorKind::InvalidInput);

    // FlightRecorder symlink rotation target (.1) must be rejected on rotate.
    let rot_log = log_dir.join("rot.jsonl");
    let rot_link = log_dir.join("rot.jsonl.1");
    symlink(log_dir.join("victim.txt"), &rot_link).unwrap();
    let mut rec_rot = FlightRecorder::new(&rot_log).with_max_bytes(20);
    rec_rot.record_line("{\"a\":123456}").unwrap(); // 13 bytes <= 20
    let err = rec_rot.record_line("{\"b\":123456}").unwrap_err(); // triggers rotate_or_stop
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // Verify 2nd rotation truncates instead of creating .2, and keeps 0600.
    let cap_log = log_dir.join("cap.jsonl");
    let mut rec_cap = FlightRecorder::new(&cap_log).with_max_bytes(25);
    assert_eq!(MAX_FLIGHT_LOG_BYTES, 16 * 1024 * 1024);
    rec_cap.record_line("{\"line\":1,\"pad\":\"aaaa\"}").unwrap();
    rec_cap.record_line("{\"line\":2,\"pad\":\"bbbb\"}").unwrap();
    rec_cap.record_line("{\"line\":3,\"pad\":\"cccc\"}").unwrap();
    rec_cap.flush().unwrap();
    assert!(log_dir.join("cap.jsonl.1").exists());
    assert!(!log_dir.join("cap.jsonl.2").exists());
    let mode = fs::symlink_metadata(&cap_log).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let len = fs::metadata(&cap_log).unwrap().len();
    assert!(len <= 25, "expected truncated cap.jsonl <= 25 bytes, got {len}");

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn probe_adapter_turn_runner_preedit_and_delete_chars_math() {
    let store = RuleStore::in_memory(Preset::Balanced);
    let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
    let mut session = SmartKeySession::new();
    session.set_profile(AppProfile::Prose);
    let caps = HostCapabilities {
        supports_preedit: true,
        supports_surrounding_text: true,
    };

    let mut runner = AdapterTurnRunner::new();
    runner.set_active_preedit("a");
    let t = runner.step(&mut session, &mut engine, KeyInput::BackSpace, 100, caps, Some("a"));
    assert_eq!(t, AdapterTurn::ClearPreeditAndCommit { committed: String::new(), forward_trigger: false });
    assert!(runner.active_preedit.is_empty());

    // Multi-byte preedit backspace pops full Unicode scalar, not byte.
    runner.set_active_preedit("tiếng");
    let t2 = runner.step(&mut session, &mut engine, KeyInput::BackSpace, 110, caps, None);
    assert_eq!(t2, AdapterTurn::UpdatePreedit { text: "tiến".to_string() });
    assert_eq!(runner.active_preedit, "tiến");

    // FocusLost flushes active preedit without forwarding trigger.
    let t3 = runner.step(&mut session, &mut engine, KeyInput::FocusLost, 120, caps, None);
    assert_eq!(
        t3,
        AdapterTurn::ClearPreeditAndCommit {
            committed: "tiến".to_string(),
            forward_trigger: false
        }
    );
    assert!(runner.active_preedit.is_empty());
}

#[test]
fn probe_flight_recorder_redacts_bypass_payloads() {
    use smartkey_adapter_kit::FlightEvent;

    let base = unique_temp_dir("redact");
    let log_file = base.join("trace-redact.jsonl");
    let mut rec = FlightRecorder::new(&log_file);
    rec.record_event(FlightEvent {
        ctx_id: 1,
        app: "kitty",
        frontend: "test",
        im: "bypass",
        ev: "key",
        out: "pass",
        code: Some(b'p' as u32),
        ch: Some("p"),
        del: None,
        txt: Some("secret-password"),
        s0: "typed-secret",
        s1: Some("prev-secret"),
    });
    rec.flush().unwrap();

    let content = fs::read_to_string(&log_file).unwrap();
    assert!(!content.contains("secret-password"), "txt must be redacted on bypass");
    assert!(!content.contains("typed-secret"), "s0 must be redacted on bypass");
    assert!(!content.contains("prev-secret"), "s1 must be redacted on bypass");
    assert!(content.contains("[REDACTED]"), "expected redaction marker");

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn probe_rf1_desynced_surrounding_skips_process_key_and_preserves_state() {
    let caps = HostCapabilities {
        supports_preedit: false,
        supports_surrounding_text: true,
    };

    for bad_surrounding in ["", "unrelated", "footeh"] {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        store.set_snippet("teh", "the").unwrap();
        let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
        let mut session = SmartKeySession::new();
        session.set_profile(AppProfile::Prose);
        let initial_id = session.session_id();
        let mut runner = AdapterTurnRunner::new();

        for (i, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
            let _ = runner.step(
                &mut session,
                &mut engine,
                KeyInput::Char(ch),
                100 + i as u64 * 10,
                caps,
                None,
            );
        }

        let recent_before = engine.store().state().recent_events.len();
        let unknown_before = engine.store().state().untouched_unknowns.len();

        let turn = runner.step(
            &mut session,
            &mut engine,
            KeyInput::Char(' '),
            250,
            caps,
            Some(bad_surrounding),
        );
        assert_eq!(turn, AdapterTurn::ForwardKey, "surrounding={bad_surrounding:?}");
        assert_eq!(session.session_id(), initial_id, "session_id must stay invariant");
        assert_eq!(engine.store().state().recent_events.len(), recent_before);
        assert_eq!(engine.store().state().untouched_unknowns.len(), unknown_before);

        for (i, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
            let _ = runner.step(
                &mut session,
                &mut engine,
                KeyInput::Char(ch),
                300 + i as u64 * 10,
                caps,
                None,
            );
        }
        let recovered = runner.step(
            &mut session,
            &mut engine,
            KeyInput::Char(' '),
            400,
            caps,
            Some("hello teh"),
        );
        assert_eq!(
            recovered,
            AdapterTurn::ReplaceCommitted {
                delete_chars: 3,
                replacement: "the ".to_string(),
                forward_trigger: false,
            },
            "recovery after surrounding={bad_surrounding:?}"
        );
    }
}

#[test]
fn probe_rf1_preedit_crossing_committed_delete_rolls_back() {
    let mut store = RuleStore::in_memory(Preset::Balanced);
    store.set_snippet("teh", "the").unwrap();
    let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
    let mut session = SmartKeySession::new();
    session.set_profile(AppProfile::Prose);
    let initial_id = session.session_id();

    let caps = HostCapabilities {
        supports_preedit: true,
        supports_surrounding_text: true,
    };
    let mut runner = AdapterTurnRunner::new();
    for (i, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
        let _ = runner.step(
            &mut session,
            &mut engine,
            KeyInput::Char(ch),
            100 + i as u64 * 10,
            caps,
            None,
        );
    }
    runner.set_active_preedit("h");

    let turn = runner.step(
        &mut session,
        &mut engine,
        KeyInput::Char(' '),
        200,
        caps,
        Some(""),
    );
    assert_eq!(turn, AdapterTurn::ForwardKey);
    assert_eq!(runner.active_preedit, "h", "active_preedit must be restored on rollback");
    assert_eq!(session.session_id(), initial_id, "session_id must be preserved on rollback");
    assert_eq!(session.debug_snapshot().active_buf, "teh");

    let ok = runner.step(
        &mut session,
        &mut engine,
        KeyInput::Char(' '),
        220,
        caps,
        Some("te"),
    );
    assert_eq!(
        ok,
        AdapterTurn::ReplaceCommitted {
            delete_chars: 2,
            replacement: "the ".to_string(),
            forward_trigger: false,
        }
    );
    assert!(runner.active_preedit.is_empty());
}

#[test]
fn probe_rf3_classify_reason_whitespace_app_id_fallback() {
    let store = RuleStore::in_memory(Preset::Balanced);
    let expected = store.compiled().app_profiles.classify_app("discord");
    for blank in [Some("   "), Some(""), None] {
        assert_eq!(
            classify_field_and_app_with_reason(
                FieldHintFlags::NONE,
                blank,
                Some("discord"),
                Some(&store)
            ),
            expected
        );
        assert_eq!(
            classify_field_and_app_with_reason(
                FieldHintFlags::NONE,
                blank,
                Some("kitty"),
                Some(&store)
            ),
            (AppProfile::Bypass, "program-list")
        );
    }
}

#[cfg(unix)]
#[test]
fn probe_rf3_try_record_event_propagates_symlink_and_rotation_errors() {
    use smartkey_adapter_kit::FlightEvent;
    use std::os::unix::fs::symlink;

    let base = unique_temp_dir("try-rec");
    let log_dir = base.join("logs");
    ensure_private_dir(&log_dir).unwrap();

    let real = log_dir.join("real.jsonl");
    fs::write(&real, b"").unwrap();
    let link = log_dir.join("link.jsonl");
    symlink(&real, &link).unwrap();

    let sample = || FlightEvent {
        ctx_id: 1,
        app: "notes",
        frontend: "test",
        im: "en",
        ev: "key",
        out: "pass",
        code: Some(b'a' as u32),
        ch: Some("a"),
        del: None,
        txt: None,
        s0: "Idle",
        s1: None,
    };

    let mut bad_rec = FlightRecorder::new(&link);
    let err = bad_rec.try_record_event(sample()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let rot_log = log_dir.join("rot-event.jsonl");
    let rot_link = log_dir.join("rot-event.jsonl.1");
    symlink(log_dir.join("victim.txt"), &rot_link).unwrap();
    let mut rot_rec = FlightRecorder::new(&rot_log).with_max_bytes(180);
    rot_rec.try_record_event(sample()).unwrap();
    let err = rot_rec.try_record_event(sample()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let _ = fs::remove_dir_all(&base);
}
