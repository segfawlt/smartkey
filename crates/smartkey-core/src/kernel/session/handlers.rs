use crate::learner::{record_manual_edit_for_session, record_manual_space_shift, LearnEvent};
#[cfg(feature = "lang-latin")]
use crate::lexicon::PackTier;
use crate::store::UndoResolution;
#[cfg(feature = "lang-latin")]
use crate::traits::LanguageScorer;
use crate::traits::{EvalContext, UserRuleView};
use crate::types::{AppProfile, EvalOutcome, InputOrigin, MatchKind};

use super::context::{
    eq_ignore_unicode_case, should_defer_pending_split, ContextRingBuffer, ContiguousPrevWord,
    KeyInput, Mode, PendingSplit, PostAutocorrectOrigin, SessionAction, SessionOutput,
};
use super::engine::SmartKeyEngine;
use super::state_machine::SmartKeySession;

impl SmartKeySession {
    pub(super) fn handle_char(&mut self, engine: &mut SmartKeyEngine, ch: char, now_ms: u64) -> SessionOutput {
        let prev_space_ms = self.last_space_ms.take();
        // Backtick toggles inline Markdown code immunity (`` `code` ``)
        if ch == '`' {
            let mut learn_events = Vec::new();
            let is_editing_unconfirmed = matches!(
                self.mode,
                Mode::EditingRestored { .. }
                    | Mode::EditingPrevious { .. }
                    | Mode::EditingPreviousPair { .. }
            );
            self.flush_pending_split(engine, None, &mut learn_events);
            self.commit_active_without_autocorrect(engine, &mut learn_events);
            if is_editing_unconfirmed {
                self.deferred.pending_recent_word = None;
            }
            self.mode = Mode::Idle;
            self.last_contiguous = None;
            self.context_ring.clear();
            self.in_markdown_code = !self.in_markdown_code;
            return SessionOutput::with_events(learn_events);
        }

        let mut learn_events = Vec::new();
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);

        match mode {
            Mode::PendingPunct {
                word,
                peak_before_bs,
                punct,
                on_screen_word_chars,
                lotus_composing,
                post_autocorrect,
            } => {
                if let Some(origin) = post_autocorrect {
                    return self.finish_post_autocorrect_pending_punct(
                        engine, word, punct, origin, ch, now_ms,
                    );
                }
                if Self::is_immediate_boundary(ch) {
                    return self.finish_token_at_boundary_inner(
                        engine,
                        word,
                        peak_before_bs,
                        Some(punct),
                        ch,
                        1,
                        on_screen_word_chars,
                        false,
                        lotus_composing,
                        now_ms,
                        learn_events,
                    );
                }
                let mut merged = word;
                merged.push(punct);
                merged.push(ch);
                self.mode = Mode::Composing {
                    buf: merged,
                    peak_before_bs,
                    origin: InputOrigin::PlainAscii,
                };
                return SessionOutput::passthrough();
            }

            // 3. User is editing a restored word right after `1x BackSpace` undo
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                mut buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                if Self::is_immediate_boundary(ch)
                    || (!buf.is_empty() && matches!(ch, '.' | ':' | ';'))
                {
                    let is_space = ch == ' ' || ch == '\t';
                    let is_pure_space = ch == ' ';
                    let punct = if is_space { None } else { Some(ch) };
                    if !is_snippet && !buf.is_empty() {
                        let is_keep_or_cancel = eq_ignore_unicode_case(&buf, &raw_typed)
                            || eq_ignore_unicode_case(&buf, &rejected);
                        if !is_keep_or_cancel
                            && should_defer_pending_split(&orig_lang, is_pure_space, &raw_typed, &buf)
                        {
                            self.deferred.pending_split = Some(PendingSplit::RestoredEdit {
                                raw_typed,
                                rejected,
                                prev_word_before: prev_word_before.clone(),
                                w1: buf.clone(),
                                was_space_fix,
                                orig_lang: orig_lang.clone(),
                            });
                        } else {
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
                                &mut learn_events,
                            );
                        }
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
                    #[cfg(feature = "lang-latin")]
                    let prev_at_sentence_start =
                        self.at_sentence_start && !self.suppress_sentence_cap;
                    if !buf.is_empty() {
                        self.stage_pending_recent_word(engine, &buf);
                        engine.store.bump_committed_word_seq_for_session(self.session_id);
                    }
                    self.update_context_after_commit(engine, &buf, punct, is_space);
                    if is_pure_space && !buf.is_empty() && !buf.chars().any(char::is_whitespace)
                        && self.lang.as_str() != "vi"
                    {
                        self.last_contiguous = Some(ContiguousPrevWord {
                            #[cfg(feature = "lang-latin")]
                            raw_typed: buf.clone(),
                            on_screen: buf.clone(),
                            prev_before: prev_word_before.clone(),
                            space_count: 1,
                            #[cfg(feature = "lang-latin")]
                            at_sentence_start: prev_at_sentence_start,
                        });
                    } else {
                        self.last_contiguous = None;
                    }
                    if is_space && !buf.is_empty() {
                        if is_pure_space {
                            self.last_space_ms = Some(now_ms);
                        }
                        self.mode = Mode::AfterWord {
                            word: buf,
                            prev_word_before,
                            prev_pair: None,
                            trailing_spaces: 1,
                        };
                    }
                    return SessionOutput::with_events(learn_events);
                }
                buf.push(ch);
                self.mode = Mode::EditingRestored {
                    raw_typed,
                    rejected,
                    prev_word_before,
                    buf,
                    is_snippet,
                    was_space_fix,
                    orig_lang,
                };
                return SessionOutput::passthrough();
            }

            // 4. User backspaced across `Space` into the previous untouched word
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                prev_pair,
                mut buf,
            } => {
                if Self::is_immediate_boundary(ch)
                    || (!buf.is_empty() && matches!(ch, '.' | ':' | ';'))
                {
                    let is_space = ch == ' ' || ch == '\t';
                    let is_pure_space = ch == ' ';
                    let punct = if is_space { None } else { Some(ch) };
                    if !buf.is_empty() {
                        self.flush_pending_split(engine, Some(&buf), &mut learn_events);
                        if should_defer_pending_split(&self.lang, is_pure_space, &orig_word, &buf) {
                            self.deferred.pending_split = Some(PendingSplit::ManualEdit {
                                orig_word,
                                prev_word_before: prev_word_before.clone(),
                                w1: buf.clone(),
                            });
                        } else if !self.in_markdown_code {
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
                                learn_events.push(ev);
                            }
                            if check_unknown {
                                let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
                                let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
                                let ctx = EvalContext {
                                    prev_word: prev_word_before.as_deref(),
                                    prev2_word: self.context_ring.prev_pair().0,
                                    recent_context: &ctx_buf[..ctx_len],
                                    boundary_punct: punct,
                                    at_sentence_start: self.at_sentence_start,
                                    suppress_sentence_cap: self.suppress_sentence_cap,
                                    in_markdown_code: self.in_markdown_code,
                                    profile: self.profile,
                                };
                                let eff_cfg =
                                    self.effective_scorer_config(engine.store.scorer_config());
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
                                    self.flush_pending_unknown(engine, &mut learn_events);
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
                        }
                    }
                    #[cfg(feature = "lang-latin")]
                    let prev_at_sentence_start =
                        self.at_sentence_start && !self.suppress_sentence_cap;
                    if !buf.is_empty() {
                        self.stage_pending_recent_word(engine, &buf);
                        engine.store.bump_committed_word_seq_for_session(self.session_id);
                    }
                    self.update_context_after_commit(engine, &buf, punct, is_space);
                    if is_pure_space && !buf.is_empty() && !buf.chars().any(char::is_whitespace)
                        && self.lang.as_str() != "vi"
                    {
                        self.last_contiguous = Some(ContiguousPrevWord {
                            #[cfg(feature = "lang-latin")]
                            raw_typed: buf.clone(),
                            on_screen: buf.clone(),
                            prev_before: prev_word_before.clone(),
                            space_count: 1,
                            #[cfg(feature = "lang-latin")]
                            at_sentence_start: prev_at_sentence_start,
                        });
                    } else {
                        self.last_contiguous = None;
                    }
                    if is_space && !buf.is_empty() {
                        if is_pure_space {
                            self.last_space_ms = Some(now_ms);
                        }
                        self.mode = Mode::AfterWord {
                            word: buf,
                            prev_word_before,
                            prev_pair,
                            trailing_spaces: 1,
                        };
                    }
                    return SessionOutput::with_events(learn_events);
                }
                buf.push(ch);
                self.mode = Mode::EditingPrevious {
                    orig_word,
                    prev_word_before,
                    prev_pair,
                    buf,
                };
                return SessionOutput::passthrough();
            }

            // 4b. User backspaced across a second `Space` into `(word1, word2)`
            Mode::EditingPreviousPair {
                orig_w1,
                orig_w2,
                prev_word_before,
                mut buf_w1,
                committed_w1,
                mut buf_w2,
            } => {
                if let Some(new_w1) = committed_w1 {
                    if Self::is_immediate_boundary(ch)
                        || (!buf_w2.is_empty() && matches!(ch, '.' | ':' | ';'))
                    {
                        let is_space = ch == ' ' || ch == '\t';
                        let punct = if is_space { None } else { Some(ch) };
                        if !buf_w2.is_empty() {
                            let lex = engine.registry.lexicon(self.lang.as_str());
                            let ev = record_manual_space_shift(
                                &mut engine.store,
                                lex,
                                &self.lang,
                                &orig_w1,
                                &orig_w2,
                                &new_w1,
                                Some(&buf_w2),
                            );
                            if !matches!(ev, LearnEvent::None) {
                                learn_events.push(ev);
                            }
                        }
                        #[cfg(feature = "lang-latin")]
                        let prev_at_sentence_start =
                            self.at_sentence_start && !self.suppress_sentence_cap;
                        if !buf_w2.is_empty() {
                            self.stage_pending_recent_word(engine, &buf_w2);
                            engine.store.bump_committed_word_seq_for_session(self.session_id);
                        }
                        self.update_context_after_commit(engine, &buf_w2, punct, is_space);
                        if ch == ' ' && !buf_w2.is_empty() {
                            let pair_prev = Some((new_w1.clone(), prev_word_before));
                            self.last_contiguous = Some(ContiguousPrevWord {
                                #[cfg(feature = "lang-latin")]
                                raw_typed: buf_w2.clone(),
                                on_screen: buf_w2.clone(),
                                prev_before: Some(new_w1.clone()),
                                space_count: 1,
                                #[cfg(feature = "lang-latin")]
                                at_sentence_start: prev_at_sentence_start,
                            });
                            self.mode = Mode::AfterWord {
                                word: buf_w2,
                                prev_word_before: Some(new_w1),
                                prev_pair: pair_prev,
                                trailing_spaces: 1,
                            };
                        } else {
                            self.last_contiguous = None;
                        }
                        return SessionOutput::with_events(learn_events);
                    }
                    buf_w2.push(ch);
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1,
                        committed_w1: Some(new_w1),
                        buf_w2,
                    };
                    return SessionOutput::passthrough();
                } else if Self::is_immediate_boundary(ch)
                    || (!buf_w1.is_empty() && matches!(ch, '.' | ':' | ';'))
                {
                    let concat_lower = format!("{orig_w1}{orig_w2}").to_lowercase();
                    if ch == ' ' {
                        if buf_w1.is_empty() {
                            self.prev_word = None;
                            self.last_contiguous = None;
                            return SessionOutput::with_events(learn_events);
                        }
                        if buf_w1.to_lowercase() == concat_lower {
                            let lex = engine.registry.lexicon(self.lang.as_str());
                            let ev = record_manual_space_shift(
                                &mut engine.store,
                                lex,
                                &self.lang,
                                &orig_w1,
                                &orig_w2,
                                &buf_w1,
                                None,
                            );
                            if !matches!(ev, LearnEvent::None) {
                                learn_events.push(ev);
                            }
                            #[cfg(feature = "lang-latin")]
                            let prev_at_sentence_start =
                                self.at_sentence_start && !self.suppress_sentence_cap;
                            self.stage_pending_recent_word(engine, &buf_w1);
                            engine.store.bump_committed_word_seq_for_session(self.session_id);
                            self.update_context_after_commit(engine, &buf_w1, None, true);
                            self.last_contiguous = Some(ContiguousPrevWord {
                                #[cfg(feature = "lang-latin")]
                                raw_typed: buf_w1.clone(),
                                on_screen: buf_w1.clone(),
                                prev_before: prev_word_before.clone(),
                                space_count: 1,
                                #[cfg(feature = "lang-latin")]
                                at_sentence_start: prev_at_sentence_start,
                            });
                            self.mode = Mode::AfterWord {
                                word: buf_w1,
                                prev_word_before,
                                prev_pair: None,
                                trailing_spaces: 1,
                            };
                            return SessionOutput::with_events(learn_events);
                        }
                        self.mode = Mode::EditingPreviousPair {
                            orig_w1,
                            orig_w2,
                            prev_word_before,
                            buf_w1: String::new(),
                            committed_w1: Some(buf_w1),
                            buf_w2: String::new(),
                        };
                        return SessionOutput::passthrough();
                    }
                    if !buf_w1.is_empty() && buf_w1.to_lowercase() == concat_lower {
                        let lex = engine.registry.lexicon(self.lang.as_str());
                        let ev = record_manual_space_shift(
                            &mut engine.store,
                            lex,
                            &self.lang,
                            &orig_w1,
                            &orig_w2,
                            &buf_w1,
                            None,
                        );
                        if !matches!(ev, LearnEvent::None) {
                            learn_events.push(ev);
                        }
                    }
                    if !buf_w1.is_empty() {
                        self.stage_pending_recent_word(engine, &buf_w1);
                        engine.store.bump_committed_word_seq_for_session(self.session_id);
                    }
                    self.update_context_after_commit(engine, &buf_w1, Some(ch), false);
                    self.last_contiguous = None;
                    return SessionOutput::with_events(learn_events);
                } else {
                    buf_w1.push(ch);
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1,
                        committed_w1: None,
                        buf_w2,
                    };
                    return SessionOutput::passthrough();
                }
            }

            // 5. Normal composing word
            Mode::Composing {
                mut buf,
                peak_before_bs,
                origin,
            } => {
                if ch == '.' || ch == ':' {
                    let on_screen_word_chars = self.is_self_composed_vi(engine).then(|| {
                        engine
                            .simulate_vi_lotus(&buf, engine.effective_lotus_options())
                            .committed_at_break
                            .chars()
                            .count()
                    });
                    self.mode = Mode::PendingPunct {
                        word: buf,
                        peak_before_bs,
                        punct: ch,
                        on_screen_word_chars,
                        lotus_composing: self.lotus_composing,
                        post_autocorrect: None,
                    };
                    return SessionOutput::passthrough();
                }
                if ch == ';' {
                    let on_screen_word_chars = self.is_self_composed_vi(engine).then(|| {
                        engine
                            .simulate_vi_lotus(&buf, engine.effective_lotus_options())
                            .committed_at_break
                            .chars()
                            .count()
                    });
                    self.mode = Mode::PendingPunct {
                        word: buf,
                        peak_before_bs,
                        punct: ';',
                        on_screen_word_chars,
                        lotus_composing: self.lotus_composing,
                        post_autocorrect: None,
                    };
                    return SessionOutput::passthrough();
                }
                if Self::is_immediate_boundary(ch) {
                    return self.finish_token_at_boundary_inner(
                        engine,
                        buf,
                        peak_before_bs,
                        None,
                        ch,
                        0,
                        None,
                        false,
                        self.lotus_composing,
                        now_ms,
                        learn_events,
                    );
                }
                buf.push(ch);
                self.mode = Mode::Composing {
                    buf,
                    peak_before_bs,
                    origin,
                };
                return SessionOutput::passthrough();
            }

            // 6. Immediately after an autocorrect: allow trailing boundaries (e.g. `"fomr, "`) or
            //    peeled post-backspace punctuation/suffix edits (`"reosurce <BS>. "`, `"reosurce <BS>s "`)!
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
                if ch == ' '
                    && self.mobile_double_space_period
                    && self.profile != AppProfile::Bypass
                    && !self.in_markdown_code
                    && prev_space_ms.is_some_and(|t| now_ms.saturating_sub(t) <= 500)
                    && trailing_boundaries == " "
                    && applied.chars().last().is_some_and(char::is_alphanumeric)
                {
                    self.last_contiguous = None;
                    self.update_context_after_commit(engine, &applied, Some('.'), true);
                    self.mode = Mode::JustAutocorrected {
                        raw_typed,
                        applied,
                        prev_word_before,
                        trailing_boundaries: ". ".to_string(),
                        is_snippet,
                        corrected_at_ms,
                        was_space_fix,
                        orig_lang,
                    };
                    return SessionOutput {
                        action: SessionAction::Replace {
                            delete_chars: 1,
                            insert: ". ".to_string(),
                        },
                        matched_kind: None,
                        learn_events,
                    };
                }
                if (ch == ' ' || ch == '\t')
                    && !trailing_boundaries.ends_with(' ')
                    && !trailing_boundaries.ends_with('\t')
                {
                    let was_empty = trailing_boundaries.is_empty();
                    trailing_boundaries.push(ch);
                    if was_empty {
                        #[cfg(feature = "lang-latin")]
                        let prev_at_sentence_start =
                            self.at_sentence_start && !self.suppress_sentence_cap;
                        // Under `UndoMode::Step`, 1st BackSpace popped `' '` without popping `applied`
                        // from `context_ring`. Only push `applied` if `prev_word` was cleared earlier
                        // (e.g. deleted punctuation); otherwise `applied` is already in `context_ring`.
                        if self.prev_word.is_none() {
                            self.update_context_after_commit(engine, &applied, None, true);
                        } else {
                            self.at_sentence_start = false;
                            self.suppress_sentence_cap = false;
                        }
                        if ch == ' '
                            && self.lang.as_str() != "vi"
                            && !applied.chars().any(char::is_whitespace)
                            && !raw_typed.chars().any(char::is_whitespace)
                        {
                            self.last_contiguous = Some(ContiguousPrevWord {
                                #[cfg(feature = "lang-latin")]
                                raw_typed: raw_typed.clone(),
                                on_screen: applied.clone(),
                                prev_before: prev_word_before.clone(),
                                space_count: 1,
                                #[cfg(feature = "lang-latin")]
                                at_sentence_start: prev_at_sentence_start,
                            });
                        }
                    }
                    self.mode = Mode::JustAutocorrected {
                        raw_typed,
                        applied,
                        prev_word_before,
                        trailing_boundaries,
                        is_snippet,
                        corrected_at_ms,
                        was_space_fix,
                        orig_lang,
                    };
                    return SessionOutput::passthrough();
                }
                if trailing_boundaries.is_empty() {
                    if ch == '.' || ch == ':' || ch == ';' {
                        let word_chars = applied.chars().count();
                        self.mode = Mode::PendingPunct {
                            word: applied,
                            peak_before_bs: None,
                            punct: ch,
                            on_screen_word_chars: Some(word_chars),
                            lotus_composing: false,
                            post_autocorrect: Some(PostAutocorrectOrigin {
                                raw_typed,
                                prev_word_before,
                                is_snippet,
                                was_space_fix,
                                orig_lang,
                            }),
                        };
                        return SessionOutput::passthrough();
                    }
                    if Self::is_immediate_boundary(ch) {
                        trailing_boundaries.push(ch);
                        self.update_context_after_commit(engine, &applied, Some(ch), false);
                        self.mode = Mode::JustAutocorrected {
                            raw_typed,
                            applied,
                            prev_word_before,
                            trailing_boundaries,
                            is_snippet,
                            corrected_at_ms,
                            was_space_fix,
                            orig_lang,
                        };
                        return SessionOutput::passthrough();
                    }
                    if !Self::is_opening_delimiter_when_idle(ch) {
                        self.deferred.pending_recent_word = None;
                        for _ in applied.split_whitespace() {
                            self.context_ring.pop_last();
                        }
                        self.prev_word = prev_word_before;
                        self.last_contiguous = None;
                        let mut buf = applied;
                        buf.push(ch);
                        self.mode = Mode::Composing {
                            buf,
                            peak_before_bs: None,
                            origin: InputOrigin::PlainAscii,
                        };
                        return SessionOutput::passthrough();
                    }
                }
                // User moved on to new characters -> start normal handling from Idle
            }

            // 7. Immediately after an untouched word + `' '`
            Mode::AfterWord {
                word,
                prev_word_before,
                prev_pair,
                trailing_spaces,
            } => {
                if ch == ' '
                    && trailing_spaces == 1
                    && self.mobile_double_space_period
                    && self.profile != AppProfile::Bypass
                    && !self.in_markdown_code
                    && prev_space_ms.is_some_and(|t| now_ms.saturating_sub(t) <= 500)
                    && word.chars().last().is_some_and(char::is_alphanumeric)
                {
                    self.flush_pending_split(engine, None, &mut learn_events);
                    self.flush_pending_unknown(engine, &mut learn_events);
                    self.last_contiguous = None;
                    self.update_context_after_commit(engine, &word, Some('.'), true);
                    self.mode = Mode::Idle;
                    return SessionOutput {
                        action: SessionAction::Replace {
                            delete_chars: 1,
                            insert: ". ".to_string(),
                        },
                        matched_kind: None,
                        learn_events,
                    };
                }
                if ch == ' ' || ch == '\t' {
                    self.flush_pending_split(engine, None, &mut learn_events);
                    self.last_contiguous = None;
                    self.mode = Mode::AfterWord {
                        word,
                        prev_word_before,
                        prev_pair,
                        trailing_spaces: trailing_spaces + 1,
                    };
                    return SessionOutput::with_events(learn_events);
                }
                // User started typing the next word without backspacing `word` -> confirm untouched unknown!
                self.flush_pending_unknown(engine, &mut learn_events);
            }

            Mode::Idle => {}
        }

        // Starting from `Idle` (or transitioning out of `JustAutocorrected` / `AfterWord`):
        // Leading `;` and `:` are allowed to start `Composing` so `;addr` / `:sig` snippets work
        // while non-snippets (`:wq`, `;)`) safely hit `TokenAnalysis::Bypass`.
        if Self::is_immediate_boundary(ch) || Self::is_opening_delimiter_when_idle(ch) || ch == '.'
        {
            self.flush_pending_split(engine, None, &mut learn_events);
            self.last_contiguous = None;
            if Self::ends_sentence(ch) {
                self.prev_word = None;
                self.context_ring.clear();
                self.lang_momentum.clear();
                self.at_sentence_start = true;
                self.suppress_sentence_cap = false;
            } else if ch != ' ' && ch != '\t' && !Self::is_opening_delimiter_when_idle(ch) {
                self.prev_word = None;
                self.context_ring.clear();
            }
            return SessionOutput::with_events(learn_events);
        }

        // User began typing a new word without backspacing any prior punctuation-terminated unknown word
        self.flush_pending_unknown(engine, &mut learn_events);
        self.flush_pending_recent_word(engine);

        let mut buf = String::with_capacity(8);
        buf.push(ch);
        self.mode = Mode::Composing {
            buf,
            peak_before_bs: None,
            origin: InputOrigin::PlainAscii,
        };
        SessionOutput::with_events(learn_events)
    }


    /// Evaluates a buffered word immediately after `fcitx5-lotus` filters a boundary key
    /// (`Space`, `,`, `.`, `!`, `?`, `;`, `:`) and commits the restored or composed word via
    /// `EventType::InputContextCommitString`.
    ///
    /// Verifies `committed_text` is a suffix of `sim.committed_at_break + boundary_ch` so Lotus
    /// macro expansions (`ko -> "không "`) and fast buffered-key batches (`"uowcss a"`) are never
    /// touched.
    pub fn on_lotus_boundary_commit(
        &mut self,
        engine: &mut SmartKeyEngine,
        boundary_ch: char,
        committed_text: &str,
        now_ms: u64,
    ) -> SessionOutput {
        if !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
            || !engine.store.compiled().vi_lotus_enabled
        {
            self.reset_state_only();
            return SessionOutput::passthrough();
        }
        if now_ms > 0 {
            self.last_key_ms = now_ms;
        }
        self.lotus_composing = true;

        if committed_text.is_empty() || !committed_text.ends_with(boundary_ch) {
            return self.process_key(engine, KeyInput::NavOrClick, now_ms);
        }

        let mut learn_events = Vec::new();
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        let (word, peak_before_bs, prior_punct, extra_buffered) = match mode {
            Mode::Composing {
                buf,
                peak_before_bs,
                ..
            } => (buf, peak_before_bs, None, 0usize),
            Mode::PendingPunct {
                word,
                punct,
                post_autocorrect: Some(origin),
                ..
            } if Self::is_immediate_boundary(boundary_ch) => {
                return self.finish_post_autocorrect_pending_punct(
                    engine, word, punct, origin, boundary_ch, now_ms,
                );
            }
            Mode::PendingPunct {
                word,
                peak_before_bs,
                punct,
                post_autocorrect: None,
                ..
            } if Self::is_immediate_boundary(boundary_ch) => {
                (word, peak_before_bs, Some(punct), 1usize)
            }
            other => {
                self.mode = other;
                return self.process_key(engine, KeyInput::NavOrClick, now_ms);
            }
        };

        let opts = engine.effective_lotus_options();
        let sim = engine.simulate_vi_lotus(&word, opts);
        let mut expected_commit = String::with_capacity(sim.committed_at_break.len() + 4);
        expected_commit.push_str(&sim.committed_at_break);
        expected_commit.push(boundary_ch);

        // If `committed_text` is not a suffix of `sim.committed_at_break + boundary_ch`, Lotus
        // expanded a user macro (`ko -> "không "`) or custom rule: update context and step aside!
        if !expected_commit.ends_with(committed_text) {
            self.flush_pending_unknown(engine, &mut learn_events);
            self.flush_pending_recent_word(engine);
            let is_space = boundary_ch == ' ' || boundary_ch == '\t';
            let punct = prior_punct.or(if is_space { None } else { Some(boundary_ch) });
            let macro_body = committed_text
                .strip_suffix(boundary_ch)
                .unwrap_or(committed_text);
            self.stage_pending_recent_word(engine, macro_body);
            engine.store.bump_committed_word_seq_for_session(self.session_id);
            self.update_context_after_commit(
                engine,
                macro_body,
                punct,
                is_space && prior_punct.is_none(),
            );
            return SessionOutput::with_events(learn_events);
        }

        let committed_word_chars = sim.committed_at_break.chars().count();
        if prior_punct.is_none() && (boundary_ch == '.' || boundary_ch == ':' || boundary_ch == ';') {
            self.mode = Mode::PendingPunct {
                word,
                peak_before_bs,
                punct: boundary_ch,
                on_screen_word_chars: Some(committed_word_chars),
                lotus_composing: true,
                post_autocorrect: None,
            };
            return SessionOutput::passthrough();
        }
        if !Self::is_immediate_boundary(boundary_ch) {
            return SessionOutput::with_events(learn_events);
        }

        self.finish_token_at_boundary_inner(
            engine,
            word,
            peak_before_bs,
            prior_punct,
            boundary_ch,
            extra_buffered,
            Some(committed_word_chars),
            true,
            true,
            now_ms,
            learn_events,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_token_at_boundary_inner(
        &mut self,
        engine: &mut SmartKeyEngine,
        word: String,
        peak_before_bs: Option<String>,
        prior_punct: Option<char>,
        trigger_ch: char,
        extra_buffered_chars: usize,
        on_screen_word_override: Option<usize>,
        boundary_already_committed: bool,
        lotus_active: bool,
        now_ms: u64,
        mut learn_events: Vec<LearnEvent>,
    ) -> SessionOutput {
        self.flush_pending_unknown(engine, &mut learn_events);
        self.flush_pending_recent_word(engine);
        let self_vi = self.is_self_composed_vi(engine);
        let is_trigger_space = trigger_ch == ' ' || trigger_ch == '\t';
        let is_pure_space = trigger_ch == ' ' && prior_punct.is_none();
        let effective_punct = prior_punct.or(if is_trigger_space {
            None
        } else {
            Some(trigger_ch)
        });
        let make_trailing_boundaries = |prior: Option<char>, trig: char| -> String {
            let mut tb = String::with_capacity(2);
            if let Some(p) = prior {
                tb.push(p);
            }
            tb.push(trig);
            tb
        };
        let prev_before = self.prev_word.clone();
        let prev2_before = self.context_ring.prev_pair().0.map(str::to_string);
        let prev_at_sentence_start = self.at_sentence_start && !self.suppress_sentence_cap;
        let prev_pair_for_after = self
            .last_contiguous
            .as_ref()
            .filter(|lc| lc.space_count == 1 && self.lang.as_str() != "vi")
            .map(|lc| (lc.on_screen.clone(), lc.prev_before.clone()));

        // Pre-Space mid-word manual fix (`"cna" -> BS -> "can "`):
        // The user ALREADY manually edited this word mid-flight; learn from `(peak -> word)` and
        // do not overwrite their fresh manual edit with statistical guesses!
        if let Some(peak) = peak_before_bs {
            let self_vi_sim = self_vi
                .then(|| engine.simulate_vi_lotus(&word, engine.effective_lotus_options()));
            let final_word = self_vi_sim
                .as_ref()
                .map(|s| s.committed_at_break.clone())
                .unwrap_or_else(|| word.clone());
            if !final_word.is_empty() {
                self.flush_pending_split(engine, Some(&final_word), &mut learn_events);
            } else {
                self.flush_pending_split(engine, None, &mut learn_events);
            }
            let check_unknown = if self.lang.as_str() != "vi" {
                if should_defer_pending_split(&self.lang, is_pure_space, &peak, &word) {
                    self.deferred.pending_split = Some(PendingSplit::ManualEdit {
                        orig_word: peak,
                        prev_word_before: prev_before.clone(),
                        w1: word.clone(),
                    });
                    false
                } else {
                    let ev = if let Some(lex) = engine.registry.lexicon(self.lang.as_str()) {
                        record_manual_edit_for_session(
                                    self.session_id,
                            &mut engine.store,
                            Some(lex),
                            &self.lang,
                            prev_before.as_deref(),
                            &peak,
                            &word,
                        )
                    } else {
                        let _ = crate::traits::VocabularyOracle::check_word(
                            &crate::traits::UnavailableVocabOracle,
                            &word.to_lowercase(),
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
                        learn_events.push(ev);
                    }
                    is_unk
                }
            } else {
                true
            };
            if check_unknown && !self.in_markdown_code {
                let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
                let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
                let ctx = EvalContext {
                    prev_word: prev_before.as_deref(),
                    prev2_word: prev2_before.as_deref(),
                    recent_context: &ctx_buf[..ctx_len],
                    boundary_punct: effective_punct,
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
                        &word,
                        &ctx,
                        &eff_cfg,
                        lotus_active,
                        self.clause_log_odds(),
                    ) {
                    if engine
                        .store
                        .learning_config()
                        .allows_passive_unknown_in(self.profile)
                    {
                        self.deferred.pending_unknown =
                            Some((self.lang.clone(), final_word.clone(), self.profile));
                    }
                }
            }
            self.stage_pending_recent_word(engine, &final_word);
            engine.store.bump_committed_word_seq_for_session(self.session_id);
            self.record_vi_clause_momentum(
                engine,
                &final_word,
                self_vi_sim
                    .as_ref()
                    .is_some_and(|s| s.is_valid_vietnamese && s.is_composed_vietnamese),
            );
            self.update_context_after_commit(
                engine,
                &final_word,
                effective_punct,
                is_trigger_space && prior_punct.is_none(),
            );
            if is_pure_space
                && !final_word.is_empty()
                && !final_word.chars().any(char::is_whitespace)
                && self.lang.as_str() != "vi"
            {
                self.last_contiguous = Some(ContiguousPrevWord {
                    #[cfg(feature = "lang-latin")]
                    raw_typed: final_word.clone(),
                    on_screen: final_word.clone(),
                    prev_before: prev_before.clone(),
                    space_count: 1,
                    #[cfg(feature = "lang-latin")]
                    at_sentence_start: prev_at_sentence_start,
                });
            } else {
                self.last_contiguous = None;
            }
            if is_trigger_space && prior_punct.is_none() {
                if is_pure_space {
                    self.last_space_ms = Some(now_ms);
                }
                self.mode = Mode::AfterWord {
                    word: final_word.clone(),
                    prev_word_before: prev_before,
                    prev_pair: prev_pair_for_after,
                    trailing_spaces: 1,
                };
            }
            if let Some(sim) = self_vi_sim {
                let trailing_boundaries = make_trailing_boundaries(prior_punct, trigger_ch);
                let delete_chars =
                    on_screen_word_override.unwrap_or(sim.screen_chars) + extra_buffered_chars;
                return SessionOutput {
                    action: SessionAction::Replace {
                        delete_chars,
                        insert: format!("{final_word}{trailing_boundaries}"),
                    },
                    matched_kind: None,
                    learn_events: learn_events
                        .into_iter()
                        .filter(|e| !matches!(e, LearnEvent::None))
                        .collect(),
                };
            }
            return SessionOutput::with_events(learn_events);
        }

        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
        let ctx = EvalContext {
            prev_word: prev_before.as_deref(),
            prev2_word: prev2_before.as_deref(),
            recent_context: &ctx_buf[..ctx_len],
            boundary_punct: effective_punct,
            at_sentence_start: self.at_sentence_start,
            suppress_sentence_cap: self.suppress_sentence_cap,
            in_markdown_code: self.in_markdown_code,
            profile: self.profile,
        };
        let eff_cfg = self.effective_scorer_config(engine.store.scorer_config()).into_owned();

        let is_vi_lotus = self.lang.as_str() == "vi" && engine.store.compiled().vi_lotus_enabled;
        let lotus_opts = engine.effective_lotus_options();
        let vi_sim = if is_vi_lotus && lotus_active {
            let sim = engine.simulate_vi_lotus(&word, lotus_opts);
            // If Lotus itself is performing a uinput fallback burst on an unfiltered test path,
            // step aside until `on_lotus_boundary_commit` delivers the completed commit.
            if sim.needs_uinput_restore_on_break && !boundary_already_committed && !self_vi {
                self.record_vi_clause_momentum(
                    engine,
                    &sim.committed_at_break,
                    sim.is_valid_vietnamese && sim.is_composed_vietnamese,
                );
                self.update_context_after_commit(
                    engine,
                    &sim.committed_at_break,
                    effective_punct,
                    is_trigger_space && prior_punct.is_none(),
                );
                return SessionOutput::with_events(learn_events);
            }
            let composed_lower = sim.committed_at_break.to_lowercase();
            let needs_sentence_cap = prev_at_sentence_start
                && eff_cfg.auto_capitalize_sentence
                && sim
                    .committed_at_break
                    .chars()
                    .all(|c| c.is_alphabetic() && c.is_lowercase());
            // If Lotus already composed a valid Vietnamese word with Vietnamese runes (e.g. `"tiếng"`),
            // leave it untouched unless `telex_passthrough`, sentence auto-cap, or the Momentum Shield applies.
            if sim.is_valid_vietnamese
                && sim.is_composed_vietnamese
                && !needs_sentence_cap
                && !engine.should_passthrough_telex_with_momentum(
                    &word,
                    &ctx,
                    &composed_lower,
                    self.clause_log_odds(),
                )
            {
                let trailing_boundaries = make_trailing_boundaries(prior_punct, trigger_ch);
                let insert = if self_vi {
                    Some(format!("{}{trailing_boundaries}", sim.committed_at_break))
                } else {
                    None
                };
                let delete_chars =
                    on_screen_word_override.unwrap_or(sim.screen_chars) + extra_buffered_chars;
                self.stage_pending_recent_word(engine, &sim.committed_at_break);
                engine.store.bump_committed_word_seq_for_session(self.session_id);
                self.record_vi_clause_momentum(engine, &sim.committed_at_break, true);
                self.update_context_after_commit(
                    engine,
                    &sim.committed_at_break,
                    effective_punct,
                    is_trigger_space && prior_punct.is_none(),
                );
                if is_trigger_space && prior_punct.is_none() {
                    if is_pure_space {
                        self.last_space_ms = Some(now_ms);
                    }
                    self.mode = Mode::AfterWord {
                        word: sim.committed_at_break,
                        prev_word_before: prev_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    };
                }
                return match insert {
                    Some(insert) => SessionOutput {
                        action: SessionAction::Replace {
                            delete_chars,
                            insert,
                        },
                        matched_kind: None,
                        learn_events: learn_events
                            .into_iter()
                            .filter(|e| !matches!(e, LearnEvent::None))
                            .collect(),
                    },
                    None => SessionOutput::with_events(learn_events),
                };
            }
            Some(sim)
        } else {
            None
        };

        let outcome = engine
            .view_for_session(self.session_id)
            .evaluate_token_with_momentum(
                self.lang.as_str(),
                &word,
                &ctx,
                &eff_cfg,
                lotus_active,
                self.clause_log_odds(),
            );

        // Layer 1 cross-space resegmentation (`addi n -> add in`, `theo ther -> the other`,
        // `cany ou -> can you`, `th e -> the`) for direct-keyboard Latin/English.
        if engine.store.compiled().enabled
            && !is_vi_lotus
            && self.lang.as_str() != "vi"
            && !self.in_markdown_code
            && self.profile != AppProfile::Bypass
        {
            #[cfg(feature = "lang-latin")]
            if let (Some(last), Some(scorer)) = (
                self.last_contiguous.as_ref().filter(|lc| lc.space_count == 1),
                engine.scorer_for(self.lang.as_str()),
            ) {
                let prev_raw_opt = if last.on_screen != last.raw_typed {
                    Some(last.raw_typed.as_str())
                } else {
                    None
                };
                let rule_view = engine.store.view_for_session(self.lang.as_str(), self.session_id);
                if let Some(shift) = scorer.evaluate_space_shift(
                    &last.on_screen,
                    prev_raw_opt,
                    &word,
                    last.prev_before.as_deref(),
                    last.at_sentence_start,
                    &eff_cfg,
                    &rule_view,
                ) {
                    let wins = match &outcome {
                        EvalOutcome::Unchanged { .. } => true,
                        EvalOutcome::Autocorrect { kind, .. } => match kind {
                            MatchKind::UserSnippet
                            | MatchKind::UserContextRule
                            | MatchKind::UserCorrectionRule
                            | MatchKind::ShorthandExpansion
                            | MatchKind::ShiftSlip
                            | MatchKind::ProperNoun
                            | MatchKind::DialectNormalization
                            | MatchKind::Contraction => false,
                            _ => {
                                !shift.prev_on_screen_valid
                                    || shift.used_prev_raw
                                    || (shift.prev_on_screen_freq < 130
                                        && shift.bg_12 >= 0.65
                                        && shift.avg_freq >= 220.0)
                            }
                        },
                    };
                    if wins {
                        let raw_pair = format!("{} {word}", last.on_screen);
                        let prev_before_pair = last.prev_before.clone();
                        let prev_on_screen_chars = last.on_screen.chars().count();
                        self.flush_pending_split(engine, None, &mut learn_events);
                        let mut trailing_boundaries = String::with_capacity(2);
                        if let Some(p) = prior_punct {
                            trailing_boundaries.push(p);
                        }
                        trailing_boundaries.push(trigger_ch);
                        let mut insert = String::with_capacity(
                            shift.replacement.len() + trailing_boundaries.len(),
                        );
                        insert.push_str(&shift.replacement);
                        insert.push_str(&trailing_boundaries);
                        let base_chars = on_screen_word_override.unwrap_or_else(|| word.chars().count());
                        let delete_chars = prev_on_screen_chars
                            + 1
                            + base_chars
                            + extra_buffered_chars
                            + usize::from(boundary_already_committed);

                        engine.store.log_autocorrect_applied_with_context_in(self.lang.as_str(), self.app.as_deref(), 
                            prev_before_pair.as_deref(),
                            &raw_pair,
                            &shift.replacement,
                            MatchKind::SpaceShift,
                        );
                        self.stage_pending_recent_word(engine, &shift.replacement);
                        engine.store.bump_committed_word_seq_for_session(self.session_id);
                        self.context_ring.pop_last();
                        self.update_context_after_commit(
                            engine,
                            &shift.replacement,
                            effective_punct,
                            is_trigger_space && prior_punct.is_none(),
                        );
                        self.last_contiguous = None;
                        self.mode = Mode::JustAutocorrected {
                            raw_typed: raw_pair,
                            applied: shift.replacement,
                            prev_word_before: prev_before_pair,
                            trailing_boundaries,
                            is_snippet: false,
                            corrected_at_ms: now_ms,
                            was_space_fix: true,
                            orig_lang: self.lang.clone(),
                        };
                        return SessionOutput {
                            action: SessionAction::Replace {
                                delete_chars,
                                insert,
                            },
                            matched_kind: Some(MatchKind::SpaceShift),
                            learn_events,
                        };
                    }
                }
            }
        }

        match outcome {
            EvalOutcome::Autocorrect {
                replacement, kind, ..
            } => {
                if !replacement.is_empty() {
                    self.flush_pending_split(engine, Some(&replacement), &mut learn_events);
                } else {
                    self.flush_pending_split(engine, None, &mut learn_events);
                }
                let mut trailing_boundaries = String::with_capacity(2);
                if let Some(p) = prior_punct {
                    trailing_boundaries.push(p);
                }
                trailing_boundaries.push(trigger_ch);

                let mut insert =
                    String::with_capacity(replacement.len() + trailing_boundaries.len());
                insert.push_str(&replacement);
                insert.push_str(&trailing_boundaries);

                if boundary_already_committed {
                    let on_screen_word = vi_sim
                        .as_ref()
                        .map(|s| s.committed_at_break.as_str())
                        .unwrap_or(word.as_str());
                    if replacement == on_screen_word {
                        self.stage_pending_recent_word(engine, &replacement);
                        engine.store.bump_committed_word_seq_for_session(self.session_id);
                        self.record_vi_clause_momentum(
                            engine,
                            &replacement,
                            vi_sim.as_ref().is_some_and(|s| {
                                s.is_composed_vietnamese && replacement == s.committed_at_break
                            }),
                        );
                        self.update_context_after_commit(
                            engine,
                            &replacement,
                            effective_punct,
                            is_trigger_space && prior_punct.is_none(),
                        );
                        self.last_contiguous = None;
                        return SessionOutput::with_events(learn_events);
                    }
                }

                engine.store.log_autocorrect_applied_with_context_in(self.lang.as_str(), self.app.as_deref(), 
                    prev_before.as_deref(),
                    &word,
                    &replacement,
                    kind,
                );

                let base_chars = on_screen_word_override.unwrap_or_else(|| {
                    vi_sim
                        .as_ref()
                        .map(|s| s.screen_chars)
                        .unwrap_or_else(|| word.chars().count())
                });
                let delete_chars =
                    base_chars + extra_buffered_chars + usize::from(boundary_already_committed);

                // For a `telex_passthrough` / Momentum-Shield restore (`"of"` replacing `"ò"`),
                // or sentence-start auto-capitalization of a valid Vietnamese word (`"Chào"` from `"chào"`),
                // `1x BackSpace` reverts to the lowercase/composed form.
                let undo_raw_typed = match &vi_sim {
                    Some(s)
                        if s.is_composed_vietnamese
                            && (replacement == word
                                || (kind == MatchKind::ShiftSlip
                                    && s.is_valid_vietnamese
                                    && replacement.to_lowercase()
                                        == s.committed_at_break.to_lowercase())) =>
                    {
                        s.committed_at_break.clone()
                    }
                    _ => word,
                };

                self.stage_pending_recent_word(engine, &replacement);
                engine.store.bump_committed_word_seq_for_session(self.session_id);
                self.record_vi_clause_momentum(
                    engine,
                    &replacement,
                    vi_sim
                        .as_ref()
                        .is_some_and(|s| s.is_composed_vietnamese && replacement == s.committed_at_break),
                );
                self.update_context_after_commit(
                    engine,
                    &replacement,
                    effective_punct,
                    is_trigger_space && prior_punct.is_none(),
                );
                if is_pure_space
                    && self.lang.as_str() != "vi"
                    && !undo_raw_typed.chars().any(char::is_whitespace)
                    && !replacement.chars().any(char::is_whitespace)
                {
                    self.last_contiguous = Some(ContiguousPrevWord {
                        #[cfg(feature = "lang-latin")]
                        raw_typed: undo_raw_typed.clone(),
                        on_screen: replacement.clone(),
                        prev_before: prev_before.clone(),
                        space_count: 1,
                        #[cfg(feature = "lang-latin")]
                        at_sentence_start: prev_at_sentence_start,
                    });
                } else {
                    self.last_contiguous = None;
                }
                let was_space_fix =
                    matches!(kind, MatchKind::SpaceShift | MatchKind::MissedSpaceSplit);
                if is_pure_space {
                    self.last_space_ms = Some(now_ms);
                }
                self.mode = Mode::JustAutocorrected {
                    raw_typed: undo_raw_typed,
                    applied: replacement,
                    prev_word_before: prev_before,
                    trailing_boundaries,
                    is_snippet: kind == MatchKind::UserSnippet,
                    corrected_at_ms: now_ms,
                    was_space_fix,
                    orig_lang: self.lang.clone(),
                };

                SessionOutput {
                    action: SessionAction::Replace {
                        delete_chars,
                        insert,
                    },
                    matched_kind: Some(kind),
                    learn_events,
                }
            }
            EvalOutcome::Unchanged {
                reason,
                do_not_learn,
            } => {
                // `$t+1$` English `a <-> an` phonology on `last_contiguous` (runs only when
                // `evaluate_space_shift` did not fire and `outcome` did not rewrite `word`).
                if engine.store.compiled().enabled
                    && !boundary_already_committed
                    && self.lang.as_str() == "en"
                    && !self.in_markdown_code
                    && self.profile != AppProfile::Bypass
                    && reason == MatchKind::ValidWord
                {
                    if let Some(last) = self.last_contiguous.as_ref().filter(|lc| lc.space_count == 1)
                    {
                        let last_screen = last.on_screen.as_str();
                        if matches!(last_screen, "a" | "A" | "an" | "An") {
                            let curr_core = word.trim_matches(|c: char| !c.is_alphabetic());
                            let curr_lower = curr_core.to_lowercase();
                            let valid_curr = curr_core.len() >= 2
                                && word.starts_with(curr_core)
                                && curr_core.is_ascii()
                                && curr_core.chars().all(|c| c.is_ascii_alphabetic())
                                && !curr_core.chars().all(|c| c.is_ascii_uppercase())
                                && !curr_core.chars().skip(1).any(|c| c.is_ascii_uppercase())
                                && !Self::has_triple_ascii_repeat(&curr_lower);
                            if valid_curr {
                                if let Some(want_an) = Self::needs_an_for_english_word(&curr_lower) {
                                    let last_lower = last_screen.to_lowercase();
                                    let swap = if last_lower == "a" && want_an {
                                        Some((
                                            "an",
                                            if last_screen == "A" { "An" } else { "an" },
                                        ))
                                    } else if last_lower == "an" && !want_an {
                                        Some((
                                            "a",
                                            if last_screen == "An" { "A" } else { "a" },
                                        ))
                                    } else {
                                        None
                                    };
                                    if let Some((new_article_lower, new_article_cased)) = swap {
                                        let rule_view = engine.store.view_for_session(self.lang.as_str(), self.session_id);
                                        let unigram_blocked =
                                            rule_view.is_pair_blocked(&last_lower, new_article_lower);
                                        let phrase_raw_lower = format!("{last_lower} {curr_lower}");
                                        let phrase_rep_lower =
                                            format!("{new_article_lower} {curr_lower}");
                                        let phrase_blocked = rule_view
                                            .is_pair_blocked(&phrase_raw_lower, &phrase_rep_lower);
                                        if !unigram_blocked && !phrase_blocked {
                                            let raw_pair = format!("{last_screen} {word}");
                                            let replacement_pair =
                                                format!("{new_article_cased} {word}");
                                            let prev_before_pair = last.prev_before.clone();
                                            let last_chars = last_screen.chars().count();
                                            let base_chars = on_screen_word_override
                                                .unwrap_or_else(|| word.chars().count());
                                            let delete_chars =
                                                last_chars + 1 + base_chars + extra_buffered_chars;
                                            let trailing_boundaries =
                                                make_trailing_boundaries(prior_punct, trigger_ch);
                                            let insert = format!(
                                                "{replacement_pair}{trailing_boundaries}"
                                            );
                                            self.flush_pending_split(
                                                engine,
                                                None,
                                                &mut learn_events,
                                            );
                                            engine.store.log_autocorrect_applied_with_context_in(self.lang.as_str(), self.app.as_deref(), 
                                                prev_before_pair.as_deref(),
                                                &raw_pair,
                                                &replacement_pair,
                                                MatchKind::DialectNormalization,
                                            );
                                            self.stage_pending_recent_word(engine, &replacement_pair);
                                            engine.store.bump_committed_word_seq_for_session(self.session_id);
                                            self.context_ring.pop_last();
                                            self.update_context_after_commit(
                                                engine,
                                                &replacement_pair,
                                                effective_punct,
                                                is_trigger_space && prior_punct.is_none(),
                                            );
                                            self.last_contiguous = None;
                                            if is_pure_space {
                                                self.last_space_ms = Some(now_ms);
                                            }
                                            self.mode = Mode::JustAutocorrected {
                                                raw_typed: raw_pair,
                                                applied: replacement_pair,
                                                prev_word_before: prev_before_pair,
                                                trailing_boundaries,
                                                is_snippet: false,
                                                corrected_at_ms: now_ms,
                                                was_space_fix: false,
                                                orig_lang: self.lang.clone(),
                                            };
                                            return SessionOutput {
                                                action: SessionAction::Replace {
                                                    delete_chars,
                                                    insert,
                                                },
                                                matched_kind: Some(
                                                    MatchKind::DialectNormalization,
                                                ),
                                                learn_events,
                                            };
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Stage deliberate Telex double-key undo escapes (`"didd "` -> `"did"` on screen
                // where `"did"` composes `"đi"`) for explicit TUI review without silent graduation.
                if let Some(sim) = &vi_sim {
                    if word.len() >= 3
                        && word.is_ascii()
                        && !sim.is_composed_vietnamese
                        && sim.preedit_before_break.is_ascii()
                        && sim.preedit_before_break.len() + 1 == word.len()
                    {
                        let base = sim.preedit_before_break.clone();
                        let base_sim = engine.simulate_vi_lotus(&base, lotus_opts);
                        if base_sim.is_valid_vietnamese && base_sim.is_composed_vietnamese {
                            let composed_lower = base_sim.committed_at_break.to_lowercase();
                            Self::maybe_stage_vi_passthrough_candidate(
                                engine,
                                &base,
                                &composed_lower,
                            );
                        }
                    }
                }

                if reason == MatchKind::ValidWord {
                    let core_lower = word
                        .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
                        .to_lowercase();
                    if !core_lower.is_empty() {
                        engine
                            .store
                            .record_personal_word_use(&self.lang, &core_lower);
                    }
                }

                if !do_not_learn {
                    if engine
                        .store
                        .learning_config()
                        .allows_passive_unknown_in(self.profile)
                    {
                        self.deferred.pending_unknown =
                            Some((self.lang.clone(), word.clone(), self.profile));
                    }
                    if reason != MatchKind::ValidWord {
                        #[cfg(feature = "lang-latin")]
                        let (best_candidate, best_score, threshold) =
                            if let Some(scorer) = engine.scorer_for(self.lang.as_str()) {
                                let rule_view = engine.store.view_for_session(self.lang.as_str(), self.session_id);
                                let explanation = scorer.explain(
                                    &word,
                                    &ctx,
                                    &eff_cfg,
                                    &rule_view,
                                );
                                let (thresh, _) =
                                    crate::scorer::LatinScorer::thresholds(eff_cfg.aggressiveness);
                                let (cand, score) = match explanation.top_candidates.first() {
                                    Some(c) => (Some(c.replacement.clone()), c.score),
                                    None => (None, 0.0),
                                };
                                (cand, score, thresh)
                            } else {
                                (None, 0.0, 0.14)
                            };
                        #[cfg(not(feature = "lang-latin"))]
                        let (best_candidate, best_score, threshold): (Option<String>, f32, f32) =
                            (None, 0.0, 0.14);
                        engine.store.log_unfixed_unknown_in(self.lang.as_str(), self.app.as_deref(), 
                            &word,
                            best_candidate.as_deref(),
                            best_score,
                            threshold,
                        );
                    }
                } else {
                    if reason == MatchKind::ValidWord && engine.store.diagnostics().event_log {
                        #[cfg(feature = "lang-latin")]
                        if let (Some(prev), Some(scorer)) = (
                            prev_before.as_deref(),
                            engine.scorer_for(self.lang.as_str()),
                        ) {
                            if scorer.lexicon().header().tier == PackTier::Data {
                                let rule_view = engine.store.view_for_session(self.lang.as_str(), self.session_id);
                                let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
                                let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
                                let alt = scorer.find_real_word_context_alternative_with_ctx(
                                    &word,
                                    prev,
                                    &ctx_buf[..ctx_len],
                                    &eff_cfg,
                                    &rule_view,
                                );
                                if let Some((cand, cand_bg, typed_bg)) = alt {
                                    engine.store.log_real_word_declined(
                                        &word, prev, &cand, cand_bg, typed_bg,
                                    );
                                }
                            }
                        }
                    }
                    if engine.store.diagnostics().event_log
                        && engine.store.diagnostics().log_level
                            == crate::event_log::EventLogLevel::All
                    {
                        engine.store.log_word_unchanged_in(self.lang.as_str(), self.app.as_deref(), &word, reason);
                    }
                }
                let base_chars = on_screen_word_override.unwrap_or_else(|| {
                    vi_sim
                        .as_ref()
                        .map(|s| s.screen_chars)
                        .unwrap_or_else(|| word.chars().count())
                });
                let on_screen_final = vi_sim
                    .as_ref()
                    .map(|s| s.committed_at_break.clone())
                    .unwrap_or(word);
                if !on_screen_final.is_empty() {
                    self.flush_pending_split(engine, Some(&on_screen_final), &mut learn_events);
                } else {
                    self.flush_pending_split(engine, None, &mut learn_events);
                }
                self.stage_pending_recent_word(engine, &on_screen_final);
                engine.store.bump_committed_word_seq_for_session(self.session_id);
                self.record_vi_clause_momentum(
                    engine,
                    &on_screen_final,
                    vi_sim
                        .as_ref()
                        .is_some_and(|s| s.is_valid_vietnamese && s.is_composed_vietnamese),
                );
                self.update_context_after_commit(
                    engine,
                    &on_screen_final,
                    effective_punct,
                    is_trigger_space && prior_punct.is_none(),
                );
                if is_pure_space
                    && !on_screen_final.is_empty()
                    && !on_screen_final.chars().any(char::is_whitespace)
                    && self.lang.as_str() != "vi"
                {
                    self.last_contiguous = Some(ContiguousPrevWord {
                        #[cfg(feature = "lang-latin")]
                        raw_typed: on_screen_final.clone(),
                        on_screen: on_screen_final.clone(),
                        prev_before: prev_before.clone(),
                        space_count: 1,
                        #[cfg(feature = "lang-latin")]
                        at_sentence_start: prev_at_sentence_start,
                    });
                } else {
                    self.last_contiguous = None;
                }
                let insert_self_vi = if self_vi {
                    let trailing_boundaries = make_trailing_boundaries(prior_punct, trigger_ch);
                    Some(format!("{on_screen_final}{trailing_boundaries}"))
                } else {
                    None
                };
                if is_trigger_space && prior_punct.is_none() {
                    if is_pure_space {
                        self.last_space_ms = Some(now_ms);
                    }
                    self.mode = Mode::AfterWord {
                        word: on_screen_final,
                        prev_word_before: prev_before,
                        prev_pair: prev_pair_for_after,
                        trailing_spaces: 1,
                    };
                }
                match insert_self_vi {
                    Some(insert) => SessionOutput {
                        action: SessionAction::Replace {
                            delete_chars: base_chars + extra_buffered_chars,
                            insert,
                        },
                        matched_kind: None,
                        learn_events: learn_events
                            .into_iter()
                            .filter(|e| !matches!(e, LearnEvent::None))
                            .collect(),
                    },
                    None => SessionOutput::with_events(learn_events),
                }
            }
        }
    }
}
