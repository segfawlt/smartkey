use std::ffi::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::AtomicBool;

use smartkey_adapter_kit::{FlightEvent, FlightRecorder};
use smartkey_core::AppProfile;

use crate::abi::SmartKeyFlightEvent;
use crate::handles::{
    decode_profile, opt_cstr, parse_optional_cstr_allow_empty, with_recorder_mut,
    SmartKeyFlightRecorderHandle,
};

#[no_mangle]
pub unsafe extern "C" fn smartkey_flight_recorder_new(
    log_dir_utf8: *const c_char,
) -> *mut SmartKeyFlightRecorderHandle {
    catch_unwind(|| {
        let Some(dir) = opt_cstr(log_dir_utf8) else {
            return ptr::null_mut();
        };
        Box::into_raw(Box::new(SmartKeyFlightRecorderHandle {
            inner: FlightRecorder::new(PathBuf::from(dir)),
            poisoned: AtomicBool::new(false),
            _not_send_sync: std::marker::PhantomData,
        }))
    })
    .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_flight_recorder_record(
    recorder: *mut SmartKeyFlightRecorderHandle,
    event_kind_utf8: *const c_char,
    ic_id: u32,
    app_utf8: *const c_char,
    profile: u8,
    codepoint: u32,
    detail_utf8: *const c_char,
) -> bool {
    with_recorder_mut(recorder, false, |rec| {
        let kind = opt_cstr(event_kind_utf8).unwrap_or("event");
        let app = opt_cstr(app_utf8).unwrap_or("");
        let detail = opt_cstr(detail_utf8).unwrap_or("");
        let prof_label = match decode_profile(profile) {
            AppProfile::Bypass => "bypass",
            AppProfile::Browser => "browser",
            AppProfile::Chat => "chat",
            AppProfile::Prose => "prose",
        };
        rec.try_record_event(FlightEvent {
            ctx_id: ic_id as u64,
            app,
            frontend: "ffi",
            im: prof_label,
            ev: kind,
            out: "ok",
            code: Some(codepoint),
            ch: None,
            del: None,
            txt: None,
            s0: detail,
            s1: None,
        })
        .is_ok()
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_flight_recorder_try_record(
    recorder: *mut SmartKeyFlightRecorderHandle,
    event: *const SmartKeyFlightEvent,
) -> bool {
    if event.is_null() {
        return false;
    }
    with_recorder_mut(recorder, false, |rec| {
        let ev = &*event;
        let (Ok(app), Ok(frontend), Ok(im), Ok(ev_kind), Ok(out), Ok(ch), Ok(txt), Ok(s0), Ok(s1)) = (
            parse_optional_cstr_allow_empty(ev.app_utf8),
            parse_optional_cstr_allow_empty(ev.frontend_utf8),
            parse_optional_cstr_allow_empty(ev.im_utf8),
            parse_optional_cstr_allow_empty(ev.ev_utf8),
            parse_optional_cstr_allow_empty(ev.out_utf8),
            parse_optional_cstr_allow_empty(ev.ch_utf8),
            parse_optional_cstr_allow_empty(ev.txt_utf8),
            parse_optional_cstr_allow_empty(ev.s0_utf8),
            parse_optional_cstr_allow_empty(ev.s1_utf8),
        ) else {
            return false;
        };
        rec.try_record_event(FlightEvent {
            ctx_id: ev.ctx_id,
            app: app.unwrap_or(""),
            frontend: frontend.unwrap_or(""),
            im: im.unwrap_or(""),
            ev: ev_kind.unwrap_or(""),
            out: out.unwrap_or(""),
            code: ev.has_code.then_some(ev.code),
            ch,
            del: ev.has_del.then_some(ev.del),
            txt,
            s0: s0.unwrap_or(""),
            s1,
        })
        .is_ok()
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_flight_recorder_close(
    recorder: *mut SmartKeyFlightRecorderHandle,
) {
    with_recorder_mut(recorder, (), |rec| {
        let _ = rec.flush();
        rec.close_if_open();
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_flight_recorder_free(
    recorder: *mut SmartKeyFlightRecorderHandle,
) {
    if !recorder.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(recorder));
        }));
    }
}
