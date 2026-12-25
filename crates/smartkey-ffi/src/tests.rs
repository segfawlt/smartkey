use std::ffi::{c_char, CStr, CString};
use std::ptr;
use std::slice;
use std::sync::atomic::Ordering;

use crate::handles::with_session_and_engine_ref;
use crate::*;

#[test]
fn ffi_with_session_and_engine_ref_poisons_both_handles_on_panic() {
    let eng = unsafe { smartkey_engine_new(ptr::null(), ptr::null(), SMARTKEY_PRESET_BALANCED) };
    assert!(!eng.is_null());
    let sess = smartkey_session_new();
    assert!(!sess.is_null());

    let got = unsafe {
        with_session_and_engine_ref(sess, eng, 7u32, |_s, _e| {
            panic!("simulated panic in shared ref closure");
        })
    };
    assert_eq!(got, 7u32);
    unsafe {
        assert!((*sess).poisoned.load(Ordering::Acquire));
        assert!((*eng).poisoned.load(Ordering::Acquire));
        assert!(!smartkey_engine_is_enabled(eng));
        assert_eq!(smartkey_session_get_turn_preedit(sess, ptr::null_mut(), 0), 0);
        smartkey_session_free(sess);
        smartkey_engine_free(eng);
    }
}

#[test]
fn ffi_classify_app_respects_builtins_overrides_and_unknown_policy() {
    let dir = std::env::temp_dir().join(format!("smartkey_ffi_app_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rules = dir.join("rules.toml");
    std::fs::write(
        &rules,
        "[app_profiles]\nunknown_app_policy = \"bypass\"\nprose = [\"obsidian\"]\n",
    )
    .unwrap();

    let state = dir.join("state.json");
    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();
    let eng = unsafe {
        smartkey_engine_new(c_rules.as_ptr(), c_state.as_ptr(), SMARTKEY_PRESET_BALANCED)
    };
    assert!(!eng.is_null());

    let check = |app: &str, expected_prof: u8, expected_reason: &str| {
        let c_app = CString::new(app).unwrap();
        let mut reason_ptr: *const c_char = std::ptr::null();
        let prof =
            unsafe { smartkey_engine_classify_app(eng, c_app.as_ptr(), &mut reason_ptr) };
        assert_eq!(prof, expected_prof, "unexpected profile for {app:?}");
        assert!(!reason_ptr.is_null());
        let reason = unsafe { CStr::from_ptr(reason_ptr) }.to_str().unwrap();
        assert_eq!(reason, expected_reason, "unexpected reason for {app:?}");
    };

    check("zcode", SMARTKEY_PROFILE_BYPASS, "program-list");
    check("firefox", SMARTKEY_PROFILE_BROWSER, "browser");
    check("vesktop", SMARTKEY_PROFILE_CHAT, "chat");
    check("obsidian", SMARTKEY_PROFILE_PROSE, "user-app-override");
    check(
        "my-unlisted-app",
        SMARTKEY_PROFILE_BYPASS,
        "unknown-app-policy",
    );
    check("", SMARTKEY_PROFILE_BYPASS, "unknown-app-policy");

    unsafe { smartkey_engine_free(eng) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_trace_enabled_and_debug_snapshot_across_session_modes() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_trace_{}_{}",
        std::process::id(),
        smartkey_core::event_log::current_epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    std::fs::write(&rules, "[diagnostics]\ntrace_log = false\n").unwrap();

    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();
    let eng = unsafe {
        smartkey_engine_new(c_rules.as_ptr(), c_state.as_ptr(), SMARTKEY_PRESET_BALANCED)
    };
    assert!(!eng.is_null());
    let sess = smartkey_session_new();
    assert!(!sess.is_null());

    assert!(!unsafe { smartkey_engine_is_trace_enabled(eng) });
    std::fs::write(&rules, "[diagnostics]\ntrace_log = true\n").unwrap();
    assert!(unsafe { smartkey_engine_reload_dicts(eng) });
    assert!(unsafe { smartkey_engine_is_trace_enabled(eng) });

    let read_snap = || -> (String, String, String, String, u32, bool) {
        let mut snap = SmartKeySessionSnapshot::default();
        assert!(unsafe { smartkey_session_debug_snapshot(sess, &mut snap) });
        let slice = |ptr: *const c_char, len: u32| -> String {
            if ptr.is_null() || len == 0 {
                String::new()
            } else {
                let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
                std::str::from_utf8(bytes).unwrap().to_string()
            }
        };
        let mode = unsafe { CStr::from_ptr(snap.mode_utf8) }
            .to_str()
            .unwrap()
            .to_string();
        (
            mode,
            slice(snap.buf_utf8, snap.buf_byte_len),
            slice(snap.aux_utf8, snap.aux_byte_len),
            slice(snap.prev_utf8, snap.prev_byte_len),
            snap.trailing_count,
            snap.lotus_composing,
        )
    };

    assert_eq!(
        read_snap(),
        ("Idle".to_string(), "".to_string(), "".to_string(), "".to_string(), 0, true)
    );

    let mut act = SmartKeyAction::default();
    for (idx, cp) in ['t' as u32, 'e' as u32, 'h' as u32].into_iter().enumerate() {
        assert!(unsafe {
            smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                cp,
                100 + idx as u64 * 10,
                &mut act,
            )
        });
        assert_eq!(act.kind, SMARTKEY_ACTION_PASS_THROUGH);
    }
    assert_eq!(
        read_snap(),
        ("Composing".to_string(), "teh".to_string(), "".to_string(), "".to_string(), 0, true)
    );

    assert!(unsafe {
        smartkey_session_process_key(sess, eng, SMARTKEY_KEY_CHAR, ' ' as u32, 150, &mut act)
    });
    assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);
    assert_eq!(
        read_snap(),
        (
            "JustAutocorrected".to_string(),
            "the".to_string(),
            "teh".to_string(),
            "the".to_string(),
            1,
            true
        )
    );

    assert!(unsafe {
        smartkey_session_process_key(sess, eng, SMARTKEY_KEY_BACKSPACE, 0, 180, &mut act)
    });
    assert_eq!(act.kind, SMARTKEY_ACTION_PASS_THROUGH);
    assert_eq!(
        read_snap(),
        (
            "JustAutocorrected".to_string(),
            "the".to_string(),
            "teh".to_string(),
            "the".to_string(),
            0,
            true
        )
    );

    assert!(unsafe {
        smartkey_session_process_key(sess, eng, SMARTKEY_KEY_BACKSPACE, 0, 200, &mut act)
    });
    assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);
    assert_eq!(
        read_snap(),
        (
            "EditingRestored".to_string(),
            "teh".to_string(),
            "teh".to_string(),
            "".to_string(),
            0,
            true
        )
    );

    unsafe {
        smartkey_session_free(sess);
        smartkey_engine_free(eng);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_reset_for_lang_switch_clears_editing_restored_without_blocking() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_lang_switch_{}_{}",
        std::process::id(),
        smartkey_core::event_log::current_epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    std::fs::write(&rules, "version = 1\n[settings]\nenabled = true\n").unwrap();

    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();
    let eng = unsafe {
        smartkey_engine_new(c_rules.as_ptr(), c_state.as_ptr(), SMARTKEY_PRESET_BALANCED)
    };
    assert!(!eng.is_null());
    let sess = smartkey_session_new();
    assert!(!sess.is_null());

    let mut act = SmartKeyAction::default();
    for (idx, cp) in ['t' as u32, 'e' as u32, 'h' as u32, ' ' as u32]
        .into_iter()
        .enumerate()
    {
        assert!(unsafe {
            smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                cp,
                100 + idx as u64 * 10,
                &mut act,
            )
        });
    }
    assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);

    // 2x BackSpace enters EditingRestored("teh" <- "the").
    assert!(unsafe {
        smartkey_session_process_key(sess, eng, SMARTKEY_KEY_BACKSPACE, 0, 180, &mut act)
    });
    assert!(unsafe {
        smartkey_session_process_key(sess, eng, SMARTKEY_KEY_BACKSPACE, 0, 200, &mut act)
    });
    assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);

    unsafe { smartkey_session_reset_for_lang_switch(sess, eng) };

    let mut snap = SmartKeySessionSnapshot::default();
    assert!(unsafe { smartkey_session_debug_snapshot(sess, &mut snap) });
    let mode = unsafe { CStr::from_ptr(snap.mode_utf8) }.to_str().unwrap();
    assert_eq!(mode, "Idle");

    let c_typed = CString::new("teh").unwrap();
    let c_cand = CString::new("the").unwrap();
    assert!(!unsafe {
        smartkey_engine_is_pair_blocked(eng, c_typed.as_ptr(), c_cand.as_ptr())
    });

    // Retyping "teh " still autocorrects to "the".
    for (idx, cp) in ['t' as u32, 'e' as u32, 'h' as u32, ' ' as u32]
        .into_iter()
        .enumerate()
    {
        assert!(unsafe {
            smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                cp,
                300 + idx as u64 * 10,
                &mut act,
            )
        });
    }
    assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);

    unsafe {
        smartkey_session_free(sess);
        smartkey_engine_free(eng);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_engine_enabled_set_toggle_syncs_external_edits_and_respects_parse_lock() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_toggle_{}_{}",
        std::process::id(),
        smartkey_core::event_log::current_epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();
    let eng = unsafe {
        smartkey_engine_new(c_rules.as_ptr(), c_state.as_ptr(), SMARTKEY_PRESET_BALANCED)
    };
    assert!(!eng.is_null());

    assert!(unsafe { smartkey_engine_is_enabled(eng) });
    assert!(unsafe { smartkey_engine_set_enabled(eng, false) });
    assert!(!unsafe { smartkey_engine_is_enabled(eng) });
    assert!(std::fs::read_to_string(&rules).unwrap().contains("enabled = false"));

    // External edit (e.g. `smartkey enable`) flips enabled = true; toggle should reload first
    // and flip true -> false instead of oscillating on stale in-memory state.
    let updated = std::fs::read_to_string(&rules)
        .unwrap()
        .replace("enabled = false", "enabled = true");
    std::fs::write(&rules, updated).unwrap();
    let mut new_enabled = true;
    assert!(unsafe { smartkey_engine_toggle_enabled(eng, &mut new_enabled) });
    assert!(!new_enabled);
    assert!(!unsafe { smartkey_engine_is_enabled(eng) });

    // Corrupt rules.toml write-locks the store; toggle returns false cleanly without panic.
    std::fs::write(&rules, "[settings\nbroken = [1, 2\n").unwrap();
    let mut lock_state = true;
    assert!(!unsafe { smartkey_engine_toggle_enabled(eng, &mut lock_state) });
    assert!(!unsafe { smartkey_engine_set_enabled(eng, true) });
    assert!(!lock_state);

    unsafe { smartkey_engine_free(eng) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_engine_readonly_and_vi_dict_lookup() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_readonly_{}_{}",
        std::process::id(),
        smartkey_core::event_log::current_epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();

    let eng = unsafe {
        smartkey_engine_new_readonly(c_rules.as_ptr(), c_state.as_ptr(), SMARTKEY_PRESET_BALANCED)
    };
    assert!(!eng.is_null());
    assert!(
        !dir.exists(),
        "smartkey_engine_new_readonly must not create missing config directory"
    );

    let anh = CString::new("anh").unwrap();
    let thanh = CString::new("Thanh").unwrap();
    let fomr = CString::new("fomr").unwrap();
    assert!(unsafe { smartkey_engine_is_vi_dict_word(eng, anh.as_ptr()) });
    assert!(unsafe { smartkey_engine_is_vi_dict_word(eng, thanh.as_ptr()) });
    assert!(!unsafe { smartkey_engine_is_vi_dict_word(eng, fomr.as_ptr()) });

    unsafe { smartkey_engine_free(eng) };
}

#[test]
fn ffi_android_app_profiles_dict_dirs_and_mobile_candidate_api() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_mobile_{}_{}",
        std::process::id(),
        smartkey_core::event_log::current_epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let dicts_dir = dir.join("dicts");
    std::fs::create_dir_all(&dicts_dir).unwrap();
    let en_src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../smartkey-core/assets/en_lexicon.skdict");
    std::fs::copy(&en_src, dicts_dir.join("en.skdict")).unwrap();

    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    let c_dicts = CString::new(dicts_dir.to_str().unwrap()).unwrap();
    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();

    let eng = unsafe {
        smartkey_engine_new_with_dict_dirs(
            c_dicts.as_ptr(),
            c_rules.as_ptr(),
            c_state.as_ptr(),
            SMARTKEY_PRESET_BALANCED,
        )
    };
    assert!(!eng.is_null());

    let mut langs_buf = [0 as c_char; 128];
    let lang_count =
        unsafe { smartkey_engine_get_data_langs(eng, langs_buf.as_mut_ptr(), langs_buf.len()) };
    assert!(lang_count >= 1);
    let langs_str = unsafe { CStr::from_ptr(langs_buf.as_ptr()) }
        .to_str()
        .unwrap();
    assert!(langs_str.lines().any(|l| l == "en"), "langs={langs_str:?}");

    let check_prof = |pkg: &str, expected: u8| {
        let c_pkg = CString::new(pkg).unwrap();
        let got = unsafe { smartkey_engine_classify_app(eng, c_pkg.as_ptr(), ptr::null_mut()) };
        assert_eq!(got, expected, "pkg={pkg}");
    };
    check_prof("com.termux", SMARTKEY_PROFILE_BYPASS);
    check_prof("com.whatsapp", SMARTKEY_PROFILE_CHAT);
    check_prof("org.thoughtcrime.securesms", SMARTKEY_PROFILE_CHAT);
    check_prof("com.android.chrome", SMARTKEY_PROFILE_BROWSER);

    let sess = smartkey_session_new();
    assert!(!sess.is_null());
    unsafe { smartkey_session_set_mobile_options(sess, 1, true) };

    let mut act = SmartKeyAction::default();
    for (i, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
        assert!(unsafe {
            smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                100 + i as u64 * 20,
                &mut act,
            )
        });
    }
    let mut ptrs: [*const c_char; 4] = [ptr::null(); 4];
    let mut lens: [u32; 4] = [0; 4];
    let n = unsafe {
        smartkey_session_suggest_candidates(
            sess,
            eng,
            4,
            ptrs.as_mut_ptr(),
            lens.as_mut_ptr(),
        )
    };
    assert!(n >= 1);
    let top0 = unsafe {
        std::str::from_utf8(slice::from_raw_parts(ptrs[0] as *const u8, lens[0] as usize))
            .unwrap()
    };
    assert_eq!(top0, "The");

    let c_sel = CString::new("The").unwrap();
    assert!(unsafe {
        smartkey_session_select_candidate(sess, eng, c_sel.as_ptr(), true, 200, &mut act)
    });
    assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);
    assert_eq!(act.delete_chars, 0);
    let committed = unsafe {
        std::str::from_utf8(slice::from_raw_parts(
            act.insert_utf8 as *const u8,
            act.insert_byte_len as usize,
        ))
        .unwrap()
    };
    assert_eq!(committed, "The ");

    unsafe {
        smartkey_session_free(sess);
        smartkey_engine_free(eng);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_android_vietnamese_self_composing_rescue_and_chips() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_vi_mobile_{}_{}",
        std::process::id(),
        smartkey_core::event_log::current_epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let dicts_dir = dir.join("dicts");
    std::fs::create_dir_all(&dicts_dir).unwrap();
    let en_src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../smartkey-core/assets/en_lexicon.skdict");
    let vi_src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../smartkey-core/assets/vi_lexicon.skdict");
    std::fs::copy(&en_src, dicts_dir.join("en.skdict")).unwrap();
    std::fs::copy(&vi_src, dicts_dir.join("vi.skdict")).unwrap();

    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    let c_dicts = CString::new(dicts_dir.to_str().unwrap()).unwrap();
    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();

    let eng = unsafe {
        smartkey_engine_new_with_dict_dirs(
            c_dicts.as_ptr(),
            c_rules.as_ptr(),
            c_state.as_ptr(),
            SMARTKEY_PRESET_BALANCED,
        )
    };
    assert!(!eng.is_null());
    assert!(unsafe { smartkey_engine_has_vi_pack(eng) });

    unsafe {
        smartkey_engine_set_vi_options(
            eng,
            true,
            true,
            true,
            true,
            true,
            SMARTKEY_W2U_NON_START,
            false,
        );
    }

    let sess = smartkey_session_new();
    assert!(!sess.is_null());
    let c_vi = CString::new("vi").unwrap();
    unsafe {
        smartkey_session_set_lang(sess, c_vi.as_ptr());
        smartkey_session_set_mobile_vi_composing(sess, true);
        smartkey_session_set_mobile_options(sess, 0, true);
    }

    let read_pre = |s: *const SmartKeySessionHandle| -> String {
        let mut buf = [0 as c_char; 256];
        let n = unsafe {
            smartkey_session_get_composing_preedit(s, eng, buf.as_mut_ptr(), buf.len())
        };
        if n == 0 {
            String::new()
        } else {
            let bytes =
                unsafe { slice::from_raw_parts(buf.as_ptr() as *const u8, n as usize) };
            std::str::from_utf8(bytes).unwrap().to_string()
        }
    };

    let mut act = SmartKeyAction::default();
    for (i, ch) in ['t', 'i', 'e', 'n', 'f'].into_iter().enumerate() {
        assert!(unsafe {
            smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                100 + i as u64 * 20,
                &mut act,
            )
        });
        assert_eq!(act.kind, SMARTKEY_ACTION_PASS_THROUGH);
    }
    let mut ptrs: [*const c_char; 4] = [ptr::null(); 4];
    let mut lens: [u32; 4] = [0; 4];
    let n_cands = unsafe {
        smartkey_session_suggest_candidates(
            sess,
            eng,
            4,
            ptrs.as_mut_ptr(),
            lens.as_mut_ptr(),
        )
    };
    assert!(n_cands >= 1);
    let top0 = unsafe {
        std::str::from_utf8(slice::from_raw_parts(ptrs[0] as *const u8, lens[0] as usize))
            .unwrap()
    };
    assert_eq!(top0, "tiền");

    // Flush on Space commits rescued `"tiền "`:
    assert!(unsafe {
        smartkey_session_process_key(sess, eng, SMARTKEY_KEY_CHAR, ' ' as u32, 260, &mut act)
    });
    assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);
    let commit = unsafe {
        std::str::from_utf8(slice::from_raw_parts(
            act.insert_utf8 as *const u8,
            act.insert_byte_len as usize,
        ))
        .unwrap()
    };
    assert_eq!(commit, "tiền ");
    assert_eq!(read_pre(sess), "");

    // Mid-word composing preedit + flush string with `w -> ư`:
    for (i, ch) in ['d', 'u', 'o', 'n', 'g', 'x'].into_iter().enumerate() {
        assert!(unsafe {
            smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                400 + i as u64 * 20,
                &mut act,
            )
        });
    }
    assert!(!read_pre(sess).is_empty());
    let mut flush_buf = [0 as c_char; 256];
    let fn_len = unsafe {
        smartkey_session_get_composing_flush(sess, eng, flush_buf.as_mut_ptr(), flush_buf.len())
    };
    let flush_str = unsafe {
        std::str::from_utf8(slice::from_raw_parts(
            flush_buf.as_ptr() as *const u8,
            fn_len as usize,
        ))
        .unwrap()
    };
    assert_eq!(flush_str, "duongx");

    unsafe {
        smartkey_session_free(sess);
        smartkey_engine_free(eng);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_settings_snapshot_apply_external_reload_and_safety() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_settings_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    std::fs::write(&rules, "# FFI comment check\n[settings]\nenabled = true\n").unwrap();

    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();
    let eng = unsafe {
        smartkey_engine_new(c_rules.as_ptr(), c_state.as_ptr(), SMARTKEY_PRESET_BALANCED)
    };
    assert!(!eng.is_null());

    let mut s = unsafe { std::mem::zeroed::<SmartKeySettings>() };
    assert!(unsafe { smartkey_engine_get_settings(eng, &mut s) });
    assert!(s.enabled);
    assert_eq!(s.aggressiveness, SMARTKEY_AGGRESSIVENESS_BALANCED);
    assert_eq!(s.dialect, SMARTKEY_DIALECT_MIXED);
    assert_eq!(s.undo_mode, SMARTKEY_UNDO_STEP);
    assert_eq!(s.undo_window_ms, 5000);
    assert_eq!(s.unknown_app_policy, SMARTKEY_UNKNOWN_APP_DEFAULT);
    assert_eq!(s.keep_days, 14);
    assert_eq!(s.near_miss_band_pct, 50);
    assert_eq!(s.learning_mode, SMARTKEY_LEARNING_FULL);
    assert_eq!(s.unknown_words_scope, SMARTKEY_PASSIVE_SCOPE_SKIP_BROWSERS);
    assert_eq!(s.fix_threshold, 2);
    assert_eq!(s.unknown_threshold, 3);
    assert_eq!(s.block_threshold, 1);
    assert_eq!(s.staged_ttl_days, 14);

    // No-op apply must not rewrite rules.toml.
    let before_noop = std::fs::read_to_string(&rules).unwrap();
    assert!(unsafe { smartkey_engine_apply_settings(eng, &s) });
    assert_eq!(std::fs::read_to_string(&rules).unwrap(), before_noop);

    // Flip all 26 fields and round-trip.
    let updated = SmartKeySettings {
        enabled: false,
        aggressiveness: SMARTKEY_AGGRESSIVENESS_AGGRESSIVE,
        dialect: SMARTKEY_DIALECT_EN_GB,
        enable_missed_space_split: false,
        enable_contractions: false,
        fix_shift_slips: false,
        fix_proper_nouns: false,
        expand_shorthand: false,
        auto_capitalize_i: false,
        auto_capitalize_sentence: true,
        undo_mode: SMARTKEY_UNDO_IMMEDIATE,
        undo_window_ms: 2500,
        vi_lotus: false,
        unknown_app_policy: SMARTKEY_UNKNOWN_APP_CHAT,
        event_log: false,
        log_level: SMARTKEY_LOG_LEVEL_ALL,
        keep_days: 30,
        near_miss_band_pct: 35,
        trace_log: true,
        annotate_rules: false,
        learning_mode: SMARTKEY_LEARNING_FIXES_ONLY,
        unknown_words_scope: SMARTKEY_PASSIVE_SCOPE_PROSE_ONLY,
        fix_threshold: 4,
        unknown_threshold: 6,
        block_threshold: 2,
        staged_ttl_days: 30,
    };
    assert!(unsafe { smartkey_engine_apply_settings(eng, &updated) });
    let after_apply = std::fs::read_to_string(&rules).unwrap();
    assert!(after_apply.contains("# FFI comment check"));

    let mut read_back = unsafe { std::mem::zeroed::<SmartKeySettings>() };
    assert!(unsafe { smartkey_engine_get_settings(eng, &mut read_back) });
    assert_eq!(read_back, updated);

    // Invalid enum / out-of-range values must be rejected cleanly.
    let mut bad = updated;
    bad.aggressiveness = 99;
    assert!(!unsafe { smartkey_engine_apply_settings(eng, &bad) });
    bad = updated;
    bad.undo_window_ms = 50;
    assert!(!unsafe { smartkey_engine_apply_settings(eng, &bad) });
    bad = updated;
    bad.near_miss_band_pct = 101;
    assert!(!unsafe { smartkey_engine_apply_settings(eng, &bad) });
    bad = updated;
    bad.fix_threshold = 0;
    assert!(!unsafe { smartkey_engine_apply_settings(eng, &bad) });
    bad = updated;
    bad.staged_ttl_days = 400;
    assert!(!unsafe { smartkey_engine_apply_settings(eng, &bad) });
    assert!(!unsafe { smartkey_engine_get_settings(eng, ptr::null_mut()) });
    assert!(!unsafe { smartkey_engine_apply_settings(eng, ptr::null()) });

    // External disk edit is picked up by smartkey_engine_get_settings.
    let patched = format!("{after_apply}\n# external edit\n");
    std::fs::write(&rules, patched.replace("undo_window_ms = 2500", "undo_window_ms = 7500"))
        .unwrap();
    assert!(unsafe { smartkey_engine_get_settings(eng, &mut read_back) });
    assert_eq!(read_back.undo_window_ms, 7500);

    // Corrupt rules.toml refuses writes without overwriting file bytes.
    let corrupt = "[settings\nundo_window_ms = 7500\n";
    std::fs::write(&rules, corrupt).unwrap();
    let mut flipped = read_back;
    flipped.undo_window_ms = 9000;
    assert!(!unsafe { smartkey_engine_apply_settings(eng, &flipped) });
    assert_eq!(std::fs::read_to_string(&rules).unwrap(), corrupt);

    unsafe { smartkey_engine_free(eng) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_new_with_lexicon_bytes_preserves_in_memory_pack_across_reload_dicts() {
    let dir = std::env::temp_dir().join(format!(
        "smartkey_ffi_lexbytes_{}_{}",
        std::process::id(),
        smartkey_core::event_log::current_epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rules = dir.join("rules.toml");
    let state = dir.join("state.json");
    std::fs::write(&rules, "[diagnostics]\ntrace_log = false\n").unwrap();

    let en_bytes = include_bytes!("../../smartkey-core/assets/en_lexicon.skdict");
    let c_rules = CString::new(rules.to_str().unwrap()).unwrap();
    let c_state = CString::new(state.to_str().unwrap()).unwrap();
    let eng = unsafe {
        smartkey_engine_new_with_lexicon_bytes(
            en_bytes.as_ptr(),
            en_bytes.len(),
            c_rules.as_ptr(),
            c_state.as_ptr(),
            SMARTKEY_PRESET_BALANCED,
        )
    };
    assert!(!eng.is_null());

    std::fs::write(&rules, "[diagnostics]\ntrace_log = true\n").unwrap();
    assert!(unsafe { smartkey_engine_reload_dicts(eng) });
    assert!(unsafe { smartkey_engine_is_trace_enabled(eng) });

    let mut langs_buf = [0 as c_char; 64];
    let lang_count =
        unsafe { smartkey_engine_get_data_langs(eng, langs_buf.as_mut_ptr(), langs_buf.len()) };
    assert_eq!(lang_count, 1);
    let langs_str = unsafe { CStr::from_ptr(langs_buf.as_ptr()) }
        .to_str()
        .unwrap();
    assert_eq!(langs_str, "en");

    unsafe { smartkey_engine_free(eng) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_new_with_lexicon_bytes_rejects_len_above_isize_max() {
    let dummy: [u8; 1] = [0];
    let eng = unsafe {
        smartkey_engine_new_with_lexicon_bytes(
            dummy.as_ptr(),
            (isize::MAX as usize).saturating_add(1),
            ptr::null(),
            ptr::null(),
            SMARTKEY_PRESET_BALANCED,
        )
    };
    assert!(eng.is_null());
}
