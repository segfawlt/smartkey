use std::ffi::{CStr, CString};
use std::ptr;

use smartkey_ffi::*;

#[test]
fn probe_ffi_null_invalid_utf8_and_fail_closed() {
    unsafe {
        // Non-UTF-8 bytes (invalid lead/continuation sequence)
        let bad_utf8: [u8; 3] = [0xFF, 0xFE, 0x00];
        let bad_ptr = bad_utf8.as_ptr() as *const std::ffi::c_char;

        let eng = smartkey_engine_new(ptr::null(), ptr::null(), SMARTKEY_PRESET_BALANCED);
        assert!(!eng.is_null());
        let sess = smartkey_session_new();
        assert!(!sess.is_null());

        // Classify with invalid UTF-8 app/title must fail closed or not panic.
        let mut reason: *const std::ffi::c_char = ptr::null();
        let prof_null = smartkey_engine_classify_app(ptr::null(), bad_ptr, &mut reason);
        assert_eq!(prof_null, SMARTKEY_PROFILE_BYPASS);

        let prof_bad = smartkey_engine_classify_field_and_app(
            eng,
            1u32 << 20, // unknown bit
            bad_ptr,
            bad_ptr,
        );
        assert_eq!(prof_bad, SMARTKEY_PROFILE_BYPASS);

        // Classify with valid hint PROSE + null engine must still be BYPASS with "invalid_engine".
        let mut cls_reason: *const std::ffi::c_char = ptr::null();
        assert_eq!(
            smartkey_engine_classify_field_and_app_with_reason(
                ptr::null(),
                SMARTKEY_FIELD_HINT_PROSE,
                ptr::null(),
                ptr::null(),
                &mut cls_reason,
            ),
            SMARTKEY_PROFILE_BYPASS
        );
        assert!(!cls_reason.is_null());
        assert_eq!(CStr::from_ptr(cls_reason).to_str().unwrap(), "invalid_engine");

        assert_eq!(
            smartkey_engine_classify_field_and_app(
                ptr::null(),
                SMARTKEY_FIELD_HINT_PROSE,
                ptr::null(),
                ptr::null()
            ),
            SMARTKEY_PROFILE_BYPASS
        );

        let mut hint_reason: *const std::ffi::c_char = ptr::null();
        assert_eq!(
            smartkey_engine_classify_field_and_app_with_reason(
                eng,
                SMARTKEY_FIELD_HINT_PASSWORD,
                ptr::null(),
                ptr::null(),
                &mut hint_reason,
            ),
            SMARTKEY_PROFILE_BYPASS
        );
        assert!(!hint_reason.is_null());
        assert_eq!(CStr::from_ptr(hint_reason).to_str().unwrap(), "field_hint_bypass");

        // SETTINGS_SCHEMA KV round-trips on invalid/out-of-range inputs.
        let k_dial = CString::new("settings.dialect").unwrap();
        assert!(!smartkey_engine_set_setting_kv(eng, k_dial.as_ptr(), bad_ptr));
        assert!(!smartkey_engine_set_setting_kv(eng, bad_ptr, k_dial.as_ptr()));
        assert!(!smartkey_engine_set_setting_kv(eng, k_dial.as_ptr(), ptr::null()));
        assert!(!smartkey_engine_set_setting_kv(ptr::null_mut(), k_dial.as_ptr(), k_dial.as_ptr()));
        assert!(smartkey_engine_get_setting_kv(ptr::null(), k_dial.as_ptr()).is_null());
        assert!(smartkey_engine_get_setting_kv(eng, bad_ptr).is_null());
        assert!(smartkey_engine_get_setting_kv(eng, ptr::null()).is_null());

        let unknown_key = CString::new("settings.does_not_exist").unwrap();
        let any_val = CString::new("1").unwrap();
        assert!(!smartkey_engine_set_setting_kv(eng, unknown_key.as_ptr(), any_val.as_ptr()));
        assert!(smartkey_engine_get_setting_kv(eng, unknown_key.as_ptr()).is_null());

        // Out-of-range numeric setting must be rejected without crashing.
        let k_fix_thr = CString::new("settings.fix_threshold").unwrap();
        let bad_num = CString::new("999999").unwrap();
        let neg_num = CString::new("-5").unwrap();
        assert!(!smartkey_engine_set_setting_kv(eng, k_fix_thr.as_ptr(), bad_num.as_ptr()));
        assert!(!smartkey_engine_set_setting_kv(eng, k_fix_thr.as_ptr(), neg_num.as_ptr()));

        // Valid dialect write/read round-trip.
        let en_gb = CString::new("en_GB").unwrap();
        assert!(smartkey_engine_set_setting_kv(eng, k_dial.as_ptr(), en_gb.as_ptr()));
        let got = smartkey_engine_get_setting_kv(eng, k_dial.as_ptr());
        assert!(!got.is_null());
        assert_eq!(CStr::from_ptr(got).to_str().unwrap(), "en_GB");
        smartkey_string_free(got);

        // Free null string must be a safe no-op.
        smartkey_string_free(ptr::null_mut());

        // Unknown XDG kinds return null.
        assert!(smartkey_resolve_xdg_dir(3, false).is_null());
        assert!(smartkey_resolve_xdg_dir(255, true).is_null());

        // Flight recorder null/bad-utf8 hygiene.
        assert!(!smartkey_flight_recorder_record(
            ptr::null_mut(),
            bad_ptr,
            0,
            bad_ptr,
            255,
            0,
            bad_ptr
        ));
        assert!(smartkey_flight_recorder_new(ptr::null()).is_null());
        assert!(smartkey_flight_recorder_new(bad_ptr).is_null());
        smartkey_flight_recorder_free(ptr::null_mut());

        // smartkey_session_step_turn with invalid codepoints, unknown key_kind, bad UTF-8, null handles.
        let caps = SmartKeyHostCaps {
            supports_preedit: true,
            supports_surrounding_text: true,
        };
        let r_null = smartkey_session_step_turn(
            ptr::null_mut(),
            eng,
            SMARTKEY_KEY_CHAR,
            b'a' as u32,
            100,
            caps,
            ptr::null(),
            ptr::null(),
        );
        assert_eq!(r_null.kind, SMARTKEY_TURN_FORWARD_KEY);
        smartkey_turn_result_free(r_null);

        let r_surrogate = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            0xD800,
            101,
            caps,
            bad_ptr,
            bad_ptr,
        );
        assert_eq!(r_surrogate.kind, SMARTKEY_TURN_FORWARD_KEY);
        smartkey_turn_result_free(r_surrogate);

        let r_oob_cp = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            0x11_0000,
            102,
            caps,
            ptr::null(),
            ptr::null(),
        );
        assert_eq!(r_oob_cp.kind, SMARTKEY_TURN_FORWARD_KEY);
        smartkey_turn_result_free(r_oob_cp);

        let r_bad_kind = smartkey_session_step_turn(
            sess,
            eng,
            255,
            b'a' as u32,
            103,
            caps,
            ptr::null(),
            ptr::null(),
        );
        assert_eq!(r_bad_kind.kind, SMARTKEY_TURN_FORWARD_KEY);
        smartkey_turn_result_free(r_bad_kind);

        // Unknown profile code 255 must keep Bypass under step_turn as well.
        smartkey_session_set_profile(sess, 255);
        for (i, ch) in "teh ".chars().enumerate() {
            let r = smartkey_session_step_turn(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                200 + i as u64,
                caps,
                ptr::null(),
                ptr::null(),
            );
            assert_eq!(r.kind, SMARTKEY_TURN_FORWARD_KEY);
            smartkey_turn_result_free(r);
        }

        // Flush / free ordering hygiene.
        smartkey_engine_set_flush_policy(eng, SMARTKEY_FLUSH_DEFERRED);
        assert!(smartkey_engine_flush_now(eng));
        assert!(!smartkey_engine_flush_now(ptr::null_mut()));
        smartkey_session_free_with_engine(sess, eng);
        smartkey_session_free_with_engine(ptr::null_mut(), eng);
        smartkey_engine_free(eng);
    }
}

#[test]
fn rf3_window_title_reason_and_symlink_flight_recorder_rejected() {
    unsafe {
        let eng = smartkey_engine_new(ptr::null(), ptr::null(), SMARTKEY_PRESET_BALANCED);
        assert!(!eng.is_null());

        let empty = CString::new("").unwrap();
        let kitty = CString::new("kitty").unwrap();
        let mut reason: *const std::ffi::c_char = ptr::null();
        let prof = smartkey_engine_classify_field_and_app_with_reason(
            eng,
            SMARTKEY_FIELD_HINT_NONE,
            empty.as_ptr(),
            kitty.as_ptr(),
            &mut reason,
        );
        assert_eq!(prof, SMARTKEY_PROFILE_BYPASS);
        assert!(!reason.is_null());
        assert_eq!(CStr::from_ptr(reason).to_str().unwrap(), "program-list");

        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join(format!(
                "smartkey_ffi_rf3_sym_{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let target = dir.join("real.jsonl");
            std::fs::write(&target, "").unwrap();
            let link = dir.join("trace.jsonl");
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let c_link = CString::new(link.to_str().unwrap()).unwrap();
            let rec = smartkey_flight_recorder_new(c_link.as_ptr());
            assert!(!rec.is_null());

            let c_ev = CString::new("key").unwrap();
            let c_app = CString::new("kate").unwrap();
            let c_det = CString::new("rf3").unwrap();
            assert!(!smartkey_flight_recorder_record(
                rec,
                c_ev.as_ptr(),
                1,
                c_app.as_ptr(),
                SMARTKEY_PROFILE_PROSE,
                b'a' as u32,
                c_det.as_ptr(),
            ));

            let ev = SmartKeyFlightEvent {
                ctx_id: 1,
                app_utf8: c_app.as_ptr(),
                frontend_utf8: c_ev.as_ptr(),
                im_utf8: c_ev.as_ptr(),
                ev_utf8: c_ev.as_ptr(),
                out_utf8: c_ev.as_ptr(),
                has_code: true,
                code: b'a' as u32,
                ch_utf8: ptr::null(),
                has_del: false,
                del: 0,
                txt_utf8: ptr::null(),
                s0_utf8: c_det.as_ptr(),
                s1_utf8: ptr::null(),
            };
            assert!(!smartkey_flight_recorder_try_record(rec, &ev));

            // Invalid UTF-8 in try_record must also fail closed.
            let bad_utf8: [u8; 3] = [0xFF, 0xFE, 0x00];
            let bad_ev = SmartKeyFlightEvent {
                app_utf8: bad_utf8.as_ptr() as *const std::ffi::c_char,
                ..ev
            };
            assert!(!smartkey_flight_recorder_try_record(rec, &bad_ev));

            smartkey_flight_recorder_free(rec);
            let _ = std::fs::remove_dir_all(&dir);
        }

        smartkey_engine_free(eng);
    }
}
