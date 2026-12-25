use std::ffi::c_char;
use std::ptr;

use smartkey_adapter_kit::FieldHintFlags;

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

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SmartKeyFlightEvent {
    pub ctx_id: u64,
    pub app_utf8: *const c_char,
    pub frontend_utf8: *const c_char,
    pub im_utf8: *const c_char,
    pub ev_utf8: *const c_char,
    pub out_utf8: *const c_char,
    pub has_code: bool,
    pub code: u32,
    pub ch_utf8: *const c_char,
    pub has_del: bool,
    pub del: u32,
    pub txt_utf8: *const c_char,
    pub s0_utf8: *const c_char,
    pub s1_utf8: *const c_char,
}

impl Default for SmartKeyFlightEvent {
    fn default() -> Self {
        Self {
            ctx_id: 0,
            app_utf8: ptr::null(),
            frontend_utf8: ptr::null(),
            im_utf8: ptr::null(),
            ev_utf8: ptr::null(),
            out_utf8: ptr::null(),
            has_code: false,
            code: 0,
            ch_utf8: ptr::null(),
            has_del: false,
            del: 0,
            txt_utf8: ptr::null(),
            s0_utf8: ptr::null(),
            s1_utf8: ptr::null(),
        }
    }
}
