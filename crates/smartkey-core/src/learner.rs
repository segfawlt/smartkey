use serde::{Deserialize, Serialize};

use crate::casing::is_expressive_stretch;
use crate::event_log::current_epoch_ms;
use crate::keyboard::{damerau_levenshtein_chars, weighted_keyboard_cost};
use crate::lexicon::PackLexicon;
use crate::scorer::{
    allows_personal_proper_case, is_staged_rejection_pair_for, UserRuleView, RARE_FUZZY_MIN_FREQ,
};
use crate::store::{LearnerState, RuleStore, UndoResolution};
use crate::types::{LangId, LearningMode, SpaceHabitKind};

#[inline]
fn norm_apos(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('’') || s.contains('‘') {
        std::borrow::Cow::Owned(s.replace(['’', '‘'], "'"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

#[inline]
fn is_lexicon_known_word(lex: &PackLexicon, lower: &str) -> bool {
    let norm = norm_apos(lower);
    let q = norm.as_ref();
    lex.contains_any_variant_or_elided(q)
        || (!lex.syllable_dict().is_empty()
            && crate::vi_telex::is_dict_word_in(lex.syllable_dict(), q))
        || lex.is_slang_word(q)
}

#[inline]
fn is_lexicon_offensive_word(lex: Option<&PackLexicon>, lower: &str) -> bool {
    let norm = norm_apos(lower);
    lex.is_some_and(|l| l.lookup_word(norm.as_ref()).is_some_and(|m| m.is_offensive()))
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
    reject_pair_permanently_with_min(store, lexicon, lang, typed_lower, rejected_lower, 1)
}

fn reject_pair_permanently_with_min(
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
    if store.refresh_is_parse_locked() {
        store.add_session_pair_block(typed_lower, rejected_lower);
        let _ = store.flush_state();
        return false;
    }
    store.add_permanent_block(typed_lower, rejected_lower);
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
pub fn record_undo_keep_verbatim(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    typed_raw: &str,
    rejected: &str,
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
        store.add_session_word_shield(lang.as_str(), &typed_lower);
        store.add_session_pair_block(&typed_lower, &rejected_lower);
        let learn_cfg = store.learning_config().clone();
        if !learn_cfg.allows_fix_learning() {
            return LearnEvent::ShieldedWordSession { word: typed_lower };
        }
        if typed_lower == rejected_lower && trimmed_raw.chars().any(char::is_uppercase) {
            return LearnEvent::ShieldedWordSession { word: typed_lower };
        }
        store.sync_state_before_write();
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
        if crate::vi_telex::has_any_vietnamese_rune(&typed_lower) && rejected_lower.is_ascii() {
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

        if cnt >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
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
                    store.add_personal_word_with_stage(lang, word_to_save, "undo_keep_2x");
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

fn is_unswitched_vi_telex_oov(store: &RuleStore, lower: &str) -> bool {
    let undo_prefix = format!("en:{lower}->");
    let has_prior_undo = store
        .state()
        .staged_undo_keep
        .iter()
        .any(|(k, &v)| v >= 1 && k.starts_with(&undo_prefix));
    if has_prior_undo {
        return false;
    }
    let opts = store.lotus_options();
    let sim = crate::vi_telex::simulate_lotus_word_with_options(lower, opts);
    sim.is_composed_vietnamese
        || sim.needs_uinput_restore_on_break
        || crate::vi_telex::rescue_telex_typo_with_options(lower, opts).is_some()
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
    store.with_file_lock(|store| {
        let raw_lower = raw_typed.to_lowercase();
        let rej_lower = rejected.to_lowercase();
        let fin_lower = final_committed.to_lowercase();

        // Case-only corrections (`polish -> Polish`) compare equal once lowercased, so Row 3 would
        // swallow a deliberate keep-verbatim. Compare exact case for those pairs.
        let case_only = raw_lower == rej_lower;
        let final_refines_rejected_case = !case_only
            && fin_lower == rej_lower
            && final_committed != rejected
            && is_intentional_cased_token(final_committed.trim())
            && allows_personal_proper_case(lexicon, &fin_lower, final_committed.trim());
        let final_is_rejected = if case_only || final_refines_rejected_case {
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
            return vec![record_undo_keep_verbatim(
                store, lexicon, lang, raw_typed, rejected,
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
                store.record_pair_cooldown(&raw_lower, &rej_lower);
            } else if !fin_lower.is_empty() {
                store.add_session_pair_block(&raw_lower, &rej_lower);
            }
            return vec![LearnEvent::None];
        }
        if ambiguous_competitor {
            store.record_pair_cooldown(&raw_lower, &rej_lower);
            return vec![LearnEvent::None];
        }
        let edit_ev = record_manual_edit(store, lexicon, lang, prev_word, raw_typed, final_committed);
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
        let pair_blocked = if rej_lower != fin_lower {
            store.sync_state_before_write();
            store.penalize_motor_edit(&raw_lower, &rej_lower);
            let blocked = if from_machine_learned_rule {
                if store.refresh_is_parse_locked() {
                    store.add_session_pair_block(&raw_lower, &rej_lower);
                    false
                } else {
                    store.add_permanent_block(&raw_lower, &rej_lower);
                    true
                }
            } else {
                store.add_session_pair_block(&raw_lower, &rej_lower);
                reject_pair_permanently_with_min(store, lexicon, lang, &raw_lower, &rej_lower, 2)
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
                if cnt >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
                    store.state_mut().staged_undo_keep.remove(&demote_key);
                    store
                        .state_mut()
                        .staged_timestamps_ms
                        .remove(&format!("undo:{demote_key}"));
                    store.remove_personal_word(lang, &rej_lower);
                }
                let _ = store.flush_state();
            }
            blocked
        } else {
            false
        };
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
    store.with_file_lock(|store| {
        let ev = record_manual_edit_inner(store, lexicon, lang, prev_word, orig_raw, fixed_raw);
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
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    prev_word: Option<&str>,
    orig_raw: &str,
    fixed_raw: &str,
) -> LearnEvent {
    store.reload_if_modified();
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
            let effective_lang = lang.clone();
            let has_internal_upper = fixed_trimmed.chars().skip(1).any(char::is_uppercase);
            let active_lex = lexicon;
            let fixed_norm = norm_apos(&fixed_lower);
            let is_tech_word = active_lex.is_some_and(|l| {
                l.lookup_proper_noun(fixed_norm.as_ref()).is_none()
                    && l.lookup_word(fixed_norm.as_ref()).is_some_and(|m| m.is_tech())
            });
            let is_blocked_proper = active_lex.is_some_and(|l| {
                l.lookup_proper_noun(fixed_norm.as_ref())
                    .is_some_and(|p| p == fixed_trimmed)
            }) && store.is_pair_blocked(&fixed_lower, &fixed_lower);
            let is_non_lex_word = active_lex.is_none_or(|l| {
                !is_lexicon_known_word(l, &fixed_lower)
                    && l.lookup_known_typos(fixed_norm.as_ref()).is_none()
            });
            let is_stretch = !store.view_for(effective_lang.as_str()).is_personal_word(&fixed_lower)
                && is_expressive_stretch(&fixed_lower, |w| {
                    store.view_for(effective_lang.as_str()).is_personal_word(w)
                        || active_lex.is_some_and(|l| is_lexicon_known_word(l, w))
                });
            if !is_stretch
                && (has_internal_upper || is_tech_word || is_blocked_proper || is_non_lex_word)
                && !is_lexicon_offensive_word(active_lex, &fixed_lower)
            {
                let learn_cfg = store.learning_config().clone();
                let now_ms = current_epoch_ms();
                let in_lang_specific = store
                    .compiled()
                    .lang_personal_dict
                    .get(effective_lang.as_str())
                    .is_some_and(|s| s.contains(&fixed_lower));
                let target_lang = if effective_lang.as_str() != "en"
                    && !in_lang_specific
                    && store.compiled().personal_dict.contains(&fixed_lower)
                {
                    LangId::en()
                } else {
                    effective_lang.clone()
                };
                if is_non_lex_word
                    && !store.view_for(effective_lang.as_str()).is_personal_word(&fixed_lower)
                    && learn_cfg.mode == LearningMode::Full
                    && learn_cfg.unknown_threshold > 0
                {
                    store.add_session_word_shield(effective_lang.as_str(), &fixed_lower);
                    let unk_key = format!("{}:{fixed_lower}", target_lang.as_str());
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
                let case_key = format!("case:{}:{fixed_lower}", target_lang.as_str());
                let (count, _) = {
                    let st = store.state_mut();
                    let res = LearnerState::bump_staged_with_ttl(
                        &mut st.staged_corrections,
                        &mut st.staged_timestamps_ms,
                        &case_key,
                        "corr",
                        1,
                        now_ms,
                        learn_cfg.staged_ttl_days,
                    );
                    st.staged_personal_canonical
                        .insert(case_key.clone(), fixed_trimmed.to_string());
                    res
                };
                if count >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
                    let eff_lex = if target_lang == *lang {
                        lexicon
                    } else {
                        None
                    };
                    clear_pair_rejection(
                        store,
                        eff_lex,
                        &target_lang,
                        &fixed_lower,
                        fixed_trimmed,
                    );
                    let undo_key = format!("{}:{fixed_lower}->{fixed_lower}", target_lang.as_str());
                    let uncase_key = format!("uncase:{}:{fixed_lower}", target_lang.as_str());
                    {
                        let st = store.state_mut();
                        st.staged_undo_keep.remove(&undo_key);
                        st.staged_timestamps_ms.remove(&format!("undo:{undo_key}"));
                        st.staged_corrections.remove(&case_key);
                        st.staged_personal_canonical.remove(&case_key);
                        st.staged_timestamps_ms.remove(&format!("corr:{case_key}"));
                        st.staged_corrections.remove(&uncase_key);
                        st.staged_timestamps_ms
                            .remove(&format!("corr:{uncase_key}"));
                    }
                    if !is_blocked_proper {
                        store.add_personal_word_with_stage(
                            &target_lang,
                            fixed_trimmed,
                            "case_fix_2x",
                        );
                        store.clear_untouched_unknown(&target_lang, &fixed_lower);
                    }
                    let _ = store.flush_state();
                    return LearnEvent::GraduatedPersonalWord {
                        lang: target_lang.0,
                        word: fixed_trimmed.to_string(),
                    };
                }
                let _ = store.flush_state();
                return LearnEvent::StagedCorrection {
                    lang: target_lang.0,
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
            let effective_lang = lang.clone();
            if store.is_pinned(&fixed_lower) {
                return LearnEvent::None;
            }
            let active_lex = lexicon;
            let personal_target_lang = if effective_lang.as_str() != "en"
                && !store
                    .compiled()
                    .lang_personal_dict
                    .get(effective_lang.as_str())
                    .is_some_and(|s| s.contains(&fixed_lower))
                && store.compiled().personal_dict.contains(&fixed_lower)
            {
                LangId::en()
            } else {
                effective_lang.clone()
            };
            let personal_canon_upper = store
                .lookup_personal_canonical_for(&personal_target_lang, &fixed_lower)
                .filter(|c| c.chars().any(char::is_uppercase))
                .map(str::to_string);
            let curated_proper_active = active_lex
                .is_some_and(|l| l.lookup_proper_noun(norm_apos(&fixed_lower).as_ref()).is_some())
                && !store.is_pair_blocked(&fixed_lower, &fixed_lower);
            let staged_canon_active = store
                .state()
                .staged_personal_canonical
                .contains_key(&format!("{}:{fixed_lower}", effective_lang.as_str()))
                || store
                    .state()
                    .staged_corrections
                    .contains_key(&format!("case:{}:{fixed_lower}", effective_lang.as_str()));

            if personal_canon_upper.is_some() || curated_proper_active || staged_canon_active {
                store.add_session_word_shield(effective_lang.as_str(), &fixed_lower);
                store.add_session_pair_block(&fixed_lower, &fixed_lower);
                let canon_key = format!("{}:{fixed_lower}", effective_lang.as_str());
                let case_key = format!("case:{}:{fixed_lower}", effective_lang.as_str());
                {
                    let st = store.state_mut();
                    st.staged_personal_canonical.remove(&fixed_lower);
                    st.staged_personal_canonical.remove(&canon_key);
                    st.staged_corrections.remove(&case_key);
                }
                if personal_canon_upper
                    .as_deref()
                    .is_some_and(|c| !allows_personal_proper_case(active_lex, &fixed_lower, c))
                {
                    store.remove_personal_word(&personal_target_lang, &fixed_lower);
                    store.add_permanent_block(&fixed_lower, &fixed_lower);
                    let _ = store.flush_state();
                    return LearnEvent::BlockedPairPermanent {
                        typed: fixed_lower.clone(),
                        rejected: fixed_lower,
                    };
                }
                let learn_cfg = store.learning_config().clone();
                let now_ms = current_epoch_ms();
                let uncase_key = format!("uncase:{}:{fixed_lower}", effective_lang.as_str());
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
                if count >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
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
                    store.add_permanent_block(&fixed_lower, &fixed_lower);
                    let _ = store.flush_state();
                    return LearnEvent::BlockedPairPermanent {
                        typed: fixed_lower.clone(),
                        rejected: fixed_lower,
                    };
                }
                let _ = store.flush_state();
                return LearnEvent::StagedCorrection {
                    lang: effective_lang.0,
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
    let effective_lang = lang.clone();

    // Sync any external edits to `rules.toml` / `learner_state.json` BEFORE mutating in-memory
    // staging maps or flushing state so concurrent CLI commands are never clobbered.
    store.reload_if_modified();

    // Length & Delta-Span Check (`XXYYY -> XXZZZZ` suffix/idea rewrite rejection)
    if orig_chars.len().abs_diff(fixed_chars.len()) > 2 {
        store.record_skipped_if_logging(
            effective_lang.as_str(),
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
            effective_lang.as_str(),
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
                effective_lang.as_str(),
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
            effective_lang.as_str(),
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
                effective_lang.as_str(),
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
            effective_lang.as_str(),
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
            && !store.view_for(effective_lang.as_str()).is_personal_word(&fixed_lower)
        {
            let is_key_bounce_extension = fixed_lower.starts_with(&orig_lower)
                && fixed_chars.len() == orig_chars.len() + 1
                && fixed_chars.last() == orig_chars.last();
            let is_stretch = is_expressive_stretch(&fixed_lower, |w| {
                store.view_for(effective_lang.as_str()).is_personal_word(w)
                    || is_lexicon_known_word(lex, w)
            });
            if fixed_chars.len() < 4
                || is_key_bounce_extension
                || is_stretch
                || lex.lookup_known_typos(norm_apos(&fixed_lower).as_ref()).is_some()
                || (effective_lang.as_str() == "en"
                    && fixed_lower.len() >= 4
                    && fixed_lower.is_ascii()
                    && is_unswitched_vi_telex_oov(store, &fixed_lower))
            {
                store.record_skipped_if_logging(
                    effective_lang.as_str(),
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
        store.clear_undo_shield(&effective_lang, &orig_lower);

        // Track `trouble_words` prior so future similar smashes near `fixed_lower` get a tie-break boost
        *store
            .state_mut()
            .trouble_words
            .entry(fixed_lower.clone())
            .or_insert(0) += 1;

        if learn_cfg.allows_fix_learning()
            && !crate::scorer::is_english_inflection_of(&orig_lower, &fixed_lower)
            && !crate::scorer::is_english_inflection_of(&fixed_lower, &orig_lower)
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
            .and_then(|l| l.lookup_proper_noun(norm_apos(&fixed_lower).as_ref()))
            .filter(|_| !store.is_pair_blocked(&fixed_lower, &fixed_lower));
        let target_to_save = if can_personal_case {
            fixed_trimmed.to_string()
        } else if let Some(proper) = curated_proper {
            proper.to_string()
        } else {
            fixed_lower.clone()
        };

        if target_is_novel_unknown {
            store.add_session_word_shield(effective_lang.as_str(), &fixed_lower);
            if learn_cfg.mode == LearningMode::Full && learn_cfg.unknown_threshold > 0 {
                let unk_key = format!("{}:{}", effective_lang.as_str(), fixed_lower);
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
                if unk_cnt >= learn_cfg.unknown_threshold && !store.refresh_is_parse_locked() {
                    store.add_personal_word_with_stage(
                        &effective_lang,
                        &target_to_save,
                        "personal_promoted_2x",
                    );
                    store.clear_untouched_unknown(&effective_lang, &fixed_lower);
                }
            }
        }

        let stage_key = format!(
            "{}:{}->{}",
            effective_lang.as_str(),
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

        if count >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
            {
                let st = store.state_mut();
                st.staged_corrections.remove(&stage_key);
                st.staged_timestamps_ms
                    .remove(&format!("corr:{stage_key}"));
            }
            if store.is_explicit_personal_word(&effective_lang, &orig_lower) {
                store.remove_personal_word(&effective_lang, &orig_lower);
            }
            if target_is_novel_unknown || can_personal_case {
                let in_lang_specific = store
                    .compiled()
                    .lang_personal_dict
                    .get(effective_lang.as_str())
                    .is_some_and(|s| s.contains(&fixed_lower));
                let personal_lang = if effective_lang.as_str() != "en"
                    && !in_lang_specific
                    && store.compiled().personal_dict.contains(&fixed_lower)
                {
                    LangId::en()
                } else {
                    effective_lang.clone()
                };
                let existing_canon =
                    store.lookup_explicit_personal_canonical(&personal_lang, &fixed_lower);
                let needs_personal_save = existing_canon.is_none()
                    || (can_personal_case
                        && target_to_save.chars().any(char::is_uppercase)
                        && existing_canon != Some(target_to_save.as_str()));
                if needs_personal_save {
                    store.add_personal_word_with_stage(
                        &personal_lang,
                        &target_to_save,
                        "personal_promoted_2x",
                    );
                    store.clear_untouched_unknown(&personal_lang, &fixed_lower);
                }
            }
            store.add_correction(&effective_lang, &orig_lower, &target_to_save);
            // Graduation is strictly stronger evidence than any earlier rejection of the same
            // pair — clear its blocklist entry so the new rule actually fires.
            let eff_lex = if effective_lang == *lang {
                lexicon
            } else {
                None
            };
            clear_pair_rejection(
                store,
                eff_lex,
                &effective_lang,
                &orig_lower,
                &target_to_save,
            );
            let _ = store.flush_state();
            return LearnEvent::GraduatedCorrection {
                lang: effective_lang.0,
                orig: orig_lower,
                fixed: target_to_save,
            };
        }
        let block_is_machine_undo = store
            .state()
            .rule_stats
            .get(&RuleStore::stat_key_block(&orig_lower, &fixed_lower))
            .is_some_and(|s| s.origin == crate::store::RuleOrigin::UndoReject);
        if !target_is_novel_unknown
            && block_is_machine_undo
            && !store.refresh_is_parse_locked()
            && store.is_pair_blocked(&orig_lower, &fixed_lower)
        {
            let eff_lex = if effective_lang == *lang {
                lexicon
            } else {
                None
            };
            clear_pair_rejection(
                store,
                eff_lex,
                &effective_lang,
                &orig_lower,
                &target_to_save,
            );
        }
        let _ = store.flush_state();
        return LearnEvent::StagedCorrection {
            lang: effective_lang.0,
            orig: orig_lower,
            fixed: target_to_save,
            count,
        };
    }

    // Guard 3: Contextual Bigram Asymmetry Shield (`"sent form" -> "sent from"`)
    let Some(prev_raw) = prev_word else {
        store.record_skipped_if_logging(
            effective_lang.as_str(),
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
        let p_norm = norm_apos(&prev_lower);
        let o_norm = norm_apos(&orig_lower);
        let f_norm = norm_apos(&fixed_lower);
        let bg_orig = lex.bigram_score(p_norm.as_ref(), o_norm.as_ref());
        let bg_fixed = lex.bigram_score(p_norm.as_ref(), f_norm.as_ref());
        if bg_orig >= 0.25 || bg_fixed < 0.50 || (bg_fixed - bg_orig) < 0.35 {
            store.record_skipped_if_logging(
                effective_lang.as_str(),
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
    if count >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
        {
            let st = store.state_mut();
            st.staged_context.remove(&ctx_key);
            st.staged_timestamps_ms.remove(&format!("ctx:{ctx_key}"));
        }
        store.add_context_correction(&prev_lower, &orig_lower, &fixed_lower);
        // Same as the plain graduation above: a stale rejection of this pair must not shadow
        // the newly graduated context correction.
        let eff_lex = if effective_lang == *lang {
            lexicon
        } else {
            None
        };
        clear_pair_rejection(store, eff_lex, &effective_lang, &orig_lower, &fixed_lower);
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

/// Row 5: Records an unknown word that the user typed and left untouched (`3x -> personal_dict`).
pub fn record_untouched_unknown(
    store: &mut RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
    word_raw: &str,
) -> LearnEvent {
    let word_trimmed = word_raw.trim();
    let lower = word_trimmed.to_lowercase();
    let char_count = lower.chars().count();
    if char_count < 2 || !is_prose_word_token(&lower) {
        return LearnEvent::None;
    }

    store.with_file_lock(|store| {
        store.reload_if_modified();
        let learn_cfg = store.learning_config().clone();
        if learn_cfg.mode != LearningMode::Full || learn_cfg.unknown_threshold == 0 {
            return LearnEvent::None;
        }
        if is_lexicon_offensive_word(lexicon, &lower) {
            return LearnEvent::None;
        }

        // Never pollute `personal_dict` with expressive stretches (`soooo`, `trờiiii`)
        if is_expressive_stretch(&lower, |w| {
            store.view_for(lang.as_str()).is_personal_word(w)
                || lexicon.is_some_and(|l| is_lexicon_known_word(l, w))
        }) {
            return LearnEvent::None;
        }

        let now_ms = current_epoch_ms();
        let has_upper = word_trimmed.chars().any(char::is_uppercase);
        let has_internal_upper = word_trimmed.chars().skip(1).any(char::is_uppercase);
        let is_cased_tech_word = has_upper
            && lexicon.is_some_and(|l| {
                l.lookup_proper_noun(&lower).is_none()
                    && l.lookup_word(&lower).is_some_and(|m| m.is_tech())
            });

        if store.view_for(lang.as_str()).is_personal_word(&lower) {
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
                let in_lang_specific = store
                    .compiled()
                    .lang_personal_dict
                    .get(lang.as_str())
                    .is_some_and(|s| s.contains(&lower));
                let target_lang = if lang.as_str() != "en"
                    && !in_lang_specific
                    && store.compiled().personal_dict.contains(&lower)
                {
                    LangId::en()
                } else {
                    lang.clone()
                };
                let up_key = format!("case_upgrade:{}:{}", target_lang.as_str(), lower);
                let (cnt, _) = {
                    let st = store.state_mut();
                    let res = LearnerState::bump_staged_with_ttl(
                        &mut st.untouched_unknowns,
                        &mut st.staged_timestamps_ms,
                        &up_key,
                        "unk",
                        1,
                        now_ms,
                        learn_cfg.staged_ttl_days,
                    );
                    st.staged_personal_canonical
                        .insert(up_key.clone(), word_trimmed.to_string());
                    res
                };
                if cnt >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
                    let st = store.state_mut();
                    st.untouched_unknowns.remove(&up_key);
                    st.staged_personal_canonical.remove(&up_key);
                    st.staged_timestamps_ms.remove(&format!("unk:{up_key}"));
                    store.add_personal_word_with_stage(
                        &target_lang,
                        word_trimmed,
                        "case_upgrade_2x",
                    );
                    let _ = store.flush_state();
                    return LearnEvent::GraduatedPersonalWord {
                        lang: target_lang.0,
                        word: word_trimmed.to_string(),
                    };
                }
                let _ = store.flush_state();
                return LearnEvent::StagedUntouchedUnknown {
                    lang: target_lang.0,
                    word: word_trimmed.to_string(),
                    count: cnt,
                };
            }
            return LearnEvent::None;
        }
        if !has_internal_upper
            && !is_cased_tech_word
            && lexicon.is_some_and(|l| is_lexicon_known_word(l, &lower))
        {
            return LearnEvent::None;
        }

        let undo_prefix = format!("{}:{}->", lang.as_str(), lower);
        let has_prior_undo = store
            .state()
            .staged_undo_keep
            .iter()
            .any(|(k, &v)| v >= 1 && k.starts_with(&undo_prefix));
        if char_count < 3 && !has_prior_undo {
            return LearnEvent::None;
        }
        if !has_prior_undo
            && lexicon.is_some_and(|l| {
                l.lookup_known_typos(&lower).is_some()
                    || l.rules().replacements.iter().any(|r| r.typed == lower)
                    || l.lookup_shorthand(&lower).is_some()
            })
        {
            return LearnEvent::None;
        }

        let key = format!("{}:{}", lang.as_str(), lower);
        let (count, was_expired) = {
            let st = store.state_mut();
            LearnerState::bump_staged_with_ttl(
                &mut st.untouched_unknowns,
                &mut st.staged_timestamps_ms,
                &key,
                "unk",
                1,
                now_ms,
                learn_cfg.staged_ttl_days,
            )
        };
        if was_expired {
            store.state_mut().staged_personal_canonical.remove(&key);
        }
        if has_upper
            && is_intentional_cased_token(word_trimmed)
            && allows_personal_proper_case(lexicon, &lower, word_trimmed)
        {
            store
                .state_mut()
                .staged_personal_canonical
                .insert(key.clone(), word_trimmed.to_string());
        } else if !has_upper {
            let lang_prefix = format!("{}:", lang.as_str());
            let target_suffix = format!("->{lower}");
            let case_key = format!("case:{}:{lower}", lang.as_str());
            let has_active_manual_fix = store.state().staged_corrections.iter().any(|(k, &v)| {
                v >= 1
                    && (k == &case_key
                        || (k.starts_with(&lang_prefix) && k.ends_with(&target_suffix)))
            });
            if !has_active_manual_fix {
                store.state_mut().staged_personal_canonical.remove(&key);
            }
        }

        let required_count = if has_prior_undo {
            1
        } else {
            learn_cfg.unknown_threshold
        };
        let word_to_save =
            if has_upper && allows_personal_proper_case(lexicon, &lower, word_trimmed) {
                word_trimmed.to_string()
            } else if let Some(canon) = store.state().staged_personal_canonical.get(&key).cloned() {
                canon
            } else {
                lower.clone()
            };

        if count >= required_count && !store.refresh_is_parse_locked() {
            let stage = if has_prior_undo {
                "undo_keep_2x"
            } else {
                "untouched_3x"
            };
            store.add_personal_word_with_stage(lang, &word_to_save, stage);
            store.clear_untouched_unknown(lang, &lower);
            let _ = store.flush_state();
            LearnEvent::GraduatedPersonalWord {
                lang: lang.0.clone(),
                word: word_to_save,
            }
        } else {
            let _ = store.flush_state();
            LearnEvent::StagedUntouchedUnknown {
                lang: lang.0.clone(),
                word: word_to_save,
                count,
            }
        }
    })
}

/// Stages a candidate ASCII passthrough word for explicit review in `smartkey tui`
/// without auto-graduating into `rules.toml`.
pub fn stage_telex_passthrough_candidate(store: &mut RuleStore, raw_ascii: &str) -> LearnEvent {
    let lower = raw_ascii.trim().to_lowercase();
    if lower.len() < 2 || !lower.is_ascii() {
        return LearnEvent::None;
    }
    store.with_file_lock(|store| {
        store.reload_if_modified();
        let learn_cfg = store.learning_config().clone();
        if !learn_cfg.allows_fix_learning() {
            return LearnEvent::None;
        }
        store.sync_state_before_write();
        if store.compiled().telex_passthrough.contains(&lower)
            || store.is_pair_blocked(&lower, &lower)
        {
            return LearnEvent::None;
        }
        let now_ms = current_epoch_ms();
        let st = store.state_mut();
        LearnerState::bump_staged_with_ttl(
            &mut st.staged_telex_passthrough,
            &mut st.staged_timestamps_ms,
            &lower,
            "pt",
            1,
            now_ms,
            learn_cfg.staged_ttl_days,
        );
        let _ = store.flush_state();
        LearnEvent::None
    })
}

/// Phase 2 (`fcitx5-lotus`): Records when a user repairs a Telex-composed token (`ảu`) back to raw ASCII (`aur`).
/// Graduates to `telex_passthrough` at `fix_threshold` (default `2x`).
pub fn record_telex_passthrough_repair(store: &mut RuleStore, raw_ascii: &str) -> LearnEvent {
    let lower = raw_ascii.trim().to_lowercase();
    if lower.len() < 2 || !lower.is_ascii() {
        return LearnEvent::None;
    }
    store.with_file_lock(|store| {
        store.reload_if_modified();
        let learn_cfg = store.learning_config().clone();
        if !learn_cfg.allows_fix_learning() {
            return LearnEvent::None;
        }
        store.sync_state_before_write();
        let now_ms = current_epoch_ms();
        let (count, _) = {
            let st = store.state_mut();
            LearnerState::bump_staged_with_ttl(
                &mut st.staged_telex_repairs,
                &mut st.staged_timestamps_ms,
                &lower,
                "ptrep",
                1,
                now_ms,
                learn_cfg.staged_ttl_days,
            )
        };
        if count >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
            store.add_telex_passthrough(&lower);
            let _ = store.flush_state();
            LearnEvent::GraduatedTelexPassthrough { raw_ascii: lower }
        } else {
            let _ = store.flush_state();
            LearnEvent::None
        }
    })
}

fn is_valid_prose_word_for_space(
    store: &RuleStore,
    lexicon: Option<&PackLexicon>,
    lang: &LangId,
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
        Some(lex) => {
            is_lexicon_known_word(lex, lower) || store.view_for(lang.as_str()).is_personal_word(lower)
        }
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
            || !is_valid_prose_word_for_space(store, lexicon, lang, &w1_lower)
            || !is_valid_prose_word_for_space(store, lexicon, lang, &w2_lower)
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
                store.add_session_pair_block(&orig_lower, &rejected.to_lowercase());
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

        if count >= learn_cfg.fix_threshold.max(1) && !store.refresh_is_parse_locked() {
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
            store.log_manual_backspace_fix(orig_trimmed, &target, "staged (1x)");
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
    if lang.as_str() == "vi" {
        return LearnEvent::None;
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
        return LearnEvent::None;
    }

    store.with_file_lock(|store| {
        store.reload_if_modified();
        if !store.learning_config().allows_fix_learning() {
            return LearnEvent::None;
        }
        let orig_concat = format!("{ow1}{ow2}");
        let (habit, fixed_display) = match new_w2 {
            None => {
                if nw1 != orig_concat || !is_valid_prose_word_for_space(store, lexicon, lang, &nw1) {
                    return LearnEvent::None;
                }
                (SpaceHabitKind::ExtraSpace, new_w1.trim().to_string())
            }
            Some(nw2_raw) => {
                let nw2 = nw2_raw.trim().to_lowercase();
                if nw2.is_empty() || !nw2.is_ascii() || !is_prose_word_token(&nw2) {
                    return LearnEvent::None;
                }
                let new_concat = format!("{nw1}{nw2}");
                if new_concat != orig_concat
                    || ow1.len().abs_diff(nw1.len()) != 1
                    || !is_valid_prose_word_for_space(store, lexicon, lang, &nw1)
                    || !is_valid_prose_word_for_space(store, lexicon, lang, &nw2)
                {
                    return LearnEvent::None;
                }
                let habit = if ow1.len() > nw1.len() {
                    SpaceHabitKind::LateSpace
                } else {
                    SpaceHabitKind::EarlySpace
                };
                (habit, format!("{} {}", new_w1.trim(), nw2_raw.trim()))
            }
        };

        let count = store.record_space_habit(habit);
        store.log_manual_backspace_fix(
            &format!("{} {}", orig_w1.trim(), orig_w2.trim()),
            &fixed_display,
            &format!("space_habit:{habit:?}"),
        );
        LearnEvent::RecordedSpaceHabit { habit, count }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Preset;

    #[test]
    fn learner_scopes_personal_words_by_explicit_lang_and_upgrades_global_en() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        let en = LangId::en();
        let es = LangId("es".to_string());
        store.add_personal_word(&en, "domixi");
        store.add_personal_word(&es, "espword");
        store.set_active_lang(es.clone());

        // Case upgrade of a global `en` personal word seen in `es` updates global `en` instead of duplicating into `es`.
        let ev1 = record_untouched_unknown(&mut store, None, &es, "Domixi");
        assert!(matches!(ev1, LearnEvent::StagedUntouchedUnknown { ref lang, .. } if lang == "en"));
        let ev2 = record_untouched_unknown(&mut store, None, &es, "Domixi");
        assert!(matches!(ev2, LearnEvent::GraduatedPersonalWord { ref lang, ref word } if lang == "en" && word == "Domixi"));
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("Domixi")
        );
        assert!(store
            .compiled()
            .lang_personal_dict
            .get("es")
            .is_none_or(|s| !s.contains("domixi")));

        // `resolve_restored_edit` with `orig_lang = "en"` while `store.active_lang == "es"` must not treat `espword` as personal in `en`.
        #[cfg(feature = "bundled-en")]
        {
            let lex = crate::lexicon::PackLexicon::from_bundled().unwrap();
            let _ = record_manual_edit(&mut store, Some(&lex), &en, None, "espwor", "espword");
            assert!(
                !store.compiled().lang_personal_dict.contains_key("en"),
                "unexpected en personal dict leak"
            );
            assert!(
                !store.view_for("en").is_personal_word("espword"),
                "es personal word must not leak into en view"
            );
        }
    }

    #[test]
    fn restored_case_refinement_does_not_block_or_demote_and_case_fix_upgrades_global_en() {
        let en = LangId::en();
        let es = LangId("es".to_string());

        // 1. 2x `resolve_restored_edit` case-only refinement (`domixii -> domixi -> Domixi`)
        //    must not blocklist `("domixii", "domixi")` or delete `"domixi"` from `personal_dict`.
        let mut s1 = RuleStore::in_memory(Preset::Balanced);
        s1.add_personal_word(&en, "domixi");
        for _ in 0..2 {
            let _ = resolve_restored_edit(&mut s1, None, &en, None, "domixii", "domixi", "Domixi");
        }
        assert!(!s1.is_pair_blocked("domixii", "domixi"));
        assert!(s1.compiled().personal_dict.contains("domixi"));
        assert_eq!(
            s1.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("Domixi")
        );

        // 2. 2x `record_manual_edit` `case_fix` on global `en` personal word while in `es`
        //    upgrades global `en` instead of duplicating into `[lang.es]`.
        let mut s2 = RuleStore::in_memory(Preset::Balanced);
        s2.add_personal_word(&en, "domixi");
        let ev1 = record_manual_edit(&mut s2, None, &es, None, "domixi", "Domixi");
        assert!(matches!(ev1, LearnEvent::StagedCorrection { ref lang, .. } if lang == "en"));
        let ev2 = record_manual_edit(&mut s2, None, &es, None, "domixi", "Domixi");
        assert!(matches!(ev2, LearnEvent::GraduatedPersonalWord { ref lang, ref word } if lang == "en" && word == "Domixi"));
        assert_eq!(
            s2.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("Domixi")
        );
        assert!(s2
            .compiled()
            .lang_personal_dict
            .get("es")
            .is_none_or(|set| !set.contains("domixi")));
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn cycle13_curly_apos_guards_and_non_ascii_title_case_do_not_leak() {
        let lex = PackLexicon::from_bundled().unwrap();
        let en = LangId::en();

        // 1. Curly apostrophe valid word `it’s` -> `its` hits ValidWordNoContext instead of graduating.
        let mut s1 = RuleStore::in_memory(Preset::Balanced);
        let ev = record_manual_edit(&mut s1, Some(&lex), &en, None, "it’s", "its");
        assert!(
            matches!(ev, LearnEvent::Ignored(SkipReason::ValidWordNoContext)),
            "got {ev:?}"
        );

        // 2. Curly apostrophe valid contraction `don’t` is never staged as a novel OOV word in personal_dict.
        let mut s2 = RuleStore::in_memory(Preset::Balanced);
        let _ = record_manual_edit(&mut s2, Some(&lex), &en, None, "dont", "don’t");
        let _ = record_manual_edit(&mut s2, Some(&lex), &en, None, "dont", "don’t");
        assert!(!s2.compiled().personal_dict.contains("don’t"));

        // 3. Sentence-start ordinary non-ASCII `Café` saves lowercase `café` (while `Đắk` keeps `Đắk`).
        let mut s3 = RuleStore::in_memory(Preset::Balanced);
        let ev_cafe1 = record_manual_edit(&mut s3, Some(&lex), &en, None, "cfe", "Café");
        assert!(matches!(ev_cafe1, LearnEvent::StagedCorrection { ref fixed, .. } if fixed == "café"));

        let vi = LangId::vi();
        let mut s4 = RuleStore::in_memory(Preset::Balanced);
        let ev_dak1 = record_manual_edit(&mut s4, None, &vi, None, "dak", "Đắk");
        assert!(matches!(ev_dak1, LearnEvent::StagedCorrection { ref fixed, .. } if fixed == "Đắk"));
    }
}
