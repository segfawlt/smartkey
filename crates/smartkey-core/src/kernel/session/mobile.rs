use crate::learner::{
    record_manual_edit, record_telex_passthrough_repair, record_undo_keep_verbatim_in_profile,
    resolve_restored_edit_in_profile, LearnEvent, RestoredEdit,
};
use crate::lexicon::PackLexicon;
use crate::store::{RuleStore, UndoResolution};
use crate::traits::{EvalContext, UserRuleView};
use crate::types::{AppProfile, Candidate, EvalOutcome, MatchKind};

use super::context::{eq_ignore_unicode_case, ContextRingBuffer, Mode};
use super::engine::SmartKeyEngine;
use super::state_machine::SmartKeySession;

impl SmartKeySession {

    // =========================================================================
    // Mobile Preedit Candidate Bar Helpers (`fcitx5-android` / candidate strip)
    // =========================================================================

    pub fn suggest_composing_candidates(
        &self,
        engine: &SmartKeyEngine,
        max_candidates: usize,
    ) -> Vec<String> {
        if max_candidates == 0
            || !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
            || self.in_markdown_code
        {
            return Vec::new();
        }
        let buf = match &self.mode {
            Mode::Composing { buf, .. }
            | Mode::EditingRestored { buf, .. }
            | Mode::EditingPrevious { buf, .. } => buf.as_str(),
            _ => return Vec::new(),
        };
        if buf.is_empty() {
            return Vec::new();
        }

        let self_vi_composing =
            self.is_self_composed_vi(engine) && matches!(self.mode, Mode::Composing { .. });
        let display_preedit: std::borrow::Cow<'_, str> = if self_vi_composing {
            std::borrow::Cow::Owned(
                engine
                    .simulate_vi_lotus(buf, engine.effective_lotus_options())
                    .preedit_before_break,
            )
        } else {
            std::borrow::Cow::Borrowed(buf)
        };

        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
        let ctx = EvalContext {
            prev_word: self.prev_word.as_deref(),
            prev2_word: self.context_ring.prev_pair().0,
            recent_context: &ctx_buf[..ctx_len],
            boundary_punct: None,
            at_sentence_start: self.at_sentence_start,
            suppress_sentence_cap: self.suppress_sentence_cap,
            in_markdown_code: self.in_markdown_code,
            profile: self.profile,
        };
        let eff_cfg = self.effective_scorer_config(engine.store.scorer_config());
        let rule_view = engine.store.view_for_session(self.lang.as_str(), self.session_id);
        let exp = engine.explain_token_for_lang_with_config(
            self.lang.as_str(),
            buf,
            &ctx,
            &eff_cfg,
        );
        let buf_lower = buf.to_lowercase();
        let display_lower = display_preedit.to_lowercase();

        let mut out = Vec::with_capacity(max_candidates.min(32));
        if let EvalOutcome::Autocorrect { replacement, .. } = exp.outcome {
            if replacement != buf
                && replacement != display_preedit.as_ref()
                && !rule_view.is_pair_blocked(&buf_lower, &replacement.to_lowercase())
            {
                out.push(replacement);
            }
        }
        let known_english_escape = self_vi_composing
            && buf != display_preedit.as_ref()
            && engine.is_known_english_or_personal_for_passthrough(&buf_lower)
            && !rule_view.is_pair_blocked(&display_lower, &buf_lower);
        if known_english_escape && !out.iter().any(|existing| existing == buf) {
            out.push(buf.to_string());
        }
        for cand in exp.top_candidates {
            if out.len() >= max_candidates {
                break;
            }
            if cand.replacement == buf
                || cand.replacement == display_preedit.as_ref()
                || out.iter().any(|existing| existing == &cand.replacement)
                || rule_view.is_pair_blocked(&buf_lower, &cand.replacement.to_lowercase())
            {
                continue;
            }
            out.push(cand.replacement);
        }
        if self_vi_composing
            && !known_english_escape
            && buf != display_preedit.as_ref()
            && out.len() < max_candidates
            && !out.iter().any(|existing| existing == buf)
        {
            out.push(buf.to_string());
        }
        out.truncate(max_candidates);
        out
    }

    pub fn select_composing_candidate(
        &mut self,
        engine: &mut SmartKeyEngine,
        selected: &str,
        append_space: bool,
        now_ms: u64,
    ) -> Option<(usize, String)> {
        if selected.is_empty()
            || !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
        {
            return None;
        }
        let self_vi_composing =
            self.is_self_composed_vi(engine) && matches!(self.mode, Mode::Composing { .. });
        let self_vi_punct = self.is_self_composed_vi(engine);
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        let (raw_typed, prev_word_before, delete_chars, eval_lang, pending_punct) = match mode {
            Mode::Composing { buf, .. } => {
                (buf, self.prev_word.clone(), 0, self.lang.clone(), None)
            }
            Mode::EditingRestored {
                raw_typed,
                prev_word_before,
                buf,
                orig_lang,
                ..
            } => (
                raw_typed,
                prev_word_before,
                buf.chars().count(),
                orig_lang,
                None,
            ),
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                buf,
                ..
            } => (
                orig_word,
                prev_word_before,
                buf.chars().count(),
                self.lang.clone(),
                None,
            ),
            Mode::PendingPunct {
                word,
                punct,
                post_autocorrect: None,
                ..
            } => (
                word,
                self.prev_word.clone(),
                0,
                self.lang.clone(),
                Some(punct),
            ),
            other => {
                self.mode = other;
                return None;
            }
        };

        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        let prev2_before = self.context_ring.prev_pair().0.map(str::to_string);
        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
        let ctx = EvalContext {
            prev_word: prev_word_before.as_deref(),
            prev2_word: prev2_before.as_deref(),
            recent_context: &ctx_buf[..ctx_len],
            boundary_punct: pending_punct,
            at_sentence_start: self.at_sentence_start,
            suppress_sentence_cap: self.suppress_sentence_cap,
            in_markdown_code: self.in_markdown_code,
            profile: self.profile,
        };
        let eff_cfg = self
            .effective_scorer_config(engine.store.scorer_config())
            .into_owned();
        let auto_outcome = engine.evaluate_token_for_lang_with_config_and_momentum(
            eval_lang.as_str(),
            &raw_typed,
            &ctx,
            &eff_cfg,
            self_vi_composing || (pending_punct.is_some() && self_vi_punct),
            self.clause_log_odds(),
        );

        let mut dummy = Vec::new();
        self.flush_pending_split(engine, None, &mut dummy);
        self.flush_pending_unknown(engine, &mut dummy);
        engine.store.set_active_session_id(self.session_id);
        if now_ms > 0 {
            self.last_key_ms = now_ms;
        }
        self.last_contiguous = None;

        if let Some(punct_char) = pending_punct {
            let selected_word = selected.strip_suffix(punct_char).unwrap_or(selected);
            let punct_opt = selected.ends_with(punct_char).then_some(punct_char);
            let is_vi = self_vi_punct;
            let vi_sim = is_vi.then(|| {
                engine.simulate_vi_lotus(&raw_typed, engine.effective_lotus_options())
            });
            let matches_raw_or_vi = selected_word == raw_typed
                || vi_sim.as_ref().is_some_and(|sim| {
                    selected_word == sim.preedit_before_break
                        || selected_word == sim.committed_at_break
                });
            self.stage_pending_recent_word(engine, selected_word);
            engine.store.bump_committed_word_seq();
            if matches_raw_or_vi {
                if let EvalOutcome::Autocorrect { replacement, .. } = &auto_outcome {
                    if replacement != selected_word {
                        let _ = self.on_mobile_undo_keep(engine, &raw_typed, replacement);
                    }
                } else if !self.in_markdown_code
                    && engine
                        .store
                        .learning_config()
                        .allows_passive_unknown_in(self.profile)
                {
                    let should_record = if let Some(sim) = &vi_sim {
                        selected_word == raw_typed || !sim.is_valid_vietnamese
                    } else {
                        matches!(
                            auto_outcome,
                            EvalOutcome::Unchanged {
                                do_not_learn: false,
                                ..
                            }
                        )
                    };
                    if should_record {
                        let _ = engine.record_untouched_unknown_token(&eval_lang, selected_word);
                        let _ = engine.store.flush_dirty_state();
                    }
                }
                self.update_context_after_commit(engine, selected_word, punct_opt, append_space);
                self.mode = if punct_opt.is_none() && append_space {
                    Mode::AfterWord {
                        word: selected_word.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
            } else {
                self.update_context_after_commit(engine, selected_word, punct_opt, append_space);
                let mut trailing_boundaries = String::with_capacity(2);
                if let Some(p) = punct_opt {
                    trailing_boundaries.push(p);
                }
                if append_space {
                    trailing_boundaries.push(' ');
                }
                self.mode = Mode::JustAutocorrected {
                    raw_typed,
                    applied: selected_word.to_string(),
                    prev_word_before,
                    trailing_boundaries,
                    is_snippet: selected_word.contains(' '),
                    corrected_at_ms: now_ms,
                    was_space_fix: false,
                    orig_lang: eval_lang,
                };
                let _ = engine.store.flush_dirty_state();
            }
            self.last_space_ms = if append_space { Some(now_ms) } else { None };
            return Some((
                delete_chars,
                if append_space {
                    format!("{selected} ")
                } else {
                    selected.to_string()
                },
            ));
        }

        if self_vi_composing {
            let sim = engine.simulate_vi_lotus(&raw_typed, engine.effective_lotus_options());
            let preedit = sim.preedit_before_break;
            if selected == raw_typed && raw_typed != preedit {
                if sim.is_composed_vietnamese {
                    Self::maybe_stage_vi_passthrough_candidate(
                        engine,
                        &raw_typed,
                        &sim.committed_at_break.to_lowercase(),
                    );
                }
                if let EvalOutcome::Autocorrect { replacement, .. } = &auto_outcome {
                    if replacement != selected {
                        let _ = self.on_mobile_undo_keep(engine, &raw_typed, replacement);
                    }
                }
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = if append_space {
                    Mode::AfterWord {
                        word: selected.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
            } else if selected == preedit {
                if let EvalOutcome::Autocorrect { replacement, .. } = &auto_outcome {
                    if replacement != selected {
                        let _ = self.on_mobile_undo_keep(engine, &raw_typed, replacement);
                    }
                } else if !self.in_markdown_code
                    && !sim.is_valid_vietnamese
                    && engine
                        .store
                        .learning_config()
                        .allows_passive_unknown_in(self.profile)
                {
                    let _ = engine.record_untouched_unknown_token(&eval_lang, &preedit);
                    let _ = engine.store.flush_dirty_state();
                }
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = if append_space {
                    Mode::AfterWord {
                        word: selected.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
            } else {
                let undo_raw = if sim.is_valid_vietnamese && sim.is_composed_vietnamese {
                    preedit
                } else {
                    raw_typed
                };
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = Mode::JustAutocorrected {
                    raw_typed: undo_raw,
                    applied: selected.to_string(),
                    prev_word_before,
                    trailing_boundaries: if append_space {
                        " ".to_string()
                    } else {
                        String::new()
                    },
                    is_snippet: selected.contains(' '),
                    corrected_at_ms: now_ms,
                    was_space_fix: false,
                    orig_lang: eval_lang,
                };
                let _ = engine.store.flush_dirty_state();
            }
        } else if selected == raw_typed {
            if let EvalOutcome::Autocorrect { replacement, .. } = auto_outcome {
                if replacement != raw_typed {
                    let _ = self.on_mobile_undo_keep(engine, &raw_typed, &replacement);
                }
            } else if !self.in_markdown_code
                && matches!(
                    auto_outcome,
                    EvalOutcome::Unchanged {
                        do_not_learn: false,
                        ..
                    }
                )
                && engine
                    .store
                    .learning_config()
                    .allows_passive_unknown_in(self.profile)
            {
                let _ = engine.record_untouched_unknown_token(&eval_lang, &raw_typed);
                let _ = engine.store.flush_dirty_state();
            }
            self.stage_pending_recent_word(engine, selected);
            engine.store.bump_committed_word_seq();
            self.update_context_after_commit(engine, selected, None, append_space);
            self.mode = if append_space {
                Mode::AfterWord {
                    word: selected.to_string(),
                    prev_word_before,
                    prev_pair: None,
                    trailing_spaces: 1,
                }
            } else {
                Mode::Idle
            };
        } else {
            self.stage_pending_recent_word(engine, selected);
            engine.store.bump_committed_word_seq();
            self.update_context_after_commit(engine, selected, None, append_space);
            self.mode = Mode::JustAutocorrected {
                raw_typed,
                applied: selected.to_string(),
                prev_word_before,
                trailing_boundaries: if append_space {
                    " ".to_string()
                } else {
                    String::new()
                },
                is_snippet: selected.contains(' '),
                corrected_at_ms: now_ms,
                was_space_fix: false,
                orig_lang: eval_lang,
            };
            let _ = engine.store.flush_dirty_state();
        }
        self.last_space_ms = if append_space { Some(now_ms) } else { None };

        Some((
            delete_chars,
            if append_space {
                format!("{selected} ")
            } else {
                selected.to_string()
            },
        ))
    }

    // =========================================================================
    // Portable Word-Level Learner API (for Android HeliBoard JNI & `fcitx5-lotus` Phase 2)
    // =========================================================================

    /// Filters blocked pairs, shields `personal_dict` words, and applies user rule / `trouble_words`
    /// boosts onto an external candidate list (such as HeliBoard's `SuggestedWords`).
    pub fn filter_and_rerank_candidates(
        &self,
        engine: &SmartKeyEngine,
        typed: &str,
        candidates: &mut Vec<Candidate>,
    ) {
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            return;
        }
        let view = engine.store.view_for_session(self.lang.as_str(), self.session_id);
        let lower = typed.to_lowercase();
        candidates.retain(|c| !view.is_pair_blocked(&lower, &c.replacement.to_lowercase()));

        if let Some(corr) = view.lookup_correction(&lower) {
            let corr_lower = corr.to_lowercase();
            if !view.is_pair_blocked(&lower, &corr_lower) {
                candidates.retain(|c| c.replacement.to_lowercase() != corr_lower);
                candidates.insert(
                    0,
                    Candidate {
                        replacement: corr.to_string(),
                        score: 8.5,
                        edit_cost: 0.0,
                        freq: 255,
                        bigram_boost: 0.0,
                        kind: MatchKind::UserCorrectionRule,
                    },
                );
            }
        }

        if let Some(prev) = self.prev_word.as_deref() {
            if let Some(ctx_target) = view.lookup_context_rule(&prev.to_lowercase(), &lower) {
                let ctx_lower = ctx_target.to_lowercase();
                if !view.is_pair_blocked(&lower, &ctx_lower) {
                    candidates.retain(|c| c.replacement.to_lowercase() != ctx_lower);
                    candidates.insert(
                        0,
                        Candidate {
                            replacement: ctx_target.to_string(),
                            score: 9.0,
                            edit_cost: 0.0,
                            freq: 255,
                            bigram_boost: 1.0,
                            kind: MatchKind::UserContextRule,
                        },
                    );
                }
            }
        }

        for cand in candidates.iter_mut() {
            cand.score += view.trouble_word_boost(&cand.replacement.to_lowercase());
        }

        if view.is_personal_word(&lower) {
            candidates.retain(|c| c.replacement.to_lowercase() != lower);
            candidates.insert(
                0,
                Candidate {
                    replacement: typed.to_string(),
                    score: 100.0,
                    edit_cost: 0.0,
                    freq: 255,
                    bigram_boost: 0.0,
                    kind: MatchKind::ValidWord,
                },
            );
        }
    }

    /// HeliBoard hook: called when the mobile keyboard auto-commits `applied` in place of `raw_typed`.
    pub fn on_mobile_auto_commit(&mut self, raw_typed: &str, applied: &str) {
        if self.profile == AppProfile::Bypass {
            return;
        }
        if matches!(self.mode, Mode::Composing { .. }) {
            self.mode = Mode::Idle;
        }
        let prev = self.prev_word.clone();
        self.deferred.mobile_pending_undo = Some((raw_typed.to_string(), applied.to_string(), prev));
        self.prev_word = Some(applied.to_string());
        self.context_ring.push(applied);
    }

    /// HeliBoard hook: called when `revertCommit` fires on `1x BackSpace`.
    /// Immediately applies the `1x` session shield if the user keeps the reverted word, or awaits edit resolution.
    pub fn on_mobile_undo_keep(
        &mut self,
        engine: &mut SmartKeyEngine,
        raw_typed: &str,
        rejected: &str,
    ) -> LearnEvent {
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.deferred.mobile_pending_undo = None;
            return LearnEvent::None;
        }
        engine.store.set_active_session_id(self.session_id);
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        self.deferred.mobile_pending_undo = None;
        self.prev_word = Some(raw_typed.to_string());
        engine
            .store
            .log_backspace_undo(raw_typed, rejected, UndoResolution::KeptVerbatim);
        let lex = if self.lang.as_str() == "vi" && raw_typed.is_ascii() && rejected.is_ascii() {
            engine
                .registry
                .lexicon("en")
                .or_else(|| engine.registry.lexicon(self.lang.as_str()))
        } else {
            engine.registry.lexicon(self.lang.as_str())
        };
        record_undo_keep_verbatim_in_profile(
            &mut engine.store,
            lex,
            &self.lang,
            raw_typed,
            rejected,
            self.profile,
        )
    }

    /// HeliBoard hook: called when a user reverts an auto-commit and edits/commits `final_word`,
    /// OR manually edits `orig -> fixed` / taps a suggestion chip.
    pub fn on_mobile_manual_fix(
        &mut self,
        engine: &mut SmartKeyEngine,
        orig: &str,
        fixed: &str,
    ) -> Vec<LearnEvent> {
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.deferred.mobile_pending_undo = None;
            self.deferred.pending_recent_word = None;
            self.deferred.pending_unknown = None;
            return Vec::new();
        }
        engine.store.set_active_session_id(self.session_id);
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        let mut prior_events = Vec::new();
        if self.deferred.mobile_pending_undo.is_none()
            && self
                .deferred
                .pending_unknown
                .as_ref()
                .is_some_and(|(_, w, _)| eq_ignore_unicode_case(w, orig))
        {
            self.deferred.pending_recent_word = None;
            if let Some((_, pending_w, _)) = self.deferred.pending_unknown.take() {
                engine.store.cancel_pending_unfixed_unknown(&pending_w);
            }
        } else {
            self.flush_pending_recent_word(engine);
            self.flush_pending_unknown(engine, &mut prior_events);
        }
        engine.store.bump_committed_word_seq();
        if !self.in_markdown_code {
            engine.store.record_recent_word(&self.lang, fixed);
        }
        let lex = engine.registry.lexicon(self.lang.as_str());
        if let Some((raw_typed, rejected, prev_before)) = self.deferred.mobile_pending_undo.take() {
            if eq_ignore_unicode_case(&raw_typed, orig) {
                self.prev_word = Some(fixed.to_string());
                self.context_ring.push(fixed);
                let undo_lex =
                    if self.lang.as_str() == "vi" && raw_typed.is_ascii() && rejected.is_ascii() {
                        engine.registry.lexicon("en").or(lex)
                    } else {
                        lex
                    };
                let oracle: &dyn crate::traits::VocabularyOracle = undo_lex
                    .map(|l| l as &dyn crate::traits::VocabularyOracle)
                    .unwrap_or(&crate::traits::UnavailableVocabOracle);
                prior_events.extend(resolve_restored_edit_in_profile(
                    &mut engine.store,
                    undo_lex,
                    oracle,
                    &self.lang,
                    self.profile,
                    RestoredEdit {
                        prev_word: prev_before.as_deref(),
                        raw_typed: &raw_typed,
                        rejected: &rejected,
                        final_committed: fixed,
                    },
                ));
                return prior_events;
            }
            self.resolve_mismatched_mobile_undo(&mut engine.store, lex, &raw_typed, &rejected);
        }
        let prev = self.prev_word.clone();
        self.prev_word = Some(fixed.to_string());
        self.context_ring.push(fixed);
        let ev = if let Some(lex) = lex {
            record_manual_edit(
                &mut engine.store,
                Some(lex),
                &self.lang,
                prev.as_deref(),
                orig,
                fixed,
            )
        } else {
            let _ = crate::traits::VocabularyOracle::check_word(
                &crate::traits::UnavailableVocabOracle,
                &fixed.to_lowercase(),
            );
            LearnEvent::None
        };
        prior_events.push(ev);
        prior_events
    }

    pub(super) fn resolve_mismatched_mobile_undo(
        &self,
        store: &mut RuleStore,
        lex: Option<&PackLexicon>,
        raw_typed: &str,
        rejected: &str,
    ) {
        let _ = record_undo_keep_verbatim_in_profile(
            store,
            lex,
            &self.lang,
            raw_typed,
            rejected,
            self.profile,
        );
    }

    /// HeliBoard hook: called when a word is committed untouched (stages `3x -> personal_dict` if unknown).
    /// Defers 1 word so an immediate `BackSpace` cancels recent-word and untouched-unknown staging;
    /// returns the `LearnEvent` produced by flushing the prior staged word (or `LearnEvent::None`).
    pub fn on_mobile_untouched_commit(
        &mut self,
        engine: &mut SmartKeyEngine,
        word: &str,
    ) -> LearnEvent {
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.deferred.mobile_pending_undo = None;
            self.deferred.pending_recent_word = None;
            self.deferred.pending_unknown = None;
            return LearnEvent::None;
        }
        engine.store.set_active_session_id(self.session_id);
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        let mut events = Vec::new();
        self.flush_pending_recent_word(engine);
        self.flush_pending_unknown(engine, &mut events);
        self.flush_pending_split(engine, None, &mut events);
        engine.store.bump_committed_word_seq();
        self.stage_pending_recent_word(engine, word);
        self.deferred.mobile_pending_undo = None;
        if !self.in_markdown_code
            && engine
                .store
                .learning_config()
                .allows_passive_unknown_in(self.profile)
        {
            self.deferred.pending_unknown = Some((self.lang.clone(), word.to_string(), self.profile));
        }
        self.prev_word = Some(word.to_string());
        self.context_ring.push(word);
        events
            .into_iter()
            .find(|e| !matches!(e, LearnEvent::None))
            .unwrap_or(LearnEvent::None)
    }

    /// Phase 2 (`fcitx5-lotus`) hook: records a Telex-to-ASCII repair (`2x -> telex_passthrough`).
    pub fn on_lotus_passthrough_repair(
        &mut self,
        engine: &mut SmartKeyEngine,
        raw_ascii: &str,
    ) -> LearnEvent {
        if !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
            || self.in_markdown_code
            || !engine.store.learning_config().allows_fix_learning()
        {
            return LearnEvent::None;
        }
        let lower = raw_ascii.trim().to_lowercase();
        if !engine.is_known_english_or_personal_for_passthrough(&lower) {
            return LearnEvent::None;
        }
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        record_telex_passthrough_repair(&mut engine.store, &lower)
    }
}

