use std::ffi::c_char;
use std::ptr;

use smartkey_adapter_kit::{AdapterTurn, HostCapabilities};
use smartkey_core::KeyInput;

use crate::abi::{
    SmartKeyHostCaps, SmartKeyTurnResult, SMARTKEY_KEY_BACKSPACE, SMARTKEY_KEY_CHAR,
    SMARTKEY_KEY_CTRL_BACKSPACE, SMARTKEY_KEY_ENTER, SMARTKEY_KEY_FOCUS_LOST,
    SMARTKEY_KEY_NAV_OR_CLICK, SMARTKEY_KEY_TAB, SMARTKEY_TURN_CLEAR_PREEDIT_AND_COMMIT,
    SMARTKEY_TURN_CONSUME_NOOP, SMARTKEY_TURN_REPLACE_COMMITTED, SMARTKEY_TURN_UPDATE_PREEDIT,
};
use crate::engine::smartkey_string_free;
use crate::handles::{
    parse_optional_cstr_allow_empty, string_into_raw_c, with_session_and_engine_mut,
    SmartKeyEngineHandle, SmartKeySessionHandle,
};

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
        let Ok(pre_cursor) = parse_optional_cstr_allow_empty(pre_cursor_utf8) else {
            return SmartKeyTurnResult::default();
        };
        let Ok(active_preedit) = parse_optional_cstr_allow_empty(active_preedit_utf8) else {
            return SmartKeyTurnResult::default();
        };
        if let Some(preedit) = active_preedit {
            sess.turn_runner.set_active_preedit(preedit);
        }
        let turn = sess.turn_runner.step(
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
