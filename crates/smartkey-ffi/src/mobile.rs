use std::ffi::{c_char, CString};

use crate::abi::SmartKeyAction;
use crate::handles::{
    opt_cstr, with_session_and_engine_mut, with_session_and_engine_ref,
    with_session_handle_and_engine_ref, with_session_mut, write_optional_utf8_cstr,
    write_replace_action, SmartKeyEngineHandle, SmartKeySessionHandle,
};

#[no_mangle]
pub unsafe extern "C" fn smartkey_mobile_on_auto_commit(
    session: *mut SmartKeySessionHandle,
    raw_typed_utf8: *const c_char,
    applied_utf8: *const c_char,
) {
    with_session_mut(session, (), |sess| {
        if let (Some(raw), Some(app)) = (opt_cstr(raw_typed_utf8), opt_cstr(applied_utf8)) {
            sess.on_mobile_auto_commit(raw, app);
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_mobile_on_undo_keep(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    raw_typed_utf8: *const c_char,
    rejected_utf8: *const c_char,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        if let (Some(raw), Some(rej)) = (opt_cstr(raw_typed_utf8), opt_cstr(rejected_utf8)) {
            let _ = sess.inner.on_mobile_undo_keep(eng, raw, rej);
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_mobile_on_manual_fix(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    orig_utf8: *const c_char,
    fixed_utf8: *const c_char,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        if let (Some(orig), Some(fixed)) = (opt_cstr(orig_utf8), opt_cstr(fixed_utf8)) {
            let _ = sess.inner.on_mobile_manual_fix(eng, orig, fixed);
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_mobile_on_untouched_commit(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    word_utf8: *const c_char,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        if let Some(word) = opt_cstr(word_utf8) {
            let _ = sess.inner.on_mobile_untouched_commit(eng, word);
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_mobile_options(
    session: *mut SmartKeySessionHandle,
    auto_cap_sentence_override: i8,
    double_space_period: bool,
) {
    with_session_mut(session, (), |sess| {
        let auto_cap = if auto_cap_sentence_override < 0 {
            None
        } else {
            Some(auto_cap_sentence_override > 0)
        };
        sess.set_mobile_options(auto_cap, double_space_period);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_mobile_vi_composing(
    session: *mut SmartKeySessionHandle,
    enabled: bool,
) {
    with_session_mut(session, (), |sess| {
        sess.set_mobile_vi_composing(enabled);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_suggest_candidates(
    session: *mut SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    max_candidates: u32,
    out_utf8_ptrs: *mut *const c_char,
    out_byte_lens: *mut u32,
) -> u32 {
    if max_candidates == 0 || out_utf8_ptrs.is_null() || out_byte_lens.is_null() {
        return 0;
    }
    with_session_handle_and_engine_ref(session, engine, 0, |sess, eng| {
        let cands = sess
            .inner
            .suggest_composing_candidates(eng, max_candidates as usize);
        sess.scratch_candidates.clear();
        for cand in cands {
            if let Ok(cstr) = CString::new(cand) {
                sess.scratch_candidates.push(cstr);
            }
        }
        let count = sess
            .scratch_candidates
            .len()
            .min(max_candidates as usize);
        for (idx, cstr) in sess.scratch_candidates.iter().take(count).enumerate() {
            *out_utf8_ptrs.add(idx) = cstr.as_ptr();
            *out_byte_lens.add(idx) = cstr.as_bytes().len().min(u32::MAX as usize) as u32;
        }
        count as u32
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_select_candidate(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    selected_utf8: *const c_char,
    append_space: bool,
    now_ms: u64,
    out_action: *mut SmartKeyAction,
) -> bool {
    if out_action.is_null() {
        return false;
    }
    *out_action = SmartKeyAction::default();
    with_session_and_engine_mut(session, engine, false, |sess, eng| {
        let Some(selected) = opt_cstr(selected_utf8) else {
            return false;
        };
        let Some((delete_chars, insert)) =
            sess.inner
                .select_composing_candidate(eng, selected, append_space, now_ms)
        else {
            return false;
        };
        *out_action = write_replace_action(sess, delete_chars, &insert);
        true
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_get_composing_preedit(
    session: *const SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    out_buf: *mut c_char,
    out_cap: usize,
) -> u32 {
    if !out_buf.is_null() && out_cap > 0 {
        *out_buf = 0;
    }
    let written = with_session_and_engine_ref(session, engine, None, |sess, eng| {
        let text = sess.composing_preedit(eng);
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

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_get_composing_flush(
    session: *const SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    out_buf: *mut c_char,
    out_cap: usize,
) -> u32 {
    if !out_buf.is_null() && out_cap > 0 {
        *out_buf = 0;
    }
    let written = with_session_and_engine_ref(session, engine, None, |sess, eng| {
        let text = sess.composing_flush_text(eng);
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
