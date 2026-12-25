use crate::learner::{record_manual_edit_for_session, stage_telex_passthrough_candidate, LearnEvent};
use crate::store::UndoResolution;
use crate::traits::EvalContext;
use crate::types::{EvalOutcome, InputOrigin, UndoMode};

use super::context::{
    eq_ignore_unicode_case, ContextRingBuffer, Mode, PendingSplit, PostAutocorrectOrigin,
    SessionAction, SessionOutput,
};
use super::engine::SmartKeyEngine;
use super::state_machine::SmartKeySession;
use super::vi_telex;

impl SmartKeySession {
    pub(super) fn commit_active_without_autocorrect(
        &mut self,
        engine: &mut SmartKeyEngine,
        events: &mut Vec<LearnEvent>,
    ) {
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        match mode {
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                if !is_snippet && !buf.is_empty() {
                    Self::resolve_restored_non_snippet(
                        self.session_id,
                        engine,
                        &orig_lang,
                        self.profile,
                        prev_word_before.as_deref(),
                        &raw_typed,
                        &rejected,
                        &buf,
                        was_space_fix,
                        events,
                    );
                } else if is_snippet && !buf.is_empty() {
                    let res = if eq_ignore_unicode_case(&buf, &raw_typed) {
                        UndoResolution::KeptVerbatim
                    } else if eq_ignore_unicode_case(&buf, &rejected) {
                        UndoResolution::SelfConfirmCancelled
                    } else {
                        UndoResolution::EditedToThird {
                            final_word: buf.clone(),
                        }
                    };
                    engine
                        .store
                        .resolve_pending_undo_log(&raw_typed, &rejected, res);
                }
                if !buf.is_empty() {
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq_for_session(self.session_id);
                }
            }
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                buf,
                ..
            } => {
                if !buf.is_empty() && !self.in_markdown_code {
                    self.maybe_record_vi_passthrough_repair(engine, &orig_word, &buf);
                    let ev = if let Some(lex) = engine.registry.lexicon(self.lang.as_str()) {
                        record_manual_edit_for_session(
                        self.session_id,
                            &mut engine.store,
                            Some(lex),
                            &self.lang,
                            prev_word_before.as_deref(),
                            &orig_word,
                            &buf,
                        )
                    } else {
                        let _ = crate::traits::VocabularyOracle::check_word(
                            &crate::traits::UnavailableVocabOracle,
                            &buf.to_lowercase(),
                        );
                        LearnEvent::None
                    };
                    let check_unknown = matches!(
                        ev,
                        LearnEvent::Ignored(
                            crate::learner::SkipReason::TargetNotValidWord
                                | crate::learner::SkipReason::SameWord
                        )
                    );
                    if !matches!(ev, LearnEvent::None) {
                        events.push(ev);
                    }
                    if check_unknown {
                        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
                        let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
                        let ctx = EvalContext {
                            prev_word: prev_word_before.as_deref(),
                            prev2_word: self.context_ring.prev_pair().0,
                            recent_context: &ctx_buf[..ctx_len],
                            boundary_punct: None,
                            at_sentence_start: self.at_sentence_start,
                            suppress_sentence_cap: self.suppress_sentence_cap,
                            in_markdown_code: self.in_markdown_code,
                            profile: self.profile,
                        };
                        let eff_cfg = self.effective_scorer_config(engine.store.scorer_config());
                        if let EvalOutcome::Unchanged {
                            do_not_learn: false,
                            ..
                        } = engine
                            .view_for_session(self.session_id)
                            .evaluate_token_with_momentum(
                                self.lang.as_str(),
                                &buf,
                                &ctx,
                                &eff_cfg,
                                self.lotus_composing,
                                self.clause_log_odds(),
                            ) {
                            self.flush_pending_unknown(engine, events);
                            if engine
                                .store
                                .learning_config()
                                .allows_passive_unknown_in(self.profile)
                            {
                                self.deferred.pending_unknown =
                                    Some((self.lang.clone(), buf.clone(), self.profile));
                            }
                        }
                    }
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq_for_session(self.session_id);
                }
            }
            Mode::PendingPunct {
                word: buf,
                punct,
                post_autocorrect: Some(_),
                ..
            } => {
                if !buf.is_empty() {
                    self.update_context_after_commit(engine, &buf, Some(punct), false);
                }
            }
            Mode::PendingPunct {
                word: buf,
                peak_before_bs,
                lotus_composing,
                post_autocorrect: None,
                ..
            } if !buf.is_empty() => {
                if self.in_markdown_code {
                    self.flush_pending_recent_word(engine);
                } else {
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq_for_session(self.session_id);
                    self.record_active_buf_without_autocorrect(
                        engine,
                        buf,
                        peak_before_bs,
                        lotus_composing,
                        events,
                    );
                }
            }
            Mode::Composing {
                buf,
                peak_before_bs,
                ..
            } if !buf.is_empty() => {
                if self.in_markdown_code {
                    self.flush_pending_recent_word(engine);
                } else {
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq_for_session(self.session_id);
                    self.record_active_buf_without_autocorrect(
                        engine,
                        buf,
                        peak_before_bs,
                        self.lotus_composing,
                        events,
                    );
                }
            }
            _ => {}
        }
    }

    pub(super) fn record_active_buf_without_autocorrect(
        &mut self,
        engine: &mut SmartKeyEngine,
        buf: String,
        peak_before_bs: Option<String>,
        lotus_active: bool,
        events: &mut Vec<LearnEvent>,
    ) {
        let check_unknown = if let Some(peak) = peak_before_bs {
            let ev = if let Some(lex) = engine.registry.lexicon(self.lang.as_str()) {
                record_manual_edit_for_session(
                        self.session_id,
                    &mut engine.store,
                    Some(lex),
                    &self.lang,
                    self.prev_word.as_deref(),
                    &peak,
                    &buf,
                )
            } else {
                let _ = crate::traits::VocabularyOracle::check_word(
                    &crate::traits::UnavailableVocabOracle,
                    &buf.to_lowercase(),
                );
                LearnEvent::None
            };
            let is_unk = matches!(
                ev,
                LearnEvent::Ignored(
                    crate::learner::SkipReason::TargetNotValidWord
                        | crate::learner::SkipReason::SameWord
                )
            );
            if !matches!(ev, LearnEvent::None) {
                events.push(ev);
            }
            is_unk
        } else {
            true
        };
        if check_unknown {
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
            if let EvalOutcome::Unchanged {
                do_not_learn: false,
                ..
            } = engine
                .view_for_session(self.session_id)
                .evaluate_token_with_momentum(
                    self.lang.as_str(),
                    &buf,
                    &ctx,
                    &eff_cfg,
                    lotus_active,
                    self.clause_log_odds(),
                ) {
                self.flush_pending_unknown(engine, events);
                if engine
                    .store
                    .learning_config()
                    .allows_passive_unknown_in(self.profile)
                {
                    self.deferred.pending_unknown = Some((self.lang.clone(), buf, self.profile));
                }
            }
        }
    }

    pub(super) fn handle_backspace(&mut self, engine: &mut SmartKeyEngine, now_ms: u64) -> SessionOutput {
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        match mode {
            Mode::Idle => {
                self.deferred.pending_recent_word = None;
                if let Some((_, pending_w, _)) = self.deferred.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.prev_word = None;
                self.context_ring.clear();
                self.last_contiguous = None;
                SessionOutput::passthrough()
            }
            Mode::JustAutocorrected {
                raw_typed,
                applied,
                prev_word_before,
                mut trailing_boundaries,
                is_snippet,
                corrected_at_ms,
                was_space_fix,
                orig_lang,
            } => {
                let (undo_window, undo_mode) = {
                    let c = engine.store.compiled();
                    (c.undo_window_ms, c.undo_mode)
                };
                let in_window = now_ms.saturating_sub(corrected_at_ms) <= undo_window;
                match undo_mode {
                    UndoMode::Immediate => {
                        if in_window {
                            self.deferred.pending_recent_word = None;
                            engine.store.log_backspace_undo_in(self.lang.as_str(), self.app.as_deref(), 
                                &raw_typed,
                                &applied,
                                UndoResolution::Triggered,
                            );
                            let delete_chars =
                                applied.chars().count() + trailing_boundaries.chars().count();
                            let restored = raw_typed.clone();
                            for _ in applied.split_whitespace() {
                                self.context_ring.pop_last();
                            }
                            self.prev_word = prev_word_before.clone();
                            self.last_contiguous = None;
                            self.mode = Mode::EditingRestored {
                                raw_typed,
                                rejected: applied,
                                prev_word_before,
                                buf: restored.clone(),
                                is_snippet,
                                was_space_fix,
                                orig_lang,
                            };
                            SessionOutput {
                                action: SessionAction::Replace {
                                    delete_chars,
                                    insert: restored,
                                },
                                matched_kind: None,
                                learn_events: Vec::new(),
                            }
                        } else {
                            self.prev_word = None;
                            self.context_ring.clear();
                            self.last_contiguous = None;
                            SessionOutput::passthrough()
                        }
                    }
                    UndoMode::Step => {
                        if !in_window {
                            self.prev_word = None;
                            self.context_ring.clear();
                            self.last_contiguous = None;
                            SessionOutput::passthrough()
                        } else if !trailing_boundaries.is_empty() {
                            trailing_boundaries.pop();
                            self.last_contiguous = None;
                            if trailing_boundaries.is_empty() {
                                self.deferred.pending_recent_word = None;
                                self.at_sentence_start = false;
                                self.suppress_sentence_cap = false;
                            }
                            self.mode = Mode::JustAutocorrected {
                                raw_typed,
                                applied,
                                prev_word_before,
                                trailing_boundaries,
                                is_snippet,
                                corrected_at_ms: now_ms,
                                was_space_fix,
                                orig_lang,
                            };
                            SessionOutput::passthrough()
                        } else {
                            self.deferred.pending_recent_word = None;
                            engine.store.log_backspace_undo_in(self.lang.as_str(), self.app.as_deref(), 
                                &raw_typed,
                                &applied,
                                UndoResolution::Triggered,
                            );
                            let delete_chars = applied.chars().count();
                            let restored = raw_typed.clone();
                            for _ in applied.split_whitespace() {
                                self.context_ring.pop_last();
                            }
                            self.prev_word = prev_word_before.clone();
                            self.last_contiguous = None;
                            self.mode = Mode::EditingRestored {
                                raw_typed,
                                rejected: applied,
                                prev_word_before,
                                buf: restored.clone(),
                                is_snippet,
                                was_space_fix,
                                orig_lang,
                            };
                            SessionOutput {
                                action: SessionAction::Replace {
                                    delete_chars,
                                    insert: restored,
                                },
                                matched_kind: None,
                                learn_events: Vec::new(),
                            }
                        }
                    }
                    UndoMode::Off => {
                        if in_window && !trailing_boundaries.is_empty() {
                            trailing_boundaries.pop();
                            self.last_contiguous = None;
                            if trailing_boundaries.is_empty() {
                                self.deferred.pending_recent_word = None;
                                self.at_sentence_start = false;
                                self.suppress_sentence_cap = false;
                            }
                            self.mode = Mode::JustAutocorrected {
                                raw_typed,
                                applied,
                                prev_word_before,
                                trailing_boundaries,
                                is_snippet,
                                corrected_at_ms: now_ms,
                                was_space_fix,
                                orig_lang,
                            };
                        } else if trailing_boundaries.is_empty() {
                            self.deferred.pending_recent_word = None;
                            self.last_contiguous = None;
                            for _ in applied.split_whitespace() {
                                self.context_ring.pop_last();
                            }
                            let mut buf = applied;
                            buf.pop();
                            if buf.is_empty() {
                                self.prev_word = None;
                                self.context_ring.clear();
                            } else {
                                self.prev_word = prev_word_before;
                                self.mode = Mode::Composing {
                                    buf,
                                    peak_before_bs: None,
                                    origin: InputOrigin::PlainAscii,
                                };
                            }
                        } else {
                            self.prev_word = None;
                            self.context_ring.clear();
                            self.last_contiguous = None;
                        }
                        SessionOutput::passthrough()
                    }
                }
            }
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                mut buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                self.deferred.pending_recent_word = None;
                if buf.is_empty() {
                    // Clause-Erase Cancel: user held BackSpace past index 0 into previous word!
                    engine.store.resolve_pending_undo_log(
                        &raw_typed,
                        &rejected,
                        UndoResolution::ClauseErased,
                    );
                    if was_space_fix {
                        engine.store.record_space_fix_undo();
                    }
                    self.prev_word = None;
                    self.context_ring.clear();
                    self.last_contiguous = None;
                } else {
                    buf.pop();
                    self.mode = Mode::EditingRestored {
                        raw_typed,
                        rejected,
                        prev_word_before,
                        buf,
                        is_snippet,
                        was_space_fix,
                        orig_lang,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::AfterWord {
                word,
                prev_word_before,
                prev_pair,
                trailing_spaces,
            } => {
                self.deferred.pending_recent_word = None;
                // Cancel untouched-unknown staging since user immediately backspaced into this word!
                if let Some((_, pending_w, _)) = self.deferred.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.last_contiguous = None;
                if trailing_spaces > 1 {
                    self.mode = Mode::AfterWord {
                        word,
                        prev_word_before,
                        prev_pair,
                        trailing_spaces: trailing_spaces - 1,
                    };
                } else if let Some(ps) = self.deferred.pending_split.take() {
                    self.context_ring.pop_last();
                    match ps {
                        PendingSplit::ManualEdit {
                            orig_word,
                            prev_word_before: pwb,
                            w1,
                        } => {
                            self.prev_word = pwb.clone();
                            self.mode = Mode::EditingPrevious {
                                orig_word,
                                prev_word_before: pwb,
                                prev_pair,
                                buf: w1,
                            };
                        }
                        PendingSplit::RestoredEdit {
                            raw_typed,
                            rejected,
                            prev_word_before: pwb,
                            w1,
                            was_space_fix,
                            orig_lang,
                        } => {
                            self.prev_word = pwb.clone();
                            self.mode = Mode::EditingRestored {
                                raw_typed,
                                rejected,
                                prev_word_before: pwb,
                                buf: w1,
                                is_snippet: false,
                                was_space_fix,
                                orig_lang,
                            };
                        }
                    }
                } else {
                    self.context_ring.pop_last();
                    self.prev_word = prev_word_before.clone();
                    self.mode = Mode::EditingPrevious {
                        orig_word: word.clone(),
                        prev_word_before,
                        prev_pair,
                        buf: word,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                prev_pair,
                mut buf,
            } => {
                self.deferred.pending_recent_word = None;
                self.last_contiguous = None;
                if buf.is_empty() {
                    if let Some((orig_w1, prev_before_w1)) = prev_pair {
                        self.context_ring.pop_last();
                        self.prev_word = prev_before_w1.clone();
                        self.mode = Mode::EditingPreviousPair {
                            orig_w1: orig_w1.clone(),
                            orig_w2: orig_word,
                            prev_word_before: prev_before_w1,
                            buf_w1: orig_w1,
                            committed_w1: None,
                            buf_w2: String::new(),
                        };
                    } else {
                        // Row 6: Backspaced past index 0 into a 2nd word -> ignore (`>1` word erase)!
                        self.prev_word = None;
                        self.context_ring.clear();
                    }
                } else {
                    buf.pop();
                    self.mode = Mode::EditingPrevious {
                        orig_word,
                        prev_word_before,
                        prev_pair,
                        buf,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::EditingPreviousPair {
                orig_w1,
                orig_w2,
                prev_word_before,
                mut buf_w1,
                mut committed_w1,
                mut buf_w2,
            } => {
                self.last_contiguous = None;
                if committed_w1.is_some() {
                    if buf_w2.is_empty() {
                        buf_w1 = committed_w1.take().unwrap_or_default();
                    } else {
                        buf_w2.pop();
                    }
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1,
                        committed_w1,
                        buf_w2,
                    };
                } else if buf_w1.is_empty() {
                    self.prev_word = None;
                    self.context_ring.clear();
                } else {
                    buf_w1.pop();
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1,
                        committed_w1,
                        buf_w2,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::PendingPunct {
                word,
                peak_before_bs,
                lotus_composing,
                post_autocorrect,
                ..
            } => {
                // Backspace deletes the provisional `.`, `:`, or `;`
                if let Some(origin) = post_autocorrect {
                    self.at_sentence_start = false;
                    self.suppress_sentence_cap = false;
                    self.mode = Mode::JustAutocorrected {
                        raw_typed: origin.raw_typed,
                        applied: word,
                        prev_word_before: origin.prev_word_before,
                        trailing_boundaries: String::new(),
                        is_snippet: origin.is_snippet,
                        corrected_at_ms: now_ms,
                        was_space_fix: origin.was_space_fix,
                        orig_lang: origin.orig_lang,
                    };
                } else {
                    self.lotus_composing = lotus_composing;
                    self.mode = Mode::Composing {
                        buf: word,
                        peak_before_bs,
                        origin: InputOrigin::PlainAscii,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::Composing {
                mut buf,
                mut peak_before_bs,
                origin,
            } => {
                if buf.is_empty() {
                    self.prev_word = None;
                    self.context_ring.clear();
                } else {
                    let cur_chars = buf.chars().count();
                    if cur_chars >= 3 || self.lang.as_str() == "vi" {
                        let replace_peak = match &peak_before_bs {
                            None => true,
                            Some(prev_peak) => cur_chars > prev_peak.chars().count(),
                        };
                        if replace_peak {
                            peak_before_bs = Some(buf.clone());
                        }
                    }
                    if self.lang.as_str() == "vi" && self.lotus_composing {
                        let opts = engine.effective_lotus_options();
                        if self.mobile_self_compose_vi {
                            buf = vi_telex::backspace_telex_keys(
                                &buf,
                                opts,
                                engine.active_vi_syllables(),
                            );
                        } else {
                            let before_screen = engine
                                .simulate_vi_lotus(&buf, opts)
                                .preedit_before_break
                                .chars()
                                .count();
                            buf.pop();
                            while !buf.is_empty() {
                                let after_screen = engine
                                    .simulate_vi_lotus(&buf, opts)
                                    .preedit_before_break
                                    .chars()
                                    .count();
                                if after_screen < before_screen {
                                    break;
                                }
                                buf.pop();
                            }
                        }
                    } else {
                        buf.pop();
                    }
                    if !(buf.is_empty() && self.lang.as_str() == "vi" && self.lotus_composing) {
                        self.mode = Mode::Composing {
                            buf,
                            peak_before_bs,
                            origin,
                        };
                    }
                }
                SessionOutput::passthrough()
            }
        }
    }

    pub(super) fn handle_ctrl_backspace(&mut self, engine: &mut SmartKeyEngine) -> SessionOutput {
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        match mode {
            Mode::JustAutocorrected {
                raw_typed,
                applied,
                prev_word_before,
                trailing_boundaries,
                is_snippet,
                corrected_at_ms,
                was_space_fix,
                orig_lang,
            } => {
                self.deferred.pending_recent_word = None;
                let (undo_window, undo_mode) = {
                    let c = engine.store.compiled();
                    (c.undo_window_ms, c.undo_mode)
                };
                self.last_contiguous = None;
                let single_word_space = !applied.chars().any(char::is_whitespace)
                    && trailing_boundaries.chars().all(char::is_whitespace);
                if undo_mode == UndoMode::Off {
                    if single_word_space {
                        self.prev_word = prev_word_before;
                        self.context_ring.pop_last();
                    } else {
                        self.prev_word = None;
                        self.context_ring.clear();
                    }
                } else if self.last_key_ms.saturating_sub(corrected_at_ms) <= undo_window
                    && single_word_space
                {
                    engine.store.log_backspace_undo_in(self.lang.as_str(), self.app.as_deref(), 
                        &raw_typed,
                        &applied,
                        UndoResolution::Triggered,
                    );
                    self.context_ring.pop_last();
                    self.prev_word = prev_word_before.clone();
                    self.mode = Mode::EditingRestored {
                        raw_typed,
                        rejected: applied,
                        prev_word_before,
                        buf: String::new(),
                        is_snippet,
                        was_space_fix,
                        orig_lang,
                    };
                } else {
                    self.prev_word = None;
                    self.context_ring.clear();
                }
            }
            Mode::AfterWord {
                word,
                prev_word_before,
                prev_pair,
                ..
            } => {
                self.deferred.pending_recent_word = None;
                if let Some((_, pending_w, _)) = self.deferred.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.last_contiguous = None;
                if let Some(ps) = self.deferred.pending_split.take() {
                    let mut dummy = Vec::new();
                    self.deferred.pending_split = Some(ps);
                    self.flush_pending_split(engine, None, &mut dummy);
                }
                self.context_ring.pop_last();
                self.prev_word = prev_word_before.clone();
                self.mode = Mode::EditingPrevious {
                    orig_word: word,
                    prev_word_before,
                    prev_pair,
                    buf: String::new(),
                };
            }
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                prev_pair,
                buf,
            } if !buf.is_empty() => {
                self.deferred.pending_recent_word = None;
                self.last_contiguous = None;
                self.mode = Mode::EditingPrevious {
                    orig_word,
                    prev_word_before,
                    prev_pair,
                    buf: String::new(),
                };
            }
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                self.deferred.pending_recent_word = None;
                self.last_contiguous = None;
                if buf.is_empty() {
                    engine.store.resolve_pending_undo_log(
                        &raw_typed,
                        &rejected,
                        UndoResolution::ClauseErased,
                    );
                    if was_space_fix {
                        engine.store.record_space_fix_undo();
                    }
                    self.prev_word = None;
                    self.context_ring.clear();
                } else {
                    self.mode = Mode::EditingRestored {
                        raw_typed,
                        rejected,
                        prev_word_before,
                        buf: String::new(),
                        is_snippet,
                        was_space_fix,
                        orig_lang,
                    };
                }
            }
            Mode::Composing {
                buf,
                peak_before_bs,
                origin,
            } if !buf.is_empty() => {
                let peak = if buf.chars().count() >= 3 {
                    Some(buf)
                } else {
                    peak_before_bs
                };
                self.mode = Mode::Composing {
                    buf: String::new(),
                    peak_before_bs: peak,
                    origin,
                };
            }
            _ => {
                // Deleting past index 0 into previous word -> reset cleanly to Idle
                self.deferred.pending_recent_word = None;
                if let Some((_, pending_w, _)) = self.deferred.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.prev_word = None;
                self.context_ring.clear();
            }
        }
        SessionOutput::passthrough()
    }

    pub(super) fn finish_post_autocorrect_pending_punct(
        &mut self,
        engine: &SmartKeyEngine,
        word: String,
        punct_char: char,
        origin: PostAutocorrectOrigin,
        next_ch: char,
        now_ms: u64,
    ) -> SessionOutput {
        if Self::is_immediate_boundary(next_ch) {
            self.update_context_after_commit(engine, &word, Some(punct_char), false);
            let mut trailing_boundaries = String::with_capacity(4);
            trailing_boundaries.push(punct_char);
            trailing_boundaries.push(next_ch);
            self.mode = Mode::JustAutocorrected {
                raw_typed: origin.raw_typed,
                applied: word,
                prev_word_before: origin.prev_word_before,
                trailing_boundaries,
                is_snippet: origin.is_snippet,
                corrected_at_ms: now_ms,
                was_space_fix: origin.was_space_fix,
                orig_lang: origin.orig_lang,
            };
        } else {
            self.context_ring.pop_last();
            self.prev_word = origin.prev_word_before;
            let mut merged = word;
            merged.push(punct_char);
            merged.push(next_ch);
            self.mode = Mode::Composing {
                buf: merged,
                peak_before_bs: None,
                origin: InputOrigin::PlainAscii,
            };
        }
        SessionOutput::passthrough()
    }


    pub(super) fn maybe_stage_vi_passthrough_candidate(
        engine: &mut SmartKeyEngine,
        cand_ascii: &str,
        composed_lower: &str,
    ) {
        if vi_telex::is_impossible_standalone_vi_syllable(composed_lower) {
            return;
        }
        let cand_lower = cand_ascii.to_lowercase();
        if !engine.is_known_english_or_personal_for_passthrough(&cand_lower) {
            return;
        }
        let _ = stage_telex_passthrough_candidate(&mut engine.store, cand_ascii);
    }

    pub(super) fn maybe_record_vi_passthrough_repair(
        &mut self,
        engine: &mut SmartKeyEngine,
        orig_word: &str,
        new_buf: &str,
    ) {
        if self.lang.as_str() != "vi" || !vi_telex::has_any_vietnamese_rune(orig_word) {
            return;
        }
        let opts = engine.effective_lotus_options();
        let buf_sim = engine.simulate_vi_lotus(new_buf, opts);
        let cand_ascii =
            if !buf_sim.is_composed_vietnamese && buf_sim.preedit_before_break.is_ascii() {
                buf_sim.preedit_before_break.as_str()
            } else if !self.lotus_composing && new_buf.is_ascii() {
                new_buf
            } else {
                return;
            };
        if cand_ascii.len() < 2 {
            return;
        }
        let re_sim = engine.simulate_vi_lotus(cand_ascii, opts);
        if eq_ignore_unicode_case(&re_sim.committed_at_break, orig_word) {
            let composed_lower = re_sim.committed_at_break.to_lowercase();
            Self::maybe_stage_vi_passthrough_candidate(engine, cand_ascii, &composed_lower);
        }
    }

}
