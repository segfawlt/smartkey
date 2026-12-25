#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, CStr, CString, OsStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};

use smartkey_adapter_kit::{
    classify_field_and_app, ensure_private_dir, step_turn, AdapterTurn, FieldHintFlags,
    FlightRecorder, HostCapabilities, SmartKeyPaths,
};
use smartkey_core::{
    Aggressiveness, AppProfile, Dialect, EventLogLevel, FlushPolicy, KeyInput, LangId, LearnEvent,
    LearningMode, LexiconRegistry, PackLexicon, PassiveLearningScope, Preset, RuleStore,
    SessionAction, SmartKeyEngine, SmartKeySession, UndoMode, UserRuleView, SETTINGS_SCHEMA,
};
#[cfg(feature = "lang-vi")]
use smartkey_core::{LotusOptions, W2uMode};

pub const SMARTKEY_PRESET_BALANCED: u8 = 0;
pub const SMARTKEY_PRESET_CHAT_CASUAL: u8 = 1;
pub const SMARTKEY_PRESET_DEVELOPER_STRICT: u8 = 2;

pub const SMARTKEY_PROFILE_BYPASS: u8 = 0;
pub const SMARTKEY_PROFILE_BROWSER: u8 = 1;
pub const SMARTKEY_PROFILE_CHAT: u8 = 2;
pub const SMARTKEY_PROFILE_PROSE: u8 = 3;
pub const SMARTKEY_PROFILE_NONE: u8 = 255;

pub const SMARTKEY_KEY_CHAR: u8 = 0;
pub const SMARTKEY_KEY_BACKSPACE: u8 = 1;
pub const SMARTKEY_KEY_CTRL_BACKSPACE: u8 = 2;
pub const SMARTKEY_KEY_ENTER: u8 = 3;
pub const SMARTKEY_KEY_TAB: u8 = 4;
pub const SMARTKEY_KEY_NAV_OR_CLICK: u8 = 5;
pub const SMARTKEY_KEY_FOCUS_LOST: u8 = 6;

pub const SMARTKEY_ACTION_PASS_THROUGH: u8 = 0;
pub const SMARTKEY_ACTION_REPLACE: u8 = 1;

pub const SMARTKEY_DIALECT_MIXED: u8 = 0;
pub const SMARTKEY_DIALECT_EN_US: u8 = 1;
pub const SMARTKEY_DIALECT_EN_GB: u8 = 2;

pub const SMARTKEY_AGGRESSIVENESS_CONSERVATIVE: u8 = 0;
pub const SMARTKEY_AGGRESSIVENESS_BALANCED: u8 = 1;
pub const SMARTKEY_AGGRESSIVENESS_AGGRESSIVE: u8 = 2;

pub const SMARTKEY_UNDO_STEP: u8 = 0;
pub const SMARTKEY_UNDO_IMMEDIATE: u8 = 1;
pub const SMARTKEY_UNDO_OFF: u8 = 2;

pub const SMARTKEY_UNKNOWN_APP_DEFAULT: u8 = 0;
pub const SMARTKEY_UNKNOWN_APP_BYPASS: u8 = 1;
pub const SMARTKEY_UNKNOWN_APP_BROWSER: u8 = 2;
pub const SMARTKEY_UNKNOWN_APP_CHAT: u8 = 3;
pub const SMARTKEY_UNKNOWN_APP_PROSE: u8 = 4;

pub const SMARTKEY_LOG_LEVEL_INTERESTING: u8 = 0;
pub const SMARTKEY_LOG_LEVEL_ALL: u8 = 1;

pub const SMARTKEY_LEARNING_FULL: u8 = 0;
pub const SMARTKEY_LEARNING_FIXES_ONLY: u8 = 1;
pub const SMARTKEY_LEARNING_OFF: u8 = 2;

pub const SMARTKEY_PASSIVE_SCOPE_EVERYWHERE: u8 = 0;
pub const SMARTKEY_PASSIVE_SCOPE_SKIP_BROWSERS: u8 = 1;
pub const SMARTKEY_PASSIVE_SCOPE_PROSE_ONLY: u8 = 2;

pub const SMARTKEY_W2U_DISABLED: u8 = 0;
pub const SMARTKEY_W2U_NON_START: u8 = 1;
pub const SMARTKEY_W2U_EVERYWHERE: u8 = 2;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmartKeySettings {
    pub enabled: bool,
    pub aggressiveness: u8,
    pub dialect: u8,
    pub enable_missed_space_split: bool,
    pub enable_contractions: bool,
    pub fix_shift_slips: bool,
    pub fix_proper_nouns: bool,
    pub expand_shorthand: bool,
    pub auto_capitalize_i: bool,
    pub auto_capitalize_sentence: bool,
    pub undo_mode: u8,
    pub undo_window_ms: u32,
    pub vi_lotus: bool,
    pub unknown_app_policy: u8,
    pub event_log: bool,
    pub log_level: u8,
    pub keep_days: u32,
    pub near_miss_band_pct: u8,
    pub trace_log: bool,
    pub annotate_rules: bool,
    pub learning_mode: u8,
    pub unknown_words_scope: u8,
    pub fix_threshold: u8,
    pub unknown_threshold: u8,
    pub block_threshold: u8,
    pub staged_ttl_days: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SmartKeyAction {
    pub kind: u8,
    pub delete_chars: u32,
    pub insert_utf8: *const c_char,
    pub insert_byte_len: u32,
}

impl Default for SmartKeyAction {
    fn default() -> Self {
        Self {
            kind: SMARTKEY_ACTION_PASS_THROUGH,
            delete_chars: 0,
            insert_utf8: ptr::null(),
            insert_byte_len: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SmartKeySessionSnapshot {
    pub mode_utf8: *const c_char,
    pub buf_utf8: *const c_char,
    pub buf_byte_len: u32,
    pub aux_utf8: *const c_char,
    pub aux_byte_len: u32,
    pub prev_utf8: *const c_char,
    pub prev_byte_len: u32,
    pub trailing_count: u32,
    pub lotus_composing: bool,
}

impl Default for SmartKeySessionSnapshot {
    fn default() -> Self {
        Self {
            mode_utf8: c"Idle".as_ptr(),
            buf_utf8: c"".as_ptr(),
            buf_byte_len: 0,
            aux_utf8: c"".as_ptr(),
            aux_byte_len: 0,
            prev_utf8: c"".as_ptr(),
            prev_byte_len: 0,
            trailing_count: 0,
            lotus_composing: true,
        }
    }
}

/// Single-threaded engine handle owned by the C/C++ host event loop.
/// Not `Send` or `Sync` (enforced via `_not_send_sync`); poisoned if an internal panic is caught.
pub struct SmartKeyEngineHandle {
    inner: SmartKeyEngine,
    poisoned: AtomicBool,
    _not_send_sync: std::marker::PhantomData<*mut ()>,
}

/// Single-threaded per-context session handle owned by the C/C++ host event loop.
pub struct SmartKeySessionHandle {
    inner: SmartKeySession,
    /// NUL-terminated scratch buffer keeping `SmartKeyAction::insert_utf8` valid with zero leaks.
    scratch_insert: Vec<u8>,
    /// NUL-terminated candidate strings keeping `smartkey_session_suggest_candidates` pointers valid.
    scratch_candidates: Vec<CString>,
    poisoned: AtomicBool,
    _not_send_sync: std::marker::PhantomData<*mut ()>,
}

fn decode_preset(preset: u8) -> Preset {
    match preset {
        SMARTKEY_PRESET_CHAT_CASUAL => Preset::ChatCasual,
        SMARTKEY_PRESET_DEVELOPER_STRICT => Preset::DeveloperStrict,
        _ => Preset::Balanced,
    }
}

fn decode_profile(profile: u8) -> AppProfile {
    match profile {
        SMARTKEY_PROFILE_BYPASS => AppProfile::Bypass,
        SMARTKEY_PROFILE_BROWSER => AppProfile::Browser,
        SMARTKEY_PROFILE_CHAT => AppProfile::Chat,
        SMARTKEY_PROFILE_PROSE => AppProfile::Prose,
        _ => AppProfile::Bypass,
    }
}

fn encode_profile(profile: AppProfile) -> u8 {
    match profile {
        AppProfile::Bypass => SMARTKEY_PROFILE_BYPASS,
        AppProfile::Browser => SMARTKEY_PROFILE_BROWSER,
        AppProfile::Chat => SMARTKEY_PROFILE_CHAT,
        AppProfile::Prose => SMARTKEY_PROFILE_PROSE,
    }
}

unsafe fn opt_cstr<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().filter(|s| !s.is_empty())
}

/// Distinguishes an intentional `NULL` pointer (`Ok(None)` -> in-memory store) from a non-NULL
/// empty/whitespace or non-UTF-8 path (`Err(())` -> fail `smartkey_engine_new` instead of silently
/// dropping persistence).
unsafe fn parse_optional_path<'a>(ptr: *const c_char) -> Result<Option<&'a str>, ()> {
    if ptr.is_null() {
        return Ok(None);
    }
    let s = CStr::from_ptr(ptr).to_str().map_err(|_| ())?;
    if s.trim().is_empty() {
        return Err(());
    }
    Ok(Some(s))
}

unsafe fn with_engine_ref<R>(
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

unsafe fn with_engine_mut<R>(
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

unsafe fn with_session_ref<R>(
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

unsafe fn with_session_mut<R>(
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

unsafe fn with_session_and_engine_mut<R>(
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

unsafe fn with_session_handle_and_engine_ref<R>(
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

fn build_store(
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

fn build_store_readonly(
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

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_new(
    rules_path_utf8: *const c_char,
    state_path_utf8: *const c_char,
    preset: u8,
) -> *mut SmartKeyEngineHandle {
    catch_unwind(|| {
        let Ok(store) = build_store(rules_path_utf8, state_path_utf8, preset) else {
            return ptr::null_mut();
        };

        Box::into_raw(Box::new(SmartKeyEngineHandle {
            inner: SmartKeyEngine::new_auto(store),
            poisoned: AtomicBool::new(false),
            _not_send_sync: std::marker::PhantomData,
        }))
    })
    .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_new_readonly(
    rules_path_utf8: *const c_char,
    state_path_utf8: *const c_char,
    preset: u8,
) -> *mut SmartKeyEngineHandle {
    catch_unwind(|| {
        let Ok(store) = build_store_readonly(rules_path_utf8, state_path_utf8, preset) else {
            return ptr::null_mut();
        };

        Box::into_raw(Box::new(SmartKeyEngineHandle {
            inner: SmartKeyEngine::new_auto(store),
            poisoned: AtomicBool::new(false),
            _not_send_sync: std::marker::PhantomData,
        }))
    })
    .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_reload_dicts(engine: *mut SmartKeyEngineHandle) -> bool {
    with_engine_mut(engine, false, |eng| eng.reload_dicts())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_is_enabled(engine: *const SmartKeyEngineHandle) -> bool {
    with_engine_ref(engine, false, |eng| eng.store().compiled().enabled)
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_set_enabled(
    engine: *mut SmartKeyEngineHandle,
    enabled: bool,
) -> bool {
    with_engine_mut(engine, false, |eng| eng.store_mut().set_enabled(enabled).is_ok())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_toggle_enabled(
    engine: *mut SmartKeyEngineHandle,
    out_enabled: *mut bool,
) -> bool {
    with_engine_mut(engine, false, |eng| {
        eng.store_mut().reload_if_modified();
        let target = !eng.store().compiled().enabled;
        match eng.store_mut().set_enabled(target) {
            Ok(()) => {
                if !out_enabled.is_null() {
                    *out_enabled = target;
                }
                true
            }
            Err(_) => {
                if !out_enabled.is_null() {
                    *out_enabled = eng.store().compiled().enabled;
                }
                false
            }
        }
    })
}

fn snapshot_settings(store: &RuleStore) -> SmartKeySettings {
    let c = store.compiled();
    let sc = &c.scorer_config;
    SmartKeySettings {
        enabled: c.enabled,
        aggressiveness: match sc.aggressiveness {
            Aggressiveness::Conservative => SMARTKEY_AGGRESSIVENESS_CONSERVATIVE,
            Aggressiveness::Balanced => SMARTKEY_AGGRESSIVENESS_BALANCED,
            Aggressiveness::Aggressive => SMARTKEY_AGGRESSIVENESS_AGGRESSIVE,
        },
        dialect: match sc.dialect {
            Dialect::Mixed => SMARTKEY_DIALECT_MIXED,
            Dialect::EnUs => SMARTKEY_DIALECT_EN_US,
            Dialect::EnGb => SMARTKEY_DIALECT_EN_GB,
        },
        enable_missed_space_split: sc.enable_missed_space_split,
        enable_contractions: sc.enable_contractions,
        fix_shift_slips: sc.fix_shift_slips,
        fix_proper_nouns: sc.fix_proper_nouns,
        expand_shorthand: sc.expand_shorthand,
        auto_capitalize_i: sc.auto_capitalize_i,
        auto_capitalize_sentence: sc.auto_capitalize_sentence,
        undo_mode: match c.undo_mode {
            UndoMode::Step => SMARTKEY_UNDO_STEP,
            UndoMode::Immediate => SMARTKEY_UNDO_IMMEDIATE,
            UndoMode::Off => SMARTKEY_UNDO_OFF,
        },
        undo_window_ms: c.undo_window_ms.min(u32::MAX as u64) as u32,
        vi_lotus: c.vi_lotus_enabled,
        unknown_app_policy: match c.app_profiles.unknown_app_policy {
            None => SMARTKEY_UNKNOWN_APP_DEFAULT,
            Some(AppProfile::Bypass) => SMARTKEY_UNKNOWN_APP_BYPASS,
            Some(AppProfile::Browser) => SMARTKEY_UNKNOWN_APP_BROWSER,
            Some(AppProfile::Chat) => SMARTKEY_UNKNOWN_APP_CHAT,
            Some(AppProfile::Prose) => SMARTKEY_UNKNOWN_APP_PROSE,
        },
        event_log: c.diagnostics.event_log,
        log_level: match c.diagnostics.log_level {
            EventLogLevel::Interesting => SMARTKEY_LOG_LEVEL_INTERESTING,
            EventLogLevel::All => SMARTKEY_LOG_LEVEL_ALL,
        },
        keep_days: c.diagnostics.keep_days,
        near_miss_band_pct: (c.diagnostics.near_miss_band.clamp(0.0, 1.0) * 100.0).round() as u8,
        trace_log: c.diagnostics.trace_log,
        annotate_rules: c.diagnostics.annotate_rules,
        learning_mode: match c.learning.mode {
            LearningMode::Full => SMARTKEY_LEARNING_FULL,
            LearningMode::FixesOnly => SMARTKEY_LEARNING_FIXES_ONLY,
            LearningMode::Off => SMARTKEY_LEARNING_OFF,
        },
        unknown_words_scope: match c.learning.unknown_words_scope {
            PassiveLearningScope::Everywhere => SMARTKEY_PASSIVE_SCOPE_EVERYWHERE,
            PassiveLearningScope::SkipBrowsers => SMARTKEY_PASSIVE_SCOPE_SKIP_BROWSERS,
            PassiveLearningScope::ProseOnly => SMARTKEY_PASSIVE_SCOPE_PROSE_ONLY,
        },
        fix_threshold: c.learning.fix_threshold.clamp(1, 5) as u8,
        unknown_threshold: c.learning.unknown_threshold.clamp(0, 10) as u8,
        block_threshold: c.learning.block_threshold.clamp(1, 5) as u8,
        staged_ttl_days: c.learning.staged_ttl_days.clamp(0, 365) as u16,
    }
}

fn validate_settings(s: &SmartKeySettings) -> Result<(), ()> {
    if s.aggressiveness > SMARTKEY_AGGRESSIVENESS_AGGRESSIVE
        || s.dialect > SMARTKEY_DIALECT_EN_GB
        || s.undo_mode > SMARTKEY_UNDO_OFF
        || s.unknown_app_policy > SMARTKEY_UNKNOWN_APP_PROSE
        || s.log_level > SMARTKEY_LOG_LEVEL_ALL
        || !(100..=60_000).contains(&s.undo_window_ms)
        || s.keep_days > 3650
        || s.near_miss_band_pct > 100
        || s.learning_mode > SMARTKEY_LEARNING_OFF
        || s.unknown_words_scope > SMARTKEY_PASSIVE_SCOPE_PROSE_ONLY
        || !(1..=5).contains(&s.fix_threshold)
        || s.unknown_threshold > 10
        || !(1..=5).contains(&s.block_threshold)
        || s.staged_ttl_days > 365
    {
        return Err(());
    }
    Ok(())
}

fn canonical_setting_key(key: &'static str) -> &'static str {
    SETTINGS_SCHEMA
        .iter()
        .find(|d| d.canonical == key || d.aliases.contains(&key))
        .map(|d| d.canonical)
        .unwrap_or(key)
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_get_settings(
    engine: *mut SmartKeyEngineHandle,
    out_settings: *mut SmartKeySettings,
) -> bool {
    if out_settings.is_null() {
        return false;
    }
    with_engine_mut(engine, false, |eng| {
        eng.store_mut().reload_if_modified();
        *out_settings = snapshot_settings(eng.store());
        true
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_apply_settings(
    engine: *mut SmartKeyEngineHandle,
    settings: *const SmartKeySettings,
) -> bool {
    if settings.is_null() {
        return false;
    }
    let Ok(next) = catch_unwind(AssertUnwindSafe(|| *settings)) else {
        return false;
    };
    if validate_settings(&next).is_err() {
        return false;
    }

    with_engine_mut(engine, false, |eng| {
        eng.store_mut().reload_if_modified();
        let cur = snapshot_settings(eng.store());
        let mut updates: Vec<(&'static str, String)> = Vec::new();

        let push_kv = |out: &mut Vec<(&'static str, String)>, key: &'static str, val: String| {
            out.push((canonical_setting_key(key), val));
        };
        let push_bool = |out: &mut Vec<(&'static str, String)>, key: &'static str, old: bool, val: bool| {
            if old != val {
                push_kv(out, key, val.to_string());
            }
        };

        push_bool(&mut updates, "settings.enabled", cur.enabled, next.enabled);
        if cur.aggressiveness != next.aggressiveness {
            let v = match next.aggressiveness {
                SMARTKEY_AGGRESSIVENESS_CONSERVATIVE => "conservative",
                SMARTKEY_AGGRESSIVENESS_BALANCED => "balanced",
                SMARTKEY_AGGRESSIVENESS_AGGRESSIVE => "aggressive",
                _ => return false,
            };
            push_kv(&mut updates, "settings.aggressiveness", v.to_string());
        }
        if cur.dialect != next.dialect {
            let v = match next.dialect {
                SMARTKEY_DIALECT_MIXED => "mixed",
                SMARTKEY_DIALECT_EN_US => "en_US",
                SMARTKEY_DIALECT_EN_GB => "en_GB",
                _ => return false,
            };
            push_kv(&mut updates, "settings.dialect", v.to_string());
        }
        push_bool(
            &mut updates,
            "settings.enable_missed_space_split",
            cur.enable_missed_space_split,
            next.enable_missed_space_split,
        );
        push_bool(
            &mut updates,
            "settings.enable_contractions",
            cur.enable_contractions,
            next.enable_contractions,
        );
        push_bool(
            &mut updates,
            "settings.fix_shift_slips",
            cur.fix_shift_slips,
            next.fix_shift_slips,
        );
        push_bool(
            &mut updates,
            "settings.fix_proper_nouns",
            cur.fix_proper_nouns,
            next.fix_proper_nouns,
        );
        push_bool(
            &mut updates,
            "settings.expand_shorthand",
            cur.expand_shorthand,
            next.expand_shorthand,
        );
        push_bool(
            &mut updates,
            "settings.auto_capitalize_i",
            cur.auto_capitalize_i,
            next.auto_capitalize_i,
        );
        push_bool(
            &mut updates,
            "settings.auto_capitalize_sentence",
            cur.auto_capitalize_sentence,
            next.auto_capitalize_sentence,
        );
        if cur.undo_mode != next.undo_mode {
            let v = match next.undo_mode {
                SMARTKEY_UNDO_STEP => "step",
                SMARTKEY_UNDO_IMMEDIATE => "immediate",
                SMARTKEY_UNDO_OFF => "off",
                _ => return false,
            };
            push_kv(&mut updates, "settings.undo_mode", v.to_string());
        }
        if cur.undo_window_ms != next.undo_window_ms {
            push_kv(&mut updates, "settings.undo_window_ms", next.undo_window_ms.to_string());
        }
        push_bool(&mut updates, "plugins.vi_lotus", cur.vi_lotus, next.vi_lotus);
        if cur.unknown_app_policy != next.unknown_app_policy {
            let v = match next.unknown_app_policy {
                SMARTKEY_UNKNOWN_APP_DEFAULT => "default",
                SMARTKEY_UNKNOWN_APP_BYPASS => "bypass",
                SMARTKEY_UNKNOWN_APP_BROWSER => "browser",
                SMARTKEY_UNKNOWN_APP_CHAT => "chat",
                SMARTKEY_UNKNOWN_APP_PROSE => "prose",
                _ => return false,
            };
            push_kv(&mut updates, "app_profiles.unknown_app_policy", v.to_string());
        }
        push_bool(&mut updates, "diagnostics.event_log", cur.event_log, next.event_log);
        if cur.log_level != next.log_level {
            let v = match next.log_level {
                SMARTKEY_LOG_LEVEL_INTERESTING => "interesting",
                SMARTKEY_LOG_LEVEL_ALL => "all",
                _ => return false,
            };
            push_kv(&mut updates, "diagnostics.log_level", v.to_string());
        }
        if cur.keep_days != next.keep_days {
            push_kv(&mut updates, "diagnostics.keep_days", next.keep_days.to_string());
        }
        if cur.near_miss_band_pct != next.near_miss_band_pct {
            push_kv(
                &mut updates,
                "diagnostics.near_miss_band",
                format!("{:.2}", f64::from(next.near_miss_band_pct) / 100.0),
            );
        }
        push_bool(&mut updates, "diagnostics.trace_log", cur.trace_log, next.trace_log);
        push_bool(
            &mut updates,
            "diagnostics.annotate_rules",
            cur.annotate_rules,
            next.annotate_rules,
        );
        if cur.learning_mode != next.learning_mode {
            let v = match next.learning_mode {
                SMARTKEY_LEARNING_FULL => "full",
                SMARTKEY_LEARNING_FIXES_ONLY => "fixes_only",
                SMARTKEY_LEARNING_OFF => "off",
                _ => return false,
            };
            push_kv(&mut updates, "learning.mode", v.to_string());
        }
        if cur.unknown_words_scope != next.unknown_words_scope {
            let v = match next.unknown_words_scope {
                SMARTKEY_PASSIVE_SCOPE_EVERYWHERE => "everywhere",
                SMARTKEY_PASSIVE_SCOPE_SKIP_BROWSERS => "skip_browsers",
                SMARTKEY_PASSIVE_SCOPE_PROSE_ONLY => "prose_only",
                _ => return false,
            };
            push_kv(&mut updates, "learning.unknown_words_scope", v.to_string());
        }
        if cur.fix_threshold != next.fix_threshold {
            push_kv(&mut updates, "learning.fix_threshold", next.fix_threshold.to_string());
        }
        if cur.unknown_threshold != next.unknown_threshold {
            push_kv(
                &mut updates,
                "learning.unknown_threshold",
                next.unknown_threshold.to_string(),
            );
        }
        if cur.block_threshold != next.block_threshold {
            push_kv(&mut updates, "learning.block_threshold", next.block_threshold.to_string());
        }
        if cur.staged_ttl_days != next.staged_ttl_days {
            push_kv(&mut updates, "learning.staged_ttl_days", next.staged_ttl_days.to_string());
        }

        if updates.is_empty() {
            return true;
        }

        let pairs: Vec<(&str, &str)> = updates.iter().map(|(k, v)| (*k, v.as_str())).collect();
        eng.store_mut().set_settings_batch(&pairs).is_ok()
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_new_with_lexicon_bytes(
    skdict_bytes: *const u8,
    skdict_len: usize,
    rules_path_utf8: *const c_char,
    state_path_utf8: *const c_char,
    preset: u8,
) -> *mut SmartKeyEngineHandle {
    catch_unwind(|| {
        let Ok(store) = build_store(rules_path_utf8, state_path_utf8, preset) else {
            return ptr::null_mut();
        };
        let mut registry = LexiconRegistry::new();
        if !skdict_bytes.is_null() && skdict_len > 0 {
            if skdict_len > isize::MAX as usize {
                return ptr::null_mut();
            }
            let bytes = slice::from_raw_parts(skdict_bytes, skdict_len).to_vec();
            let Ok(lex) = PackLexicon::from_owned_bytes(bytes) else {
                return ptr::null_mut();
            };
            registry.insert_pack("en", lex);
        }
        Box::into_raw(Box::new(SmartKeyEngineHandle {
            inner: SmartKeyEngine::from_registry(registry, store),
            poisoned: AtomicBool::new(false),
            _not_send_sync: std::marker::PhantomData,
        }))
    })
    .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_free(engine: *mut SmartKeyEngineHandle) {
    if !engine.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(engine));
        }));
    }
}

#[no_mangle]
pub extern "C" fn smartkey_session_new() -> *mut SmartKeySessionHandle {
    catch_unwind(|| {
        Box::into_raw(Box::new(SmartKeySessionHandle {
            inner: SmartKeySession::new(),
            scratch_insert: vec![0],
            scratch_candidates: Vec::new(),
            poisoned: AtomicBool::new(false),
            _not_send_sync: std::marker::PhantomData,
        }))
    })
    .unwrap_or(ptr::null_mut())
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
pub unsafe extern "C" fn smartkey_session_reset(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        let _ = sess.inner.reset(eng);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_reset_for_lang_switch(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
) {
    with_session_and_engine_mut(session, engine, (), |sess, eng| {
        let _ = sess.inner.reset_for_lang_switch(eng);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_profile(
    session: *mut SmartKeySessionHandle,
    profile: u8,
) {
    with_session_mut(session, (), |sess| {
        sess.set_profile(decode_profile(profile));
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_set_lang(
    session: *mut SmartKeySessionHandle,
    lang_utf8: *const c_char,
) {
    with_session_mut(session, (), |sess| {
        if let Some(lang) = opt_cstr(lang_utf8) {
            sess.set_lang(LangId(lang.to_string()));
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
pub unsafe extern "C" fn smartkey_engine_set_log_dir(
    engine: *mut SmartKeyEngineHandle,
    log_dir_utf8: *const c_char,
) -> bool {
    with_engine_mut(engine, false, |eng| {
        let dir = opt_cstr(log_dir_utf8).map(PathBuf::from);
        eng.store_mut().set_log_dir(dir);
        true
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_log_app_event(
    engine: *mut SmartKeyEngineHandle,
    app_utf8: *const c_char,
    profile: u8,
    reason_utf8: *const c_char,
) {
    with_engine_mut(engine, (), |eng| {
        let app = opt_cstr(app_utf8).unwrap_or("");
        let reason = opt_cstr(reason_utf8).unwrap_or("unknown");
        let prof = decode_profile(profile);
        eng.store_mut().log_app_bypass(app, prof, reason);
    });
}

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
pub unsafe extern "C" fn smartkey_engine_is_trace_enabled(
    engine: *const SmartKeyEngineHandle,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        eng.store().compiled().diagnostics.trace_log
    })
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

fn static_reason_cstr(reason: &str) -> *const c_char {
    match reason {
        "user-app-override" => c"user-app-override".as_ptr(),
        "unknown-app-policy" => c"unknown-app-policy".as_ptr(),
        "program-list" => c"program-list".as_ptr(),
        "browser" => c"browser".as_ptr(),
        "chat" => c"chat".as_ptr(),
        "bypass" => c"bypass".as_ptr(),
        _ => c"prose".as_ptr(),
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
                *out_reason_utf8 = static_reason_cstr(reason);
            }
            encode_profile(prof)
        })
    }))
    .unwrap_or(SMARTKEY_PROFILE_BYPASS)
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
pub unsafe extern "C" fn smartkey_session_set_lotus_composing(
    session: *mut SmartKeySessionHandle,
    composing: bool,
) {
    with_session_mut(session, (), |sess| {
        sess.set_lotus_composing(composing);
    });
}

fn write_replace_action(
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
pub unsafe extern "C" fn smartkey_engine_is_vi_lotus_enabled(
    engine: *const SmartKeyEngineHandle,
) -> bool {
    with_engine_ref(engine, false, |eng| eng.store().compiled().vi_lotus_enabled)
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_is_english_word(
    engine: *const SmartKeyEngineHandle,
    word_utf8: *const c_char,
    out_freq: *mut u8,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        let Some(word) = opt_cstr(word_utf8) else {
            return false;
        };
        let lower = word.to_lowercase();
        if eng.store().is_personal_word(&lower) {
            if !out_freq.is_null() {
                *out_freq = 200;
            }
            return true;
        }
        if let Some(lex) = eng.lexicon() {
            let dialect = eng.store().scorer_config().dialect;
            if let Some(meta) = lex.lookup_word(&lower) {
                if meta.is_valid_for_dialect(dialect) {
                    if !out_freq.is_null() {
                        *out_freq = meta.effective_freq(dialect);
                    }
                    return true;
                }
            }
        }
        false
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_is_vi_dict_word(
    engine: *const SmartKeyEngineHandle,
    word_utf8: *const c_char,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        let Some(word) = opt_cstr(word_utf8) else {
            return false;
        };
        let lower = word.to_lowercase();
        eng.is_vi_dict_word(&lower) || eng.is_vi_slang_word(&lower)
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_is_telex_passthrough(
    engine: *const SmartKeyEngineHandle,
    raw_ascii_utf8: *const c_char,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        let Some(w) = opt_cstr(raw_ascii_utf8) else {
            return false;
        };
        eng.is_telex_passthrough(w)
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
pub unsafe extern "C" fn smartkey_engine_is_pair_blocked(
    engine: *const SmartKeyEngineHandle,
    typed_utf8: *const c_char,
    candidate_utf8: *const c_char,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        let (Some(t), Some(c)) = (opt_cstr(typed_utf8), opt_cstr(candidate_utf8)) else {
            return false;
        };
        eng.store()
            .is_pair_blocked_any_session(&t.to_lowercase(), &c.to_lowercase())
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_is_personal_word(
    engine: *const SmartKeyEngineHandle,
    word_utf8: *const c_char,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        let Some(w) = opt_cstr(word_utf8) else {
            return false;
        };
        eng.store().is_personal_word(&w.to_lowercase())
    })
}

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
pub unsafe extern "C" fn smartkey_engine_new_with_dict_dirs(
    dict_dirs_utf8: *const c_char,
    rules_path_utf8: *const c_char,
    state_path_utf8: *const c_char,
    preset: u8,
) -> *mut SmartKeyEngineHandle {
    catch_unwind(|| {
        let Ok(store) = build_store(rules_path_utf8, state_path_utf8, preset) else {
            return ptr::null_mut();
        };
        let dirs: Vec<PathBuf> = match opt_cstr(dict_dirs_utf8) {
            Some(raw) => std::env::split_paths(OsStr::new(raw))
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            None => Vec::new(),
        };
        let bundled_fallback = cfg!(any(feature = "bundled-en", feature = "bundled-vi"));
        Box::into_raw(Box::new(SmartKeyEngineHandle {
            inner: SmartKeyEngine::new_with_dict_dirs(dirs, store, bundled_fallback),
            poisoned: AtomicBool::new(false),
            _not_send_sync: std::marker::PhantomData,
        }))
    })
    .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_get_data_langs(
    engine: *const SmartKeyEngineHandle,
    out_buf: *mut c_char,
    out_cap: usize,
) -> u32 {
    if !out_buf.is_null() && out_cap > 0 {
        *out_buf = 0;
    }
    with_engine_ref(engine, 0, |eng| {
        let langs = eng.loaded_data_langs();
        let total = langs.len().min(u32::MAX as usize) as u32;
        if !out_buf.is_null() && out_cap > 0 {
            let mut written = 0usize;
            let limit = out_cap - 1;
            for lang in &langs {
                let b = lang.as_bytes();
                let need = if written == 0 { b.len() } else { b.len() + 1 };
                if written + need > limit {
                    break;
                }
                if written > 0 {
                    *out_buf.add(written) = b'\n' as c_char;
                    written += 1;
                }
                ptr::copy_nonoverlapping(b.as_ptr() as *const c_char, out_buf.add(written), b.len());
                written += b.len();
            }
            *out_buf.add(written) = 0;
        }
        total
    })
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

unsafe fn write_optional_utf8_cstr(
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

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_has_vi_pack(engine: *const SmartKeyEngineHandle) -> bool {
    with_engine_ref(engine, false, |eng| eng.has_vi_pack())
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_set_vi_options(
    engine: *mut SmartKeyEngineHandle,
    modern_style: bool,
    free_marking: bool,
    auto_non_vn_restore: bool,
    dd_free_style: bool,
    spell_check_with_dicts: bool,
    w2u_mode: u8,
    bracket_transform: bool,
) {
    #[cfg(feature = "lang-vi")]
    with_engine_mut(engine, (), |eng| {
        let w2u = match w2u_mode {
            SMARTKEY_W2U_DISABLED => W2uMode::Disabled,
            SMARTKEY_W2U_EVERYWHERE => W2uMode::Everywhere,
            _ => W2uMode::NonStart,
        };
        eng.set_runtime_lotus_options(Some(LotusOptions {
            auto_non_vn_restore,
            dd_free_style,
            spell_check_with_dicts,
            modern_style,
            free_marking,
            w2u,
            bracket_transform,
            input_method: eng.store().lotus_options().input_method,
        }));
    });
    #[cfg(not(feature = "lang-vi"))]
    let _ = (
        engine,
        auto_non_vn_restore,
        dd_free_style,
        spell_check_with_dicts,
        modern_style,
        free_marking,
        w2u_mode,
        bracket_transform,
    );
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
pub unsafe extern "C" fn smartkey_session_get_composing_preedit(
    session: *const SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    out_buf: *mut c_char,
    out_cap: usize,
) -> u32 {
    catch_unwind(AssertUnwindSafe(|| {
        if !out_buf.is_null() && out_cap > 0 {
            *out_buf = 0;
        }
        if session.is_null()
            || engine.is_null()
            || (*session).poisoned.load(Ordering::Acquire)
            || (*engine).poisoned.load(Ordering::Acquire)
        {
            return 0;
        }
        let text = (*session).inner.composing_preedit(&(*engine).inner);
        write_optional_utf8_cstr(text, out_buf, out_cap)
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_get_composing_flush(
    session: *const SmartKeySessionHandle,
    engine: *const SmartKeyEngineHandle,
    out_buf: *mut c_char,
    out_cap: usize,
) -> u32 {
    catch_unwind(AssertUnwindSafe(|| {
        if !out_buf.is_null() && out_cap > 0 {
            *out_buf = 0;
        }
        if session.is_null()
            || engine.is_null()
            || (*session).poisoned.load(Ordering::Acquire)
            || (*engine).poisoned.load(Ordering::Acquire)
        {
            return 0;
        }
        let text = (*session).inner.composing_flush_text(&(*engine).inner);
        write_optional_utf8_cstr(text, out_buf, out_cap)
    }))
    .unwrap_or(0)
}

pub const SMARTKEY_FLUSH_IMMEDIATE: u8 = 0;
pub const SMARTKEY_FLUSH_DEFERRED: u8 = 1;

pub const SMARTKEY_FIELD_HINT_NONE: u32 = FieldHintFlags::NONE.0;
pub const SMARTKEY_FIELD_HINT_PASSWORD: u32 = FieldHintFlags::PASSWORD.0;
pub const SMARTKEY_FIELD_HINT_PIN: u32 = FieldHintFlags::PIN.0;
pub const SMARTKEY_FIELD_HINT_OTP: u32 = FieldHintFlags::OTP.0;
pub const SMARTKEY_FIELD_HINT_CREDIT_CARD: u32 = FieldHintFlags::CREDIT_CARD.0;
pub const SMARTKEY_FIELD_HINT_EMAIL: u32 = FieldHintFlags::EMAIL.0;
pub const SMARTKEY_FIELD_HINT_URL: u32 = FieldHintFlags::URL.0;
pub const SMARTKEY_FIELD_HINT_SEARCH: u32 = FieldHintFlags::SEARCH.0;
pub const SMARTKEY_FIELD_HINT_TERMINAL: u32 = FieldHintFlags::TERMINAL.0;
pub const SMARTKEY_FIELD_HINT_CODE: u32 = FieldHintFlags::CODE.0;
pub const SMARTKEY_FIELD_HINT_NO_SPELLCHECK: u32 = FieldHintFlags::NO_SPELLCHECK.0;
pub const SMARTKEY_FIELD_HINT_NO_AUTOCORRECT: u32 = FieldHintFlags::NO_AUTOCORRECT.0;
pub const SMARTKEY_FIELD_HINT_CHAT: u32 = FieldHintFlags::CHAT.0;
pub const SMARTKEY_FIELD_HINT_PROSE: u32 = FieldHintFlags::PROSE.0;
pub const SMARTKEY_FIELD_HINT_PERSONAL_NAME: u32 = FieldHintFlags::PERSONAL_NAME.0;
pub const SMARTKEY_FIELD_HINT_DATE_OR_TIME: u32 = FieldHintFlags::DATE_OR_TIME.0;
pub const SMARTKEY_FIELD_HINT_NUMBER: u32 = FieldHintFlags::NUMBER.0;

pub const SMARTKEY_XDG_CONFIG: u8 = 0;
pub const SMARTKEY_XDG_STATE: u8 = 1;
pub const SMARTKEY_XDG_DATA: u8 = 2;

pub const SMARTKEY_TURN_FORWARD_KEY: u8 = 0;
pub const SMARTKEY_TURN_CONSUME_NOOP: u8 = 1;
pub const SMARTKEY_TURN_UPDATE_PREEDIT: u8 = 2;
pub const SMARTKEY_TURN_CLEAR_PREEDIT_AND_COMMIT: u8 = 3;
pub const SMARTKEY_TURN_REPLACE_COMMITTED: u8 = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SmartKeyHostCaps {
    pub supports_preedit: bool,
    pub supports_surrounding_text: bool,
}

#[repr(C)]
#[derive(Debug)]
pub struct SmartKeyTurnResult {
    pub kind: u8,
    pub delete_chars: u32,
    pub text: *mut c_char,
    pub forward_trigger: bool,
}

impl Default for SmartKeyTurnResult {
    fn default() -> Self {
        Self {
            kind: SMARTKEY_TURN_FORWARD_KEY,
            delete_chars: 0,
            text: ptr::null_mut(),
            forward_trigger: false,
        }
    }
}

/// Opaque single-threaded owner-only diagnostic flight recorder handle.
pub struct SmartKeyFlightRecorderHandle {
    inner: FlightRecorder,
    _not_send_sync: std::marker::PhantomData<*mut ()>,
}

fn string_into_raw_c(s: String) -> *mut c_char {
    match CString::new(s) {
        Ok(cs) => cs.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_set_flush_policy(
    engine: *mut SmartKeyEngineHandle,
    policy: u8,
) {
    with_engine_mut(engine, (), |eng| {
        let p = match policy {
            SMARTKEY_FLUSH_DEFERRED => FlushPolicy::Deferred,
            _ => FlushPolicy::Immediate,
        };
        eng.store_mut().set_flush_policy(p);
    });
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_flush_now(engine: *mut SmartKeyEngineHandle) -> bool {
    with_engine_mut(engine, false, |eng| eng.store_mut().flush_now().is_ok())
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
            (*engine).inner.store_mut().release_session(boxed.inner.session_id());
        }
        drop(boxed);
    }));
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_string_free(s: *mut c_char) {
    if !s.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(CString::from_raw(s));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_get_setting_kv(
    engine: *const SmartKeyEngineHandle,
    key_utf8: *const c_char,
) -> *mut c_char {
    with_engine_ref(engine, ptr::null_mut(), |eng| {
        let Some(key) = opt_cstr(key_utf8) else {
            return ptr::null_mut();
        };
        match eng.store().get_setting(key) {
            Some(val) => string_into_raw_c(val),
            None => ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_set_setting_kv(
    engine: *mut SmartKeyEngineHandle,
    key_utf8: *const c_char,
    value_utf8: *const c_char,
) -> bool {
    with_engine_mut(engine, false, |eng| {
        let Some(key) = opt_cstr(key_utf8) else {
            return false;
        };
        if value_utf8.is_null() {
            return false;
        }
        let Ok(value) = CStr::from_ptr(value_utf8).to_str() else {
            return false;
        };
        eng.store_mut().set_setting(key, value).is_ok()
    })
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
        let prof = classify_field_and_app(hints, app_id, window_title, Some(eng.store()));
        let app_str = app_id.unwrap_or("");
        let (_, r) = eng.store().compiled().app_profiles.classify_app(app_str);
        let reason = match r {
            "user-app-override" => c"user-app-override",
            "unknown-app-policy" => c"unknown-app-policy",
            "program-list" => c"program-list",
            "browser" if prof != AppProfile::Bypass => c"browser",
            "chat" if prof != AppProfile::Bypass => c"chat",
            _ if prof == AppProfile::Bypass => c"field_hint_bypass",
            _ => c"prose",
        };
        (encode_profile(prof), reason)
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
    if recorder.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let kind = opt_cstr(event_kind_utf8).unwrap_or("event");
        let app = opt_cstr(app_utf8).unwrap_or("");
        let detail = opt_cstr(detail_utf8).unwrap_or("");
        let prof_label = match decode_profile(profile) {
            AppProfile::Bypass => "bypass",
            AppProfile::Browser => "browser",
            AppProfile::Chat => "chat",
            AppProfile::Prose => "prose",
        };
        (*recorder)
            .inner
            .record_event(smartkey_adapter_kit::FlightEvent {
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
            });
        true
    }))
    .unwrap_or(false)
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

#[no_mangle]
pub unsafe extern "C" fn smartkey_session_step_turn(
    session: *mut SmartKeySessionHandle,
    engine: *mut SmartKeyEngineHandle,
    key_kind: u8,
    codepoint: u32,
    now_ms: u64,
    caps: SmartKeyHostCaps,
    pre_cursor_utf8: *const c_char,
    active_preedit_utf8: *const c_char,
) -> SmartKeyTurnResult {
    with_session_and_engine_mut(session, engine, SmartKeyTurnResult::default(), |sess, eng| {
        let key = match key_kind {
            SMARTKEY_KEY_CHAR => {
                let Some(ch) = char::from_u32(codepoint) else {
                    return SmartKeyTurnResult::default();
                };
                KeyInput::Char(ch)
            }
            SMARTKEY_KEY_BACKSPACE => KeyInput::BackSpace,
            SMARTKEY_KEY_CTRL_BACKSPACE => KeyInput::CtrlBackSpace,
            SMARTKEY_KEY_ENTER => KeyInput::Enter,
            SMARTKEY_KEY_TAB => KeyInput::Tab,
            SMARTKEY_KEY_NAV_OR_CLICK => KeyInput::NavOrClick,
            SMARTKEY_KEY_FOCUS_LOST => KeyInput::FocusLost,
            _ => return SmartKeyTurnResult::default(),
        };
        let pre_cursor = opt_cstr(pre_cursor_utf8);
        let mut active_preedit = opt_cstr(active_preedit_utf8)
            .unwrap_or("")
            .to_string();
        let turn = step_turn(
            &mut active_preedit,
            &mut sess.inner,
            eng,
            key,
            now_ms,
            HostCapabilities {
                supports_preedit: caps.supports_preedit,
                supports_surrounding_text: caps.supports_surrounding_text,
            },
            pre_cursor,
        );
        match turn {
            AdapterTurn::ForwardKey => SmartKeyTurnResult::default(),
            AdapterTurn::ConsumeNoop => SmartKeyTurnResult {
                kind: SMARTKEY_TURN_CONSUME_NOOP,
                delete_chars: 0,
                text: ptr::null_mut(),
                forward_trigger: false,
            },
            AdapterTurn::UpdatePreedit { text } => SmartKeyTurnResult {
                kind: SMARTKEY_TURN_UPDATE_PREEDIT,
                delete_chars: 0,
                text: string_into_raw_c(text),
                forward_trigger: false,
            },
            AdapterTurn::ClearPreeditAndCommit {
                committed,
                forward_trigger,
            } => SmartKeyTurnResult {
                kind: SMARTKEY_TURN_CLEAR_PREEDIT_AND_COMMIT,
                delete_chars: 0,
                text: string_into_raw_c(committed),
                forward_trigger,
            },
            AdapterTurn::ReplaceCommitted {
                delete_chars,
                replacement,
                forward_trigger,
            } => SmartKeyTurnResult {
                kind: SMARTKEY_TURN_REPLACE_COMMITTED,
                delete_chars: delete_chars.min(u32::MAX as usize) as u32,
                text: string_into_raw_c(replacement),
                forward_trigger,
            },
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_turn_result_free(result: SmartKeyTurnResult) {
    smartkey_string_free(result.text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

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
}
