use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use smartkey_adapter_kit::{AdapterTurnRunner, FlightRecorder};
use smartkey_core::{AppProfile, Preset, RuleStore, SmartKeyEngine, SmartKeySession};

use crate::abi::{
    SmartKeyAction, SMARTKEY_ACTION_REPLACE, SMARTKEY_PRESET_CHAT_CASUAL,
    SMARTKEY_PRESET_DEVELOPER_STRICT, SMARTKEY_PROFILE_BROWSER, SMARTKEY_PROFILE_BYPASS,
    SMARTKEY_PROFILE_CHAT, SMARTKEY_PROFILE_PROSE,
};

/// Single-threaded engine handle owned by the C/C++ host event loop.
/// Not `Send` or `Sync` (enforced via `_not_send_sync`); poisoned if an internal panic is caught.
pub struct SmartKeyEngineHandle {
    pub(crate) inner: SmartKeyEngine,
    pub(crate) poisoned: AtomicBool,
    pub(crate) _not_send_sync: std::marker::PhantomData<*mut ()>,
}

/// Single-threaded per-context session handle owned by the C/C++ host event loop.
pub struct SmartKeySessionHandle {
    pub(crate) inner: SmartKeySession,
    /// Stateful turn runner retaining `active_preedit` across `smartkey_session_step_turn` calls.
    pub(crate) turn_runner: AdapterTurnRunner,
    /// NUL-terminated scratch buffer keeping `SmartKeyAction::insert_utf8` valid with zero leaks.
    pub(crate) scratch_insert: Vec<u8>,
    /// NUL-terminated candidate strings keeping `smartkey_session_suggest_candidates` pointers valid.
    pub(crate) scratch_candidates: Vec<CString>,
    pub(crate) poisoned: AtomicBool,
    pub(crate) _not_send_sync: std::marker::PhantomData<*mut ()>,
}

/// Opaque single-threaded owner-only diagnostic flight recorder handle.
pub struct SmartKeyFlightRecorderHandle {
    pub(crate) inner: FlightRecorder,
    pub(crate) poisoned: AtomicBool,
    pub(crate) _not_send_sync: std::marker::PhantomData<*mut ()>,
}

pub(crate) fn decode_preset(preset: u8) -> Preset {
    match preset {
        SMARTKEY_PRESET_CHAT_CASUAL => Preset::ChatCasual,
        SMARTKEY_PRESET_DEVELOPER_STRICT => Preset::DeveloperStrict,
        _ => Preset::Balanced,
    }
}

pub(crate) fn decode_profile(profile: u8) -> AppProfile {
    match profile {
        SMARTKEY_PROFILE_BYPASS => AppProfile::Bypass,
        SMARTKEY_PROFILE_BROWSER => AppProfile::Browser,
        SMARTKEY_PROFILE_CHAT => AppProfile::Chat,
        SMARTKEY_PROFILE_PROSE => AppProfile::Prose,
        _ => AppProfile::Bypass,
    }
}

pub(crate) fn encode_profile(profile: AppProfile) -> u8 {
    match profile {
        AppProfile::Bypass => SMARTKEY_PROFILE_BYPASS,
        AppProfile::Browser => SMARTKEY_PROFILE_BROWSER,
        AppProfile::Chat => SMARTKEY_PROFILE_CHAT,
        AppProfile::Prose => SMARTKEY_PROFILE_PROSE,
    }
}

pub(crate) unsafe fn opt_cstr<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().filter(|s| !s.is_empty())
}

/// Parses an optional UTF-8 C string while distinguishing `NULL` (`Ok(None)`),
/// a valid empty string `""` (`Ok(Some(""))`), and invalid UTF-8 (`Err(())`).
pub(crate) unsafe fn parse_optional_cstr_allow_empty<'a>(
    ptr: *const c_char,
) -> Result<Option<&'a str>, ()> {
    if ptr.is_null() {
        return Ok(None);
    }
    CStr::from_ptr(ptr).to_str().map(Some).map_err(|_| ())
}

/// Distinguishes an intentional `NULL` pointer (`Ok(None)` -> in-memory store) from a non-NULL
/// empty/whitespace or non-UTF-8 path (`Err(())` -> fail `smartkey_engine_new` instead of silently
/// dropping persistence).
pub(crate) unsafe fn parse_optional_path<'a>(ptr: *const c_char) -> Result<Option<&'a str>, ()> {
    if ptr.is_null() {
        return Ok(None);
    }
    let s = CStr::from_ptr(ptr).to_str().map_err(|_| ())?;
    if s.trim().is_empty() {
        return Err(());
    }
    Ok(Some(s))
}

pub(crate) fn string_into_raw_c(s: String) -> *mut c_char {
    match CString::new(s) {
        Ok(cs) => cs.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

pub(crate) unsafe fn write_optional_utf8_cstr(
    text: Option<String>,
    out_buf: *mut c_char,
    out_cap: usize,
) -> u32 {
    if !out_buf.is_null() && out_cap > 0 {
        *out_buf = 0;
    }
    let Some(s) = text else {
        return 0;
    };
    if s.is_empty() {
        return 0;
    }
    if out_buf.is_null() || out_cap == 0 {
        return s.len().min(u32::MAX as usize) as u32;
    }
    let limit = out_cap - 1;
    let mut fit = s.len().min(limit);
    while fit > 0 && !s.is_char_boundary(fit) {
        fit -= 1;
    }
    if fit > 0 {
        ptr::copy_nonoverlapping(s.as_ptr() as *const c_char, out_buf, fit);
    }
    *out_buf.add(fit) = 0;
    fit.min(u32::MAX as usize) as u32
}

pub(crate) fn write_replace_action(
    sess: &mut SmartKeySessionHandle,
    delete_chars: usize,
    insert: &str,
) -> SmartKeyAction {
    sess.scratch_insert.clear();
    sess.scratch_insert.extend_from_slice(insert.as_bytes());
    sess.scratch_insert.push(0);
    SmartKeyAction {
        kind: SMARTKEY_ACTION_REPLACE,
        delete_chars: delete_chars.min(u32::MAX as usize) as u32,
        insert_utf8: sess.scratch_insert.as_ptr() as *const c_char,
        insert_byte_len: insert.len().min(u32::MAX as usize) as u32,
    }
}

pub(crate) unsafe fn with_engine_ref<R>(
    engine: *const SmartKeyEngineHandle,
    default: R,
    f: impl FnOnce(&SmartKeyEngine) -> R,
) -> R {
    if engine.is_null() || (*engine).poisoned.load(Ordering::Acquire) {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&(*engine).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*engine).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_engine_mut<R>(
    engine: *mut SmartKeyEngineHandle,
    default: R,
    f: impl FnOnce(&mut SmartKeyEngine) -> R,
) -> R {
    if engine.is_null() || (*engine).poisoned.load(Ordering::Acquire) {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut (*engine).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*engine).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_session_ref<R>(
    session: *const SmartKeySessionHandle,
    default: R,
    f: impl FnOnce(&SmartKeySession) -> R,
) -> R {
    if session.is_null() || (*session).poisoned.load(Ordering::Acquire) {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&(*session).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*session).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_session_mut<R>(
    session: *mut SmartKeySessionHandle,
    default: R,
    f: impl FnOnce(&mut SmartKeySession) -> R,
) -> R {
    if session.is_null() || (*session).poisoned.load(Ordering::Acquire) {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut (*session).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*session).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_session_handle_ref<R>(
    session: *const SmartKeySessionHandle,
    default: R,
    f: impl FnOnce(&SmartKeySessionHandle) -> R,
) -> R {
    if session.is_null() || (*session).poisoned.load(Ordering::Acquire) {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&*session))) {
        Ok(v) => v,
        Err(_) => {
            (*session).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_session_handle_mut<R>(
    session: *mut SmartKeySessionHandle,
    default: R,
    f: impl FnOnce(&mut SmartKeySessionHandle) -> R,
) -> R {
    if session.is_null() || (*session).poisoned.load(Ordering::Acquire) {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut *session))) {
        Ok(v) => v,
        Err(_) => {
            (*session).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_session_and_engine_ref<R>(
    session: *const SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    default: R,
    f: impl FnOnce(&SmartKeySession, &SmartKeyEngine) -> R,
) -> R {
    if session.is_null()
        || engine.is_null()
        || (*session).poisoned.load(Ordering::Acquire)
        || (*engine).poisoned.load(Ordering::Acquire)
    {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&(*session).inner, &(*engine).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*session).poisoned.store(true, Ordering::Release);
            (*engine).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_session_and_engine_mut<R>(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    default: R,
    f: impl FnOnce(&mut SmartKeySessionHandle, &mut SmartKeyEngine) -> R,
) -> R {
    if session.is_null()
        || engine.is_null()
        || (*session).poisoned.load(Ordering::Acquire)
        || (*engine).poisoned.load(Ordering::Acquire)
    {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut *session, &mut (*engine).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*session).poisoned.store(true, Ordering::Release);
            (*engine).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_session_handle_and_engine_ref<R>(
    session: *mut SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    default: R,
    f: impl FnOnce(&mut SmartKeySessionHandle, &SmartKeyEngine) -> R,
) -> R {
    if session.is_null()
        || engine.is_null()
        || (*session).poisoned.load(Ordering::Acquire)
        || (*engine).poisoned.load(Ordering::Acquire)
    {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut *session, &(*engine).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*session).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) unsafe fn with_recorder_mut<R>(
    recorder: *mut SmartKeyFlightRecorderHandle,
    default: R,
    f: impl FnOnce(&mut FlightRecorder) -> R,
) -> R {
    if recorder.is_null() || (*recorder).poisoned.load(Ordering::Acquire) {
        return default;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut (*recorder).inner))) {
        Ok(v) => v,
        Err(_) => {
            (*recorder).poisoned.store(true, Ordering::Release);
            default
        }
    }
}

pub(crate) fn build_store(
    rules_path_utf8: *const c_char,
    state_path_utf8: *const c_char,
    preset: u8,
) -> Result<RuleStore, ()> {
    let p = decode_preset(preset);
    let rules_opt = unsafe { parse_optional_path(rules_path_utf8)? };
    let state_opt = unsafe { parse_optional_path(state_path_utf8)? };

    match rules_opt {
        None => Ok(RuleStore::in_memory(p)),
        Some(rp) => {
            let r_path = PathBuf::from(rp);
            let s_path = match state_opt {
                Some(sp) => PathBuf::from(sp),
                None => r_path.with_file_name("learner_state.json"),
            };
            RuleStore::load_or_init(r_path, s_path, p).map_err(|_| ())
        }
    }
}

pub(crate) fn build_store_readonly(
    rules_path_utf8: *const c_char,
    state_path_utf8: *const c_char,
    preset: u8,
) -> Result<RuleStore, ()> {
    let p = decode_preset(preset);
    let rules_opt = unsafe { parse_optional_path(rules_path_utf8)? };
    let state_opt = unsafe { parse_optional_path(state_path_utf8)? };

    match rules_opt {
        None => Ok(RuleStore::in_memory(p)),
        Some(rp) => {
            let r_path = PathBuf::from(rp);
            let s_path = match state_opt {
                Some(sp) => PathBuf::from(sp),
                None => r_path.with_file_name("learner_state.json"),
            };
            RuleStore::load_readonly_or_default(r_path, s_path, p)
                .map(|(store, _)| store)
                .map_err(|_| ())
        }
    }
}
