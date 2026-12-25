use std::ffi::{c_char, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::Ordering;

use smartkey_adapter_kit::{
    classify_field_and_app_with_reason, ensure_private_dir, FieldHintFlags, SmartKeyPaths,
};

use crate::abi::{
    SMARTKEY_PROFILE_BYPASS, SMARTKEY_PROFILE_NONE, SMARTKEY_XDG_CONFIG, SMARTKEY_XDG_DATA,
    SMARTKEY_XDG_STATE,
};
use crate::handles::{
    encode_profile, opt_cstr, string_into_raw_c, with_engine_ref, SmartKeyEngineHandle,
};

fn static_reason_cstr(reason: &str) -> &'static CStr {
    match reason {
        "invalid_engine" => c"invalid_engine",
        "poisoned_engine" => c"poisoned_engine",
        "field_hint_bypass" => c"field_hint_bypass",
        "user-app-override" => c"user-app-override",
        "unknown-app-policy" => c"unknown-app-policy",
        "program-list" => c"program-list",
        "browser" => c"browser",
        "chat" => c"chat",
        "field_hint_chat" => c"field_hint_chat",
        "field_hint_prose" => c"field_hint_prose",
        "bypass" => c"bypass",
        _ => c"prose",
    }
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_classify_app_override(
    engine: *const SmartKeyEngineHandle,
    app_utf8: *const c_char,
) -> u8 {
    with_engine_ref(engine, SMARTKEY_PROFILE_NONE, |eng| {
        let app = if app_utf8.is_null() {
            ""
        } else {
            CStr::from_ptr(app_utf8).to_str().unwrap_or("")
        };
        eng.store()
            .compiled()
            .app_profiles
            .classify_override(app)
            .map(encode_profile)
            .unwrap_or(SMARTKEY_PROFILE_NONE)
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_classify_app(
    engine: *const SmartKeyEngineHandle,
    app_utf8: *const c_char,
    out_reason_utf8: *mut *const c_char,
) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        if !out_reason_utf8.is_null() {
            *out_reason_utf8 = c"bypass".as_ptr();
        }
        let app = if app_utf8.is_null() {
            ""
        } else {
            CStr::from_ptr(app_utf8).to_str().unwrap_or("")
        };
        with_engine_ref(engine, SMARTKEY_PROFILE_BYPASS, |eng| {
            let (prof, reason) = eng.store().compiled().app_profiles.classify_app(app);
            if !out_reason_utf8.is_null() {
                *out_reason_utf8 = static_reason_cstr(reason).as_ptr();
            }
            encode_profile(prof)
        })
    }))
    .unwrap_or(SMARTKEY_PROFILE_BYPASS)
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_classify_field_and_app_with_reason(
    engine: *const SmartKeyEngineHandle,
    field_hints: u32,
    app_id_utf8: *const c_char,
    window_title_utf8: *const c_char,
    out_reason_utf8: *mut *const c_char,
) -> u8 {
    let write_reason = |r: &'static CStr| {
        if !out_reason_utf8.is_null() {
            *out_reason_utf8 = r.as_ptr();
        }
    };
    if engine.is_null() {
        write_reason(c"invalid_engine");
        return SMARTKEY_PROFILE_BYPASS;
    }
    if (*engine).poisoned.load(Ordering::Acquire) {
        write_reason(c"poisoned_engine");
        return SMARTKEY_PROFILE_BYPASS;
    }
    let hints = FieldHintFlags::from_bits_preserve(field_hints);
    if hints.forces_bypass() {
        write_reason(c"field_hint_bypass");
        return SMARTKEY_PROFILE_BYPASS;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let eng = &(*engine).inner;
        let app_id = opt_cstr(app_id_utf8);
        let window_title = opt_cstr(window_title_utf8);
        let (prof, reason) =
            classify_field_and_app_with_reason(hints, app_id, window_title, Some(eng.store()));
        (encode_profile(prof), static_reason_cstr(reason))
    }));
    match result {
        Ok((prof, reason)) => {
            write_reason(reason);
            prof
        }
        Err(_) => {
            (*engine).poisoned.store(true, Ordering::Release);
            write_reason(c"poisoned_engine");
            SMARTKEY_PROFILE_BYPASS
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_classify_field_and_app(
    engine: *const SmartKeyEngineHandle,
    field_hints: u32,
    app_id_utf8: *const c_char,
    window_title_utf8: *const c_char,
) -> u8 {
    smartkey_engine_classify_field_and_app_with_reason(
        engine,
        field_hints,
        app_id_utf8,
        window_title_utf8,
        ptr::null_mut(),
    )
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_resolve_xdg_dir(kind: u8, ensure_private: bool) -> *mut c_char {
    catch_unwind(|| {
        let path = match kind {
            SMARTKEY_XDG_CONFIG => SmartKeyPaths::resolve_config_dir(),
            SMARTKEY_XDG_STATE => SmartKeyPaths::resolve_state_dir(),
            SMARTKEY_XDG_DATA => SmartKeyPaths::resolve_data_dir(),
            _ => return ptr::null_mut(),
        };
        if ensure_private && ensure_private_dir(&path).is_err() {
            return ptr::null_mut();
        }
        match path.to_str() {
            Some(s) => string_into_raw_c(s.to_string()),
            None => ptr::null_mut(),
        }
    })
    .unwrap_or(ptr::null_mut())
}
