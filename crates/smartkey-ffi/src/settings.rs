use std::ffi::{c_char, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use smartkey_core::{
    Aggressiveness, AppProfile, Dialect, EventLogLevel, LearningMode, PassiveLearningScope,
    RuleStore, UndoMode, SETTINGS_SCHEMA,
};

use crate::abi::{
    SmartKeySettings, SMARTKEY_AGGRESSIVENESS_AGGRESSIVE, SMARTKEY_AGGRESSIVENESS_BALANCED,
    SMARTKEY_AGGRESSIVENESS_CONSERVATIVE, SMARTKEY_DIALECT_EN_GB, SMARTKEY_DIALECT_EN_US,
    SMARTKEY_DIALECT_MIXED, SMARTKEY_LEARNING_FIXES_ONLY, SMARTKEY_LEARNING_FULL,
    SMARTKEY_LEARNING_OFF, SMARTKEY_LOG_LEVEL_ALL, SMARTKEY_LOG_LEVEL_INTERESTING,
    SMARTKEY_PASSIVE_SCOPE_EVERYWHERE, SMARTKEY_PASSIVE_SCOPE_PROSE_ONLY,
    SMARTKEY_PASSIVE_SCOPE_SKIP_BROWSERS, SMARTKEY_UNDO_IMMEDIATE, SMARTKEY_UNDO_OFF,
    SMARTKEY_UNDO_STEP, SMARTKEY_UNKNOWN_APP_BROWSER, SMARTKEY_UNKNOWN_APP_BYPASS,
    SMARTKEY_UNKNOWN_APP_CHAT, SMARTKEY_UNKNOWN_APP_DEFAULT, SMARTKEY_UNKNOWN_APP_PROSE,
};
use crate::handles::{
    opt_cstr, string_into_raw_c, with_engine_mut, with_engine_ref, SmartKeyEngineHandle,
};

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
        let push_bool =
            |out: &mut Vec<(&'static str, String)>, key: &'static str, old: bool, val: bool| {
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
            push_kv(
                &mut updates,
                "settings.undo_window_ms",
                next.undo_window_ms.to_string(),
            );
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
        push_bool(
            &mut updates,
            "diagnostics.event_log",
            cur.event_log,
            next.event_log,
        );
        if cur.log_level != next.log_level {
            let v = match next.log_level {
                SMARTKEY_LOG_LEVEL_INTERESTING => "interesting",
                SMARTKEY_LOG_LEVEL_ALL => "all",
                _ => return false,
            };
            push_kv(&mut updates, "diagnostics.log_level", v.to_string());
        }
        if cur.keep_days != next.keep_days {
            push_kv(
                &mut updates,
                "diagnostics.keep_days",
                next.keep_days.to_string(),
            );
        }
        if cur.near_miss_band_pct != next.near_miss_band_pct {
            push_kv(
                &mut updates,
                "diagnostics.near_miss_band",
                format!("{:.2}", f64::from(next.near_miss_band_pct) / 100.0),
            );
        }
        push_bool(
            &mut updates,
            "diagnostics.trace_log",
            cur.trace_log,
            next.trace_log,
        );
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
            push_kv(
                &mut updates,
                "learning.fix_threshold",
                next.fix_threshold.to_string(),
            );
        }
        if cur.unknown_threshold != next.unknown_threshold {
            push_kv(
                &mut updates,
                "learning.unknown_threshold",
                next.unknown_threshold.to_string(),
            );
        }
        if cur.block_threshold != next.block_threshold {
            push_kv(
                &mut updates,
                "learning.block_threshold",
                next.block_threshold.to_string(),
            );
        }
        if cur.staged_ttl_days != next.staged_ttl_days {
            push_kv(
                &mut updates,
                "learning.staged_ttl_days",
                next.staged_ttl_days.to_string(),
            );
        }

        if updates.is_empty() {
            return true;
        }

        let pairs: Vec<(&str, &str)> = updates.iter().map(|(k, v)| (*k, v.as_str())).collect();
        eng.store_mut().set_settings_batch(&pairs).is_ok()
    })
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
