/*
 * SmartKey C/C++ FFI Header (v0.4.2)
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#ifndef SMARTKEY_H
#define SMARTKEY_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Threading & error contract:
 *   - `SmartKeyEngineHandle` and `SmartKeySessionHandle` are single-threaded
 *     handles designed to be driven on the host input-method event loop. Do not
 *     share handles concurrently across threads without external synchronization.
 *   - Passing `NULL` for `rules_path_utf8` explicitly constructs an in-memory
 *     engine; passing a non-NULL empty or invalid UTF-8 path fails and returns
 *     `NULL`.
 */
typedef struct SmartKeyEngineHandle SmartKeyEngineHandle;
typedef struct SmartKeySessionHandle SmartKeySessionHandle;

/* Preset IDs for `smartkey_engine_new` */
#define SMARTKEY_PRESET_BALANCED         0
#define SMARTKEY_PRESET_CHAT_CASUAL      1
#define SMARTKEY_PRESET_DEVELOPER_STRICT 2

/* Application profiles for `smartkey_session_set_profile` */
#define SMARTKEY_PROFILE_BYPASS  0
#define SMARTKEY_PROFILE_BROWSER 1
#define SMARTKEY_PROFILE_CHAT    2
#define SMARTKEY_PROFILE_PROSE   3
#define SMARTKEY_PROFILE_NONE    255

/* Key kinds for `smartkey_session_process_key` */
#define SMARTKEY_KEY_CHAR           0
#define SMARTKEY_KEY_BACKSPACE      1
#define SMARTKEY_KEY_CTRL_BACKSPACE 2
#define SMARTKEY_KEY_ENTER          3
#define SMARTKEY_KEY_TAB            4
#define SMARTKEY_KEY_NAV_OR_CLICK   5
#define SMARTKEY_KEY_FOCUS_LOST     6

/* Action kinds returned in `SmartKeyAction::kind` */
#define SMARTKEY_ACTION_PASS_THROUGH 0
#define SMARTKEY_ACTION_REPLACE      1

/* Setting enum constants for `SmartKeySettings` */
#define SMARTKEY_DIALECT_MIXED 0
#define SMARTKEY_DIALECT_EN_US 1
#define SMARTKEY_DIALECT_EN_GB 2

#define SMARTKEY_AGGRESSIVENESS_CONSERVATIVE 0
#define SMARTKEY_AGGRESSIVENESS_BALANCED     1
#define SMARTKEY_AGGRESSIVENESS_AGGRESSIVE   2

#define SMARTKEY_UNDO_STEP      0
#define SMARTKEY_UNDO_IMMEDIATE 1
#define SMARTKEY_UNDO_OFF       2

#define SMARTKEY_UNKNOWN_APP_DEFAULT 0
#define SMARTKEY_UNKNOWN_APP_BYPASS  1
#define SMARTKEY_UNKNOWN_APP_BROWSER 2
#define SMARTKEY_UNKNOWN_APP_CHAT    3
#define SMARTKEY_UNKNOWN_APP_PROSE   4

#define SMARTKEY_LOG_LEVEL_INTERESTING 0
#define SMARTKEY_LOG_LEVEL_ALL         1

#define SMARTKEY_LEARNING_FULL       0
#define SMARTKEY_LEARNING_FIXES_ONLY 1
#define SMARTKEY_LEARNING_OFF        2

#define SMARTKEY_PASSIVE_SCOPE_EVERYWHERE    0
#define SMARTKEY_PASSIVE_SCOPE_SKIP_BROWSERS 1
#define SMARTKEY_PASSIVE_SCOPE_PROSE_ONLY    2

/*
 * Snapshot of all 26 canonical settings backed by `rules.toml`.
 * `near_miss_band_pct` maps integer `0..=100` to `0.00..=1.00`.
 */
typedef struct SmartKeySettings {
    bool enabled;
    uint8_t aggressiveness;
    uint8_t dialect;
    bool enable_missed_space_split;
    bool enable_contractions;
    bool fix_shift_slips;
    bool fix_proper_nouns;
    bool expand_shorthand;
    bool auto_capitalize_i;
    bool auto_capitalize_sentence;
    uint8_t undo_mode;
    uint32_t undo_window_ms;
    bool vi_lotus;
    uint8_t unknown_app_policy;
    bool event_log;
    uint8_t log_level;
    uint32_t keep_days;
    uint8_t near_miss_band_pct;
    bool trace_log;
    bool annotate_rules;
    uint8_t learning_mode;
    uint8_t unknown_words_scope;
    uint8_t fix_threshold;
    uint8_t unknown_threshold;
    uint8_t block_threshold;
    uint16_t staged_ttl_days;
} SmartKeySettings;

/*
 * Result of processing a single keystroke.
 * When `kind == SMARTKEY_ACTION_REPLACE`:
 *   - Consume/filter the incoming key event.
 *   - Delete `delete_chars` Unicode scalar characters before the cursor.
 *   - Commit `insert_utf8` (`insert_byte_len` UTF-8 bytes, NUL-terminated).
 * `insert_utf8` is owned by `SmartKeySessionHandle` and stays valid until the
 * next mutating call on that session or `smartkey_session_free`.
 */
typedef struct SmartKeyAction {
    uint8_t kind;
    uint32_t delete_chars;
    const char* insert_utf8;
    uint32_t insert_byte_len;
} SmartKeyAction;

/* Engine lifecycle */
SmartKeyEngineHandle* smartkey_engine_new(
    const char* rules_path_utf8,
    const char* state_path_utf8,
    uint8_t preset
);

SmartKeyEngineHandle* smartkey_engine_new_readonly(
    const char* rules_path_utf8,
    const char* state_path_utf8,
    uint8_t preset
);

SmartKeyEngineHandle* smartkey_engine_new_with_lexicon_bytes(
    const uint8_t* skdict_bytes,
    size_t skdict_len,
    const char* rules_path_utf8,
    const char* state_path_utf8,
    uint8_t preset
);

void smartkey_engine_free(SmartKeyEngineHandle* engine);
bool smartkey_engine_reload_dicts(SmartKeyEngineHandle* engine);
bool smartkey_engine_is_enabled(const SmartKeyEngineHandle* engine);
bool smartkey_engine_set_enabled(SmartKeyEngineHandle* engine, bool enabled);
bool smartkey_engine_toggle_enabled(SmartKeyEngineHandle* engine, bool* out_enabled);
bool smartkey_engine_get_settings(SmartKeyEngineHandle* engine, SmartKeySettings* out_settings);
bool smartkey_engine_apply_settings(SmartKeyEngineHandle* engine, const SmartKeySettings* settings);

/* Session lifecycle & context */
SmartKeySessionHandle* smartkey_session_new(void);
void smartkey_session_free(SmartKeySessionHandle* session);
void smartkey_session_reset(SmartKeySessionHandle* session, SmartKeyEngineHandle* engine);
void smartkey_session_reset_for_lang_switch(SmartKeySessionHandle* session, SmartKeyEngineHandle* engine);
void smartkey_session_set_profile(SmartKeySessionHandle* session, uint8_t profile);
void smartkey_session_set_lang(SmartKeySessionHandle* session, const char* lang_utf8);
void smartkey_session_set_app(SmartKeySessionHandle* session, const char* app_utf8);

/* Durable diagnostics event log (`~/.local/state/smartkey/logs/`) */
bool smartkey_engine_set_log_dir(SmartKeyEngineHandle* engine, const char* log_dir_utf8);
void smartkey_engine_log_app_event(
    SmartKeyEngineHandle* engine,
    const char* app_utf8,
    uint8_t profile,
    const char* reason_utf8
);

/*
 * Low-overhead flight-recorder trace snapshot.
 * `buf_utf8`, `aux_utf8`, and `prev_utf8` are borrowed slices owned by
 * `SmartKeySessionHandle` (NOT NUL-terminated; inspect `*_byte_len`) and stay
 * valid until the next mutating call on that session.
 */
typedef struct SmartKeySessionSnapshot {
    const char* mode_utf8;      /* Static NUL-terminated ASCII string ("Idle", "Composing", ...) */
    const char* buf_utf8;       /* Borrowed UTF-8 bytes (NOT NUL-terminated; use buf_byte_len) */
    uint32_t buf_byte_len;
    const char* aux_utf8;       /* Borrowed UTF-8 bytes (raw_typed / orig_word / peak; use aux_byte_len) */
    uint32_t aux_byte_len;
    const char* prev_utf8;      /* Borrowed UTF-8 bytes (prev_word; use prev_byte_len) */
    uint32_t prev_byte_len;
    uint32_t trailing_count;
    bool lotus_composing;
} SmartKeySessionSnapshot;

bool smartkey_engine_is_trace_enabled(const SmartKeyEngineHandle* engine);
bool smartkey_session_debug_snapshot(
    const SmartKeySessionHandle* session,
    SmartKeySessionSnapshot* out_snapshot
);

/*
 * Legacy override-only helper retained for ABI compatibility.
 * Prefer `smartkey_engine_classify_app` for unified app classification.
 */
uint8_t smartkey_engine_classify_app_override(
    const SmartKeyEngineHandle* engine,
    const char* app_utf8
);

/*
 * Classifies `app_utf8` using `[app_profiles]` overrides, built-in desktop app lists,
 * and `unknown_app_policy`, returning `SMARTKEY_PROFILE_*`.
 * When `out_reason_utf8 != NULL`, writes a static NUL-terminated reason string
 * (`"user-app-override"`, `"unknown-app-policy"`, `"program-list"`, `"browser"`, `"chat"`, or `"prose"`).
 */
uint8_t smartkey_engine_classify_app(
    const SmartKeyEngineHandle* engine,
    const char* app_utf8,
    const char** out_reason_utf8
);

/* Desktop keystroke stream (`fcitx5-lotus` / X11 / Wayland) */
bool smartkey_session_process_key(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    uint8_t key_kind,
    uint32_t codepoint,
    uint64_t now_ms,
    SmartKeyAction* out_action
);

void smartkey_session_reconcile_surrounding(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    const char* surrounding_utf8,
    uint32_t cursor_chars,
    uint64_t now_ms
);

/* Bilingual `fcitx5-lotus` queries, commit reconciliation & `telex_passthrough` learning */
void smartkey_session_set_lotus_composing(
    SmartKeySessionHandle* session,
    bool composing
);

bool smartkey_session_on_lotus_commit(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    uint32_t boundary_codepoint,
    const char* committed_utf8,
    uint64_t now_ms,
    SmartKeyAction* out_action
);
bool smartkey_engine_is_vi_lotus_enabled(
    const SmartKeyEngineHandle* engine
);

bool smartkey_engine_is_english_word(
    const SmartKeyEngineHandle* engine,
    const char* word_utf8,
    uint8_t* out_freq
);

bool smartkey_engine_is_vi_dict_word(
    const SmartKeyEngineHandle* engine,
    const char* word_utf8
);

bool smartkey_engine_is_telex_passthrough(
    const SmartKeyEngineHandle* engine,
    const char* raw_ascii_utf8
);

bool smartkey_session_record_telex_passthrough_repair(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    const char* raw_ascii_utf8
);

/* Portable word-level learner hooks (Android HeliBoard JNI) */
bool smartkey_engine_is_pair_blocked(
    const SmartKeyEngineHandle* engine,
    const char* typed_utf8,
    const char* candidate_utf8
);

bool smartkey_engine_is_personal_word(
    const SmartKeyEngineHandle* engine,
    const char* word_utf8
);

void smartkey_mobile_on_auto_commit(
    SmartKeySessionHandle* session,
    const char* raw_typed_utf8,
    const char* applied_utf8
);

void smartkey_mobile_on_undo_keep(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    const char* raw_typed_utf8,
    const char* rejected_utf8
);

void smartkey_mobile_on_manual_fix(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    const char* orig_utf8,
    const char* fixed_utf8
);

void smartkey_mobile_on_untouched_commit(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    const char* word_utf8
);

/* Explicit dict-dir discovery & mobile preedit/candidate strip API (`fcitx5-android`) */
SmartKeyEngineHandle* smartkey_engine_new_with_dict_dirs(
    const char* dict_dirs_utf8,
    const char* rules_path_utf8,
    const char* state_path_utf8,
    uint8_t preset
);

uint32_t smartkey_engine_get_data_langs(
    const SmartKeyEngineHandle* engine,
    char* out_buf,
    size_t out_cap
);

void smartkey_session_set_mobile_options(
    SmartKeySessionHandle* session,
    int8_t auto_cap_sentence_override,
    bool double_space_period
);

uint32_t smartkey_session_suggest_candidates(
    SmartKeySessionHandle* session,
    const SmartKeyEngineHandle* engine,
    uint32_t max_candidates,
    const char** out_utf8_ptrs,
    uint32_t* out_byte_lens
);

bool smartkey_session_select_candidate(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    const char* selected_utf8,
    bool append_space,
    uint64_t now_ms,
    SmartKeyAction* out_action
);

/* Vietnamese W2U (`w -> ư`) modes for `smartkey_engine_set_vi_options` */
#define SMARTKEY_W2U_DISABLED   0
#define SMARTKEY_W2U_NON_START  1
#define SMARTKEY_W2U_EVERYWHERE 2

bool smartkey_engine_has_vi_pack(const SmartKeyEngineHandle* engine);

void smartkey_engine_set_vi_options(
    SmartKeyEngineHandle* engine,
    bool modern_style,
    bool free_marking,
    bool auto_non_vn_restore,
    bool dd_free_style,
    bool spell_check_with_dicts,
    uint8_t w2u_mode,
    bool bracket_transform
);

void smartkey_session_set_mobile_vi_composing(
    SmartKeySessionHandle* session,
    bool enabled
);

uint32_t smartkey_session_get_composing_preedit(
    const SmartKeySessionHandle* session,
    const SmartKeyEngineHandle* engine,
    char* out_buf,
    size_t out_cap
);

uint32_t smartkey_session_get_composing_flush(
    const SmartKeySessionHandle* session,
    const SmartKeyEngineHandle* engine,
    char* out_buf,
    size_t out_cap
);

/* Persistence flush policy for `smartkey_engine_set_flush_policy` */
#define SMARTKEY_FLUSH_IMMEDIATE 0
#define SMARTKEY_FLUSH_DEFERRED  1

void smartkey_engine_set_flush_policy(
    SmartKeyEngineHandle* engine,
    uint8_t policy
);

bool smartkey_engine_flush_now(SmartKeyEngineHandle* engine);

/* Releases `session`'s overlay ID on `engine` (if non-NULL) before freeing `session`. */
void smartkey_session_free_with_engine(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine
);

/* Frees a heap-allocated NUL-terminated UTF-8 string returned by FFI v2 getters. */
void smartkey_string_free(char* s);

char* smartkey_engine_get_setting_kv(
    const SmartKeyEngineHandle* engine,
    const char* key_utf8
);

bool smartkey_engine_set_setting_kv(
    SmartKeyEngineHandle* engine,
    const char* key_utf8,
    const char* value_utf8
);

/* Field hint bit flags matching `smartkey_adapter_kit::FieldHintFlags` */
#define SMARTKEY_FIELD_HINT_NONE           0u
#define SMARTKEY_FIELD_HINT_PASSWORD       (1u << 0)
#define SMARTKEY_FIELD_HINT_PIN            (1u << 1)
#define SMARTKEY_FIELD_HINT_OTP            (1u << 2)
#define SMARTKEY_FIELD_HINT_CREDIT_CARD    (1u << 3)
#define SMARTKEY_FIELD_HINT_EMAIL          (1u << 4)
#define SMARTKEY_FIELD_HINT_URL            (1u << 5)
#define SMARTKEY_FIELD_HINT_SEARCH         (1u << 6)
#define SMARTKEY_FIELD_HINT_TERMINAL       (1u << 7)
#define SMARTKEY_FIELD_HINT_CODE           (1u << 8)
#define SMARTKEY_FIELD_HINT_NO_SPELLCHECK  (1u << 9)
#define SMARTKEY_FIELD_HINT_NO_AUTOCORRECT (1u << 10)
#define SMARTKEY_FIELD_HINT_CHAT           (1u << 11)
#define SMARTKEY_FIELD_HINT_PROSE          (1u << 12)
#define SMARTKEY_FIELD_HINT_PERSONAL_NAME  (1u << 13)
#define SMARTKEY_FIELD_HINT_DATE_OR_TIME   (1u << 14)
#define SMARTKEY_FIELD_HINT_NUMBER         (1u << 15)

/*
 * Classifies field hints and app/window identity via `smartkey_adapter_kit::classify_field_and_app`.
 * Fails closed to `SMARTKEY_PROFILE_BYPASS` on NULL/poisoned engine, sensitive hints, or unknown bits.
 */
uint8_t smartkey_engine_classify_field_and_app(
    const SmartKeyEngineHandle* engine,
    uint32_t field_hints,
    const char* app_id_utf8,
    const char* window_title_utf8
);

/*
 * Single-call classification returning both `SMARTKEY_PROFILE_*` and a static
 * NUL-terminated reason string via `out_reason_utf8` (when non-NULL).
 * Checks `engine == NULL` first (writes `"invalid_engine"` and returns `SMARTKEY_PROFILE_BYPASS`).
 */
uint8_t smartkey_engine_classify_field_and_app_with_reason(
    const SmartKeyEngineHandle* engine,
    uint32_t field_hints,
    const char* app_id_utf8,
    const char* window_title_utf8,
    const char** out_reason_utf8
);

/* Hardened XDG directory kinds for `smartkey_resolve_xdg_dir` */
#define SMARTKEY_XDG_CONFIG 0
#define SMARTKEY_XDG_STATE  1
#define SMARTKEY_XDG_DATA   2

/*
 * Resolves a SmartKey XDG directory (`smartkey_adapter_kit::SmartKeyPaths`).
 * When `ensure_private` is true, creates/tightens the directory to owner-only `0700`
 * and rejects symlinks/foreign owners by returning `NULL`.
 * Free non-NULL return values with `smartkey_string_free`.
 */
char* smartkey_resolve_xdg_dir(uint8_t kind, bool ensure_private);

/* Owner-only rotated diagnostic flight recorder handle */
typedef struct SmartKeyFlightRecorderHandle SmartKeyFlightRecorderHandle;

SmartKeyFlightRecorderHandle* smartkey_flight_recorder_new(const char* log_dir_utf8);

bool smartkey_flight_recorder_record(
    SmartKeyFlightRecorderHandle* recorder,
    const char* event_kind_utf8,
    uint32_t ic_id,
    const char* app_utf8,
    uint8_t profile,
    uint32_t codepoint,
    const char* detail_utf8
);

void smartkey_flight_recorder_free(SmartKeyFlightRecorderHandle* recorder);

/* Atomic host turn runner */
typedef struct SmartKeyHostCaps {
    bool supports_preedit;
    bool supports_surrounding_text;
} SmartKeyHostCaps;

#define SMARTKEY_TURN_FORWARD_KEY              0
#define SMARTKEY_TURN_CONSUME_NOOP             1
#define SMARTKEY_TURN_UPDATE_PREEDIT           2
#define SMARTKEY_TURN_CLEAR_PREEDIT_AND_COMMIT 3
#define SMARTKEY_TURN_REPLACE_COMMITTED        4

typedef struct SmartKeyTurnResult {
    uint8_t kind;
    uint32_t delete_chars;
    char* text;
    bool forward_trigger;
} SmartKeyTurnResult;

/*
 * Executes one keystroke turn atomically via `smartkey_adapter_kit::step_turn`.
 * Free the returned result's owned `text` buffer with `smartkey_turn_result_free`.
 */
SmartKeyTurnResult smartkey_session_step_turn(
    SmartKeySessionHandle* session,
    SmartKeyEngineHandle* engine,
    uint8_t key_kind,
    uint32_t codepoint,
    uint64_t now_ms,
    SmartKeyHostCaps caps,
    const char* pre_cursor_utf8,
    const char* active_preedit_utf8
);

void smartkey_turn_result_free(SmartKeyTurnResult result);

typedef struct SmartKeyFlightEvent {
    uint64_t ctx_id;
    const char* app_utf8;
    const char* frontend_utf8;
    const char* im_utf8;
    const char* ev_utf8;
    const char* out_utf8;
    bool has_code;
    uint32_t code;
    const char* ch_utf8;
    bool has_del;
    uint32_t del;
    const char* txt_utf8;
    const char* s0_utf8;
    const char* s1_utf8;
} SmartKeyFlightEvent;

/*
 * Fallible structured flight-recorder write. Fails closed (returns false) on NULL/poisoned
 * recorder, NULL event, invalid UTF-8 in any non-NULL string field, or I/O/symlink errors.
 */
bool smartkey_flight_recorder_try_record(
    SmartKeyFlightRecorderHandle* recorder,
    const SmartKeyFlightEvent* event
);

/* Closes any open flight-recorder file descriptor without freeing the handle. */
void smartkey_flight_recorder_close(SmartKeyFlightRecorderHandle* recorder);

/*
 * Checks whether `word_utf8` is known for `lang_utf8` (personal word list, VI dict/slang
 * when `lang_utf8 == "vi"`, or loaded lexicon pack with dialect enforcement for `"en"`).
 */
bool smartkey_engine_is_known_word_for_lang(
    const SmartKeyEngineHandle* engine,
    const char* lang_utf8,
    const char* word_utf8,
    uint8_t* out_freq
);

/* Session-scoped pair-block check respecting session language and session ID. */
bool smartkey_session_is_pair_blocked(
    const SmartKeySessionHandle* session,
    const SmartKeyEngineHandle* engine,
    const char* typed_utf8,
    const char* candidate_utf8
);

/* Session-scoped personal-word check respecting session language and session ID. */
bool smartkey_session_is_personal_word(
    const SmartKeySessionHandle* session,
    const SmartKeyEngineHandle* engine,
    const char* word_utf8
);

/*
 * Reads the session's stateful `AdapterTurnRunner` active preedit UTF-8 string into `out_buf`.
 * Returns 0 when empty, NULL, or poisoned; writes at most `out_cap - 1` bytes on a UTF-8 boundary.
 */
uint32_t smartkey_session_get_turn_preedit(
    const SmartKeySessionHandle* session,
    char* out_buf,
    size_t out_cap
);

#ifdef __cplusplus
}
#endif

#endif /* SMARTKEY_H */
