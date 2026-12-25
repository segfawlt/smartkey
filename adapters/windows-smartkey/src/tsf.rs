use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use smartkey_adapter_kit::{format_snapshot_compact, FlightEvent, FlightRecorder};
use smartkey_core::{
    default_config_dir, default_state_log_dir, normalize_program_id, AppProfile, FlushPolicy,
    KeyInput, LangId, Preset, RuleStore, SmartKeyEngine, SmartKeySession,
};
use windows::core::{implement, BOOL, IUnknownImpl, Interface, Ref, GUID};
use windows::Win32::Foundation::{E_FAIL, LPARAM, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VT_I4, VT_UNKNOWN};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetKeyboardState, ToUnicodeEx, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    ITfActiveLanguageProfileNotifySink, ITfActiveLanguageProfileNotifySink_Impl, ITfContext,
    ITfDocumentMgr, ITfEditRecord, ITfEditSession, ITfEditSession_Impl, ITfInputScope,
    ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfLanguageProfileNotifySink,
    ITfLanguageProfileNotifySink_Impl, ITfRange, ITfSource, ITfTextEditSink, ITfTextEditSink_Impl,
    ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl, ITfTextInputProcessor_Impl,
    ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl, ITfThreadMgrEx,
    GUID_PROP_INPUTSCOPE, TF_ANCHOR_END, TF_DEFAULT_SELECTION, TF_ES_READ, TF_ES_READWRITE,
    TF_ES_SYNC, TF_HALTCOND, TF_SELECTION, TF_TMF_IMMERSIVEMODE, TF_TMF_SECUREMODE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetMessageExtraInfo, GetWindowThreadProcessId,
};

use crate::guids::{CLSID_SMARTKEY_TEXT_SERVICE, GUID_SMARTKEY_PROFILE_EN_US};
use crate::register::{decrement_dll_ref, increment_dll_ref};
use crate::state::{
    classify_app_direct, classify_tsf_context, deactivate_and_release_session,
    handle_focus_loss_and_flush, verify_pre_cursor_utf16, CoreSessionBridge, KeyEventInput,
    PendingReplace, SessionBridge, TsfKeyTracker, VK_LWIN, VK_PACKET, VK_RWIN,
};

struct OwnedTraceEvent {
    ctx_id: u64,
    app: String,
    ev: &'static str,
    out: &'static str,
    code: Option<u32>,
    ch: Option<String>,
    del: Option<u32>,
    txt: Option<String>,
    s0: String,
}

struct ServiceInner {
    thread_mgr: Option<ITfThreadMgr>,
    tid: u32,
    thread_mgr_cookie: u32,
    lang_profile_cookie: u32,
    active_lang_profile_cookie: u32,
    key_sink_advised: bool,
    edit_sink_cookie: u32,
    edit_sink_context: Option<ITfContext>,
    engine: Option<SmartKeyEngine>,
    session: Option<SmartKeySession>,
    tracker: TsfKeyTracker,
    start: Instant,
    current_app: String,
    current_profile: AppProfile,
    last_logged_profile: Option<(AppProfile, &'static str)>,
    pending_high_surrogate: Option<u16>,
    readonly_mode: bool,
    lang_switch_active: bool,
    ctx_counter: u64,
}

impl Default for ServiceInner {
    fn default() -> Self {
        Self {
            thread_mgr: None,
            tid: 0,
            thread_mgr_cookie: 0,
            lang_profile_cookie: 0,
            active_lang_profile_cookie: 0,
            key_sink_advised: false,
            edit_sink_cookie: 0,
            edit_sink_context: None,
            engine: None,
            session: None,
            tracker: TsfKeyTracker::new(),
            start: Instant::now(),
            current_app: String::new(),
            current_profile: AppProfile::Bypass,
            last_logged_profile: None,
            pending_high_surrogate: None,
            readonly_mode: false,
            lang_switch_active: false,
            ctx_counter: 1,
        }
    }
}

impl Drop for ServiceInner {
    fn drop(&mut self) {
        if let (Some(sess), Some(eng)) = (self.session.as_ref(), self.engine.as_mut()) {
            eng.release_session(sess.session_id());
            let _ = eng.flush_now();
        } else if let Some(eng) = self.engine.as_mut() {
            let _ = eng.flush_now();
        }
        self.session = None;
        self.engine = None;
    }
}

#[implement(
    ITfTextInputProcessorEx,
    ITfThreadMgrEventSink,
    ITfTextEditSink,
    ITfKeyEventSink,
    ITfLanguageProfileNotifySink,
    ITfActiveLanguageProfileNotifySink
)]
pub struct SmartKeyTextService {
    inner: Mutex<ServiceInner>,
    trace: Mutex<Option<FlightRecorder>>,
    self_committing: Arc<AtomicBool>,
    tid_fast: AtomicU32,
}

impl SmartKeyTextService {
    pub fn new() -> Self {
        increment_dll_ref();
        Self {
            inner: Mutex::new(ServiceInner::default()),
            trace: Mutex::new(None),
            self_committing: Arc::new(AtomicBool::new(false)),
            tid_fast: AtomicU32::new(0),
        }
    }

    fn record_trace_unlocked(&self, event: OwnedTraceEvent) {
        if let Ok(mut guard) = self.trace.lock() {
            if let Some(tr) = guard.as_mut() {
                tr.record_event(FlightEvent {
                    ctx_id: event.ctx_id,
                    app: &event.app,
                    frontend: "tsf",
                    im: "en",
                    ev: event.ev,
                    out: event.out,
                    code: event.code,
                    ch: event.ch.as_deref(),
                    del: event.del,
                    txt: event.txt.as_deref(),
                    s0: &event.s0,
                    s1: None,
                });
            }
        }
    }
}

impl Drop for SmartKeyTextService {
    fn drop(&mut self) {
        decrement_dll_ref();
    }
}

struct ScopedSelfCommit(Arc<AtomicBool>);

impl ScopedSelfCommit {
    fn enter(flag: &Arc<AtomicBool>) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self(Arc::clone(flag))
    }
}

impl Drop for ScopedSelfCommit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn foreground_process_basename() -> String {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return String::new();
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    let Ok(proc_handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    };
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(proc_handle);
    }
    if ok.is_err() || size == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    normalize_program_id(&full)
}

fn is_immersive_or_secure(tm: &ITfThreadMgr) -> (bool, bool) {
    let Ok(tm_ex) = tm.cast::<ITfThreadMgrEx>() else {
        return (false, false);
    };
    let Ok(flags) = (unsafe { tm_ex.GetActiveFlags() }) else {
        return (false, false);
    };
    (
        (flags & TF_TMF_IMMERSIVEMODE) != 0,
        (flags & TF_TMF_SECUREMODE) != 0,
    )
}

fn init_engine_for_process(immersive: bool) -> (SmartKeyEngine, bool, Option<PathBuf>) {
    let cfg_dir = default_config_dir();
    let rules_path = cfg_dir.join("rules.toml");
    let state_path = cfg_dir.join("learner_state.json");
    let log_dir = default_state_log_dir();

    if !immersive {
        if let Ok(mut store) =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
        {
            store.set_flush_policy(FlushPolicy::Deferred);
            store.set_log_dir(Some(log_dir.clone()));
            let eng = SmartKeyEngine::new_auto(store);
            return (eng, false, Some(log_dir));
        }
    }

    if let Ok((store, _)) =
        RuleStore::load_readonly_or_default(rules_path, state_path, Preset::Balanced)
    {
        let eng = SmartKeyEngine::new_auto(store);
        return (eng, true, None);
    }

    let eng = SmartKeyEngine::in_memory_default()
        .unwrap_or_else(|_| SmartKeyEngine::new_auto(RuleStore::in_memory(Preset::Balanced)));
    (eng, true, None)
}

pub(crate) fn decode_utf16_window_clean(units: &[u16]) -> String {
    let mut start = 0;
    let mut end = units.len();
    if start < end && (0xDC00..=0xDFFF).contains(&units[start]) {
        start += 1;
    }
    if end > start && (0xD800..=0xDBFF).contains(&units[end - 1]) {
        end -= 1;
    }
    String::from_utf16_lossy(&units[start..end])
}

fn read_utf16_before_caret(ec: u32, range: &ITfRange, max_units: usize) -> Option<Vec<u16>> {
    let clone = unsafe { range.Clone().ok()? };
    unsafe { clone.Collapse(ec, TF_ANCHOR_END).ok()? };
    let mut shifted: i32 = 0;
    let halt = TF_HALTCOND::default();
    unsafe {
        clone
            .ShiftStart(ec, -(max_units as i32), &mut shifted, &halt)
            .ok()?;
    }
    if shifted == 0 {
        return Some(Vec::new());
    }
    let want = (-shifted).clamp(0, max_units as i32) as usize;
    let mut buf = vec![0u16; want + 4];
    let mut got: u32 = 0;
    unsafe {
        clone.GetText(ec, 0, &mut buf, &mut got).ok()?;
    }
    buf.truncate(got as usize);
    Some(buf)
}

fn read_utf16_after_caret(ec: u32, range: &ITfRange, max_units: usize) -> Option<Vec<u16>> {
    let clone = unsafe { range.Clone().ok()? };
    unsafe { clone.Collapse(ec, TF_ANCHOR_END).ok()? };
    let mut shifted: i32 = 0;
    let halt = TF_HALTCOND::default();
    unsafe {
        clone
            .ShiftEnd(ec, max_units as i32, &mut shifted, &halt)
            .ok()?;
    }
    if shifted <= 0 {
        return Some(Vec::new());
    }
    let want = (shifted as usize).min(max_units);
    let mut buf = vec![0u16; want + 4];
    let mut got: u32 = 0;
    unsafe {
        clone.GetText(ec, 0, &mut buf, &mut got).ok()?;
    }
    buf.truncate(got as usize);
    Some(buf)
}

#[implement(ITfEditSession)]
struct ReadInputScopeEditSession {
    context: ITfContext,
    out_scopes: Arc<Mutex<Vec<i32>>>,
}

impl ITfEditSession_Impl for ReadInputScopeEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows_core::Result<()> {
        catch_unwind(AssertUnwindSafe(|| -> windows_core::Result<()> {
            let Ok(prop) = (unsafe { self.context.GetAppProperty(&GUID_PROP_INPUTSCOPE) }) else {
                return Ok(());
            };
            let mut sel = [TF_SELECTION::default()];
            let mut fetched: u32 = 0;
            if unsafe {
                self.context
                    .GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched)
            }
            .is_err()
                || fetched == 0
            {
                return Ok(());
            }
            let range_opt = unsafe { core::mem::ManuallyDrop::take(&mut sel[0].range) };
            let Some(range) = range_opt else {
                return Ok(());
            };
            let Ok(var) = (unsafe { prop.GetValue(ec, &range) }) else {
                return Ok(());
            };

            let mut collected = Vec::new();
            let vt = unsafe { var.Anonymous.Anonymous.vt };
            if vt == VT_I4 {
                let scope_val = unsafe { var.Anonymous.Anonymous.Anonymous.lVal };
                collected.push(scope_val);
            } else if vt == VT_UNKNOWN {
                if let Some(unk) = unsafe { &*var.Anonymous.Anonymous.Anonymous.punkVal } {
                    if let Ok(input_scope) = unk.cast::<ITfInputScope>() {
                        let mut ptr_scopes: *mut windows::Win32::UI::TextServices::InputScope =
                            std::ptr::null_mut();
                        let mut count: u32 = 0;
                        if unsafe { input_scope.GetInputScopes(&mut ptr_scopes, &mut count) }.is_ok()
                            && !ptr_scopes.is_null()
                        {
                            let slice =
                                unsafe { std::slice::from_raw_parts(ptr_scopes, count as usize) };
                            for s in slice {
                                collected.push(s.0);
                            }
                            unsafe { CoTaskMemFree(Some(ptr_scopes as *const core::ffi::c_void)) };
                        }
                    }
                }
            }
            if let Ok(mut guard) = self.out_scopes.lock() {
                *guard = collected;
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(E_FAIL.into()))
    }
}

#[implement(ITfEditSession)]
struct ReplaceEditSession {
    context: ITfContext,
    pending: PendingReplace,
    applied: Arc<AtomicBool>,
}

impl ITfEditSession_Impl for ReplaceEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows_core::Result<()> {
        catch_unwind(AssertUnwindSafe(|| -> windows_core::Result<()> {
            let mut sel = [TF_SELECTION::default()];
            let mut fetched: u32 = 0;
            unsafe {
                self.context
                    .GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched)?;
            }
            if fetched == 0 {
                return Err(E_FAIL.into());
            }
            let range_opt = unsafe { core::mem::ManuallyDrop::take(&mut sel[0].range) };
            let Some(range) = range_opt else {
                return Err(E_FAIL.into());
            };
            let is_empty = unsafe { range.IsEmpty(ec)? };
            if !is_empty.as_bool() {
                return Err(E_FAIL.into());
            }

            let utf16_units = if self.pending.delete_chars > 0 {
                let max_scan = (self.pending.delete_chars as usize)
                    .saturating_mul(2)
                    .saturating_add(8);
                let pre_utf16 = read_utf16_before_caret(ec, &range, max_scan).ok_or(E_FAIL)?;
                let Some(units) = verify_pre_cursor_utf16(
                    &pre_utf16,
                    self.pending.delete_chars,
                    self.pending.expected_suffix.as_deref(),
                ) else {
                    return Err(E_FAIL.into());
                };
                units
            } else {
                0
            };

            if utf16_units > 0 {
                let mut shifted: i32 = 0;
                let halt = TF_HALTCOND::default();
                unsafe {
                    range.ShiftStart(ec, -(utf16_units as i32), &mut shifted, &halt)?;
                }
                if (-shifted) as usize != utf16_units {
                    return Err(E_FAIL.into());
                }
            }

            let insert_w: Vec<u16> = self.pending.insert.encode_utf16().collect();
            unsafe {
                range.SetText(ec, 0, &insert_w)?;
                range.Collapse(ec, TF_ANCHOR_END)?;
                let new_sel = [TF_SELECTION {
                    range: core::mem::ManuallyDrop::new(Some(range)),
                    style: sel[0].style,
                }];
                let res = self.context.SetSelection(ec, &new_sel);
                let _ = core::mem::ManuallyDrop::into_inner(std::ptr::read(&new_sel[0].range));
                res?;
            }
            self.applied.store(true, Ordering::SeqCst);
            Ok(())
        }))
        .unwrap_or_else(|_| Err(E_FAIL.into()))
    }
}

impl SmartKeyTextService {
    fn sync_context_classification(&self, context_opt: Option<&ITfContext>) {
        let tid = self.tid_fast.load(Ordering::SeqCst);
        let tm_opt = self.inner.lock().ok().and_then(|g| g.thread_mgr.clone());

        let (immersive, secure_mode) = tm_opt
            .as_ref()
            .map(is_immersive_or_secure)
            .unwrap_or((false, false));
        let _ = immersive;

        let mut scopes = Vec::new();
        if let Some(ctx) = context_opt {
            if tid != 0 {
                let out_scopes = Arc::new(Mutex::new(Vec::new()));
                let sess: ITfEditSession = ReadInputScopeEditSession {
                    context: ctx.clone(),
                    out_scopes: Arc::clone(&out_scopes),
                }
                .into();
                let mut hr_session = windows::core::HRESULT(0);
                if unsafe { ctx.RequestEditSession(tid, &sess, TF_ES_READ | TF_ES_SYNC) }
                    .map(|hr| hr_session = hr)
                    .is_ok()
                    && hr_session.is_ok()
                {
                    if let Ok(guard) = out_scopes.lock() {
                        scopes = guard.clone();
                    }
                }
            }
        }

        let app_name = foreground_process_basename();
        if let Ok(mut g) = self.inner.lock() {
            g.current_app = app_name.clone();
            if let Some(sess) = g.session.as_mut() {
                sess.set_app(if app_name.is_empty() {
                    None
                } else {
                    Some(app_name.as_str())
                });
            }
            let (profile, reason) = classify_tsf_context(secure_mode, &scopes, || {
                classify_app_direct(g.engine.as_ref(), &app_name)
            });
            g.current_profile = profile;
            if let Some(sess) = g.session.as_mut() {
                sess.set_profile(profile);
            }
            if g.last_logged_profile != Some((profile, reason)) {
                g.last_logged_profile = Some((profile, reason));
                if let Some(eng) = g.engine.as_mut() {
                    eng.store_mut().log_app_bypass(&app_name, profile, reason);
                }
            }
        }
    }

    fn unadvise_edit_sink(&self) {
        let (old_ctx, old_cookie) = if let Ok(mut g) = self.inner.lock() {
            (
                g.edit_sink_context.take(),
                std::mem::take(&mut g.edit_sink_cookie),
            )
        } else {
            return;
        };
        if old_cookie != 0 {
            if let Some(ctx) = old_ctx {
                if let Ok(src) = ctx.cast::<ITfSource>() {
                    let _ = unsafe { src.UnadviseSink(old_cookie) };
                }
            }
        }
    }

    fn reset_for_lang_switch(&self, mark_lang_switch: bool) {
        if let Ok(mut g) = self.inner.lock() {
            let ServiceInner {
                tracker,
                pending_high_surrogate,
                lang_switch_active,
                session,
                engine,
                ..
            } = &mut *g;
            tracker.reset();
            *pending_high_surrogate = None;
            if mark_lang_switch {
                *lang_switch_active = true;
            }
            if let (Some(sess), Some(eng)) = (session.as_mut(), engine.as_mut()) {
                let _ = sess.reset_for_lang_switch(eng);
            }
        }
    }

    fn handle_focus_doc(
        &self,
        impl_this: &SmartKeyTextService_Impl,
        doc_opt: Option<&ITfDocumentMgr>,
    ) {
        self.unadvise_edit_sink();
        let top_ctx = doc_opt.and_then(|d| unsafe { d.GetTop().ok() });
        if let Ok(mut g) = self.inner.lock() {
            let ServiceInner {
                tracker,
                pending_high_surrogate,
                ctx_counter,
                session,
                engine,
                ..
            } = &mut *g;
            tracker.reset();
            *pending_high_surrogate = None;
            *ctx_counter = ctx_counter.saturating_add(1);
            if let (Some(sess), Some(eng)) = (session.as_mut(), engine.as_mut()) {
                let _ = sess.reset(eng);
            }
        }

        if let Some(ctx) = top_ctx.as_ref() {
            if let Ok(src) = ctx.cast::<ITfSource>() {
                let sink: ITfTextEditSink = impl_this.to_interface();
                if let Ok(cookie) = unsafe { src.AdviseSink(&ITfTextEditSink::IID, &sink) } {
                    if let Ok(mut g) = self.inner.lock() {
                        g.edit_sink_cookie = cookie;
                        g.edit_sink_context = Some(ctx.clone());
                    }
                }
            }
        }

        self.sync_context_classification(top_ctx.as_ref());
    }

    fn decode_wparam_lparam(
        g: &mut ServiceInner,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> KeyEventInput {
        let vkey = (wparam.0 & 0xFFFF) as u16;
        let scan_word = ((lparam.0 >> 16) & 0xFFFF) as u16;
        let scan_code = scan_word & 0xFF;
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
        let win = unsafe {
            (GetKeyState(VK_LWIN as i32) as u16 & 0x8000) != 0
                || (GetKeyState(VK_RWIN as i32) as u16 & 0x8000) != 0
        };
        let extra = unsafe { GetMessageExtraInfo().0 };
        let is_injected = extra != 0 || vkey == VK_PACKET;

        let unicode_char = if vkey == VK_PACKET {
            let unit = scan_word;
            if (0xD800..=0xDBFF).contains(&unit) {
                g.pending_high_surrogate = Some(unit);
                None
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                g.pending_high_surrogate.take().and_then(|hi| {
                    let combined = 0x10000 + (((hi as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                    char::from_u32(combined)
                })
            } else {
                g.pending_high_surrogate = None;
                char::from_u32(unit as u32)
            }
        } else {
            g.pending_high_surrogate = None;
            let mut ks = [0u8; 256];
            if unsafe { GetKeyboardState(&mut ks) }.is_ok() {
                let mut utf16 = [0u16; 8];
                let hkl = unsafe { GetKeyboardLayout(0) };
                // Flag 0x4 (Win10 1607+) avoids mutating dead-key state during OnTestKeyDown.
                let rc = unsafe {
                    ToUnicodeEx(
                        vkey as u32,
                        scan_code as u32,
                        &ks,
                        &mut utf16,
                        0x4,
                        Some(hkl),
                    )
                };
                if rc == 1 {
                    char::from_u32(utf16[0] as u32)
                } else if rc == 2 {
                    char::decode_utf16(utf16[..2].iter().copied())
                        .next()
                        .and_then(Result::ok)
                } else {
                    None
                }
            } else {
                None
            }
        };

        KeyEventInput {
            vkey,
            scan_code,
            unicode_char,
            ctrl,
            alt,
            shift,
            win,
            is_injected,
            now_ms: g.start.elapsed().as_millis() as u64,
        }
    }
}

impl ITfTextInputProcessor_Impl for SmartKeyTextService_Impl {
    fn Activate(&self, ptim: Ref<'_, ITfThreadMgr>, tid: u32) -> windows_core::Result<()> {
        self.ActivateEx(ptim, tid, 0)
    }

    fn Deactivate(&self) -> windows_core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            self.unadvise_edit_sink();
            let (tm_opt, tm_cookie, lang_cookie, active_lang_cookie, tid, key_advised) =
                if let Ok(mut g) = self.inner.lock() {
                    let ServiceInner {
                        tracker,
                        pending_high_surrogate,
                        lang_switch_active,
                        thread_mgr,
                        thread_mgr_cookie,
                        lang_profile_cookie,
                        active_lang_profile_cookie,
                        tid,
                        key_sink_advised,
                        session,
                        engine,
                        ..
                    } = &mut *g;
                    *pending_high_surrogate = None;
                    *lang_switch_active = false;
                    let tm = thread_mgr.take();
                    let tc = std::mem::take(thread_mgr_cookie);
                    let lc = std::mem::take(lang_profile_cookie);
                    let alc = std::mem::take(active_lang_profile_cookie);
                    let tid = std::mem::take(tid);
                    let ka = std::mem::take(key_sink_advised);
                    deactivate_and_release_session(tracker, session, engine);
                    (tm, tc, lc, alc, tid, ka)
                } else {
                    return;
                };
            if let Ok(mut tr) = self.trace.lock() {
                *tr = None;
            }
            self.tid_fast.store(0, Ordering::SeqCst);
            if let Some(tm) = tm_opt {
                if key_advised {
                    if let Ok(km) = tm.cast::<ITfKeystrokeMgr>() {
                        let _ = unsafe { km.UnadviseKeyEventSink(tid) };
                    }
                }
                if let Ok(src) = tm.cast::<ITfSource>() {
                    if tm_cookie != 0 {
                        let _ = unsafe { src.UnadviseSink(tm_cookie) };
                    }
                    if lang_cookie != 0 {
                        let _ = unsafe { src.UnadviseSink(lang_cookie) };
                    }
                    if active_lang_cookie != 0 {
                        let _ = unsafe { src.UnadviseSink(active_lang_cookie) };
                    }
                }
            }
        }));
        Ok(())
    }
}

impl ITfTextInputProcessorEx_Impl for SmartKeyTextService_Impl {
    fn ActivateEx(
        &self,
        ptim: Ref<'_, ITfThreadMgr>,
        tid: u32,
        _dwflags: u32,
    ) -> windows_core::Result<()> {
        catch_unwind(AssertUnwindSafe(|| -> windows_core::Result<()> {
            let tm = ptim.ok()?.clone();
            let (immersive, secure) = is_immersive_or_secure(&tm);
            if secure {
                if let Ok(mut g) = self.inner.lock() {
                    g.thread_mgr = Some(tm);
                    g.tid = tid;
                    g.current_profile = AppProfile::Bypass;
                    g.readonly_mode = true;
                }
                self.tid_fast.store(tid, Ordering::SeqCst);
                return Ok(());
            }
            let (eng, readonly_mode, log_dir_opt) = init_engine_for_process(immersive);
            let mut sess = SmartKeySession::new();
            sess.set_lang(LangId::en());

            if let Ok(mut g) = self.inner.lock() {
                g.thread_mgr = Some(tm.clone());
                g.tid = tid;
                g.engine = Some(eng);
                g.session = Some(sess);
                g.readonly_mode = readonly_mode;
                g.lang_switch_active = false;
            }
            if let Ok(mut tr) = self.trace.lock() {
                *tr = log_dir_opt.map(FlightRecorder::new);
            }
            self.tid_fast.store(tid, Ordering::SeqCst);

            if let Ok(src) = tm.cast::<ITfSource>() {
                let sink: ITfThreadMgrEventSink = self.to_interface();
                if let Ok(cookie) = unsafe { src.AdviseSink(&ITfThreadMgrEventSink::IID, &sink) } {
                    if let Ok(mut g) = self.inner.lock() {
                        g.thread_mgr_cookie = cookie;
                    }
                }
                let lang_sink: ITfLanguageProfileNotifySink = self.to_interface();
                if let Ok(cookie) =
                    unsafe { src.AdviseSink(&ITfLanguageProfileNotifySink::IID, &lang_sink) }
                {
                    if let Ok(mut g) = self.inner.lock() {
                        g.lang_profile_cookie = cookie;
                    }
                }
                let active_sink: ITfActiveLanguageProfileNotifySink = self.to_interface();
                if let Ok(cookie) = unsafe {
                    src.AdviseSink(&ITfActiveLanguageProfileNotifySink::IID, &active_sink)
                } {
                    if let Ok(mut g) = self.inner.lock() {
                        g.active_lang_profile_cookie = cookie;
                    }
                }
            }

            if let Ok(km) = tm.cast::<ITfKeystrokeMgr>() {
                let key_sink: ITfKeyEventSink = self.to_interface();
                if unsafe { km.AdviseKeyEventSink(tid, &key_sink, true) }.is_ok() {
                    if let Ok(mut g) = self.inner.lock() {
                        g.key_sink_advised = true;
                    }
                }
            }

            let focus_doc = unsafe { tm.GetFocus().ok() };
            self.handle_focus_doc(self, focus_doc.as_ref());
            Ok(())
        }))
        .unwrap_or_else(|_| Err(E_FAIL.into()))
    }
}

impl ITfThreadMgrEventSink_Impl for SmartKeyTextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _pdim: Ref<'_, ITfDocumentMgr>) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnSetFocus(
        &self,
        pdimfocus: Ref<'_, ITfDocumentMgr>,
        _pdimprevfocus: Ref<'_, ITfDocumentMgr>,
    ) -> windows_core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            self.handle_focus_doc(self, pdimfocus.as_ref());
        }));
        Ok(())
    }

    fn OnPushContext(&self, _pic: Ref<'_, ITfContext>) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnPopContext(&self, _pic: Ref<'_, ITfContext>) -> windows_core::Result<()> {
        Ok(())
    }
}

impl ITfTextEditSink_Impl for SmartKeyTextService_Impl {
    fn OnEndEdit(
        &self,
        pic: Ref<'_, ITfContext>,
        ecreadonly: u32,
        _peditrecord: Ref<'_, ITfEditRecord>,
    ) -> windows_core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if self.self_committing.load(Ordering::SeqCst) {
                return;
            }
            let Ok(ctx) = pic.ok() else {
                return;
            };
            let mut sel = [TF_SELECTION::default()];
            let mut fetched: u32 = 0;
            if unsafe {
                ctx.GetSelection(ecreadonly, TF_DEFAULT_SELECTION, &mut sel, &mut fetched)
            }
            .is_err()
                || fetched == 0
            {
                return;
            }
            let range_opt = unsafe { core::mem::ManuallyDrop::take(&mut sel[0].range) };
            let Some(range) = range_opt else {
                return;
            };
            let pre_u16 = read_utf16_before_caret(ecreadonly, &range, 64).unwrap_or_default();
            let post_u16 = read_utf16_after_caret(ecreadonly, &range, 64).unwrap_or_default();
            let pre_str = decode_utf16_window_clean(&pre_u16);
            let post_str = decode_utf16_window_clean(&post_u16);
            let cursor_chars = pre_str.chars().count();
            let combined = format!("{pre_str}{post_str}");

            if let Ok(mut g) = self.inner.lock() {
                let ServiceInner {
                    session,
                    engine,
                    current_profile,
                    start,
                    ..
                } = &mut *g;
                if *current_profile != AppProfile::Bypass {
                    if let (Some(sess), Some(eng)) = (session.as_mut(), engine.as_mut()) {
                        let now_ms = start.elapsed().as_millis() as u64;
                        sess.reconcile_surrounding(eng, &combined, cursor_chars, now_ms);
                    }
                }
            }
        }));
        Ok(())
    }
}

impl ITfKeyEventSink_Impl for SmartKeyTextService_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> windows_core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if !fforeground.as_bool() {
                if let Ok(mut g) = self.inner.lock() {
                    let ServiceInner {
                        tracker,
                        pending_high_surrogate,
                        lang_switch_active,
                        session,
                        engine,
                        start,
                        ..
                    } = &mut *g;
                    *pending_high_surrogate = None;
                    if let (Some(sess), Some(eng)) = (session.as_mut(), engine.as_mut()) {
                        let now_ms = start.elapsed().as_millis() as u64;
                        handle_focus_loss_and_flush(tracker, sess, eng, *lang_switch_active, now_ms);
                    } else {
                        tracker.reset();
                        if let Some(eng) = engine.as_mut() {
                            let _ = eng.flush_now();
                        }
                    }
                }
            } else {
                let doc = self
                    .inner
                    .lock()
                    .ok()
                    .and_then(|mut g| {
                        g.lang_switch_active = false;
                        g.thread_mgr.clone()
                    })
                    .and_then(|tm| unsafe { tm.GetFocus().ok() });
                let top = doc.and_then(|d| unsafe { d.GetTop().ok() });
                self.sync_context_classification(top.as_ref());
            }
        }));
        Ok(())
    }

    fn OnTestKeyDown(
        &self,
        _pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        let eaten = catch_unwind(AssertUnwindSafe(|| -> bool {
            let (result, trace_ev) = {
                let Ok(mut g) = self.inner.lock() else {
                    return false;
                };
                g.lang_switch_active = false;
                if g.current_profile == AppProfile::Bypass
                    || !g
                        .engine
                        .as_ref()
                        .is_some_and(|e| e.store().compiled().enabled)
                    || g.session.is_none()
                {
                    return false;
                }
                let ev = SmartKeyTextService::decode_wparam_lparam(&mut g, wparam, lparam);
                let ServiceInner {
                    tracker,
                    session,
                    engine,
                    ctx_counter,
                    current_app,
                    ..
                } = &mut *g;
                let (Some(sess), Some(eng)) = (session.as_mut(), engine.as_mut()) else {
                    return false;
                };
                let mut bridge = CoreSessionBridge {
                    session: sess,
                    engine: eng,
                };
                let res = tracker.on_test_key_down(&mut bridge, ev);
                let trace_ev = if bridge.engine.store().compiled().trace_log {
                    let snap = bridge.snapshot();
                    let s0 = format_snapshot_compact(
                        &snap.mode,
                        &snap.buf,
                        &snap.aux,
                        &snap.prev,
                        snap.trailing_count,
                    );
                    Some(OwnedTraceEvent {
                        ctx_id: *ctx_counter,
                        app: current_app.clone(),
                        ev: "test_key",
                        out: if res { "eat" } else { "pass" },
                        code: Some(ev.vkey as u32),
                        ch: ev.unicode_char.map(|c| c.to_string()),
                        del: None,
                        txt: None,
                        s0,
                    })
                } else {
                    None
                };
                (res, trace_ev)
            };

            if let Some(ev) = trace_ev {
                self.record_trace_unlocked(ev);
            }
            result
        }))
        .unwrap_or(false);
        Ok(BOOL::from(eaten))
    }

    fn OnTestKeyUp(
        &self,
        _pic: Ref<'_, ITfContext>,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn OnKeyDown(
        &self,
        pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        let eaten = catch_unwind(AssertUnwindSafe(|| -> bool {
            let Ok(ctx) = pic.ok() else {
                return false;
            };
            let ctx = ctx.clone();

            let pending_opt = {
                let Ok(mut g) = self.inner.lock() else {
                    return false;
                };
                g.lang_switch_active = false;
                if g.current_profile == AppProfile::Bypass
                    || !g
                        .engine
                        .as_ref()
                        .is_some_and(|e| e.store().compiled().enabled)
                    || g.session.is_none()
                {
                    return false;
                }
                let ev = SmartKeyTextService::decode_wparam_lparam(&mut g, wparam, lparam);
                let ServiceInner {
                    tracker,
                    session,
                    engine,
                    ..
                } = &mut *g;
                let (Some(sess), Some(eng)) = (session.as_mut(), engine.as_mut()) else {
                    return false;
                };
                let mut bridge = CoreSessionBridge {
                    session: sess,
                    engine: eng,
                };
                tracker.on_key_down(&mut bridge, ev)
            };

            let Some(pending) = pending_opt else {
                return false;
            };

            let tid = self.tid_fast.load(Ordering::SeqCst);
            if tid == 0 {
                return false;
            }

            let applied = Arc::new(AtomicBool::new(false));
            let session_obj: ITfEditSession = ReplaceEditSession {
                context: ctx.clone(),
                pending: pending.clone(),
                applied: Arc::clone(&applied),
            }
            .into();

            let req_ok = {
                let _self_commit = ScopedSelfCommit::enter(&self.self_committing);
                unsafe { ctx.RequestEditSession(tid, &session_obj, TF_ES_SYNC | TF_ES_READWRITE) }
            };

            let did_apply = req_ok.map(|hr| hr.is_ok()).unwrap_or(false)
                && applied.load(Ordering::SeqCst);

            if !did_apply {
                let trace_ev = if let Ok(mut g) = self.inner.lock() {
                    let ServiceInner {
                        tracker,
                        session,
                        engine,
                        start,
                        ctx_counter,
                        current_app,
                        ..
                    } = &mut *g;
                    tracker.reset();
                    if let (Some(sess), Some(eng)) = (session.as_mut(), engine.as_mut()) {
                        let now_ms = start.elapsed().as_millis() as u64;
                        let _ = sess.process_key(eng, KeyInput::NavOrClick, now_ms);
                    }
                    if engine
                        .as_ref()
                        .is_some_and(|e| e.store().compiled().trace_log)
                    {
                        Some(OwnedTraceEvent {
                            ctx_id: *ctx_counter,
                            app: current_app.clone(),
                            ev: "replace",
                            out: "aborted",
                            code: Some(pending.vkey as u32),
                            ch: None,
                            del: Some(pending.delete_chars),
                            txt: Some(pending.insert.clone()),
                            s0: "aborted".to_string(),
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(ev) = trace_ev {
                    self.record_trace_unlocked(ev);
                }
                return false;
            }

            let trace_ev = if let Ok(g) = self.inner.lock() {
                if g.engine
                    .as_ref()
                    .is_some_and(|e| e.store().compiled().trace_log)
                {
                    Some(OwnedTraceEvent {
                        ctx_id: g.ctx_counter,
                        app: g.current_app.clone(),
                        ev: "replace",
                        out: "set_text",
                        code: Some(pending.vkey as u32),
                        ch: None,
                        del: Some(pending.delete_chars),
                        txt: Some(pending.insert),
                        s0: "replaced".to_string(),
                    })
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(ev) = trace_ev {
                self.record_trace_unlocked(ev);
            }
            true
        }))
        .unwrap_or(false);

        Ok(BOOL::from(eaten))
    }

    fn OnKeyUp(
        &self,
        _pic: Ref<'_, ITfContext>,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> windows_core::Result<BOOL> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let vkey = (wparam.0 & 0xFFFF) as u16;
            let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
            let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
            let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
            let win = unsafe {
                (GetKeyState(VK_LWIN as i32) as u16 & 0x8000) != 0
                    || (GetKeyState(VK_RWIN as i32) as u16 & 0x8000) != 0
            };
            if let Ok(mut g) = self.inner.lock() {
                g.tracker.on_key_up(vkey, ctrl, shift, alt, win);
            }
        }));
        Ok(BOOL(0))
    }

    fn OnPreservedKey(
        &self,
        _pic: Ref<'_, ITfContext>,
        _rguid: *const GUID,
    ) -> windows_core::Result<BOOL> {
        Ok(BOOL(0))
    }
}

impl ITfLanguageProfileNotifySink_Impl for SmartKeyTextService_Impl {
    fn OnLanguageChange(&self, _langid: u16) -> windows_core::Result<BOOL> {
        let accept = catch_unwind(AssertUnwindSafe(|| -> BOOL {
            if let Ok(mut g) = self.inner.lock() {
                g.lang_switch_active = true;
            }
            BOOL(1)
        }))
        .unwrap_or(BOOL(1));
        Ok(accept)
    }

    fn OnLanguageChanged(&self) -> windows_core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            self.reset_for_lang_switch(true);
        }));
        Ok(())
    }
}

impl ITfActiveLanguageProfileNotifySink_Impl for SmartKeyTextService_Impl {
    fn OnActivated(
        &self,
        clsid: *const GUID,
        guidprofile: *const GUID,
        factivated: BOOL,
    ) -> windows_core::Result<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let is_self = !clsid.is_null()
                && !guidprofile.is_null()
                && unsafe {
                    *clsid == CLSID_SMARTKEY_TEXT_SERVICE
                        && *guidprofile == GUID_SMARTKEY_PROFILE_EN_US
                };
            if !factivated.as_bool() || !is_self {
                self.reset_for_lang_switch(true);
            }
        }));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartkey_core::{SessionAction, UserRuleView};
    use windows::Win32::UI::TextServices::{ITfTextInputProcessor, ITfTextInputProcessorEx};

    #[test]
    fn com_interfaces_expose_lang_profile_sinks_and_preserve_undo_on_switch() {
        let svc_inner = SmartKeyTextService::new();
        let mut eng = SmartKeyEngine::in_memory_default().expect("in-memory engine");
        let mut sess = SmartKeySession::new();
        sess.set_lang(LangId::en());
        sess.set_profile(AppProfile::Prose);

        let mut last_replace = false;
        for (idx, ch) in ['t', 'e', 'h', ' '].into_iter().enumerate() {
            let out = sess.process_key(&mut eng, KeyInput::Char(ch), 100 + idx as u64 * 10);
            last_replace = matches!(out.action, SessionAction::Replace { .. });
        }
        assert!(last_replace);
        let _ = sess.process_key(&mut eng, KeyInput::BackSpace, 180);
        let undo = sess.process_key(&mut eng, KeyInput::BackSpace, 200);
        assert!(matches!(undo.action, SessionAction::Replace { .. }));

        let sid = sess.session_id();
        {
            let mut g = svc_inner.inner.lock().unwrap();
            g.engine = Some(eng);
            g.session = Some(sess);
        }

        let com_obj: windows_core::ComObject<SmartKeyTextService> = svc_inner.into();
        let lang_sink: ITfLanguageProfileNotifySink = com_obj.to_interface();
        let active_sink: ITfActiveLanguageProfileNotifySink = com_obj.to_interface();
        let key_sink: ITfKeyEventSink = com_obj.to_interface();
        let tip: ITfTextInputProcessor = com_obj.to_interface();
        let _tip_ex: ITfTextInputProcessorEx = com_obj.to_interface();

        assert!(unsafe { lang_sink.OnLanguageChange(0x042A) }
            .unwrap()
            .as_bool());
        unsafe { active_sink.OnActivated(&GUID::zeroed(), &GUID::zeroed(), false) }.unwrap();
        unsafe { lang_sink.OnLanguageChanged() }.unwrap();
        unsafe { key_sink.OnSetFocus(false) }.unwrap();

        {
            let g = com_obj.inner.lock().unwrap();
            assert_eq!(g.session.as_ref().unwrap().debug_snapshot().mode, "Idle");
            let view = g.engine.as_ref().unwrap().store().view_for_session("en", sid);
            assert!(!view.is_pair_blocked("teh", "the"));
        }

        unsafe { tip.Deactivate() }.unwrap();
    }

    #[test]
    fn decode_utf16_window_clean_skips_orphaned_surrogates() {
        let emoji: Vec<u16> = "a😀b".encode_utf16().collect();
        assert_eq!(decode_utf16_window_clean(&emoji), "a😀b");
        assert_eq!(decode_utf16_window_clean(&[0xDE00, b'h' as u16, b'i' as u16]), "hi");
        assert_eq!(decode_utf16_window_clean(&[b'h' as u16, b'i' as u16, 0xD83D]), "hi");
        assert_eq!(decode_utf16_window_clean(&[0xDE00, b'x' as u16, 0xD83D]), "x");
        assert_eq!(decode_utf16_window_clean(&[0xDE00]), "");
        assert_eq!(decode_utf16_window_clean(&[0xD83D]), "");
    }
}
