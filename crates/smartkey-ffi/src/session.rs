use std::ffi::{c_char, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};

use smartkey_adapter_kit::AdapterTurnRunner;
use smartkey_core::{KeyInput, LangId, LearnEvent, SessionAction, SmartKeySession, UserRuleView};

use crate::abi::{
    SmartKeyAction, SmartKeySessionSnapshot, SMARTKEY_KEY_BACKSPACE, SMARTKEY_KEY_CHAR,
    SMARTKEY_KEY_CTRL_BACKSPACE, SMARTKEY_KEY_ENTER, SMARTKEY_KEY_FOCUS_LOST,
    SMARTKEY_KEY_NAV_OR_CLICK, SMARTKEY_KEY_TAB,
};
use crate::handles::{
    decode_profile, opt_cstr, with_session_and_engine_mut, with_session_and_engine_ref,
    with_session_handle_mut, with_session_handle_ref, with_session_mut, with_session_ref,
    write_optional_utf8_cstr, write_replace_action, SmartKeyEngineHandle, SmartKeySessionHandle,
};

fn static_mode_cstr(mode: &str) -> *const c_char {
    match mode {
        "Idle" => c"Idle".as_ptr(),
        "Composing" => c"Composing".as_ptr(),
        "PendingDot" => c"PendingDot".as_ptr(),
        "PendingSemi" => c"PendingSemi".as_ptr(),
        "AfterWord" => c"AfterWord".as_ptr(),
        "JustAutocorrected" => c"JustAutocorrected".as_ptr(),
        "EditingRestored" => c"EditingRestored".as_ptr(),
        "EditingPrevious" => c"EditingPrevious".as_ptr(),
        _ => c"Unknown".as_ptr(),
    }
}

fn borrowed_str_parts(s: &str) -> (*const c_char, u32) {
    if s.is_empty() {
        (c"".as_ptr(), 0)
    } else {
        (
            s.as_ptr() as *const c_char,
            s.len().min(u32::MAX as usize) as u32,
        )
    }
}

#[no_mangle]
pub extern "C" fn smartkey_session_new() -> *mut SmartKeySessionHandle {
    catch_unwind(|| {
        Box::into_raw(Box::new(SmartKeySessionHandle {
            inner: SmartKeySession::new(),
            turn_runner: AdapterTurnRunner::new(),
            scratch_insert: vec![0],
            scratch_candidates: Vec::new(),
            poisoned: AtomicBool::new(false),
            _not_send_sync: std::marker::PhantomData,
        }))
    })
    .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_free(session: *mut SmartKeySessionHandle) {
    if !session.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(session));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_free_with_engine(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
) {
    if session.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let boxed = Box::from_raw(session);
        if !engine.is_null() && !(*engine).poisoned.load(Ordering::Acquire) {
            (*engine)
                .inner
                .store_mut()
                .release_session(boxed.inner.session_id());
        }
        drop(boxed);
    }));
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_reset(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        sess.turn_runner.clear_preedit();
        let _ = sess.inner.reset(eng);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_reset_for_lang_switch(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        sess.turn_runner.clear_preedit();
        let _ = sess.inner.reset_for_lang_switch(eng);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_profile(
    session: *mut SmartKeySessionHandle,
    profile: u8,
) {
    with_session_handle_mut(session, (), |sess| {
        sess.turn_runner.clear_preedit();
        sess.inner.set_profile(decode_profile(profile));
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_lang(
    session: *mut SmartKeySessionHandle,
    lang_utf8: *const c_char,
) {
    with_session_handle_mut(session, (), |sess| {
        if let Some(lang) = opt_cstr(lang_utf8) {
            sess.turn_runner.clear_preedit();
            sess.inner.set_lang(LangId(lang.to_string()));
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_app(
    session: *mut SmartKeySessionHandle,
    app_utf8: *const c_char,
) {
    with_session_mut(session, (), |sess| {
        sess.set_app(opt_cstr(app_utf8));
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_reconcile_surrounding(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    surrounding_utf8: *const c_char,
    cursor_chars: u32,
    now_ms: u64,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        if surrounding_utf8.is_null() {
            return;
        }
        let Ok(text) = CStr::from_ptr(surrounding_utf8).to_str() else {
            return;
        };
        sess.inner
            .reconcile_surrounding(eng, text, cursor_chars as usize, now_ms);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_debug_snapshot(
    session: *const SmartKeySessionHandle,
    out_snapshot: *mut SmartKeySessionSnapshot,
) -> bool {
    if out_snapshot.is_null() {
        return false;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        *out_snapshot = SmartKeySessionSnapshot::default();
    }));
    with_session_ref(session, false, |sess| {
        let snap = sess.debug_snapshot();
        let (buf_utf8, buf_byte_len) = borrowed_str_parts(snap.active_buf);
        let (aux_utf8, aux_byte_len) = borrowed_str_parts(snap.aux_text);
        let (prev_utf8, prev_byte_len) = borrowed_str_parts(snap.prev_word);
        *out_snapshot = SmartKeySessionSnapshot {
            mode_utf8: static_mode_cstr(snap.mode),
            buf_utf8,
            buf_byte_len,
            aux_utf8,
            aux_byte_len,
            prev_utf8,
            prev_byte_len,
            trailing_count: snap.trailing_count.min(u32::MAX as usize) as u32,
            lotus_composing: snap.lotus_composing,
        };
        true
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_lotus_composing(
    session: *mut SmartKeySessionHandle,
    composing: bool,
) {
    with_session_mut(session, (), |sess| {
        sess.set_lotus_composing(composing);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_on_lotus_commit(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    boundary_codepoint: u32,
    committed_utf8: *const c_char,
    now_ms: u64,
    out_action: *mut SmartKeyAction,
) -> bool {
    if out_action.is_null() {
        return false;
    }
    *out_action = SmartKeyAction::default();

    with_session_and_engine_mut(session, engine, false, |sess, eng| {
        let Some(boundary_ch) = char::from_u32(boundary_codepoint) else {
            return false;
        };
        let Some(committed) = opt_cstr(committed_utf8) else {
            return false;
        };
        let out = sess
            .inner
            .on_lotus_boundary_commit(eng, boundary_ch, committed, now_ms);
        match out.action {
            SessionAction::PassThrough => {
                *out_action = SmartKeyAction::default();
            }
            SessionAction::Replace {
                delete_chars,
                insert,
            } => {
                *out_action = write_replace_action(sess, delete_chars, &insert);
            }
        }
        true
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_process_key(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    key_kind: u8,
    codepoint: u32,
    now_ms: u64,
    out_action: *mut SmartKeyAction,
) -> bool {
    if out_action.is_null() {
        return false;
    }
    *out_action = SmartKeyAction::default();

    with_session_and_engine_mut(session, engine, false, |sess, eng| {
        let key = match key_kind {
            SMARTKEY_KEY_CHAR => {
                let Some(ch) = char::from_u32(codepoint) else {
                    return false;
                };
                KeyInput::Char(ch)
            }
            SMARTKEY_KEY_BACKSPACE => KeyInput::BackSpace,
            SMARTKEY_KEY_CTRL_BACKSPACE => KeyInput::CtrlBackSpace,
            SMARTKEY_KEY_ENTER => KeyInput::Enter,
            SMARTKEY_KEY_TAB => KeyInput::Tab,
            SMARTKEY_KEY_NAV_OR_CLICK => KeyInput::NavOrClick,
            SMARTKEY_KEY_FOCUS_LOST => KeyInput::FocusLost,
            _ => return false,
        };

        let out = sess.inner.process_key(eng, key, now_ms);

        match out.action {
            SessionAction::PassThrough => {
                *out_action = SmartKeyAction::default();
            }
            SessionAction::Replace {
                delete_chars,
                insert,
            } => {
                *out_action = write_replace_action(sess, delete_chars, &insert);
            }
        }
        true
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_record_telex_passthrough_repair(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    raw_ascii_utf8: *const c_char,
) -> bool {
    with_session_and_engine_mut(session, engine, false, |sess, eng| {
        let Some(w) = opt_cstr(raw_ascii_utf8) else {
            return false;
        };
        matches!(
            sess.inner.on_lotus_passthrough_repair(eng, w),
            LearnEvent::GraduatedTelexPassthrough { .. }
        )
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_is_pair_blocked(
    session: *const SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    typed_utf8: *const c_char,
    candidate_utf8: *const c_char,
) -> bool {
    with_session_and_engine_ref(session, engine, false, |sess, eng| {
        let (Some(t), Some(c)) = (opt_cstr(typed_utf8), opt_cstr(candidate_utf8)) else {
            return false;
        };
        eng.store()
            .view_for_session(sess.lang().as_str(), sess.session_id())
            .is_pair_blocked(&t.to_lowercase(), &c.to_lowercase())
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_is_personal_word(
    session: *const SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    word_utf8: *const c_char,
) -> bool {
    with_session_and_engine_ref(session, engine, false, |sess, eng| {
        let Some(w) = opt_cstr(word_utf8) else {
            return false;
        };
        eng.store()
            .view_for_session(sess.lang().as_str(), sess.session_id())
            .is_personal_word(&w.to_lowercase())
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_get_turn_preedit(
    session: *const SmartKeySessionHandle,
    out_buf: *mut c_char,
    out_cap: usize,
) -> u32 {
    if !out_buf.is_null() && out_cap > 0 {
        *out_buf = 0;
    }
    let written = with_session_handle_ref(session, None, |sess| {
        let text = (!sess.turn_runner.active_preedit.is_empty())
            .then(|| sess.turn_runner.active_preedit.clone());
        Some(write_optional_utf8_cstr(text, out_buf, out_cap))
    });
    match written {
        Some(len) => len,
        None => {
            if !out_buf.is_null() && out_cap > 0 {
                *out_buf = 0;
            }
            0
        }
    }
}
