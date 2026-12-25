use std::ffi::{CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;

use smartkey_ffi::*;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn ffi_null_and_keystroke_roundtrip_safe() {
    unsafe {
        // Null-pointer resilience
        let mut act = SmartKeyAction::default();
        assert!(!smartkey_session_process_key(
            ptr::null_mut(),
            ptr::null_mut(),
            SMARTKEY_KEY_CHAR,
            b'a' as u32,
            0,
            &mut act
        ));
        smartkey_engine_free(ptr::null_mut());
        smartkey_session_free(ptr::null_mut());

        let eng = smartkey_engine_new(ptr::null(), ptr::null(), SMARTKEY_PRESET_BALANCED);
        assert!(!eng.is_null());

        // Non-NULL empty or invalid UTF-8 paths must fail (`NULL`), never silently degrade to in-memory
        let empty_path = CString::new("").unwrap();
        assert!(
            smartkey_engine_new(empty_path.as_ptr(), ptr::null(), SMARTKEY_PRESET_BALANCED)
                .is_null()
        );
        let bad_utf8: [u8; 3] = [0xff, 0xfe, 0x00];
        assert!(smartkey_engine_new(
            bad_utf8.as_ptr() as *const _,
            ptr::null(),
            SMARTKEY_PRESET_BALANCED
        )
        .is_null());

        let sess = smartkey_session_new();
        assert!(!sess.is_null());

        // Bilingual frequency query (`"is"` is a very high-frequency English word, `"khum"` is not)
        let is_c = CString::new("is").unwrap();
        let khum_c = CString::new("khum").unwrap();
        let mut freq: u8 = 0;
        assert!(smartkey_engine_is_english_word(
            eng,
            is_c.as_ptr(),
            &mut freq
        ));
        assert!(freq >= 180, "expected high freq for 'is', got {freq}");
        assert!(!smartkey_engine_is_english_word(
            eng,
            khum_c.as_ptr(),
            &mut freq
        ));

        // Type `"chagnes "` -> Replace(7, "changes ")
        for ch in "chagnes".chars() {
            assert!(smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                10,
                &mut act
            ));
            assert_eq!(act.kind, SMARTKEY_ACTION_PASS_THROUGH);
        }
        assert!(smartkey_session_process_key(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b' ' as u32,
            20,
            &mut act
        ));
        assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);
        assert_eq!(act.delete_chars, 7);
        let inserted = CStr::from_ptr(act.insert_utf8).to_str().unwrap();
        assert_eq!(inserted, "changes ");

        // 1st BackSpace peels trailing space (`PassThrough`); 2nd BackSpace -> Replace(7, "chagnes")
        assert!(smartkey_session_process_key(
            sess,
            eng,
            SMARTKEY_KEY_BACKSPACE,
            0,
            25,
            &mut act
        ));
        assert_eq!(act.kind, SMARTKEY_ACTION_PASS_THROUGH);
        assert!(smartkey_session_process_key(
            sess,
            eng,
            SMARTKEY_KEY_BACKSPACE,
            0,
            30,
            &mut act
        ));
        assert_eq!(act.kind, SMARTKEY_ACTION_REPLACE);
        assert_eq!(act.delete_chars, 7);
        let restored = CStr::from_ptr(act.insert_utf8).to_str().unwrap();
        assert_eq!(restored, "chagnes");

        // Mobile hooks + pair block query (R2.7):
        // - Ambiguous common competitor (`fomr -> from -> form`) applies cooldown without pair-blocking.
        // - Clearly-worse guess (`fomr -> foam -> form`) blocks in-session at 1x and permanently at 2x.
        // - 1x undo-keep (`hok -> hot -> hok`) blocks `(hok, hot)` immediately.
        let fomr = CString::new("fomr").unwrap();
        let from = CString::new("from").unwrap();
        let foam = CString::new("foam").unwrap();
        let form = CString::new("form").unwrap();
        assert!(!smartkey_engine_is_pair_blocked(
            eng,
            fomr.as_ptr(),
            from.as_ptr()
        ));
        smartkey_mobile_on_auto_commit(sess, fomr.as_ptr(), from.as_ptr());
        smartkey_mobile_on_manual_fix(sess, eng, fomr.as_ptr(), form.as_ptr());
        assert!(!smartkey_engine_is_pair_blocked(
            eng,
            fomr.as_ptr(),
            from.as_ptr()
        ));

        assert!(!smartkey_engine_is_pair_blocked(
            eng,
            fomr.as_ptr(),
            foam.as_ptr()
        ));
        for _ in 0..2 {
            smartkey_mobile_on_auto_commit(sess, fomr.as_ptr(), foam.as_ptr());
            smartkey_mobile_on_manual_fix(sess, eng, fomr.as_ptr(), form.as_ptr());
            assert!(smartkey_engine_is_pair_blocked(
                eng,
                fomr.as_ptr(),
                foam.as_ptr()
            ));
        }

        let hok = CString::new("hok").unwrap();
        let hot = CString::new("hot").unwrap();
        assert!(!smartkey_engine_is_pair_blocked(eng, hok.as_ptr(), hot.as_ptr()));
        smartkey_mobile_on_auto_commit(sess, hok.as_ptr(), hot.as_ptr());
        smartkey_mobile_on_undo_keep(sess, eng, hok.as_ptr(), hot.as_ptr());
        assert!(smartkey_engine_is_pair_blocked(eng, hok.as_ptr(), hot.as_ptr()));

        smartkey_session_free(sess);
        smartkey_engine_free(eng);
    }
}

#[test]
fn cpp17_links_smartkey_header_and_staticlib_cleanly() {
    let root = workspace_root();
    let header_dir = root.join("crates/smartkey-ffi/include");

    // Ensure `libsmartkey_ffi.a` is built in debug target dir
    let status = Command::new(env!("CARGO"))
        .args(["build", "-p", "smartkey-ffi"])
        .current_dir(&root)
        .status()
        .expect("invoke cargo build -p smartkey-ffi");
    assert!(status.success(), "cargo build -p smartkey-ffi failed");

    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let staticlib = target_dir.join("debug/libsmartkey_ffi.a");
    assert!(
        staticlib.exists(),
        "expected staticlib at {}",
        staticlib.display()
    );

    let tmp_dir = std::env::temp_dir().join(format!("smartkey_cpp_smoke_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();

    let cpp_src = tmp_dir.join("smoke.cpp");
    let cpp_bin = tmp_dir.join("smoke_bin");
    fs::write(
        &cpp_src,
        r#"#include "smartkey.h"
#include <cassert>
#include <cstring>
#include <string>

static void apply(std::u32string& buf, uint8_t key_kind, uint32_t cp, const SmartKeyAction& act) {
    if (act.kind == SMARTKEY_ACTION_REPLACE) {
        assert(act.delete_chars <= buf.size());
        buf.erase(buf.size() - act.delete_chars);
        std::string ins(act.insert_utf8, act.insert_byte_len);
        for (unsigned char c : ins) {
            buf.push_back(static_cast<char32_t>(c));
        }
    } else if (key_kind == SMARTKEY_KEY_CHAR) {
        buf.push_back(static_cast<char32_t>(cp));
    } else if (key_kind == SMARTKEY_KEY_BACKSPACE && !buf.empty()) {
        buf.pop_back();
    }
}

int main() {
    SmartKeyEngineHandle* eng = smartkey_engine_new(nullptr, nullptr, SMARTKEY_PRESET_BALANCED);
    assert(eng != nullptr);
    SmartKeySessionHandle* sess = smartkey_session_new();
    assert(sess != nullptr);

    std::u32string buf;
    SmartKeyAction act{};

    const char* text = "teh ";
    for (const char* p = text; *p; ++p) {
        bool ok = smartkey_session_process_key(
            sess, eng, SMARTKEY_KEY_CHAR, static_cast<uint32_t>(*p), 100, &act
        );
        assert(ok);
        apply(buf, SMARTKEY_KEY_CHAR, static_cast<uint32_t>(*p), act);
    }
    assert(buf == U"the ");

    // 1st BackSpace peels space ("the"); 2nd BackSpace snaps back to "teh"
    bool ok1 = smartkey_session_process_key(sess, eng, SMARTKEY_KEY_BACKSPACE, 0, 110, &act);
    assert(ok1);
    assert(act.kind == SMARTKEY_ACTION_PASS_THROUGH);
    apply(buf, SMARTKEY_KEY_BACKSPACE, 0, act);
    assert(buf == U"the");

    bool ok2 = smartkey_session_process_key(sess, eng, SMARTKEY_KEY_BACKSPACE, 0, 120, &act);
    assert(ok2);
    assert(act.kind == SMARTKEY_ACTION_REPLACE);
    apply(buf, SMARTKEY_KEY_BACKSPACE, 0, act);
    assert(buf == U"teh");

    // Verify Telex passthrough 2x graduation over C ABI
    assert(!smartkey_engine_is_telex_passthrough(eng, "aur"));
    assert(!smartkey_session_record_telex_passthrough_repair(sess, eng, "aur"));
    assert(smartkey_session_record_telex_passthrough_repair(sess, eng, "aur"));
    assert(smartkey_engine_is_telex_passthrough(eng, "aur"));

    smartkey_session_free(sess);
    smartkey_engine_free(eng);
    return 0;
}
"#,
    )
    .unwrap();

    let compile = Command::new("g++")
        .args([
            "-std=c++17",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            header_dir.to_str().unwrap(),
            cpp_src.to_str().unwrap(),
            staticlib.to_str().unwrap(),
            "-lpthread",
            "-ldl",
            "-lm",
            "-o",
            cpp_bin.to_str().unwrap(),
        ])
        .output()
        .expect("run g++");
    assert!(
        compile.status.success(),
        "g++ failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new(&cpp_bin).output().expect("run smoke_bin");
    assert!(
        run.status.success(),
        "smoke_bin failed:\nstderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn rf5_ffi_v2_fail_closed_and_additive_surface() {
    unsafe {
        let mut reason_ptr: *const std::ffi::c_char = ptr::null();
        let app = CString::new("libreoffice").unwrap();
        assert_eq!(
            smartkey_engine_classify_app(ptr::null(), app.as_ptr(), &mut reason_ptr),
            SMARTKEY_PROFILE_BYPASS
        );
        assert_eq!(
            smartkey_engine_classify_field_and_app(
                ptr::null(),
                SMARTKEY_FIELD_HINT_NONE,
                app.as_ptr(),
                ptr::null()
            ),
            SMARTKEY_PROFILE_BYPASS
        );

        let eng = smartkey_engine_new(ptr::null(), ptr::null(), SMARTKEY_PRESET_BALANCED);
        assert!(!eng.is_null());
        let sess = smartkey_session_new();
        assert!(!sess.is_null());

        assert_eq!(
            smartkey_engine_classify_field_and_app(eng, 1u32 << 31, app.as_ptr(), ptr::null()),
            SMARTKEY_PROFILE_BYPASS
        );
        for hint in [
            SMARTKEY_FIELD_HINT_PASSWORD,
            SMARTKEY_FIELD_HINT_PIN,
            SMARTKEY_FIELD_HINT_OTP,
            SMARTKEY_FIELD_HINT_CREDIT_CARD,
            SMARTKEY_FIELD_HINT_EMAIL,
            SMARTKEY_FIELD_HINT_URL,
            SMARTKEY_FIELD_HINT_TERMINAL,
            SMARTKEY_FIELD_HINT_NO_SPELLCHECK,
            SMARTKEY_FIELD_HINT_NO_AUTOCORRECT,
            SMARTKEY_FIELD_HINT_PERSONAL_NAME,
            SMARTKEY_FIELD_HINT_DATE_OR_TIME,
            SMARTKEY_FIELD_HINT_NUMBER,
        ] {
            assert_eq!(
                smartkey_engine_classify_field_and_app(eng, hint, app.as_ptr(), ptr::null()),
                SMARTKEY_PROFILE_BYPASS
            );
        }

        smartkey_session_set_profile(sess, 255);
        let mut act = SmartKeyAction::default();
        for ch in "teh ".chars() {
            assert!(smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                100,
                &mut act
            ));
            assert_eq!(act.kind, SMARTKEY_ACTION_PASS_THROUGH);
        }

        smartkey_session_set_profile(sess, SMARTKEY_PROFILE_PROSE);
        smartkey_engine_set_flush_policy(eng, SMARTKEY_FLUSH_DEFERRED);
        assert!(smartkey_engine_flush_now(eng));

        let key = CString::new("settings.dialect").unwrap();
        let val = CString::new("en_GB").unwrap();
        assert!(smartkey_engine_set_setting_kv(eng, key.as_ptr(), val.as_ptr()));
        let got = smartkey_engine_get_setting_kv(eng, key.as_ptr());
        assert!(!got.is_null());
        assert_eq!(CStr::from_ptr(got).to_str().unwrap(), "en_GB");
        smartkey_string_free(got);

        assert!(smartkey_resolve_xdg_dir(99, false).is_null());
        let xdg_state = smartkey_resolve_xdg_dir(SMARTKEY_XDG_STATE, false);
        assert!(!xdg_state.is_null());
        assert!(!CStr::from_ptr(xdg_state).to_str().unwrap().is_empty());
        smartkey_string_free(xdg_state);

        let log_dir =
            std::env::temp_dir().join(format!("smartkey_ffi_rec_{}", std::process::id()));
        let _ = fs::remove_dir_all(&log_dir);
        let c_log_dir = CString::new(log_dir.to_str().unwrap()).unwrap();
        let rec = smartkey_flight_recorder_new(c_log_dir.as_ptr());
        assert!(!rec.is_null());
        let ev_kind = CString::new("key").unwrap();
        let ev_detail = CString::new("rf5").unwrap();
        assert!(smartkey_flight_recorder_record(
            rec,
            ev_kind.as_ptr(),
            1,
            app.as_ptr(),
            SMARTKEY_PROFILE_PROSE,
            b'a' as u32,
            ev_detail.as_ptr()
        ));
        smartkey_flight_recorder_free(rec);
        let _ = fs::remove_dir_all(&log_dir);

        smartkey_session_reset(sess, eng);
        for ch in "teh".chars() {
            assert!(smartkey_session_process_key(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                1000,
                &mut act
            ));
        }
        assert!(smartkey_session_process_key(
            sess,
            eng,
            SMARTKEY_KEY_NAV_OR_CLICK,
            0,
            0,
            &mut act
        ));
        smartkey_session_reset(sess, eng);
        let caps = SmartKeyHostCaps {
            supports_preedit: true,
            supports_surrounding_text: true,
        };
        for ch in "teh".chars() {
            let res = smartkey_session_step_turn(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                2000,
                caps,
                ptr::null(),
                ptr::null(),
            );
            smartkey_turn_result_free(res);
        }
        let active = CString::new("teh").unwrap();
        let pre = CString::new("hello ").unwrap();
        let turn = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b' ' as u32,
            2010,
            caps,
            pre.as_ptr(),
            active.as_ptr(),
        );
        assert_eq!(turn.kind, SMARTKEY_TURN_REPLACE_COMMITTED);
        assert_eq!(turn.delete_chars, 0);
        assert!(!turn.text.is_null());
        assert_eq!(CStr::from_ptr(turn.text).to_str().unwrap(), "the ");
        smartkey_turn_result_free(turn);

        smartkey_session_free_with_engine(sess, eng);
        let sess2 = smartkey_session_new();
        smartkey_session_free_with_engine(sess2, ptr::null_mut());
        smartkey_engine_free(eng);
    }
}

#[test]
fn rf2_stateful_turn_and_additive_v2_abi() {
    unsafe {
        let eng = smartkey_engine_new(ptr::null(), ptr::null(), SMARTKEY_PRESET_BALANCED);
        assert!(!eng.is_null());
        let sess = smartkey_session_new();
        assert!(!sess.is_null());

        let read_turn_preedit = |s: *const SmartKeySessionHandle| -> String {
            let mut buf = [0 as std::ffi::c_char; 128];
            let n = smartkey_session_get_turn_preedit(s, buf.as_mut_ptr(), buf.len());
            if n == 0 {
                String::new()
            } else {
                let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, n as usize);
                std::str::from_utf8(bytes).unwrap().to_string()
            }
        };

        let caps = SmartKeyHostCaps {
            supports_preedit: true,
            supports_surrounding_text: true,
        };

        // 1. Seed active_preedit_utf8, then pass NULL across turns -> preserved statefully until boundary space clears.
        let seeded = CString::new("te").unwrap();
        let r1 = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b't' as u32,
            100,
            caps,
            ptr::null(),
            seeded.as_ptr(),
        );
        smartkey_turn_result_free(r1);
        let r2 = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b'e' as u32,
            110,
            caps,
            ptr::null(),
            ptr::null(),
        );
        smartkey_turn_result_free(r2);
        let r3 = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b'h' as u32,
            120,
            caps,
            ptr::null(),
            ptr::null(),
        );
        smartkey_turn_result_free(r3);
        let mid_pre = read_turn_preedit(sess);
        assert!(!mid_pre.is_empty(), "expected stateful preedit to remain set");

        // Boundary space clears active preedit.
        let r_sp = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b' ' as u32,
            130,
            caps,
            ptr::null(),
            ptr::null(),
        );
        smartkey_turn_result_free(r_sp);
        assert_eq!(read_turn_preedit(sess), "");

        // 2. Explicit empty string "" clears active preedit; reset also clears.
        let r_seed2 = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b'a' as u32,
            200,
            caps,
            ptr::null(),
            seeded.as_ptr(),
        );
        smartkey_turn_result_free(r_seed2);
        assert!(!read_turn_preedit(sess).is_empty());

        let empty = CString::new("").unwrap();
        let r_clr = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b' ' as u32,
            210,
            caps,
            ptr::null(),
            empty.as_ptr(),
        );
        smartkey_turn_result_free(r_clr);
        assert_eq!(read_turn_preedit(sess), "");

        let r_seed3 = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b'a' as u32,
            220,
            caps,
            ptr::null(),
            seeded.as_ptr(),
        );
        smartkey_turn_result_free(r_seed3);
        assert!(!read_turn_preedit(sess).is_empty());
        let before_bad = read_turn_preedit(sess);
        let r_bad_key = smartkey_session_step_turn(
            sess,
            eng,
            255,
            b'x' as u32,
            225,
            caps,
            ptr::null(),
            empty.as_ptr(),
        );
        assert_eq!(r_bad_key.kind, SMARTKEY_TURN_FORWARD_KEY);
        smartkey_turn_result_free(r_bad_key);
        assert_eq!(read_turn_preedit(sess), before_bad);

        smartkey_session_reset(sess, eng);
        assert_eq!(read_turn_preedit(sess), "");

        let r_seed4 = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b'a' as u32,
            230,
            caps,
            ptr::null(),
            seeded.as_ptr(),
        );
        smartkey_turn_result_free(r_seed4);
        assert!(!read_turn_preedit(sess).is_empty());
        let c_lang_en = CString::new("en").unwrap();
        smartkey_session_set_lang(sess, c_lang_en.as_ptr());
        assert_eq!(read_turn_preedit(sess), "");

        let r_seed5 = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b'a' as u32,
            235,
            caps,
            ptr::null(),
            seeded.as_ptr(),
        );
        smartkey_turn_result_free(r_seed5);
        assert!(!read_turn_preedit(sess).is_empty());
        smartkey_session_set_profile(sess, SMARTKEY_PROFILE_PROSE);
        assert_eq!(read_turn_preedit(sess), "");

        // 3. pre_cursor_utf8 = "" fails closed to SMARTKEY_TURN_FORWARD_KEY on committed delete without polluting store.
        let no_preedit_caps = SmartKeyHostCaps {
            supports_preedit: false,
            supports_surrounding_text: true,
        };
        for (i, ch) in "teh".chars().enumerate() {
            let r = smartkey_session_step_turn(
                sess,
                eng,
                SMARTKEY_KEY_CHAR,
                ch as u32,
                300 + i as u64 * 10,
                no_preedit_caps,
                ptr::null(),
                ptr::null(),
            );
            smartkey_turn_result_free(r);
        }
        let r_fail = smartkey_session_step_turn(
            sess,
            eng,
            SMARTKEY_KEY_CHAR,
            b' ' as u32,
            350,
            no_preedit_caps,
            empty.as_ptr(),
            empty.as_ptr(),
        );
        assert_eq!(r_fail.kind, SMARTKEY_TURN_FORWARD_KEY);
        smartkey_turn_result_free(r_fail);
        let c_teh = CString::new("teh").unwrap();
        let c_the = CString::new("the").unwrap();
        assert!(!smartkey_session_is_pair_blocked(
            sess,
            eng,
            c_teh.as_ptr(),
            c_the.as_ptr()
        ));

        // 4. Additive v2 queries: is_known_word_for_lang, session_is_pair_blocked, session_is_personal_word.
        let c_en = CString::new("en").unwrap();
        let c_is = CString::new("is").unwrap();
        let c_vi = CString::new("vi").unwrap();
        let c_anh = CString::new("anh").unwrap();
        let c_zzz = CString::new("zzzzqx").unwrap();
        let mut freq: u8 = 0;
        assert!(smartkey_engine_is_known_word_for_lang(
            eng,
            c_en.as_ptr(),
            c_is.as_ptr(),
            &mut freq
        ));
        assert!(freq >= 180);
        assert!(smartkey_engine_is_known_word_for_lang(
            eng,
            c_vi.as_ptr(),
            c_anh.as_ptr(),
            &mut freq
        ));
        assert_eq!(freq, 200);
        assert!(!smartkey_engine_is_known_word_for_lang(
            eng,
            c_en.as_ptr(),
            c_zzz.as_ptr(),
            &mut freq
        ));
        assert!(!smartkey_session_is_personal_word(sess, eng, c_zzz.as_ptr()));

        let fomr = CString::new("fomr").unwrap();
        let foam = CString::new("foam").unwrap();
        let form = CString::new("form").unwrap();
        smartkey_mobile_on_auto_commit(sess, fomr.as_ptr(), foam.as_ptr());
        smartkey_mobile_on_manual_fix(sess, eng, fomr.as_ptr(), form.as_ptr());
        assert!(smartkey_session_is_pair_blocked(
            sess,
            eng,
            fomr.as_ptr(),
            foam.as_ptr()
        ));

        // 5. Additive flight recorder try_record & close.
        let log_dir =
            std::env::temp_dir().join(format!("smartkey_ffi_rf2_rec_{}", std::process::id()));
        let _ = fs::remove_dir_all(&log_dir);
        let c_log_dir = CString::new(log_dir.to_str().unwrap()).unwrap();
        let rec = smartkey_flight_recorder_new(c_log_dir.as_ptr());
        assert!(!rec.is_null());
        let c_ev = CString::new("key").unwrap();
        let c_fe = CString::new("ffi").unwrap();
        let c_im = CString::new("prose").unwrap();
        let c_out = CString::new("ok").unwrap();
        let ev = SmartKeyFlightEvent {
            ctx_id: 42,
            app_utf8: empty.as_ptr(),
            frontend_utf8: c_fe.as_ptr(),
            im_utf8: c_im.as_ptr(),
            ev_utf8: c_ev.as_ptr(),
            out_utf8: c_out.as_ptr(),
            has_code: true,
            code: b'a' as u32,
            ch_utf8: ptr::null(),
            has_del: false,
            del: 0,
            txt_utf8: ptr::null(),
            s0_utf8: empty.as_ptr(),
            s1_utf8: ptr::null(),
        };
        assert!(smartkey_flight_recorder_try_record(rec, &ev));
        smartkey_flight_recorder_close(rec);
        assert!(!smartkey_flight_recorder_try_record(rec, ptr::null()));
        smartkey_flight_recorder_free(rec);
        let _ = fs::remove_dir_all(&log_dir);

        smartkey_session_free_with_engine(sess, eng);
        smartkey_engine_free(eng);
    }
}
