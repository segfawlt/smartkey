//! Shared OS adapter utilities for SmartKey (`FieldHintFlags`, hardened paths, flight recorder,
//! cursor verifiers, and atomic turn runner).

pub mod classify;
pub mod paths;
pub mod trace;
pub mod turn;
pub mod verify;

pub use classify::{classify_field_and_app, classify_field_and_app_with_reason, FieldHintFlags};
pub use paths::{ensure_private_dir, resolve_xdg_dir_from_value, SmartKeyPaths};
pub use smartkey_core::types::AppProfile;
pub use trace::{
    format_session_snapshot, format_snapshot_compact, prune_log_dir_now, FlightEvent,
    FlightRecorder, MAX_FLIGHT_LOG_BYTES,
};
pub use turn::{step_turn, AdapterTurn, AdapterTurnRunner, HostCapabilities};
pub use verify::{verify_pre_cursor_utf16, verify_pre_cursor_utf16_len, verify_pre_cursor_utf8};
