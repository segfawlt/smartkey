use std::ffi::{c_char, CString, OsStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::atomic::AtomicBool;

use smartkey_core::{FlushPolicy, LexiconRegistry, PackLexicon, SmartKeyEngine, UserRuleView};
#[cfg(feature = "lang-vi")]
use smartkey_core::{LotusOptions, W2uMode};

#[cfg(feature = "lang-vi")]
use crate::abi::{SMARTKEY_W2U_DISABLED, SMARTKEY_W2U_EVERYWHERE};
use crate::abi::SMARTKEY_FLUSH_DEFERRED;
use crate::handles::{
    build_store, build_store_readonly, decode_profile, opt_cstr, with_engine_mut, with_engine_ref,
    SmartKeyEngineHandle,
};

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
pub unsafe extern "C" fn smartkey_engine_free(engine: *mut SmartKeyEngineHandle) {
    if !engine.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(engine));
        }));
    }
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
pub unsafe extern "C" fn smartkey_string_free(s: *mut c_char) {
    if !s.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(CString::from_raw(s));
        }));
    }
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
pub unsafe extern "C" fn smartkey_engine_is_known_word_for_lang(
    engine: *const SmartKeyEngineHandle,
    lang_utf8: *const c_char,
    word_utf8: *const c_char,
    out_freq: *mut u8,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        let (Some(lang), Some(word)) = (opt_cstr(lang_utf8), opt_cstr(word_utf8)) else {
            return false;
        };
        let lang_lower = lang.to_ascii_lowercase();
        let lower = word.to_lowercase();
        if eng.store().view_for(&lang_lower).is_personal_word(&lower) {
            if !out_freq.is_null() {
                *out_freq = 200;
            }
            return true;
        }
        if lang_lower == "vi" && (eng.is_vi_dict_word(&lower) || eng.is_vi_slang_word(&lower)) {
            if !out_freq.is_null() {
                *out_freq = 200;
            }
            return true;
        }
        if let Some(lex) = eng.lexicon_for(&lang_lower) {
            if let Some(meta) = lex.lookup_word(&lower) {
                if lang_lower == "en" {
                    let dialect = eng.store().scorer_config().dialect;
                    if meta.is_valid_for_dialect(dialect) {
                        if !out_freq.is_null() {
                            *out_freq = meta.effective_freq(dialect);
                        }
                        return true;
                    }
                } else {
                    if !out_freq.is_null() {
                        *out_freq = meta.freq0;
                    }
                    return true;
                }
            }
        }
        false
    })
}

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_is_english_word(
    engine: *const SmartKeyEngineHandle,
    word_utf8: *const c_char,
    out_freq: *mut u8,
) -> bool {
    smartkey_engine_is_known_word_for_lang(engine, c"en".as_ptr(), word_utf8, out_freq)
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
pub unsafe extern "C" fn smartkey_engine_is_vi_lotus_enabled(
    engine: *const SmartKeyEngineHandle,
) -> bool {
    with_engine_ref(engine, false, |eng| eng.store().compiled().vi_lotus_enabled)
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

#[no_mangle]
pub unsafe extern "C" fn smartkey_engine_is_trace_enabled(
    engine: *const SmartKeyEngineHandle,
) -> bool {
    with_engine_ref(engine, false, |eng| {
        eng.store().compiled().diagnostics.trace_log
    })
}
