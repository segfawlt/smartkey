use serde::{Deserialize, Serialize};

use crate::casing::is_expressive_stretch;
use crate::event_log::current_epoch_ms;
use crate::keyboard::{damerau_levenshtein_chars, weighted_keyboard_cost};
use crate::lexicon::{
    allows_personal_proper_case, is_staged_rejection_pair_for, PackLexicon, RARE_FUZZY_MIN_FREQ,
};
use crate::traits::UserRuleView;
use crate::store::{LearnerState, RuleStore, UndoResolution};
use crate::types::{AppProfile, LangId, LearningMode, SpaceHabitKind};

#[inline]
fn is_lexicon_known_word(lex: &PackLexicon, lower: &str) -> bool {
    lex.contains_any_variant_or_elided(lower)
        || (!lex.syllable_dict().is_empty()
            && lex
                .syllable_dict()
                .binary_search_by(|s| s.as_ref().cmp(lower))
                .is_ok())
        || lex.is_slang_word(lower)
}

#[inline]
fn is_lexicon_offensive_word(lex: Option<&PackLexicon>, lower: &str) -> bool {
    lex.is_some_and(|l| l.lookup_word(lower).is_some_and(|m| m.is_offensive()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    SameWord,
    InvalidToken,
    TargetNotValidWord,
    DeltaSpanRewrite,
    MindChangeDistance,
    ValidWordNoContext,
    WeakContextAsymmetry,
}

impl SkipReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SameWord => "same_word",
            Self::InvalidToken => "invalid_token",
            Self::TargetNotValidWord => "target_not_valid_word",
            Self::DeltaSpanRewrite => "delta_span_rewrite",
            Self::MindChangeDistance => "mind_change_distance",
            Self::ValidWordNoContext => "valid_word_no_context",
            Self::WeakContextAsymmetry => "weak_context_asymmetry",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LearnEvent {
    None,
    SelfConfirmCancelled,
    ShieldedWordSession {
        word: String,
    },
    GraduatedUndoKeep {
        typed: String,
        rejected: String,
    },
    BlockedPairPermanent {
        typed: String,
        rejected: String,
    },
    StagedCorrection {
        lang: String,
        orig: String,
        fixed: String,
        count: u32,
    },
    GraduatedCorrection {
        lang: String,
        orig: String,
        fixed: String,
    },
    StagedContextCorrection {
        prev: String,
        orig: String,
        fixed: String,
        count: u32,
    },
    GraduatedContextCorrection {
        prev: String,
        orig: String,
        fixed: String,
    },
    StagedUntouchedUnknown {
        lang: String,
        word: String,
        count: u32,
    },
    GraduatedPersonalWord {
        lang: String,
        word: String,
    },
    GraduatedTelexPassthrough {
        raw_ascii: String,
    },
    RecordedSpaceHabit {
        habit: SpaceHabitKind,
        count: u32,
    },
    Ignored(SkipReason),
}

/// Unicode-safe multiset overlap (`0.0..=1.0`) over arbitrary scalar chars.
use crate::keyboard::fold_latin_diacritic;

fn char_multiset_overlap(a: &[char], b: &[char]) -> f32 {
    let max_len = a.len().max(b.len());
    if max_len == 0 {
        return 0.0;
    }
    let mut used = vec![false; b.len()];
    let mut shared = 0usize;
    for &ca in a {
        for (j, &cb) in b.iter().enumerate() {
            if !used[j] && ca == cb {
                used[j] = true;
                shared += 1;
                break;
            }
        }
    }
    shared as f32 / max_len as f32
}

/// Strips shared prefix `XX` and shared suffix to isolate the replaced span `YYY -> ZZZZ`.
pub fn strip_affixes<'a, 'b>(orig: &'a [char], fixed: &'b [char]) -> (&'a [char], &'b [char]) {
    let mut pre = 0usize;
    let min_len = orig.len().min(fixed.len());
    while pre < min_len && orig[pre] == fixed[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while suf < (orig.len() - pre).min(fixed.len() - pre)
        && orig[orig.len() - 1 - suf] == fixed[fixed.len() - 1 - suf]
    {
        suf += 1;
    }
    (&orig[pre..orig.len() - suf], &fixed[pre..fixed.len() - suf])
}

/// Extracts bounded ASCII edit spans (`<= 4` chars per side, not both empty) for the
/// multinomial motor-bias matrix.
pub(crate) fn extract_motor_edit_span<'a>(
    orig_lower: &'a str,
    fixed_lower: &'a str,
) -> Option<(&'a str, &'a str)> {
    if orig_lower == fixed_lower || !orig_lower.is_ascii() || !fixed_lower.is_ascii() {
        return None;
    }
    let ob = orig_lower.as_bytes();
    let fb = fixed_lower.as_bytes();
    let min_len = ob.len().min(fb.len());
    let mut pre = 0usize;
    while pre < min_len && ob[pre] == fb[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while suf < (ob.len() - pre).min(fb.len() - pre)
        && ob[ob.len() - 1 - suf] == fb[fb.len() - 1 - suf]
    {
        suf += 1;
    }
    let orig_span = &orig_lower[pre..ob.len() - suf];
    let fixed_span = &fixed_lower[pre..fb.len() - suf];
    if (orig_span.is_empty() && fixed_span.is_empty())
        || orig_span.len() > 4
        || fixed_span.len() > 4
    {
        return None;
    }
    Some((orig_span, fixed_span))
}

fn is_grammar_suffix_edit(a: &str, b: &str) -> bool {
    let check = |short: &str, long: &str| {
        long.strip_prefix(short)
            .is_some_and(|suf| matches!(suf, "s" | "d" | "r" | "ly"))
    };
    check(a, b) || check(b, a)
}

fn is_prose_word_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars().any(|c| c.is_alphabetic())
        && s.chars()
            .all(|c| c.is_alphabetic() || c == '\'' || c == '’')
}

/// A staged contraction rejection goes stale once this many corrections of the same pair were
/// accepted (not undone) after it: two stray BackSpaces months apart must not add up to a block,
/// while a user who really wants the raw form rejects it again within a few applications.
const CONTRACTION_REJECT_STALE_AFTER_ACCEPTS: u32 = 10;

/// Rejects the `(typed, rejected)` autocorrect pair. Curated unconditional-contraction pairs
/// (`dont -> don't`) and case-only proper-noun pairs (`english -> English`) are staged first: the permanent block — which also erases a matching
/// learned correction — only lands on the `2x` rejection across sessions, matching the `2x`
/// evidence the manual-fix learner needs. One accidental BackSpace must never permanently
/// silence a near-100% curated rule. Every other pair keeps the immediate `1x` permanent block.
/// Returns `true` when the pair is (now) permanently blocked.
fn reject_pair_permanently(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    typed_lower: &str,
    rejected_lower: &str,
) -> bool {
    reject_pair_permanently_with_min(0, store, lexicon, lang, typed_lower, rejected_lower, 1)
}

fn reject_pair_permanently_with_min(
    session_id: u64,
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    typed_lower: &str,
    rejected_lower: &str,
    min_required: u32,
) -> bool {
    let is_curated =
        is_staged_rejection_pair_for(lexicon, lang.as_str(), typed_lower, rejected_lower);
    let cfg = store.learning_config().clone();
    let base_min = if is_curated {
        min_required.max(2)
    } else {
        min_required.max(1)
    };
    let required = cfg.block_threshold.max(base_min);
    if required > 1 {
        let key = format!("{}:{}->{}", lang.as_str(), typed_lower, rejected_lower);
        store.sync_state_before_write();
        let applied_now = store
            .state()
            .applied_counts
            .get(&format!("{typed_lower}->{rejected_lower}"))
            .copied()
            .unwrap_or(0);
        let now_ms = current_epoch_ms();
        let state = store.state_mut();
        // Evidence decay: the application that triggered this rejection is not an acceptance,
        // so subtract it. A cleared `applied_counts` (now < snapshot) keeps the evidence.
        if is_curated || required > 1 {
            if let Some(&snapshot) = state.staged_contraction_reject_applied_at.get(&key) {
                let accepted = applied_now.saturating_sub(snapshot).saturating_sub(1);
                if accepted >= CONTRACTION_REJECT_STALE_AFTER_ACCEPTS {
                    state.staged_contraction_rejects.remove(&key);
                }
            }
        }
        state
            .staged_contraction_reject_applied_at
            .insert(key.clone(), applied_now);
        let (cnt, _) = LearnerState::bump_staged_with_ttl(
            &mut state.staged_contraction_rejects,
            &mut state.staged_timestamps_ms,
            &key,
            "crej",
            1,
            now_ms,
            cfg.staged_ttl_days,
        );
        if cnt < required {
            let _ = store.flush_state();
            return false;
        }
        let _ = store.flush_state();
    }
    store.add_permanent_block_for_session(session_id, lang.as_str(), typed_lower, rejected_lower);
    true
}

/// Clears every rejection trace for `(typed, fixed)` after a manual fix graduated: the permanent
/// blocklist pair and the staged contraction-rejection counter. Repeated deliberate fixes must
/// always outrank earlier — possibly accidental — rejections; without this, a stale block both
/// shadows the graduated correction in the scorer and makes the next `add_permanent_block`
/// erase it again, deadlocking recovery by typing.
fn clear_pair_rejection(
    store: &mut RuleStore,
    _lexicon: Option<&PackLexicon>,
    lang: &LangId,
    typed_lower: &str,
    fixed: &str,
) {
    let _ = store.remove_blocklist_pair(typed_lower, fixed);
    let key = format!(
        "{}:{}->{}",
        lang.as_str(),
        typed_lower,
        fixed.to_lowercase()
    );
    let state = store.state_mut();
    state.staged_contraction_reject_applied_at.remove(&key);
    state.staged_contraction_rejects.remove(&key);
    state.staged_undo_keep.remove(&key);
    state.staged_timestamps_ms.remove(&format!("crej:{key}"));
    state.staged_timestamps_ms.remove(&format!("undo:{key}"));
}

/// Row 2: `Undo + Keep Verbatim` (`"hok " -> "hot " -> BS -> Space`).
/// - `1x`: Immediately blocks `(typed, rejected)` in `blocklist` on disk AND shields `typed_lower`
///   in-session so the user never has to backspace the same unwanted replacement twice — EXCEPT
///   curated contraction pairs (`"dont" -> "don't"`) and curated proper nouns (`"english" -> "English"`),
///   which only stage the rejection (see `reject_pair_permanently`); the session shield already covers
///   the rest of the session.
/// - `2x`: Permanently promotes `typed` to `personal_dict` in `rules.toml` (or downgrades uppercase
///   `personal_dict` canonical casing on case-only rejections).
///
/// Demotes/removes a machine-learned `[corrections]` or `[context_corrections]` rule when its
/// recorded `undos` strictly exceed its recorded `hits`.
fn maybe_demote_misfiring_machine_rule(
    session_id: u64,
    store: &mut RuleStore,
    lang: &LangId,
    prev_word: Option<&str>,
    typed_lower: &str,
    rejected_lower: &str,
) -> bool {
    let undo_key = format!("{typed_lower}->{rejected_lower}");
    let undos = store.state().undo_counts.get(&undo_key).copied().unwrap_or(0);
    let fix_key = RuleStore::stat_key_fix(lang.as_str(), typed_lower);
    let fix_matches_rejected = store
        .view_for(lang.as_str())
        .lookup_correction(typed_lower)
        .is_some_and(|t| t.to_lowercase() == rejected_lower);
    let fix_misfiring = fix_matches_rejected
        && store
            .state()
            .rule_stats
            .get(&fix_key)
            .is_some_and(|s| s.origin.is_machine_learned() && undos > s.hits);
    let ctx_misfiring = prev_word
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .is_some_and(|prev_l| {
            let ctx_matches_rejected = store
                .view_for(lang.as_str())
                .lookup_context_rule(&prev_l, typed_lower)
                .is_some_and(|t| t.to_lowercase() == rejected_lower);
            let ctx_key = RuleStore::stat_key_ctx(&prev_l, typed_lower);
            ctx_matches_rejected
                && store
                    .state()
                    .rule_stats
                    .get(&ctx_key)
                    .is_some_and(|s| s.origin.is_machine_learned() && undos > s.hits)
        });
    if fix_misfiring || ctx_misfiring {
        let _ = store.remove_misfiring_machine_rule(lang, prev_word, typed_lower, rejected_lower);
        store.add_permanent_block_for_session(session_id, lang.as_str(), typed_lower, rejected_lower);
        return true;
    }
    false
}

pub fn record_undo_keep_verbatim(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    typed_raw: &str,
    rejected: &str,
) -> LearnEvent {
    record_undo_keep_verbatim_in_profile(
        store,
        lexicon,
        lang,
        typed_raw,
        rejected,
        AppProfile::Prose,
    )
}

/// Profile-aware variant of `record_undo_keep_verbatim`.
/// In `AppProfile::Chat`, `1x` undo records a session block + `staged_contraction_rejects`
/// (via `reject_pair_permanently_with_min(..., 2)`) and requires `2x` across sessions before
/// writing a permanent `[blocklist]` entry, without polluting the global `undo_shielded_words`.
pub fn record_undo_keep_verbatim_in_profile(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    typed_raw: &str,
    rejected: &str,
    profile: AppProfile,
) -> LearnEvent {
    record_undo_keep_verbatim_in_profile_for_session(
        0, store, lexicon, lang, typed_raw, rejected, profile,
    )
}

pub fn record_undo_keep_verbatim_in_profile_for_session(
    session_id: u64,
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    typed_raw: &str,
    rejected: &str,
    profile: AppProfile,
) -> LearnEvent {
    let trimmed_raw = typed_raw.trim();
    let typed_lower = trimmed_raw.to_lowercase();
    let rejected_lower = rejected.to_lowercase();
    if typed_lower.is_empty() {
        return LearnEvent::None;
    }

    store.with_file_lock(|store| {
        store.reload_if_modified();
        if store.is_pinned(&typed_lower) {
            // Pinned words never learn against their curated capitalization, accident or not.
            return LearnEvent::None;
        }
        store.add_session_word_shield_for_session(session_id, lang.as_str(), &typed_lower);
        store.add_session_pair_block_for_session(session_id, lang.as_str(), &typed_lower, &rejected_lower);
        let learn_cfg = store.learning_config().clone();
        if !learn_cfg.allows_fix_learning() {
            return LearnEvent::ShieldedWordSession { word: typed_lower };
        }
        if typed_lower == rejected_lower && trimmed_raw.chars().any(char::is_uppercase) {
            return LearnEvent::ShieldedWordSession { word: typed_lower };
        }
        store.sync_state_before_write();
        if maybe_demote_misfiring_machine_rule(session_id, store, lang, None, &typed_lower, &rejected_lower) {
            let _ = store.flush_state();
            return LearnEvent::BlockedPairPermanent {
                typed: typed_lower,
                rejected: rejected_lower,
            };
        }
        let personal_target_lang = if lang.as_str() != "en"
            && !store
                .compiled()
                .lang_personal_dict
                .get(lang.as_str())
                .is_some_and(|s| s.contains(&typed_lower))
            && store.compiled().personal_dict.contains(&typed_lower)
        {
            LangId::en()
        } else {
            lang.clone()
        };
        if typed_lower == rejected_lower
            && !trimmed_raw.chars().any(char::is_uppercase)
            && store
                .lookup_personal_canonical_for(&personal_target_lang, &typed_lower)
                .is_some_and(|c| !allows_personal_proper_case(lexicon, &typed_lower, c))
        {
            store.remove_personal_word(&personal_target_lang, &typed_lower);
        }
        let is_curated_pair =
            is_staged_rejection_pair_for(lexicon, lang.as_str(), &typed_lower, &rejected_lower);
        if profile == AppProfile::Chat && !is_curated_pair {
            let promoted = reject_pair_permanently_with_min(
                session_id,
                store,
                lexicon,
                lang,
                &typed_lower,
                &rejected_lower,
                learn_cfg.block_threshold.max(2),
            );
            store.penalize_motor_edit(&typed_lower, &rejected_lower);
            let _ = store.flush_state();
            if !promoted {
                return LearnEvent::ShieldedWordSession { word: typed_lower };
            }
            return LearnEvent::BlockedPairPermanent {
                typed: typed_lower,
                rejected: rejected_lower,
            };
        }
        if !reject_pair_permanently(store, lexicon, lang, &typed_lower, &rejected_lower) {
            let penalized = store.penalize_motor_edit(&typed_lower, &rejected_lower);
            if penalized {
                let _ = store.flush_state();
            }
            // `1x` rejection of a curated contraction/proper-noun pair: session shield only, nothing permanent.
            // Must return BEFORE touching `staged_undo_keep`: `RuleStore::is_undo_shielded` treats any
            // persisted `staged_undo_keep` key for the word as a cross-session shield, which would
            // silence the curated rule on the very next session and defeat the `2x` requirement.
            return LearnEvent::ShieldedWordSession { word: typed_lower };
        }
        store.penalize_motor_edit(&typed_lower, &rejected_lower);
        if is_curated_pair {
            let _ = store.flush_state();
            return LearnEvent::BlockedPairPermanent {
                typed: typed_lower,
                rejected: rejected_lower,
            };
        }
        if !typed_lower.is_ascii() && rejected_lower.is_ascii() {
            store.remove_telex_passthrough_if_machine_learned(&rejected_lower);
        }

        let key = format!("{}:{}->{}", lang.as_str(), typed_lower, rejected_lower);
        let now_ms = current_epoch_ms();
        let (cnt, _) = {
            let st = store.state_mut();
            LearnerState::bump_staged_with_ttl(
                &mut st.staged_undo_keep,
                &mut st.staged_timestamps_ms,
                &key,
                "undo",
                1,
                now_ms,
                learn_cfg.staged_ttl_days,
            )
        };

        if cnt >= learn_cfg.fix_threshold.max(1) {
            let word_to_save = if trimmed_raw.chars().any(char::is_uppercase)
                && allows_personal_proper_case(lexicon, &typed_lower, trimmed_raw)
            {
                trimmed_raw
            } else {
                &typed_lower
            };
            if is_prose_word_token(&typed_lower) {
                if typed_lower == rejected_lower && !trimmed_raw.chars().any(char::is_uppercase) {
                    store.downgrade_personal_word_case(&personal_target_lang, &typed_lower);
                } else if !is_lexicon_offensive_word(lexicon, &typed_lower) {
                    store.add_personal_word_with_stage_for_session(session_id, lang, word_to_save, "undo_keep_2x");
                }
            }
            let _ = store.flush_state();
            LearnEvent::GraduatedUndoKeep {
                typed: typed_lower,
                rejected: rejected_lower,
            }
        } else {
            let _ = store.flush_state();
            LearnEvent::ShieldedWordSession { word: typed_lower }
        }
    })
}

fn is_ambiguous_competitor(
    store: &RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    raw_lower: &str,
    rej_lower: &str,
    fin_lower: &str,
    case_only: bool,
) -> bool {
    if case_only || fin_lower.is_empty() {
        return false;
    }
    if is_staged_rejection_pair_for(lexicon, lang.as_str(), raw_lower, rej_lower) {
        return false;
    }
    if !fin_lower.is_ascii() && raw_lower.is_ascii() && rej_lower.is_ascii() {
        return false;
    }
    let Some(lex) = lexicon else {
        return false;
    };
    if !is_lexicon_known_word(lex, rej_lower) || !is_lexicon_known_word(lex, fin_lower) {
        return false;
    }
    let (Some(rej_meta), Some(fin_meta)) = (lex.lookup_word(rej_lower), lex.lookup_word(fin_lower))
    else {
        return false;
    };
    let dialect = store.scorer_config().dialect;
    let rej_freq = lex.effective_freq_meta(rej_meta, dialect);
    let fin_freq = lex.effective_freq_meta(fin_meta, dialect);
    if rej_freq < RARE_FUZZY_MIN_FREQ {
        return false;
    }
    rej_freq >= fin_freq
        || weighted_keyboard_cost(raw_lower, rej_lower)
            <= weighted_keyboard_cost(raw_lower, fin_lower) + 0.15
}

pub struct UnswitchedPreeditOovHook(pub fn(&RuleStore, &str) -> bool);

pub struct InflectionPairHook(pub fn(&str, &str) -> bool);

fn is_unswitched_vi_telex_oov(store: &RuleStore, lower: &str) -> bool {
    store
        .plugin_config::<UnswitchedPreeditOovHook>("unswitched_preedit_oov")
        .is_some_and(|hook| (hook.0)(store, lower))
}

/// Tokens involved in resolving a restored edit after an undo backspace.
pub struct RestoredEdit<'a> {
    pub prev_word: Option<&'a str>,
    pub raw_typed: &'a str,
    pub rejected: &'a str,
    pub final_committed: &'a str,
}

/// Row 1 & Row 3: Resolves an `EditingRestored` word after an autocorrect undo (`1x BackSpace`).
/// - If `final == rejected`: `Self-Confirm Cancel` (proves BackSpace was an accident!).
/// - If `final == raw_typed`: delegates to `record_undo_keep_verbatim` (`1x` immediate permanent
///   blocklist for non-curated pairs + session shield, staging curated/case-only pairs at `2x`;
///   promotes `raw_typed` to `personal_dict` at `2x`).
/// - If `final` is a 3rd word (`fomr -> foam -> BS -> form`): `1x` immediate permanent `blocklist(fomr, foam)`
///   (curated contraction pairs stage at `2x` instead, see `reject_pair_permanently`)
///   plus routes `(fomr -> form)` through the `2x` guarded manual-edit learner.
pub fn resolve_restored_edit(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    prev_word: Option<&str>,
    raw_typed: &str,
    rejected: &str,
    final_committed: &str,
) -> Vec<LearnEvent> {
    resolve_restored_edit_inner(
        0,
        store,
        lexicon,
        None,
        lang,
        AppProfile::Prose,
        RestoredEdit {
            prev_word,
            raw_typed,
            rejected,
            final_committed,
        },
    )
}

/// Profile- and oracle-aware variant of `resolve_restored_edit`.
/// Routes Row 2 (`final == raw_typed`) through `record_undo_keep_verbatim_in_profile`
/// and fails closed via `oracle` when `lexicon` is `None` on Row 1.
pub fn resolve_restored_edit_in_profile(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    oracle: &dyn crate::traits::VocabularyOracle,
    lang: &LangId,
    profile: AppProfile,
    edit: RestoredEdit<'_>,
) -> Vec<LearnEvent> {
    resolve_restored_edit_inner(0, store, lexicon, Some(oracle), lang, profile, edit)
}

pub fn resolve_restored_edit_in_profile_for_session(
    session_id: u64,
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    oracle: &dyn crate::traits::VocabularyOracle,
    lang: &LangId,
    profile: AppProfile,
    edit: RestoredEdit<'_>,
) -> Vec<LearnEvent> {
    resolve_restored_edit_inner(session_id, store, lexicon, Some(oracle), lang, profile, edit)
}

fn resolve_restored_edit_inner(
    session_id: u64,
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    oracle: Option<&dyn crate::traits::VocabularyOracle>,
    lang: &LangId,
    profile: AppProfile,
    edit: RestoredEdit<'_>,
) -> Vec<LearnEvent> {
    let RestoredEdit {
        prev_word,
        raw_typed,
        rejected,
        final_committed,
    } = edit;
    store.with_file_lock(|store| {
        let raw_lower = raw_typed.to_lowercase();
        let rej_lower = rejected.to_lowercase();
        let fin_lower = final_committed.to_lowercase();

        // Case-only corrections (`polish -> Polish`) compare equal once lowercased, so Row 3 would
        // swallow a deliberate keep-verbatim. Compare exact case for those pairs.
        let case_only = raw_lower == rej_lower;
        let final_is_rejected = if case_only {
            final_committed == rejected
        } else {
            fin_lower == rej_lower
        };
        let final_is_raw = if case_only {
            final_committed == raw_typed
        } else {
            fin_lower == raw_lower
        };

        // Row 3: Accidental BackSpace (`"chagnes " -> "changes " -> BS -> "changes "`)
        if final_is_rejected {
            store.resolve_pending_undo_log(
                raw_typed,
                rejected,
                UndoResolution::SelfConfirmCancelled,
            );
            return vec![LearnEvent::SelfConfirmCancelled];
        }

        // Row 2: Kept verbatim (`"hok " -> "hot " -> BS -> "hok "`)
        if final_is_raw {
            store.resolve_pending_undo_log(raw_typed, rejected, UndoResolution::KeptVerbatim);
            return vec![record_undo_keep_verbatim_in_profile_for_session(
                session_id,
                store, lexicon, lang, raw_typed, rejected, profile,
            )];
        }

        // Row 1: Deliberately edited to a 3rd word (`"fomr " -> "foam " -> BS -> "form "`).
        // Run `Delta-Span` / `MindChangeDistance` guards first so clearing a word at index 0 to write
        // a brand-new sentence (`"chagnes" -> "hello"`) or completing an early-space suffix
        // (`"prodcut" -> "product" -> BS -> "production"`) never poisons `blocklist`.
        store.resolve_pending_undo_log(
            raw_typed,
            rejected,
            UndoResolution::EditedToThird {
                final_word: final_committed.to_string(),
            },
        );
        let stat_fix_key = RuleStore::stat_key_fix(lang.as_str(), &raw_lower);
        let fix_rule_is_machine_learned = store
            .view_for(lang.as_str())
            .lookup_correction(&raw_lower)
            .is_some_and(|t| t.to_lowercase() == rej_lower)
            && store
                .state()
                .rule_stats
                .get(&stat_fix_key)
                .is_some_and(|s| s.origin.is_machine_learned());
        let ctx_rule_is_machine_learned = prev_word
            .map(|p| {
                p.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
                    .to_lowercase()
            })
            .filter(|p| !p.is_empty())
            .is_some_and(|prev_lower| {
                let stat_ctx_key = RuleStore::stat_key_ctx(&prev_lower, &raw_lower);
                store
                    .view_for(lang.as_str())
                    .lookup_context_rule(&prev_lower, &raw_lower)
                    .is_some_and(|t| t.to_lowercase() == rej_lower)
                    && store
                        .state()
                        .rule_stats
                        .get(&stat_ctx_key)
                        .is_some_and(|s| s.origin.is_machine_learned())
            });
        let from_machine_learned_rule = fix_rule_is_machine_learned || ctx_rule_is_machine_learned;
        let ambiguous_competitor = !from_machine_learned_rule
            && is_ambiguous_competitor(
                store,
                lexicon,
                lang,
                &raw_lower,
                &rej_lower,
                &fin_lower,
                case_only,
            );

        let learn_cfg = store.learning_config().clone();
        if !learn_cfg.allows_fix_learning() {
            if ambiguous_competitor {
                store.record_pair_cooldown_for_session(session_id, lang.as_str(), &raw_lower, &rej_lower);
            } else if !fin_lower.is_empty() {
                store.add_session_pair_block_for_session(session_id, lang.as_str(), &raw_lower, &rej_lower);
            }
            return vec![LearnEvent::None];
        }
        if ambiguous_competitor {
            store.record_pair_cooldown_for_session(session_id, lang.as_str(), &raw_lower, &rej_lower);
            return vec![LearnEvent::None];
        }
        let edit_ev = match (lexicon, oracle) {
            (None, Some(oracle)) => record_manual_edit_with_oracle(
                store,
                oracle,
                lang,
                prev_word,
                raw_typed,
                final_committed,
            ),
            _ => record_manual_edit_for_session(session_id, store, lexicon, lang, prev_word, raw_typed, final_committed),
        };
        if matches!(
            edit_ev,
            LearnEvent::Ignored(
                SkipReason::DeltaSpanRewrite
                    | SkipReason::MindChangeDistance
                    | SkipReason::InvalidToken
                    | SkipReason::TargetNotValidWord
            )
        ) {
            return vec![edit_ev];
        }
        store.sync_state_before_write();
        store.penalize_motor_edit(&raw_lower, &rej_lower);
        let pair_blocked = if from_machine_learned_rule
            || maybe_demote_misfiring_machine_rule(session_id, store, lang, prev_word, &raw_lower, &rej_lower)
        {
            store.add_permanent_block_for_session(session_id, lang.as_str(), &raw_lower, &rej_lower);
            true
        } else {
            store.add_session_pair_block_for_session(session_id, lang.as_str(), &raw_lower, &rej_lower);
            reject_pair_permanently_with_min(session_id, store, lexicon, lang, &raw_lower, &rej_lower, 2)
        };
        let rej_in_lexicon = lexicon.is_some_and(|l| is_lexicon_known_word(l, &rej_lower));
        if !rej_in_lexicon && store.is_explicit_personal_word(lang, &rej_lower) {
            let demote_key = format!("demote:{}:{}", lang.as_str(), rej_lower);
            let now_ms = current_epoch_ms();
            let (cnt, _) = {
                let st = store.state_mut();
                LearnerState::bump_staged_with_ttl(
                    &mut st.staged_undo_keep,
                    &mut st.staged_timestamps_ms,
                    &demote_key,
                    "undo",
                    1,
                    now_ms,
                    learn_cfg.staged_ttl_days,
                )
            };
            if cnt >= learn_cfg.fix_threshold.max(1) {
                store.state_mut().staged_undo_keep.remove(&demote_key);
                store
                    .state_mut()
                    .staged_timestamps_ms
                    .remove(&format!("undo:{demote_key}"));
                store.remove_personal_word(lang, &rej_lower);
            }
            let _ = store.flush_state();
        }
        let mut events = vec![edit_ev];
        if pair_blocked {
            events.insert(
                0,
                LearnEvent::BlockedPairPermanent {
                    typed: raw_lower,
                    rejected: rej_lower,
                },
            );
        }
        events
    })
}

/// Row 4 & Row 6: Evaluates a manual edit (`orig -> fixed`) through `Delta-Span Check` + Guards 1–3,
/// and logs the `1x, 2x, 3x+` manual backspace fix attempt.
pub fn record_manual_edit(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    prev_word: Option<&str>,
    orig_raw: &str,
    fixed_raw: &str,
) -> LearnEvent {
    record_manual_edit_for_session(0, store, lexicon, lang, prev_word, orig_raw, fixed_raw)
}

pub fn record_manual_edit_for_session(
    session_id: u64,
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    prev_word: Option<&str>,
    orig_raw: &str,
    fixed_raw: &str,
) -> LearnEvent {
    store.with_file_lock(|store| {
        let ev = record_manual_edit_inner(session_id, store, lexicon, lang, prev_word, orig_raw, fixed_raw);
        let label = match &ev {
            LearnEvent::StagedCorrection { count, .. } => Some(format!("staged ({count}x)")),
            LearnEvent::GraduatedCorrection { .. } => Some("graduated".to_string()),
            LearnEvent::GraduatedPersonalWord { .. } => Some("graduated_case".to_string()),
            LearnEvent::BlockedPairPermanent { .. } => Some("graduated_uncase".to_string()),
            LearnEvent::StagedContextCorrection { count, .. } => {
                Some(format!("staged_context ({count}x)"))
            }
            LearnEvent::GraduatedContextCorrection { .. } => Some("graduated_context".to_string()),
            LearnEvent::Ignored(
                reason @ (SkipReason::TargetNotValidWord
                | SkipReason::DeltaSpanRewrite
                | SkipReason::MindChangeDistance
                | SkipReason::ValidWordNoContext
                | SkipReason::WeakContextAsymmetry),
            ) => Some(format!("skipped:{}", reason.as_str())),
            _ => None,
        };
        if let Some(outcome_str) = label {
            store.log_manual_backspace_fix(orig_raw, fixed_raw, &outcome_str);
        }
        ev
    })
}

/// Fail-closed oracle-backed variant of `record_manual_edit` used when no `PackLexicon` is loaded.
pub fn record_manual_edit_with_oracle(
    store: &mut RuleStore,
    oracle: &dyn crate::traits::VocabularyOracle,
    lang: &LangId,
    prev_word: Option<&str>,
    orig_raw: &str,
    fixed_raw: &str,
) -> LearnEvent {
    let fixed_lower = fixed_raw.trim().to_lowercase();
    if oracle.check_word(&fixed_lower) == crate::traits::WordValidity::Unavailable {
        let ev = LearnEvent::Ignored(SkipReason::TargetNotValidWord);
        store.with_file_lock(|store| {
            store.log_manual_backspace_fix(
                orig_raw,
                fixed_raw,
                &format!("skipped:{}", SkipReason::TargetNotValidWord.as_str()),
            );
        });
        return ev;
    }
    record_manual_edit(store, None, lang, prev_word, orig_raw, fixed_raw)
}

fn is_intentional_cased_token(trimmed: &str) -> bool {
    let alpha: Vec<char> = trimmed.chars().filter(|c| c.is_alphabetic()).collect();
    if alpha.len() < 2 {
        return false;
    }
    let has_upper = alpha.iter().any(|c| c.is_uppercase());
    let has_lower = alpha.iter().any(|c| c.is_lowercase());
    let looks_like_shift_slip = alpha[0].is_uppercase()
        && alpha[1].is_uppercase()
        && alpha.iter().skip(2).any(|c| c.is_lowercase());
    has_upper && has_lower && !looks_like_shift_slip
}

fn record_manual_edit_inner(
    session_id: u64,
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    prev_word: Option<&str>,
    orig_raw: &str,
    fixed_raw: &str,
) -> LearnEvent {
    if !store.learning_config().allows_fix_learning() {
        return LearnEvent::None;
    }
    let orig_trimmed = orig_raw.trim();
    let fixed_trimmed = fixed_raw.trim();
    let orig_lower = orig_trimmed.to_lowercase();
    let fixed_lower = fixed_trimmed.to_lowercase();

    if orig_lower == fixed_lower {
        if orig_trimmed != fixed_trimmed
            && is_prose_word_token(&fixed_lower)
            && fixed_lower.chars().count() >= 2
            && is_intentional_cased_token(fixed_trimmed)
        {
            let target_has_non_ascii = fixed_lower
                .chars()
                .any(|c| !c.is_ascii() && c.is_alphabetic());
            if lang.as_str() == "vi" && !target_has_non_ascii {
                return LearnEvent::None;
            }
            let has_internal_upper = fixed_trimmed.chars().skip(1).any(char::is_uppercase);
            let active_lex = lexicon;
            let is_tech_word = active_lex.is_some_and(|l| {
                l.lookup_proper_noun(&fixed_lower).is_none()
                    && l.lookup_word(&fixed_lower).is_some_and(|m| m.is_tech())
            });
            let is_blocked_proper = active_lex.is_some_and(|l| {
                l.lookup_proper_noun(&fixed_lower)
                    .is_some_and(|p| p == fixed_trimmed)
            }) && store.is_pair_blocked(&fixed_lower, &fixed_lower);
            let is_non_lex_word = active_lex.is_none_or(|l| {
                !is_lexicon_known_word(l, &fixed_lower)
                    && l.lookup_known_typos(&fixed_lower).is_none()
            });
            let is_stretch = !store.is_personal_word(&fixed_lower)
                && is_expressive_stretch(&fixed_lower, |w| {
                    store.is_personal_word(w)
                        || active_lex.is_some_and(|l| is_lexicon_known_word(l, w))
                });
            if !is_stretch
                && (has_internal_upper || is_tech_word || is_blocked_proper || is_non_lex_word)
                && !is_lexicon_offensive_word(active_lex, &fixed_lower)
            {
                store.reload_if_modified();
                let learn_cfg = store.learning_config().clone();
                let now_ms = current_epoch_ms();
                if is_non_lex_word
                    && !store.is_personal_word(&fixed_lower)
                    && learn_cfg.mode == LearningMode::Full
                    && learn_cfg.unknown_threshold > 0
                {
                    store.add_session_word_shield_for_session(session_id, lang.as_str(), &fixed_lower);
                    let unk_key = format!("{}:{fixed_lower}", lang.as_str());
                    let preload = learn_cfg.unknown_threshold.saturating_sub(1);
                    if preload > 0 {
                        let st = store.state_mut();
                        LearnerState::bump_staged_with_ttl(
                            &mut st.untouched_unknowns,
                            &mut st.staged_timestamps_ms,
                            &unk_key,
                            "unk",
                            preload,
                            now_ms,
                            learn_cfg.staged_ttl_days,
                        );
                    }
                    store
                        .state_mut()
                        .staged_personal_canonical
                        .insert(unk_key, fixed_trimmed.to_string());
                }
                let case_key = format!("case:{}:{fixed_lower}", lang.as_str());
                let (count, _) = {
                    let st = store.state_mut();
                    LearnerState::bump_staged_with_ttl(
                        &mut st.staged_corrections,
                        &mut st.staged_timestamps_ms,
                        &case_key,
                        "corr",
                        1,
                        now_ms,
                        learn_cfg.staged_ttl_days,
                    )
                };
                if count >= learn_cfg.fix_threshold.max(1) {
                    clear_pair_rejection(
                        store,
                        lexicon,
                        lang,
                        &fixed_lower,
                        fixed_trimmed,
                    );
                    let undo_key = format!("{}:{fixed_lower}->{fixed_lower}", lang.as_str());
                    let uncase_key = format!("uncase:{}:{fixed_lower}", lang.as_str());
                    {
                        let st = store.state_mut();
                        st.staged_undo_keep.remove(&undo_key);
                        st.staged_timestamps_ms.remove(&format!("undo:{undo_key}"));
                        st.staged_corrections.remove(&case_key);
                        st.staged_timestamps_ms.remove(&format!("corr:{case_key}"));
                        st.staged_corrections.remove(&uncase_key);
                        st.staged_timestamps_ms
                            .remove(&format!("corr:{uncase_key}"));
                    }
                    if !is_blocked_proper {
                        store.add_personal_word_with_stage_for_session(session_id, 
                            lang,
                            fixed_trimmed,
                            "case_fix_2x",
                        );
                        store.clear_untouched_unknown(lang, &fixed_lower);
                    }
                    let _ = store.flush_state();
                    return LearnEvent::GraduatedPersonalWord {
                        lang: lang.0.clone(),
                        word: fixed_trimmed.to_string(),
                    };
                }
                let _ = store.flush_state();
                return LearnEvent::StagedCorrection {
                    lang: lang.0.clone(),
                    orig: orig_trimmed.to_string(),
                    fixed: fixed_trimmed.to_string(),
                    count,
                };
            }
        } else if orig_trimmed != fixed_trimmed
            && is_prose_word_token(&fixed_lower)
            && fixed_lower.chars().count() >= 2
            && orig_trimmed.chars().any(char::is_uppercase)
            && !fixed_trimmed.chars().any(char::is_uppercase)
        {
            let target_has_non_ascii = fixed_lower
                .chars()
                .any(|c| !c.is_ascii() && c.is_alphabetic());
            if lang.as_str() == "vi" && !target_has_non_ascii {
                return LearnEvent::None;
            }
            if store.is_pinned(&fixed_lower) {
                return LearnEvent::None;
            }
            let active_lex = lexicon;
            let personal_target_lang = if lang.as_str() != "en"
                && !store
                    .compiled()
                    .lang_personal_dict
                    .get(lang.as_str())
                    .is_some_and(|s| s.contains(&fixed_lower))
                && store.compiled().personal_dict.contains(&fixed_lower)
            {
                LangId::en()
            } else {
                lang.clone()
            };
            let personal_canon_upper = store
                .lookup_personal_canonical_for(&personal_target_lang, &fixed_lower)
                .filter(|c| c.chars().any(char::is_uppercase))
                .map(str::to_string);
            let curated_proper_active = active_lex
                .is_some_and(|l| l.lookup_proper_noun(&fixed_lower).is_some())
                && !store.is_pair_blocked(&fixed_lower, &fixed_lower);
            let staged_canon_active = store
                .state()
                .staged_personal_canonical
                .contains_key(&format!("{}:{fixed_lower}", lang.as_str()))
                || store
                    .state()
                    .staged_corrections
                    .contains_key(&format!("case:{}:{fixed_lower}", lang.as_str()));

            if personal_canon_upper.is_some() || curated_proper_active || staged_canon_active {
                store.reload_if_modified();
                store.add_session_word_shield_for_session(session_id, lang.as_str(), &fixed_lower);
                store.add_session_pair_block_for_session(session_id, lang.as_str(), &fixed_lower, &fixed_lower);
                let canon_key = format!("{}:{fixed_lower}", lang.as_str());
                let case_key = format!("case:{}:{fixed_lower}", lang.as_str());
                {
                    let st = store.state_mut();
                    st.staged_personal_canonical.remove(&fixed_lower);
                    st.staged_personal_canonical.remove(&canon_key);
                    st.staged_corrections.remove(&case_key);
                    st.staged_timestamps_ms.remove(&format!("corr:{case_key}"));
                }
                if personal_canon_upper
                    .as_deref()
                    .is_some_and(|c| !allows_personal_proper_case(active_lex, &fixed_lower, c))
                {
                    store.remove_personal_word(&personal_target_lang, &fixed_lower);
                    store.add_permanent_block_for_session(session_id, lang.as_str(), &fixed_lower, &fixed_lower);
                    let _ = store.flush_state();
                    return LearnEvent::BlockedPairPermanent {
                        typed: fixed_lower.clone(),
                        rejected: fixed_lower,
                    };
                }
                let learn_cfg = store.learning_config().clone();
                let now_ms = current_epoch_ms();
                let uncase_key = format!("uncase:{}:{fixed_lower}", lang.as_str());
                let (count, _) = {
                    let st = store.state_mut();
                    LearnerState::bump_staged_with_ttl(
                        &mut st.staged_corrections,
                        &mut st.staged_timestamps_ms,
                        &uncase_key,
                        "corr",
                        1,
                        now_ms,
                        learn_cfg.staged_ttl_days,
                    )
                };
                if count >= learn_cfg.fix_threshold.max(1) {
                    {
                        let st = store.state_mut();
                        st.staged_corrections.remove(&uncase_key);
                        st.staged_timestamps_ms
                            .remove(&format!("corr:{uncase_key}"));
                    }
                    if active_lex.is_some_and(|l| {
                        l.contains_any_variant_or_elided(&fixed_lower)
                            && !l.lookup_word(&fixed_lower).is_some_and(|m| m.is_tech())
                    }) {
                        store.remove_personal_word(&personal_target_lang, &fixed_lower);
                    } else {
                        store.downgrade_personal_word_case(&personal_target_lang, &fixed_lower);
                    }
                    store.add_permanent_block_for_session(session_id, lang.as_str(), &fixed_lower, &fixed_lower);
                    let _ = store.flush_state();
                    return LearnEvent::BlockedPairPermanent {
                        typed: fixed_lower.clone(),
                        rejected: fixed_lower,
                    };
                }
                let _ = store.flush_state();
                return LearnEvent::StagedCorrection {
                    lang: lang.0.clone(),
                    orig: orig_trimmed.to_string(),
                    fixed: fixed_trimmed.to_string(),
                    count,
                };
            }
        }
        return LearnEvent::Ignored(SkipReason::SameWord);
    }
    if !is_prose_word_token(&orig_lower) || !is_prose_word_token(&fixed_lower) {
        return LearnEvent::Ignored(SkipReason::InvalidToken);
    }

    let orig_chars: Vec<char> = orig_lower.chars().collect();
    let fixed_chars: Vec<char> = fixed_lower.chars().collect();
    if fixed_chars.len() < 2 {
        return LearnEvent::Ignored(SkipReason::InvalidToken);
    }

    // Keep manual edits in the active keyboard language so English accented words (`"cafe" -> "café"`)
    // graduate under `[corrections]` and retain Guard 2 valid-word protection (`"resume" -> "résumé"`).
    let target_has_non_ascii = fixed_chars
        .iter()
        .any(|c| !c.is_ascii() && c.is_alphabetic());
    // In `fcitx5-lotus` (`lang == "vi"`), `PreInputMethod` only observes raw ASCII Telex keys (`"nhir" -> "nhi"`,
    // `"maf" -> "ma"`, `"quas" -> "qua"`). Never learn pure-ASCII Telex key edits as `[lang.vi.corrections]`.
    if lang.as_str() == "vi" && !target_has_non_ascii {
        return LearnEvent::None;
    }

    // Sync any external edits to `rules.toml` / `learner_state.json` BEFORE mutating in-memory
    // staging maps or flushing state so concurrent CLI commands are never clobbered.
    store.reload_if_modified();

    // Length & Delta-Span Check (`XXYYY -> XXZZZZ` suffix/idea rewrite rejection)
    if orig_chars.len().abs_diff(fixed_chars.len()) > 2 {
        store.record_skipped_if_logging(
            lang.as_str(),
            prev_word,
            &orig_lower,
            &fixed_lower,
            SkipReason::DeltaSpanRewrite.as_str(),
        );
        return LearnEvent::Ignored(SkipReason::DeltaSpanRewrite);
    }

    // Compare on diacritic-folded Latin base chars so adding Vietnamese/accents (`"dak" -> "Đắk"`,
    // `"duoc" -> "được"`, `"cafe" -> "café"`) measures base-key similarity (`dl = 0`), while still
    // rejecting unrelated Vietnamese/English mind changes (`"dak" -> "không"` has `dl = 5`).
    let cmp_orig_chars: Vec<char> = orig_chars
        .iter()
        .copied()
        .map(fold_latin_diacritic)
        .collect();
    let cmp_fixed_chars: Vec<char> = fixed_chars
        .iter()
        .copied()
        .map(fold_latin_diacritic)
        .collect();
    let cmp_orig_str: String = cmp_orig_chars.iter().collect();
    let cmp_fixed_str: String = cmp_fixed_chars.iter().collect();

    let (rem_orig, rem_fixed) = strip_affixes(&cmp_orig_chars, &cmp_fixed_chars);
    if rem_orig.len().abs_diff(rem_fixed.len()) > 2 {
        store.record_skipped_if_logging(
            lang.as_str(),
            prev_word,
            &orig_lower,
            &fixed_lower,
            SkipReason::DeltaSpanRewrite.as_str(),
        );
        return LearnEvent::Ignored(SkipReason::DeltaSpanRewrite);
    }

    // Reject prefix truncation by >= 2 non-bounce chars (`wantto -> want`, `haveto -> have`)
    // that results from deleting word 2 after forgetting a space.
    if orig_chars.len() > fixed_chars.len() && orig_chars.starts_with(&fixed_chars) {
        let deleted = &orig_chars[fixed_chars.len()..];
        let is_repeat_bounce = fixed_chars
            .last()
            .copied()
            .is_some_and(|lf| deleted.iter().all(|&c| c == lf));
        if deleted.len() >= 2 && !is_repeat_bounce {
            store.record_skipped_if_logging(
                lang.as_str(),
                prev_word,
                &orig_lower,
                &fixed_lower,
                SkipReason::DeltaSpanRewrite.as_str(),
            );
            return LearnEvent::Ignored(SkipReason::DeltaSpanRewrite);
        }
    }

    // Guard 1: Whole-word similarity + Stripped Delta-Span overlap
    let max_len = cmp_orig_chars.len().max(cmp_fixed_chars.len());
    let whole_dl = damerau_levenshtein_chars(&cmp_orig_str, &cmp_fixed_str);
    let whole_overlap = char_multiset_overlap(&cmp_orig_chars, &cmp_fixed_chars);

    let max_allowed_dl = if max_len <= 4 {
        1
    } else if max_len <= 7 {
        2
    } else if whole_overlap >= 0.85 {
        4
    } else {
        3
    };

    if whole_dl > max_allowed_dl {
        store.record_skipped_if_logging(
            lang.as_str(),
            prev_word,
            &orig_lower,
            &fixed_lower,
            SkipReason::MindChangeDistance.as_str(),
        );
        return LearnEvent::Ignored(SkipReason::MindChangeDistance);
    }

    if rem_orig.len() >= 2 && rem_fixed.len() >= 2 {
        let rem_orig_str: String = rem_orig.iter().collect();
        let rem_fixed_str: String = rem_fixed.iter().collect();
        let delta_dl = damerau_levenshtein_chars(&rem_orig_str, &rem_fixed_str);
        let delta_overlap = char_multiset_overlap(rem_orig, rem_fixed);
        if delta_dl > 1 && delta_overlap < 0.50 {
            store.record_skipped_if_logging(
                lang.as_str(),
                prev_word,
                &orig_lower,
                &fixed_lower,
                SkipReason::DeltaSpanRewrite.as_str(),
            );
            return LearnEvent::Ignored(SkipReason::DeltaSpanRewrite);
        }
    }

    let active_lex = lexicon;
    if is_lexicon_offensive_word(active_lex, &fixed_lower) {
        store.record_skipped_if_logging(
            lang.as_str(),
            prev_word,
            &orig_lower,
            &fixed_lower,
            SkipReason::TargetNotValidWord.as_str(),
        );
        return LearnEvent::Ignored(SkipReason::TargetNotValidWord);
    }

    // Target word validity check (prevents learning a typo-to-typo edit like `fomr -> fomrr`
    // or promoting a known typo like `recieve` into `personal_dict`).
    let mut target_is_novel_unknown = false;
    if let Some(lex) = active_lex {
        if !is_lexicon_known_word(lex, &fixed_lower)
            && !store.is_personal_word(&fixed_lower)
        {
            let is_key_bounce_extension = fixed_lower.starts_with(&orig_lower)
                && fixed_chars.len() == orig_chars.len() + 1
                && fixed_chars.last() == orig_chars.last();
            let is_stretch = is_expressive_stretch(&fixed_lower, |w| {
                store.is_personal_word(w) || is_lexicon_known_word(lex, w)
            });
            if fixed_chars.len() < 4
                || is_key_bounce_extension
                || is_stretch
                || lex.lookup_known_typos(&fixed_lower).is_some()
                || (lang.as_str() == "en"
                    && fixed_lower.len() >= 4
                    && fixed_lower.is_ascii()
                    && is_unswitched_vi_telex_oov(store, &fixed_lower))
            {
                store.record_skipped_if_logging(
                    lang.as_str(),
                    prev_word,
                    &orig_lower,
                    &fixed_lower,
                    SkipReason::TargetNotValidWord.as_str(),
                );
                return LearnEvent::Ignored(SkipReason::TargetNotValidWord);
            }
            target_is_novel_unknown = true;
        }
    }

    // Guard 2: Valid-Word Shield (`"form" -> "from"` must NEVER learn as a global unigram rule!).
    // Core lexicon words are permanently shielded; `personal_dict`-only words can be un-dictionaried
    // if the user manually fixes them into another word `2x`.
    let orig_in_lexicon = active_lex.is_some_and(|l| is_lexicon_known_word(l, &orig_lower));
    let learn_cfg = store.learning_config().clone();
    let now_ms = current_epoch_ms();

    if !orig_in_lexicon {
        if orig_chars.len() < 2 {
            return LearnEvent::None;
        }
        // If `orig_lower` previously had a `1x` undo-keep shield (e.g. an accidental `1x` undo on `"forn"`),
        // manually fixing `orig_lower -> fixed_lower` immediately clears that undo shield.
        store.clear_undo_shield(lang, &orig_lower);

        // Track `trouble_words` prior so future similar smashes near `fixed_lower` get a tie-break boost
        *store
            .state_mut()
            .trouble_words
            .entry(fixed_lower.clone())
            .or_insert(0) += 1;

        let is_inflection = store
            .plugin_config::<InflectionPairHook>("inflection_pair")
            .is_some_and(|hook| (hook.0)(&orig_lower, &fixed_lower) || (hook.0)(&fixed_lower, &orig_lower));
        if learn_cfg.allows_fix_learning()
            && !is_inflection
            && !is_grammar_suffix_edit(&orig_lower, &fixed_lower)
        {
            store.record_motor_edit(&orig_lower, &fixed_lower);
        }

        // Preserve target casing only when explicitly non-ASCII (`"Đắk"`), mixed-case
        // (`"PyTorch"`, `"FastAPI"`), novel OOV (`"Hyprland"`), lexicon tech (`FLAG_TECH`),
        // or an unblocked curated proper noun — never sentence-start TitleCase on ordinary prose!
        let fixed_trimmed = fixed_raw.trim();
        let can_personal_case = is_intentional_cased_token(fixed_trimmed)
            && allows_personal_proper_case(active_lex, &fixed_lower, fixed_trimmed);
        let curated_proper = active_lex
            .and_then(|l| l.lookup_proper_noun(&fixed_lower))
            .filter(|_| !store.is_pair_blocked(&fixed_lower, &fixed_lower));
        let target_to_save = if target_has_non_ascii || can_personal_case {
            fixed_trimmed.to_string()
        } else if let Some(proper) = curated_proper {
            proper.to_string()
        } else {
            fixed_lower.clone()
        };

        if target_is_novel_unknown {
            store.add_session_word_shield_for_session(session_id, lang.as_str(), &fixed_lower);
            if learn_cfg.mode == LearningMode::Full && learn_cfg.unknown_threshold > 0 {
                let unk_key = format!("{}:{}", lang.as_str(), fixed_lower);
                if target_to_save.chars().any(char::is_uppercase) {
                    store
                        .state_mut()
                        .staged_personal_canonical
                        .insert(unk_key.clone(), target_to_save.clone());
                }
                let preload = learn_cfg.unknown_threshold.saturating_sub(1).max(1);
                let unk_cnt = {
                    let st = store.state_mut();
                    LearnerState::bump_staged_with_ttl(
                        &mut st.untouched_unknowns,
                        &mut st.staged_timestamps_ms,
                        &unk_key,
                        "unk",
                        preload,
                        now_ms,
                        learn_cfg.staged_ttl_days,
                    )
                    .0
                };
                if unk_cnt >= learn_cfg.unknown_threshold {
                    store.add_personal_word_with_stage_for_session(session_id, 
                        lang,
                        &target_to_save,
                        "personal_promoted_2x",
                    );
                    store.clear_untouched_unknown(lang, &fixed_lower);
                }
            }
        }

        let stage_key = format!(
            "{}:{}->{}",
            lang.as_str(),
            orig_lower,
            fixed_lower
        );
        let (count, _) = {
            let st = store.state_mut();
            LearnerState::bump_staged_with_ttl(
                &mut st.staged_corrections,
                &mut st.staged_timestamps_ms,
                &stage_key,
                "corr",
                1,
                now_ms,
                learn_cfg.staged_ttl_days,
            )
        };

        if count >= learn_cfg.fix_threshold.max(1) {
            {
                let st = store.state_mut();
                st.staged_corrections.remove(&stage_key);
                st.staged_timestamps_ms
                    .remove(&format!("corr:{stage_key}"));
            }
            if store.is_explicit_personal_word(lang, &orig_lower) {
                store.remove_personal_word(lang, &orig_lower);
            }
            if (target_is_novel_unknown || can_personal_case)
                && !store.is_personal_word(&fixed_lower)
            {
                store.add_personal_word_with_stage_for_session(session_id, 
                    lang,
                    &target_to_save,
                    "personal_promoted_2x",
                );
                store.clear_untouched_unknown(lang, &fixed_lower);
            }
            store.add_correction(lang, &orig_lower, &target_to_save);
            // Graduation is strictly stronger evidence than any earlier rejection of the same
            // pair — clear its blocklist entry so the new rule actually fires.
            clear_pair_rejection(
                store,
                lexicon,
                lang,
                &orig_lower,
                &target_to_save,
            );
            let _ = store.flush_state();
            return LearnEvent::GraduatedCorrection {
                lang: lang.0.clone(),
                orig: orig_lower,
                fixed: target_to_save,
            };
        }
        if !target_is_novel_unknown && store.is_pair_blocked(&orig_lower, &fixed_lower) {
            clear_pair_rejection(
                store,
                lexicon,
                lang,
                &orig_lower,
                &target_to_save,
            );
        }
        let _ = store.flush_state();
        return LearnEvent::StagedCorrection {
            lang: lang.0.clone(),
            orig: orig_lower,
            fixed: target_to_save,
            count,
        };
    }

    // Guard 3: Contextual Bigram Asymmetry Shield (`"sent form" -> "sent from"`)
    let Some(prev_raw) = prev_word else {
        store.record_skipped_if_logging(
            lang.as_str(),
            None,
            &orig_lower,
            &fixed_lower,
            SkipReason::ValidWordNoContext.as_str(),
        );
        return LearnEvent::Ignored(SkipReason::ValidWordNoContext);
    };
    let prev_lower = prev_raw.trim().to_lowercase();
    if prev_lower.is_empty() {
        return LearnEvent::Ignored(SkipReason::ValidWordNoContext);
    }

    if let Some(lex) = active_lex {
        let bg_orig = lex.bigram_score(&prev_lower, &orig_lower);
        let bg_fixed = lex.bigram_score(&prev_lower, &fixed_lower);
        if bg_orig >= 0.25 || bg_fixed < 0.50 || (bg_fixed - bg_orig) < 0.35 {
            store.record_skipped_if_logging(
                lang.as_str(),
                Some(&prev_lower),
                &orig_lower,
                &fixed_lower,
                SkipReason::WeakContextAsymmetry.as_str(),
            );
            return LearnEvent::Ignored(SkipReason::WeakContextAsymmetry);
        }
    }

    let ctx_key = format!("{prev_lower}|{orig_lower}->{fixed_lower}");
    let (count, _) = {
        let st = store.state_mut();
        LearnerState::bump_staged_with_ttl(
            &mut st.staged_context,
            &mut st.staged_timestamps_ms,
            &ctx_key,
            "ctx",
            1,
            now_ms,
            learn_cfg.staged_ttl_days,
        )
    };
    if count >= learn_cfg.fix_threshold.max(1) {
        {
            let st = store.state_mut();
            st.staged_context.remove(&ctx_key);
            st.staged_timestamps_ms.remove(&format!("ctx:{ctx_key}"));
        }
        store.add_context_correction(&prev_lower, &orig_lower, &fixed_lower);
        // Same as the plain graduation above: a stale rejection of this pair must not shadow
        // the newly graduated context correction.
        clear_pair_rejection(store, lexicon, lang, &orig_lower, &fixed_lower);
        let _ = store.flush_state();
        LearnEvent::GraduatedContextCorrection {
            prev: prev_lower,
            orig: orig_lower,
            fixed: fixed_lower,
        }
    } else {
        let _ = store.flush_state();
        LearnEvent::StagedContextCorrection {
            prev: prev_lower,
            orig: orig_lower,
            fixed: fixed_lower,
            count,
        }
    }
}

fn preview_bump_with_ttl(
    map: &std::collections::BTreeMap<String, u32>,
    timestamps: &std::collections::BTreeMap<String, u64>,
    key: &str,
    ns_prefix: &str,
    delta: u32,
    now_ms: u64,
    ttl_days: u32,
) -> (u32, bool) {
    let ns_key = format!("{ns_prefix}:{key}");
    let expired = ttl_days > 0
        && timestamps.get(&ns_key).is_some_and(|&ts| {
            now_ms > ts && (now_ms - ts) > u64::from(ttl_days).saturating_mul(86_400_000)
        });
    let base = if expired {
        0
    } else {
        map.get(key).copied().unwrap_or(0)
    };
    (base.saturating_add(delta), expired)
}

pub fn plan_untouched_unknown(
    store: &RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    word_raw: &str,
    now_ms: u64,
) -> LearnerPlan {
    let word_trimmed = word_raw.trim();
    let lower = word_trimmed.to_lowercase();
    let char_count = lower.chars().count();
    if char_count < 2 || !is_prose_word_token(&lower) {
        return LearnerPlan::default();
    }

    let learn_cfg = store.learning_config();
    if learn_cfg.mode != LearningMode::Full || learn_cfg.unknown_threshold == 0 {
        return LearnerPlan::default();
    }
    if is_lexicon_offensive_word(lexicon, &lower) {
        return LearnerPlan::default();
    }

    // Never pollute `personal_dict` with expressive stretches (`soooo`, `trờiiii`)
    if is_expressive_stretch(&lower, |w| {
        store.is_personal_word(w) || lexicon.is_some_and(|l| is_lexicon_known_word(l, w))
    }) {
        return LearnerPlan::default();
    }

    let has_upper = word_trimmed.chars().any(char::is_uppercase);
    let has_internal_upper = word_trimmed.chars().skip(1).any(char::is_uppercase);
    let is_cased_tech_word = has_upper
        && lexicon.is_some_and(|l| {
            l.lookup_proper_noun(&lower).is_none()
                && l.lookup_word(&lower).is_some_and(|m| m.is_tech())
        });

    if store.is_personal_word(&lower) {
        let canon = if lang.as_str() != "en" {
            store
                .compiled()
                .lang_personal_dict_canonical
                .get(lang.as_str())
                .and_then(|m| m.get(&lower))
                .or_else(|| store.compiled().personal_dict_canonical.get(&lower))
        } else {
            store.compiled().personal_dict_canonical.get(&lower)
        };
        if is_intentional_cased_token(word_trimmed)
            && allows_personal_proper_case(lexicon, &lower, word_trimmed)
            && canon.is_none_or(|c| !c.chars().any(char::is_uppercase))
        {
            let target_lang = if lang.as_str() != "en"
                && !store.is_explicit_personal_word(lang, &lower)
                && store.compiled().personal_dict.contains(&lower)
            {
                LangId::en()
            } else {
                lang.clone()
            };
            let up_key = format!("case_upgrade:{}:{}", target_lang.as_str(), lower);
            let (cnt, _) = preview_bump_with_ttl(
                &store.state().untouched_unknowns,
                &store.state().staged_timestamps_ms,
                &up_key,
                "unk",
                1,
                now_ms,
                learn_cfg.staged_ttl_days,
            );
            if cnt >= learn_cfg.fix_threshold.max(1) {
                return LearnerPlan {
                    events: vec![LearnEvent::GraduatedPersonalWord {
                        lang: target_lang.0.clone(),
                        word: word_trimmed.to_string(),
                    }],
                    ops: vec![
                        LearnOp::ClearUntouchedUnknownKey { key: up_key },
                        LearnOp::AddPersonalWordWithStage {
                            lang: target_lang.0,
                            word: word_trimmed.to_string(),
                            stage: "case_upgrade_2x".to_string(),
                        },
                    ],
                };
            }
            return LearnerPlan {
                events: vec![LearnEvent::StagedUntouchedUnknown {
                    lang: target_lang.0,
                    word: word_trimmed.to_string(),
                    count: cnt,
                }],
                ops: vec![LearnOp::BumpUntouchedUnknown {
                    key: up_key,
                    ttl_days: learn_cfg.staged_ttl_days,
                    set_canonical: None,
                    clear_canonical: false,
                }],
            };
        }
        return LearnerPlan::default();
    }
    if !has_internal_upper
        && !is_cased_tech_word
        && lexicon.is_some_and(|l| is_lexicon_known_word(l, &lower))
    {
        return LearnerPlan::default();
    }

    let undo_prefix = format!("{}:{}->", lang.as_str(), lower);
    let has_prior_undo = store
        .state()
        .staged_undo_keep
        .iter()
        .any(|(k, &v)| v >= 1 && k.starts_with(&undo_prefix));
    if char_count < 3 && !has_prior_undo {
        return LearnerPlan::default();
    }
    if !has_prior_undo
        && lexicon.is_some_and(|l| {
            l.lookup_known_typos(&lower).is_some()
                || l.rules().replacements.iter().any(|r| r.typed == lower)
                || l.lookup_shorthand(&lower).is_some()
        })
    {
        return LearnerPlan::default();
    }

    let key = format!("{}:{}", lang.as_str(), lower);
    let (count, was_expired) = preview_bump_with_ttl(
        &store.state().untouched_unknowns,
        &store.state().staged_timestamps_ms,
        &key,
        "unk",
        1,
        now_ms,
        learn_cfg.staged_ttl_days,
    );
    let intentional_cased = has_upper
        && is_intentional_cased_token(word_trimmed)
        && allows_personal_proper_case(lexicon, &lower, word_trimmed);
    let mut clear_canonical = was_expired;
    let mut set_canonical = None;
    if intentional_cased {
        set_canonical = Some(word_trimmed.to_string());
    } else if !has_upper {
        let lang_prefix = format!("{}:", lang.as_str());
        let target_suffix = format!("->{lower}");
        let case_key = format!("case:{}:{lower}", lang.as_str());
        let has_active_manual_fix = store.state().staged_corrections.iter().any(|(k, &v)| {
            v >= 1
                && (k == &case_key || (k.starts_with(&lang_prefix) && k.ends_with(&target_suffix)))
        });
        if !has_active_manual_fix {
            clear_canonical = true;
        }
    }

    let required_count = if has_prior_undo {
        1
    } else {
        learn_cfg.unknown_threshold
    };
    let word_to_save = if intentional_cased {
        word_trimmed.to_string()
    } else if !clear_canonical {
        store
            .state()
            .staged_personal_canonical
            .get(&key)
            .cloned()
            .unwrap_or_else(|| lower.clone())
    } else {
        lower.clone()
    };

    if count >= required_count {
        let stage = if has_prior_undo {
            "undo_keep_2x"
        } else {
            "untouched_3x"
        };
        LearnerPlan {
            events: vec![LearnEvent::GraduatedPersonalWord {
                lang: lang.0.clone(),
                word: word_to_save.clone(),
            }],
            ops: vec![
                LearnOp::AddPersonalWordWithStage {
                    lang: lang.0.clone(),
                    word: word_to_save,
                    stage: stage.to_string(),
                },
                LearnOp::ClearUntouchedUnknown {
                    lang: lang.0.clone(),
                    lower,
                },
            ],
        }
    } else {
        LearnerPlan {
            events: vec![LearnEvent::StagedUntouchedUnknown {
                lang: lang.0.clone(),
                word: word_to_save,
                count,
            }],
            ops: vec![LearnOp::BumpUntouchedUnknown {
                key,
                ttl_days: learn_cfg.staged_ttl_days,
                set_canonical,
                clear_canonical,
            }],
        }
    }
}

/// Row 5: Records an unknown word that the user typed and left untouched (`3x -> personal_dict`).
pub fn record_untouched_unknown(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    word_raw: &str,
) -> LearnEvent {
    let now_ms = current_epoch_ms();
    store
        .execute_learner_plan(0u64, lang.as_str(), None, now_ms, |s, ts| {
            plan_untouched_unknown(s, lexicon, lang, word_raw, ts)
        })
        .into_iter()
        .next()
        .unwrap_or(LearnEvent::None)
}

/// Single atomic side effect produced by a pure learner planning step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LearnOp {
    BumpTelexPassthroughCandidate {
        lower: String,
        ttl_days: u32,
    },
    BumpTelexRepair {
        lower: String,
        ttl_days: u32,
    },
    BumpUntouchedUnknown {
        key: String,
        ttl_days: u32,
        set_canonical: Option<String>,
        clear_canonical: bool,
    },
    ClearUntouchedUnknownKey {
        key: String,
    },
    ClearUntouchedUnknown {
        lang: String,
        lower: String,
    },
    AddTelexPassthrough {
        raw_ascii: String,
    },
    AddPersonalWord {
        lang: String,
        word: String,
    },
    AddPersonalWordWithStage {
        lang: String,
        word: String,
        stage: String,
    },
    AddSessionWordShield {
        lang: String,
        word: String,
    },
    AddSessionPairBlock {
        lang: String,
        typed: String,
        rejected: String,
    },
    AddPermanentBlock {
        lang: String,
        typed: String,
        rejected: String,
    },
    RecordPairCooldown {
        lang: String,
        typed: String,
        rejected: String,
    },
    RecordSpaceHabit {
        habit: SpaceHabitKind,
    },
    LogManualBackspaceFix {
        orig: String,
        fixed: String,
        outcome: String,
    },
    LogBackspaceUndo {
        typed: String,
        rejected: String,
        resolution: crate::store::UndoResolution,
    },
    ResolvePendingUndoLog {
        typed: String,
        rejected: String,
        resolution: crate::store::UndoResolution,
    },
}

impl LearnOp {
    pub fn touches_rules_toml(&self) -> bool {
        matches!(
            self,
            Self::AddTelexPassthrough { .. }
                | Self::AddPersonalWord { .. }
                | Self::AddPersonalWordWithStage { .. }
                | Self::AddPermanentBlock { .. }
        )
    }
}

/// Output of a pure learner planning function before side effects are applied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LearnerPlan {
    pub events: Vec<LearnEvent>,
    pub ops: Vec<LearnOp>,
}

impl RuleStore {
    fn apply_learn_ops_inner(
        &mut self,
        session_id: u64,
        lang: &str,
        app_id: Option<&str>,
        ops: Vec<LearnOp>,
        now_ms: u64,
    ) {
        for op in ops {
            match op {
                LearnOp::BumpTelexPassthroughCandidate { lower, ttl_days } => {
                    let st = self.state_mut();
                    LearnerState::bump_staged_with_ttl(
                        &mut st.staged_telex_passthrough,
                        &mut st.staged_timestamps_ms,
                        &lower,
                        "pt",
                        1,
                        now_ms,
                        ttl_days,
                    );
                }
                LearnOp::BumpTelexRepair { lower, ttl_days } => {
                    let st = self.state_mut();
                    LearnerState::bump_staged_with_ttl(
                        &mut st.staged_telex_repairs,
                        &mut st.staged_timestamps_ms,
                        &lower,
                        "ptrep",
                        1,
                        now_ms,
                        ttl_days,
                    );
                }
                LearnOp::BumpUntouchedUnknown {
                    key,
                    ttl_days,
                    set_canonical,
                    clear_canonical,
                } => {
                    let st = self.state_mut();
                    LearnerState::bump_staged_with_ttl(
                        &mut st.untouched_unknowns,
                        &mut st.staged_timestamps_ms,
                        &key,
                        "unk",
                        1,
                        now_ms,
                        ttl_days,
                    );
                    if clear_canonical {
                        st.staged_personal_canonical.remove(&key);
                    }
                    if let Some(canon) = set_canonical {
                        st.staged_personal_canonical.insert(key, canon);
                    }
                }
                LearnOp::ClearUntouchedUnknownKey { key } => {
                    let st = self.state_mut();
                    st.untouched_unknowns.remove(&key);
                    st.staged_timestamps_ms.remove(&format!("unk:{key}"));
                }
                LearnOp::ClearUntouchedUnknown {
                    lang: unk_lang,
                    lower,
                } => {
                    self.clear_untouched_unknown(&LangId(unk_lang), &lower);
                }
                LearnOp::AddTelexPassthrough { raw_ascii } => {
                    self.add_telex_passthrough(&raw_ascii);
                }
                LearnOp::AddPersonalWord {
                    lang: word_lang,
                    word,
                } => {
                    let lang_id = LangId(word_lang);
                    self.add_personal_word_with_stage_for_session(
                        session_id,
                        &lang_id,
                        &word,
                        "learner",
                    );
                }
                LearnOp::AddPersonalWordWithStage {
                    lang: word_lang,
                    word,
                    stage,
                } => {
                    let lang_id = LangId(word_lang);
                    self.add_personal_word_with_stage_for_session(
                        session_id, &lang_id, &word, &stage,
                    );
                }
                LearnOp::AddSessionWordShield {
                    lang: shield_lang,
                    word,
                } => {
                    self.add_session_word_shield_for_session(session_id, &shield_lang, &word);
                }
                LearnOp::AddSessionPairBlock {
                    lang: block_lang,
                    typed,
                    rejected,
                } => {
                    self.add_session_pair_block_for_session(
                        session_id,
                        &block_lang,
                        &typed,
                        &rejected,
                    );
                }
                LearnOp::AddPermanentBlock {
                    lang: block_lang,
                    typed,
                    rejected,
                } => {
                    self.add_permanent_block_for_session(session_id, &block_lang, &typed, &rejected);
                }
                LearnOp::RecordPairCooldown {
                    lang: cd_lang,
                    typed,
                    rejected,
                } => {
                    self.record_pair_cooldown_for_session(session_id, &cd_lang, &typed, &rejected);
                }
                LearnOp::RecordSpaceHabit { habit } => {
                    let _ = self.record_space_habit_unflushed(habit);
                }
                LearnOp::LogManualBackspaceFix {
                    orig,
                    fixed,
                    outcome,
                } => {
                    self.log_manual_backspace_fix_in_unflushed(
                        lang, app_id, &orig, &fixed, &outcome,
                    );
                }
                LearnOp::LogBackspaceUndo {
                    typed,
                    rejected,
                    resolution,
                } => {
                    self.log_backspace_undo_in_unflushed(
                        lang, app_id, &typed, &rejected, resolution,
                    );
                }
                LearnOp::ResolvePendingUndoLog {
                    typed,
                    rejected,
                    resolution,
                } => {
                    self.resolve_pending_undo_log_in_unflushed(
                        Some(lang),
                        app_id,
                        &typed,
                        &rejected,
                        resolution,
                    );
                }
            }
        }
    }

    pub fn apply_learn_ops(
        &mut self,
        session_id: u64,
        lang: &str,
        app_id: Option<&str>,
        ops: Vec<LearnOp>,
        now_ms: u64,
    ) {
        if ops.is_empty() {
            return;
        }
        if self.flush_policy() == crate::store::FlushPolicy::Deferred
            && self.has_background_flush_worker()
            && self.lock_depth() == 0
            && !ops.iter().any(LearnOp::touches_rules_toml)
        {
            self.mutate_state_passive(|this| {
                this.apply_learn_ops_inner(session_id, lang, app_id, ops, now_ms);
            });
            return;
        }
        self.with_file_lock(|this| {
            this.reload_if_modified();
            this.sync_state_before_write();
            this.apply_learn_ops_inner(session_id, lang, app_id, ops, now_ms);
            let _ = this.flush_state();
        });
    }

    pub fn execute_learner_plan(
        &mut self,
        session_id: u64,
        lang: &str,
        app_id: Option<&str>,
        now_ms: u64,
        plan_fn: impl Fn(&RuleStore, u64) -> LearnerPlan,
    ) -> Vec<LearnEvent> {
        if self.flush_policy() == crate::store::FlushPolicy::Deferred
            && self.has_background_flush_worker()
            && self.lock_depth() == 0
        {
            let plan = plan_fn(self, now_ms);
            if !plan.ops.iter().any(LearnOp::touches_rules_toml) {
                if !plan.ops.is_empty() {
                    self.mutate_state_passive(|this| {
                        this.apply_learn_ops_inner(session_id, lang, app_id, plan.ops, now_ms);
                    });
                }
                return plan.events;
            }
        }
        self.with_file_lock(|this| {
            this.reload_if_modified();
            this.sync_state_before_write();
            let fresh = plan_fn(this, now_ms);
            if !fresh.ops.is_empty() {
                this.apply_learn_ops_inner(session_id, lang, app_id, fresh.ops, now_ms);
                let _ = this.flush_state();
            }
            fresh.events
        })
    }
}

/// Stages a candidate ASCII passthrough word for explicit review in `smartkey tui`
/// without auto-graduating into `rules.toml`.
pub fn stage_telex_passthrough_candidate(store: &mut RuleStore, raw_ascii: &str) -> LearnEvent {
    let lower = raw_ascii.trim().to_lowercase();
    if lower.len() < 2 || !lower.is_ascii() {
        return LearnEvent::None;
    }
    let now_ms = current_epoch_ms();
    let events = store.execute_learner_plan(0, "vi", None, now_ms, |s, _| {
        let learn_cfg = s.learning_config();
        if !learn_cfg.allows_fix_learning()
            || s.compiled().telex_passthrough.contains(&lower)
            || s.is_pair_blocked(&lower, &lower)
        {
            return LearnerPlan::default();
        }
        LearnerPlan {
            events: Vec::new(),
            ops: vec![LearnOp::BumpTelexPassthroughCandidate {
                lower: lower.clone(),
                ttl_days: learn_cfg.staged_ttl_days,
            }],
        }
    });
    events.into_iter().next().unwrap_or(LearnEvent::None)
}

/// Phase 2 (`fcitx5-lotus`): Records when a user repairs a Telex-composed token (`ảu`) back to raw ASCII (`aur`).
/// Graduates to `telex_passthrough` at `fix_threshold` (default `2x`).
pub fn record_telex_passthrough_repair(store: &mut RuleStore, raw_ascii: &str) -> LearnEvent {
    let lower = raw_ascii.trim().to_lowercase();
    if lower.len() < 2 || !lower.is_ascii() {
        return LearnEvent::None;
    }
    let now_ms = current_epoch_ms();
    let events = store.execute_learner_plan(0, "vi", None, now_ms, |s, _| {
        let learn_cfg = s.learning_config();
        if !learn_cfg.allows_fix_learning() {
            return LearnerPlan::default();
        }
        let next_count = s
            .state()
            .staged_telex_repairs
            .get(&lower)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        let mut ops = vec![LearnOp::BumpTelexRepair {
            lower: lower.clone(),
            ttl_days: learn_cfg.staged_ttl_days,
        }];
        let mut events = Vec::new();
        if next_count >= learn_cfg.fix_threshold.max(1) {
            ops.push(LearnOp::AddTelexPassthrough {
                raw_ascii: lower.clone(),
            });
            events.push(LearnEvent::GraduatedTelexPassthrough {
                raw_ascii: lower.clone(),
            });
        }
        LearnerPlan { events, ops }
    });
    events.into_iter().next().unwrap_or(LearnEvent::None)
}

fn is_valid_prose_word_for_space(
    store: &RuleStore,
    lexicon: Option<&PackLexicon>,
    lower: &str,
) -> bool {
    if lower.is_empty() || !is_prose_word_token(lower) {
        return false;
    }
    let single_ok = lower.len() >= 2 || lower == "a" || lower == "i";
    if !single_ok {
        return false;
    }
    match lexicon {
        Some(lex) => is_lexicon_known_word(lex, lower) || store.is_personal_word(lower),
        None => true,
    }
}

/// Records a manual missed-space split repair (`orig -> "w1 w2"`, e.g. `wantto<BS><BS> to `),
/// blocking any rejected single-word autocorrect on `orig` and graduating exact fused pairs at `2x`.
#[allow(clippy::too_many_arguments)]
pub fn record_manual_space_split(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    orig_raw: &str,
    w1_raw: &str,
    w2_raw: &str,
    rejected_autocorrect: Option<&str>,
    is_complete_fused: bool,
) -> Vec<LearnEvent> {
    let session_id = 0u64;
    if lang.as_str() == "vi" {
        return Vec::new();
    }
    let orig_trimmed = orig_raw.trim();
    let w1_trimmed = w1_raw.trim();
    let w2_trimmed = w2_raw.trim();
    let orig_lower = orig_trimmed.to_lowercase();
    let w1_lower = w1_trimmed.to_lowercase();
    let w2_lower = w2_trimmed.to_lowercase();

    store.with_file_lock(|store| {
        store.reload_if_modified();
        let learn_cfg = store.learning_config().clone();
        if !learn_cfg.allows_fix_learning() {
            return Vec::new();
        }
        let mut events = Vec::new();

        if !is_prose_word_token(&orig_lower)
            || !is_prose_word_token(&w1_lower)
            || !is_prose_word_token(&w2_lower)
            || orig_lower.chars().count() < 4
            || lexicon.is_some_and(|l| l.contains_any_variant_or_elided(&orig_lower))
            || is_lexicon_offensive_word(lexicon, &w1_lower)
            || is_lexicon_offensive_word(lexicon, &w2_lower)
            || !is_valid_prose_word_for_space(store, lexicon, &w1_lower)
            || !is_valid_prose_word_for_space(store, lexicon, &w2_lower)
        {
            return events;
        }

        let habit_count = store.record_space_habit(SpaceHabitKind::MissedSpace);
        events.push(LearnEvent::RecordedSpaceHabit {
            habit: SpaceHabitKind::MissedSpace,
            count: habit_count,
        });

        if !is_complete_fused {
            if let Some(rejected) = rejected_autocorrect {
                store.add_session_pair_block_for_session(session_id, lang.as_str(), &orig_lower, &rejected.to_lowercase());
            }
            store.log_manual_backspace_fix(
                orig_trimmed,
                &format!("{w1_trimmed} {w2_trimmed}"),
                "space_split_partial",
            );
            return events;
        }

        if let Some(rejected) = rejected_autocorrect {
            let final_phrase = format!("{w1_trimmed} {w2_trimmed}");
            store.resolve_pending_undo_log(
                orig_trimmed,
                rejected,
                UndoResolution::EditedToThird {
                    final_word: final_phrase,
                },
            );
            let rej_lower = rejected.to_lowercase();
            if reject_pair_permanently(store, lexicon, lang, &orig_lower, &rej_lower) {
                events.push(LearnEvent::BlockedPairPermanent {
                    typed: orig_lower.clone(),
                    rejected: rej_lower,
                });
            }
        }

        let w1_fmt = if w1_lower == "i"
            && store.scorer_config().auto_capitalize_i
            && lexicon.is_none_or(|l| l.rules().capitalize_standalone_i)
        {
            "I"
        } else {
            w1_lower.as_str()
        };
        let target = format!("{w1_fmt} {w2_lower}");
        let target_lower = target.to_lowercase();

        store.clear_undo_shield(lang, &orig_lower);

        let stage_key = format!("{}:{}->{}", lang.as_str(), orig_lower, target_lower);
        let now_ms = current_epoch_ms();
        let (count, _) = {
            let st = store.state_mut();
            LearnerState::bump_staged_with_ttl(
                &mut st.staged_corrections,
                &mut st.staged_timestamps_ms,
                &stage_key,
                "corr",
                1,
                now_ms,
                learn_cfg.staged_ttl_days,
            )
        };

        if count >= learn_cfg.fix_threshold.max(1) {
            {
                let st = store.state_mut();
                st.staged_corrections.remove(&stage_key);
                st.staged_timestamps_ms
                    .remove(&format!("corr:{stage_key}"));
            }
            if store.is_explicit_personal_word(lang, &orig_lower) {
                store.remove_personal_word(lang, &orig_lower);
            }
            store.add_correction(lang, &orig_lower, &target);
            clear_pair_rejection(store, lexicon, lang, &orig_lower, &target);
            let _ = store.flush_state();
            store.log_manual_backspace_fix(orig_trimmed, &target, "graduated");
            events.push(LearnEvent::GraduatedCorrection {
                lang: lang.0.clone(),
                orig: orig_lower,
                fixed: target,
            });
        } else {
            let _ = store.flush_state();
            store.log_manual_backspace_fix(orig_trimmed, &target, &format!("staged ({count}x)"));
            events.push(LearnEvent::StagedCorrection {
                lang: lang.0.clone(),
                orig: orig_lower,
                fixed: target,
                count,
            });
        }

        events
    })
}

pub fn plan_manual_space_shift(
    store: &RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    orig_w1: &str,
    orig_w2: &str,
    new_w1: &str,
    new_w2: Option<&str>,
) -> LearnerPlan {
    if lang.as_str() == "vi" {
        return LearnerPlan::default();
    }
    let ow1 = orig_w1.trim().to_lowercase();
    let ow2 = orig_w2.trim().to_lowercase();
    let nw1 = new_w1.trim().to_lowercase();
    if ow1.is_empty()
        || ow2.is_empty()
        || nw1.is_empty()
        || !ow1.is_ascii()
        || !ow2.is_ascii()
        || !nw1.is_ascii()
        || !is_prose_word_token(&ow1)
        || !is_prose_word_token(&ow2)
        || !is_prose_word_token(&nw1)
    {
        return LearnerPlan::default();
    }
    if !store.learning_config().allows_fix_learning() {
        return LearnerPlan::default();
    }

    let orig_concat = format!("{ow1}{ow2}");
    let (habit, fixed_display) = match new_w2 {
        None => {
            if nw1 != orig_concat || !is_valid_prose_word_for_space(store, lexicon, &nw1) {
                return LearnerPlan::default();
            }
            (SpaceHabitKind::ExtraSpace, new_w1.trim().to_string())
        }
        Some(nw2_raw) => {
            let nw2 = nw2_raw.trim().to_lowercase();
            if nw2.is_empty() || !nw2.is_ascii() || !is_prose_word_token(&nw2) {
                return LearnerPlan::default();
            }
            let new_concat = format!("{nw1}{nw2}");
            if new_concat != orig_concat
                || ow1.len().abs_diff(nw1.len()) != 1
                || !is_valid_prose_word_for_space(store, lexicon, &nw1)
                || !is_valid_prose_word_for_space(store, lexicon, &nw2)
            {
                return LearnerPlan::default();
            }
            let habit = if ow1.len() > nw1.len() {
                SpaceHabitKind::LateSpace
            } else {
                SpaceHabitKind::EarlySpace
            };
            (habit, format!("{} {}", new_w1.trim(), nw2_raw.trim()))
        }
    };

    let current = match habit {
        SpaceHabitKind::MissedSpace => store.state().space_habits.missed_space,
        SpaceHabitKind::LateSpace => store.state().space_habits.late_space,
        SpaceHabitKind::EarlySpace => store.state().space_habits.early_space,
        SpaceHabitKind::ExtraSpace => store.state().space_habits.extra_space,
    };
    let count = if store.should_flush_passive_state() {
        current.saturating_add(1)
    } else {
        current
    };

    LearnerPlan {
        events: vec![LearnEvent::RecordedSpaceHabit { habit, count }],
        ops: vec![
            LearnOp::RecordSpaceHabit { habit },
            LearnOp::LogManualBackspaceFix {
                orig: format!("{} {}", orig_w1.trim(), orig_w2.trim()),
                fixed: fixed_display,
                outcome: format!("space_habit:{habit:?}"),
            },
        ],
    }
}

/// Records a manual cross-space shift or extra-space merge repair (`addi n -> add in`,
/// `fo rme -> for me`, `th e -> the`) to reinforce the corresponding `SpaceHabitKind`.
pub fn record_manual_space_shift(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    orig_w1: &str,
    orig_w2: &str,
    new_w1: &str,
    new_w2: Option<&str>,
) -> LearnEvent {
    let now_ms = current_epoch_ms();
    store
        .execute_learner_plan(0u64, lang.as_str(), None, now_ms, |s, _ts| {
            plan_manual_space_shift(s, lexicon, lang, orig_w1, orig_w2, new_w1, new_w2)
        })
        .into_iter()
        .next()
        .unwrap_or(LearnEvent::None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f09_untouched_unknown_casing_and_uncase_timestamp() {
        let mut store = RuleStore::in_memory(crate::store::Preset::Balanced);
        store.learning_config_mut().unknown_threshold = 1;
        let en = LangId::en();
        let ev = record_untouched_unknown(&mut store, None, &en, "FOOBAR");
        assert_eq!(
            ev,
            LearnEvent::GraduatedPersonalWord {
                lang: "en".to_string(),
                word: "foobar".to_string(),
            }
        );

        let mut store2 = RuleStore::in_memory(crate::store::Preset::Balanced);
        let case_key = "case:en:acme".to_string();
        let ts_key = format!("corr:{case_key}");
        {
            let st = store2.state_mut();
            st.staged_corrections.insert(case_key.clone(), 1);
            st.staged_timestamps_ms.insert(ts_key.clone(), 12345);
        }
        let _ = record_manual_edit(&mut store2, None, &en, None, "Acme", "acme");
        assert!(!store2.state().staged_corrections.contains_key(&case_key));
        assert!(!store2.state().staged_timestamps_ms.contains_key(&ts_key));
    }
}
