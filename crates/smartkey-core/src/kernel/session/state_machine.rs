use std::collections::VecDeque;

use crate::casing::is_abbreviation_with_rules;
use crate::keyboard::damerau_levenshtein_chars;
use crate::learner::{
    record_manual_edit_for_session, record_manual_space_split, resolve_restored_edit_in_profile_for_session, LearnEvent,
    RestoredEdit,
};
use crate::store::UndoResolution;
use crate::types::{AppProfile, LangId};

use super::context::{
    alloc_session_id, eq_ignore_unicode_case, is_split_prose_token, ContextRingBuffer,
    ContiguousPrevWord, DeferredLearnQueue, KeyInput, Mode, PendingSplit, SessionAction,
    SessionDebugSnapshot, SessionOutput,
};
use super::engine::SmartKeyEngine;

pub struct SmartKeySession {
    pub(super) session_id: u64,
    pub(super) profile: AppProfile,
    pub(super) lang: LangId,
    pub(super) app: Option<String>,
    pub(super) mode: Mode,
    pub(super) prev_word: Option<String>,
    pub(crate) context_ring: ContextRingBuffer,
    pub(super) lang_momentum: VecDeque<f32>,
    pub(crate) at_sentence_start: bool,
    pub(crate) suppress_sentence_cap: bool,
    pub(crate) in_markdown_code: bool,
    /// True when `fcitx5-lotus` is actively composing (false when Lotus is in `Off`/`Default` mode
    /// and forwarding raw ASCII keys without committing runes).
    pub(super) lotus_composing: bool,
    /// Timestamp of the most recent key event processed on this session (guards `SurroundingText`
    /// reconciliation against asynchronous toolkit key-echo lag).
    pub(super) last_key_ms: u64,
    /// Deferred learning queue (`pending_unknown`, `pending_recent_word`, `mobile_pending_undo`, `pending_split`).
    pub(super) deferred: DeferredLearnQueue,
    /// Per-session typing kinematics (IKI / backspace counters).
    pub(super) kinematics: crate::traits::SessionKinematics,
    /// Contiguous single-word history before a single `' '` for cross-space resegmentation / rollback.
    pub(super) last_contiguous: Option<ContiguousPrevWord>,
    /// Mobile runtime override for sentence-start auto-capitalization (`None` = defer to `rules.toml`).
    pub(super) mobile_auto_cap_sentence: Option<bool>,
    /// Mobile runtime toggle for double-space period insertion (`"word  "` -> `"word. "`).
    pub(super) mobile_double_space_period: bool,
    /// When true on mobile with `lang == "vi"`, SmartKey composes Vietnamese Telex directly inside
    /// `SmartKeySession` instead of delegating composition to an external IME like `fcitx5-lotus`.
    pub(super) mobile_self_compose_vi: bool,
    /// Timestamp of the immediately preceding single space commit for double-space period detection.
    pub(crate) last_space_ms: Option<u64>,
}

impl Clone for SmartKeySession {
    fn clone(&self) -> Self {
        Self {
            session_id: alloc_session_id(),
            profile: self.profile,
            lang: self.lang.clone(),
            app: self.app.clone(),
            mode: self.mode.clone(),
            prev_word: self.prev_word.clone(),
            context_ring: self.context_ring.clone(),
            lang_momentum: self.lang_momentum.clone(),
            at_sentence_start: self.at_sentence_start,
            suppress_sentence_cap: self.suppress_sentence_cap,
            in_markdown_code: self.in_markdown_code,
            lotus_composing: self.lotus_composing,
            last_key_ms: self.last_key_ms,
            deferred: self.deferred.clone(),
            kinematics: self.kinematics,
            last_contiguous: self.last_contiguous.clone(),
            mobile_auto_cap_sentence: self.mobile_auto_cap_sentence,
            mobile_double_space_period: self.mobile_double_space_period,
            mobile_self_compose_vi: self.mobile_self_compose_vi,
            last_space_ms: self.last_space_ms,
        }
    }
}

impl Default for SmartKeySession {
    fn default() -> Self {
        Self::new()
    }
}

impl SmartKeySession {
    pub fn new() -> Self {
        Self {
            session_id: alloc_session_id(),
            profile: AppProfile::Prose,
            lang: LangId::en(),
            app: None,
            mode: Mode::Idle,
            prev_word: None,
            context_ring: ContextRingBuffer::new(),
            lang_momentum: VecDeque::with_capacity(10),
            at_sentence_start: true,
            suppress_sentence_cap: false,
            in_markdown_code: false,
            lotus_composing: true,
            last_key_ms: 0,
            deferred: DeferredLearnQueue::default(),
            kinematics: crate::traits::SessionKinematics::default(),
            last_contiguous: None,
            mobile_auto_cap_sentence: None,
            mobile_double_space_period: false,
            mobile_self_compose_vi: false,
            last_space_ms: None,
        }
    }

    /// Returns this session's unique non-zero identifier for `SessionRuntimeSlot` isolation.
    #[inline]
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Restores session state from a snapshot while preserving this session's `session_id`.
    #[inline]
    pub fn restore_state_from(&mut self, mut snapshot: Self) {
        snapshot.session_id = self.session_id;
        *self = snapshot;
    }

    pub fn set_mobile_options(
        &mut self,
        auto_cap_sentence: Option<bool>,
        double_space_period: bool,
    ) {
        self.mobile_auto_cap_sentence = auto_cap_sentence;
        self.mobile_double_space_period = double_space_period;
        if !double_space_period {
            self.last_space_ms = None;
        }
    }

    pub fn set_mobile_vi_composing(&mut self, enabled: bool) {
        self.mobile_self_compose_vi = enabled;
    }

    #[inline]
    pub(super) fn is_self_composed_vi(&self, engine: &SmartKeyEngine) -> bool {
        self.mobile_self_compose_vi
            && self.lang.as_str() == "vi"
            && self.lotus_composing
            && engine.store.compiled().vi_lotus_enabled
    }

    /// Returns the inline composing preedit string for mobile adapters (`fcitx5-android`),
    /// composing Vietnamese Telex on screen when self-composed mode is active.
    pub fn composing_preedit(&self, engine: &SmartKeyEngine) -> Option<String> {
        let self_vi = self.is_self_composed_vi(engine);
        match &self.mode {
            Mode::Composing { buf, .. } => Some(if self_vi {
                engine
                    .simulate_preedit_for("vi", buf)
                    .preedit_before_break
            } else {
                buf.clone()
            }),
            Mode::PendingPunct {
                word,
                punct,
                post_autocorrect: None,
                ..
            } => {
                let mut out = if self_vi {
                    engine
                        .simulate_preedit_for("vi", word)
                        .committed_at_break
                } else {
                    word.clone()
                };
                out.push(*punct);
                Some(out)
            }
            _ => None,
        }
    }

    /// Returns the committed flush string when ending composition abruptly (`Enter` / `Tab` / nav),
    /// applying auto-non-Vietnamese restoration for self-composed Vietnamese preedits.
    pub fn composing_flush_text(&self, engine: &SmartKeyEngine) -> Option<String> {
        let self_vi = self.is_self_composed_vi(engine);
        match &self.mode {
            Mode::Composing { buf, .. } => Some(if self_vi {
                engine
                    .simulate_preedit_for("vi", buf)
                    .committed_at_break
            } else {
                buf.clone()
            }),
            Mode::PendingPunct {
                word,
                punct,
                post_autocorrect: None,
                ..
            } => {
                let mut out = if self_vi {
                    engine
                        .simulate_preedit_for("vi", word)
                        .committed_at_break
                } else {
                    word.clone()
                };
                out.push(*punct);
                Some(out)
            }
            _ => None,
        }
    }

    pub(super) fn effective_scorer_config<'a>(
        &self,
        base: &'a crate::types::ScorerConfig,
    ) -> std::borrow::Cow<'a, crate::types::ScorerConfig> {
        match self.mobile_auto_cap_sentence {
            Some(v) if v != base.auto_capitalize_sentence => {
                let mut cfg = base.clone();
                cfg.auto_capitalize_sentence = v;
                std::borrow::Cow::Owned(cfg)
            }
            _ => std::borrow::Cow::Borrowed(base),
        }
    }

    pub fn set_lotus_composing(&mut self, composing: bool) {
        self.lotus_composing = composing;
    }

    pub fn lotus_composing(&self) -> bool {
        self.lotus_composing
    }

    pub fn set_profile(&mut self, profile: AppProfile) {
        if profile == AppProfile::Bypass {
            self.reset_state_only();
        } else if self.profile != profile {
            self.mode = Mode::Idle;
            self.deferred.pending_split = None;
            self.prev_word = None;
            self.last_contiguous = None;
            self.context_ring.clear();
            self.lang_momentum.clear();
            self.at_sentence_start = true;
            self.suppress_sentence_cap = false;
            self.in_markdown_code = false;
            self.last_space_ms = None;
        }
        self.profile = profile;
    }

    pub fn profile(&self) -> AppProfile {
        self.profile
    }

    pub fn set_lang(&mut self, lang: LangId) {
        if self.lang != lang {
            if matches!(self.mode, Mode::JustAutocorrected { .. }) {
                self.lang_momentum.clear();
            } else {
                self.mode = Mode::Idle;
                self.deferred.pending_split = None;
                self.prev_word = None;
                self.last_contiguous = None;
                self.context_ring.clear();
                self.lang_momentum.clear();
            }
        }
        self.lang = lang;
    }

    pub fn lang(&self) -> &LangId {
        &self.lang
    }

    pub fn set_app(&mut self, app: Option<&str>) {
        self.app = app.map(str::to_string);
    }

    pub fn app(&self) -> Option<&str> {
        self.app.as_deref()
    }

    pub fn in_markdown_code(&self) -> bool {
        self.in_markdown_code
    }

    pub fn context_ring(&self) -> &ContextRingBuffer {
        &self.context_ring
    }

    pub fn clause_log_odds(&self) -> f32 {
        self.lang_momentum.iter().sum()
    }

    /// Returns a zero-allocation borrowed snapshot of the session's current state machine mode
    /// and shadow buffer for flight-recorder tracing.
    pub fn debug_snapshot(&self) -> SessionDebugSnapshot<'_> {
        let (mode, active_buf, aux_text, trailing_count) = match &self.mode {
            Mode::Idle => ("Idle", "", "", 0),
            Mode::Composing {
                buf,
                peak_before_bs,
                ..
            } => (
                "Composing",
                buf.as_str(),
                peak_before_bs.as_deref().unwrap_or(""),
                0,
            ),
            Mode::PendingPunct {
                word,
                peak_before_bs,
                punct,
                ..
            } => (
                if *punct == ';' {
                    "PendingSemi"
                } else {
                    "PendingDot"
                },
                word.as_str(),
                peak_before_bs.as_deref().unwrap_or(""),
                1,
            ),
            Mode::AfterWord {
                word,
                trailing_spaces,
                ..
            } => ("AfterWord", word.as_str(), "", *trailing_spaces),
            Mode::JustAutocorrected {
                raw_typed,
                applied,
                trailing_boundaries,
                ..
            } => (
                "JustAutocorrected",
                applied.as_str(),
                raw_typed.as_str(),
                trailing_boundaries.chars().count(),
            ),
            Mode::EditingRestored { raw_typed, buf, .. } => {
                ("EditingRestored", buf.as_str(), raw_typed.as_str(), 0)
            }
            Mode::EditingPrevious { orig_word, buf, .. } => {
                ("EditingPrevious", buf.as_str(), orig_word.as_str(), 0)
            }
            Mode::EditingPreviousPair {
                buf_w1,
                committed_w1,
                buf_w2,
                ..
            } => {
                if let Some(w1) = committed_w1 {
                    ("EditingPrevPair", buf_w2.as_str(), w1.as_str(), 0)
                } else {
                    ("EditingPrevPair", buf_w1.as_str(), "", 0)
                }
            }
        };
        SessionDebugSnapshot {
            mode,
            active_buf,
            aux_text,
            prev_word: self.prev_word.as_deref().unwrap_or(""),
            trailing_count,
            lotus_composing: self.lotus_composing,
        }
    }

    pub(super) fn reset_state_only(&mut self) {
        self.mode = Mode::Idle;
        self.prev_word = None;
        self.context_ring.clear();
        self.lang_momentum.clear();
        self.at_sentence_start = true;
        self.suppress_sentence_cap = false;
        self.in_markdown_code = false;
        self.lotus_composing = true;
        self.last_key_ms = 0;
        self.last_contiguous = None;
        self.deferred.clear();
        self.kinematics.reset();
        self.last_space_ms = None;
    }

    /// Reconciles the shadow buffer when the client notifies `InputContextSurroundingTextUpdated`
    /// (e.g. user clicked the mouse elsewhere mid-word or post-correction without pressing a
    /// cursor-movement key). Ignores updates within `80 ms` (or `400 ms` during active `vi` Lotus
    /// uinput bursts) of a keystroke so async Wayland/GTK key-echo lag never resets active typing.
    pub fn reconcile_surrounding(
        &mut self,
        engine: &mut SmartKeyEngine,
        surrounding_text: &str,
        cursor_chars: usize,
        now_ms: u64,
    ) {
        let echo_guard_ms = if self.lang.as_str() == "vi" && self.lotus_composing {
            400
        } else if matches!(self.mode, Mode::EditingRestored { .. }) {
            180
        } else {
            80
        };
        if now_ms.saturating_sub(self.last_key_ms) <= echo_guard_ms {
            return;
        }

        let mut total = 0usize;
        let mut byte_end = surrounding_text.len();
        for (b_idx, _) in surrounding_text.char_indices() {
            if total == cursor_chars {
                byte_end = b_idx;
                break;
            }
            total += 1;
        }
        if total < cursor_chars {
            return;
        }
        let before = &surrounding_text[..byte_end];

        fn ends_with_or_window_suffix(before: &str, expected: &str) -> bool {
            if expected.is_empty() {
                return true;
            }
            if before.is_empty() {
                return false;
            }
            before.ends_with(expected)
                || (before.len() < expected.len() && expected.ends_with(before))
        }

        fn tail_token_matches(tail_token: &str, buf: &str) -> bool {
            let t = tail_token.to_lowercase();
            let b = buf.to_lowercase();
            t == b || (!t.is_empty() && b.starts_with(&t))
        }

        let should_reset = match &self.mode {
            Mode::JustAutocorrected {
                raw_typed,
                applied,
                trailing_boundaries,
                ..
            } => {
                let expected = format!("{applied}{trailing_boundaries}");
                let dropped_dup = format!("{raw_typed}{applied}{trailing_boundaries}");
                !ends_with_or_window_suffix(before, &expected)
                    || (!raw_typed.is_empty() && before.ends_with(&dropped_dup))
            }
            Mode::AfterWord {
                word,
                trailing_spaces,
                ..
            } if !(self.lang.as_str() == "vi" && self.lotus_composing) => {
                let expected = format!("{word}{}", " ".repeat(*trailing_spaces));
                !ends_with_or_window_suffix(before, &expected)
            }
            Mode::EditingPreviousPair {
                buf_w1,
                committed_w1,
                buf_w2,
                ..
            } => {
                let expected = match committed_w1 {
                    Some(w1) => format!("{w1} {buf_w2}"),
                    None => buf_w1.clone(),
                };
                if expected.is_empty() {
                    false
                } else {
                    !before.to_lowercase().ends_with(&expected.to_lowercase())
                }
            }
            Mode::Composing { buf, .. }
            | Mode::EditingRestored { buf, .. }
            | Mode::EditingPrevious { buf, .. }
                if !buf.is_empty() =>
            {
                if buf.chars().any(char::is_whitespace) {
                    !before.to_lowercase().ends_with(&buf.to_lowercase())
                } else {
                    let tail_token = before
                        .rsplit(|c: char| {
                            Self::is_immediate_boundary(c)
                                || Self::is_opening_delimiter_when_idle(c)
                                || c == '\n'
                                || c == '\r'
                        })
                        .next()
                        .unwrap_or("");
                    if self.lang.as_str() == "vi" && self.lotus_composing {
                        let preedit = engine
                            .simulate_preedit_for("vi", buf)
                            .preedit_before_break;
                        !tail_token_matches(tail_token, buf)
                            && !tail_token_matches(tail_token, &preedit)
                    } else {
                        !tail_token_matches(tail_token, buf)
                    }
                }
            }
            Mode::PendingPunct {
                word,
                punct,
                lotus_composing,
                post_autocorrect,
                ..
            } => {
                let mut expected = if post_autocorrect.is_none()
                    && self.lang.as_str() == "vi"
                    && *lotus_composing
                {
                    engine
                        .simulate_preedit_for("vi", word)
                        .committed_at_break
                } else {
                    word.clone()
                };
                expected.push(*punct);
                !ends_with_or_window_suffix(before, &expected)
            }
            _ => false,
        };
        if should_reset {
            self.deferred.pending_recent_word = None;
            let _ = self.process_key(engine, KeyInput::NavOrClick, now_ms);
            if self.profile != AppProfile::Bypass && !self.in_markdown_code {
                self.context_ring.reconcile_whitespace_jump(before);
                self.prev_word = self.context_ring.prev_pair().1.map(str::to_string);
            }
        }
    }

    /// Flushes any confirmed untouched unknown word before resetting session state,
    /// after hot-reloading `rules.toml` / `learner_state.json` if modified externally
    /// so external CLI edits (e.g. `smartkey log --clear`, `smartkey toggle`) are never clobbered.
    pub fn reset(&mut self, engine: &mut SmartKeyEngine) -> Vec<LearnEvent> {
        engine.store.reload_if_modified();
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.reset_state_only();
            return Vec::new();
        }
        let mut events = Vec::new();
        if let Mode::EditingRestored {
            ref raw_typed,
            ref rejected,
            ref buf,
            is_snippet,
            ref orig_lang,
            ..
        } = self.mode
        {
            if eq_ignore_unicode_case(buf, raw_typed) {
                self.shield_restored_session_only(
                    engine,
                    orig_lang,
                    raw_typed,
                    rejected,
                    is_snippet,
                    &mut events,
                );
            }
        }
        let is_editing_unconfirmed = matches!(
            self.mode,
            Mode::EditingRestored { .. }
                | Mode::EditingPrevious { .. }
                | Mode::EditingPreviousPair { .. }
        );
        if is_editing_unconfirmed {
            self.deferred.pending_recent_word = None;
        } else {
            self.flush_pending_recent_word(engine);
        }
        self.flush_pending_split(engine, None, &mut events);
        self.flush_pending_unknown(engine, &mut events);
        let _ = engine.store.flush_dirty_state();
        self.reset_state_only();
        events
    }

    /// Resets session state on an explicit input-method / language switch without
    /// rejecting or session-shielding an active undo (`EditingRestored` / `PendingSplit::RestoredEdit`),
    /// preserves active `Mode::JustAutocorrected` as well as sentence-start / Markdown code state,
    /// and cancels any staged `pending_unknown` token so mid-switch edits never poison learning.
    pub fn reset_for_lang_switch(&mut self, engine: &mut SmartKeyEngine) -> Vec<LearnEvent> {
        engine.store.reload_if_modified();
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.reset_state_only();
            return Vec::new();
        }
        if let Some(PendingSplit::RestoredEdit {
            raw_typed,
            rejected,
            ..
        }) = self.deferred.pending_split.take()
        {
            engine.store.resolve_pending_undo_log(
                &raw_typed,
                &rejected,
                UndoResolution::ClauseErased,
            );
        }
        if let Some((_, pending_w, _)) = self.deferred.pending_unknown.take() {
            engine.store.cancel_pending_unfixed_unknown(&pending_w);
        }
        if matches!(self.mode, Mode::JustAutocorrected { .. }) {
            self.flush_pending_recent_word(engine);
            let _ = engine.store.flush_dirty_state();
            self.lang_momentum.clear();
            self.lotus_composing = true;
            self.last_space_ms = None;
            return Vec::new();
        }
        if let Mode::EditingRestored {
            ref raw_typed,
            ref rejected,
            ..
        } = self.mode
        {
            engine.store.resolve_pending_undo_log(
                raw_typed,
                rejected,
                UndoResolution::ClauseErased,
            );
        }
        let is_editing_unconfirmed = matches!(
            self.mode,
            Mode::EditingRestored { .. }
                | Mode::EditingPrevious { .. }
                | Mode::EditingPreviousPair { .. }
        );
        if is_editing_unconfirmed {
            self.deferred.pending_recent_word = None;
        } else {
            self.flush_pending_recent_word(engine);
        }
        let _ = engine.store.flush_dirty_state();
        self.mode = Mode::Idle;
        self.prev_word = None;
        self.context_ring.clear();
        self.lang_momentum.clear();
        self.lotus_composing = true;
        self.last_contiguous = None;
        self.deferred.clear();
        self.kinematics.reset();
        self.last_space_ms = None;
        Vec::new()
    }

    pub(super) fn stage_pending_recent_word(&mut self, engine: &mut SmartKeyEngine, text: &str) {
        self.flush_pending_recent_word(engine);
        if self.profile == AppProfile::Bypass || self.in_markdown_code {
            return;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut count = 0usize;
        for part in trimmed.split_whitespace() {
            count += 1;
            if count > 2 {
                return;
            }
            let core = part.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');
            let lower = core.to_lowercase();
            if lower.is_empty()
                || !lower.chars().any(|c| c.is_alphabetic())
                || !lower
                    .chars()
                    .all(|c| c.is_alphabetic() || c == '\'' || c == '’')
            {
                return;
            }
        }
        self.deferred.pending_recent_word = Some((self.lang.clone(), trimmed.to_string()));
    }

    pub(super) fn flush_pending_recent_word(&mut self, engine: &mut SmartKeyEngine) {
        if let Some((lang, text)) = self.deferred.pending_recent_word.take() {
            if self.profile == AppProfile::Bypass {
                return;
            }
            let parts: Vec<&str> = text.split_whitespace().collect();
            if parts.is_empty() || parts.len() > 2 {
                return;
            }
            for part in parts {
                engine.store.record_recent_word(&lang, part);
            }
        }
    }

    pub(super) fn has_triple_ascii_repeat(lower: &str) -> bool {
        let bytes = lower.as_bytes();
        bytes.windows(3).any(|w| w[0] == w[1] && w[1] == w[2])
    }

    pub(super) fn needs_an_for_english_word(lower: &str) -> Option<bool> {
        const SILENT_H: &[&str] = &[
            "hour",
            "hourly",
            "hours",
            "honest",
            "honestly",
            "honesty",
            "honor",
            "honors",
            "honored",
            "honoring",
            "honorable",
            "honour",
            "honours",
            "honoured",
            "heir",
            "heirs",
            "heiress",
        ];
        if SILENT_H.contains(&lower) {
            return Some(true);
        }
        const CONSONANT_SOUND_VOWEL: &[&str] = &[
            "one",
            "once",
            "use",
            "used",
            "user",
            "users",
            "using",
            "useful",
            "useless",
            "usual",
            "usually",
            "unit",
            "units",
            "unite",
            "united",
            "unity",
            "union",
            "unions",
            "unique",
            "uniquely",
            "unicorn",
            "uniform",
            "uniforms",
            "universe",
            "universal",
            "university",
            "universities",
            "utensil",
            "utility",
            "utilities",
            "uranium",
            "uranus",
            "unix",
            "unixes",
            "unicode",
            "url",
            "urls",
            "ukulele",
            "utah",
            "euro",
            "euros",
            "european",
            "eulogy",
            "euphemism",
        ];
        if CONSONANT_SOUND_VOWEL.contains(&lower) {
            return Some(false);
        }
        const AMBIGUOUS_H_Y: &[&str] = &[
            "herb",
            "herbs",
            "herbal",
            "herbalist",
            "historic",
            "historical",
            "historically",
            "hotel",
            "hotels",
            "humble",
            "yttrium",
            "ytterbium",
            "yggdrasil",
        ];
        if AMBIGUOUS_H_Y.contains(&lower) {
            return None;
        }
        match lower.as_bytes().first().copied()? {
            b'a' | b'e' | b'i' | b'o' | b'u' => Some(true),
            b'b'..=b'z' => Some(false),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_restored_non_snippet(
        session_id: u64,
        engine: &mut SmartKeyEngine,
        lang: &LangId,
        profile: AppProfile,
        prev_word_before: Option<&str>,
        raw_typed: &str,
        rejected: &str,
        buf: &str,
        was_space_fix: bool,
        events: &mut Vec<LearnEvent>,
    ) {
        let lex = if lang.as_str() == "vi" && raw_typed.is_ascii() && rejected.is_ascii() {
            engine
                .registry
                .lexicon("en")
                .or_else(|| engine.registry.lexicon(lang.as_str()))
        } else {
            engine.registry.lexicon(lang.as_str())
        };
        let oracle: &dyn crate::traits::VocabularyOracle = lex
            .map(|l| l as &dyn crate::traits::VocabularyOracle)
            .unwrap_or(&crate::traits::UnavailableVocabOracle);
        let evs = resolve_restored_edit_in_profile_for_session(
            session_id,
            &mut engine.store,
            lex,
            oracle,
            lang,
            profile,
            RestoredEdit {
                prev_word: prev_word_before,
                raw_typed,
                rejected,
                final_committed: buf,
            },
        );
        let is_self_confirm = evs
            .iter()
            .any(|e| matches!(e, LearnEvent::SelfConfirmCancelled));
        if was_space_fix && !is_self_confirm {
            engine.store.record_space_fix_undo();
        }
        events.extend(evs.into_iter().filter(|e| !matches!(e, LearnEvent::None)));
    }

    pub(super) fn flush_pending_split(
        &mut self,
        engine: &mut SmartKeyEngine,
        w2_final: Option<&str>,
        events: &mut Vec<LearnEvent>,
    ) {
        let Some(ps) = self.deferred.pending_split.take() else {
            return;
        };
        let (orig, w1, prev_before, restored_info) = match ps {
            PendingSplit::ManualEdit {
                orig_word,
                prev_word_before,
                w1,
            } => (orig_word, w1, prev_word_before, None),
            PendingSplit::RestoredEdit {
                raw_typed,
                rejected,
                prev_word_before,
                w1,
                was_space_fix,
                orig_lang,
            } => (
                raw_typed,
                w1,
                prev_word_before,
                Some((rejected, was_space_fix, orig_lang)),
            ),
        };

        let Some(w2) = w2_final else {
            if let Some((rejected, _, orig_lang)) = restored_info {
                let raw_lower = orig.trim().to_lowercase();
                let rej_lower = rejected.to_lowercase();
                engine.store.add_session_word_shield_for_session(
                    self.session_id,
                    orig_lang.as_str(),
                    &raw_lower,
                );
                engine.store.add_session_pair_block_for_session(
                    self.session_id,
                    orig_lang.as_str(),
                    &raw_lower,
                    &rej_lower,
                );
                engine.store.resolve_pending_undo_log(
                    &orig,
                    &rejected,
                    UndoResolution::KeptVerbatim,
                );
            }
            return;
        };

        {
            let orig_l = orig.trim().to_lowercase();
            let w1_l = w1.trim().to_lowercase();
            let orig_chars: Vec<char> = orig_l.chars().collect();
            let w1_chars: Vec<char> = w1_l.chars().collect();
            if orig_chars.len() > w1_chars.len() && orig_chars.starts_with(&w1_chars) {
                let tail_chars = &orig_chars[w1_chars.len()..];
                let tail_lower: String = tail_chars.iter().collect();
                let w2_l = w2.trim().to_lowercase();
                let w2_chars: Vec<char> = w2_l.chars().collect();
                let is_complete_fused = is_split_prose_token(&w2_l)
                    && (w2_l == tail_lower
                        || (tail_chars.len() >= 3
                            && w2_chars.len() >= 3
                            && damerau_levenshtein_chars(&tail_lower, &w2_l) <= 1));
                let is_partial_prefix = !is_complete_fused
                    && is_split_prose_token(&w2_l)
                    && w2_l.starts_with(&tail_lower)
                    && w2_l.len() > tail_lower.len();
                if is_complete_fused || is_partial_prefix {
                    let split_lang = restored_info
                        .as_ref()
                        .map(|(_, _, l)| l)
                        .unwrap_or(&self.lang);
                    let Some(lex) = engine.registry.lexicon(split_lang.as_str()) else {
                        let _ = crate::traits::VocabularyOracle::check_word(
                            &crate::traits::UnavailableVocabOracle,
                            &w1.to_lowercase(),
                        );
                        return;
                    };
                    let rejected_ref = restored_info.as_ref().map(|(r, _, _)| r.as_str());
                    let evs = record_manual_space_split(
                        &mut engine.store,
                        Some(lex),
                        split_lang,
                        &orig,
                        &w1,
                        w2,
                        rejected_ref,
                        is_complete_fused,
                    );
                    if let Some((_, true, _)) = restored_info {
                        engine.store.record_space_fix_undo();
                    }
                    events.extend(evs.into_iter().filter(|e| !matches!(e, LearnEvent::None)));
                    return;
                }
            }
        }

        // Tier C fallback: normal manual edit / restored edit on `w1`
        if let Some((rejected, was_space_fix, orig_lang)) = restored_info {
            Self::resolve_restored_non_snippet(
                self.session_id,
                engine,
                &orig_lang,
                self.profile,
                prev_before.as_deref(),
                &orig,
                &rejected,
                &w1,
                was_space_fix,
                events,
            );
        } else {
            let ev = if let Some(lex) = engine.registry.lexicon(self.lang.as_str()) {
                record_manual_edit_for_session(
                    self.session_id,
                    &mut engine.store,
                    Some(lex),
                    &self.lang,
                    prev_before.as_deref(),
                    &orig,
                    &w1,
                )
            } else {
                let _ = crate::traits::VocabularyOracle::check_word(
                    &crate::traits::UnavailableVocabOracle,
                    &w1.to_lowercase(),
                );
                LearnEvent::None
            };
            if !matches!(ev, LearnEvent::None) {
                events.push(ev);
            }
        }
    }

    pub(super) fn shield_restored_session_only(
        &self,
        engine: &mut SmartKeyEngine,
        orig_lang: &LangId,
        raw_typed: &str,
        rejected: &str,
        is_snippet: bool,
        events: &mut Vec<LearnEvent>,
    ) {
        let raw_lower = raw_typed.trim().to_lowercase();
        let rej_lower = rejected.to_lowercase();
        if raw_lower.is_empty() {
            return;
        }
        engine
            .store
            .resolve_pending_undo_log(raw_typed, rejected, UndoResolution::KeptVerbatim);
        if !is_snippet {
            engine.store.add_session_word_shield_for_session(
                self.session_id,
                orig_lang.as_str(),
                &raw_lower,
            );
            engine.store.add_session_pair_block_for_session(
                self.session_id,
                orig_lang.as_str(),
                &raw_lower,
                &rej_lower,
            );
            events.push(LearnEvent::ShieldedWordSession { word: raw_lower });
        }
    }

    pub(super) fn flush_pending_unknown(&mut self, engine: &mut SmartKeyEngine, events: &mut Vec<LearnEvent>) {
        if let Some((lang, word, typed_profile)) = self.deferred.pending_unknown.take() {
            if !engine
                .store
                .learning_config()
                .allows_passive_unknown_in(typed_profile)
            {
                return;
            }
            let ev = engine.record_untouched_unknown_token(&lang, &word);
            if !matches!(ev, LearnEvent::None) {
                events.push(ev);
            }
        }
    }

    #[inline]
    pub(super) fn is_immediate_boundary(ch: char) -> bool {
        matches!(
            ch,
            ' ' | '\t' | ',' | '!' | '?' | ')' | ']' | '}' | '"' | '”'
        )
    }

    #[inline]
    pub(super) fn is_opening_delimiter_when_idle(ch: char) -> bool {
        matches!(ch, '(' | '[' | '{' | '"' | '“')
    }

    #[inline]
    pub(super) fn ends_sentence(ch: char) -> bool {
        matches!(ch, '.' | '!' | '?')
    }

    pub(super) fn push_clause_momentum(&mut self, score: f32) {
        if self.lang_momentum.len() == ContextRingBuffer::CAPACITY {
            self.lang_momentum.pop_front();
        }
        self.lang_momentum.push_back(score);
    }

    pub(super) fn record_vi_clause_momentum(
        &mut self,
        engine: &SmartKeyEngine,
        committed_word: &str,
        is_composed_vi: bool,
    ) {
        if self.lang.as_str() != "vi"
            || self.profile == AppProfile::Bypass
            || self.in_markdown_code
        {
            return;
        }
        let core =
            committed_word.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');
        if core.is_empty() {
            return;
        }
        let lower = core.to_lowercase();
        let is_vi = is_composed_vi
            || engine.is_preedit_dict_word("vi", &lower)
            || engine.is_preedit_slang_word("vi", &lower)
            || engine.store.is_lang_only_personal_word("vi", &lower);
        let dialect = engine.store.scorer_config().dialect;
        let is_en = lower.is_ascii()
            && (engine.lexicon().is_some_and(|lex| {
                lex.lookup_word(&lower)
                    .is_some_and(|m| m.is_valid_for_dialect(dialect))
            }) || (engine.store.compiled().personal_dict.contains(&lower)
                && !engine.store.is_lang_only_personal_word("vi", &lower)));
        let delta = if !is_vi && is_en {
            1.0
        } else if is_vi && !is_en {
            -1.0
        } else {
            0.0
        };
        self.push_clause_momentum(delta);
    }

    pub(super) fn update_context_after_commit(
        &mut self,
        engine: &SmartKeyEngine,
        final_text: &str,
        punct: Option<char>,
        has_space: bool,
    ) {
        let last_word = final_text
            .split_whitespace()
            .last()
            .unwrap_or(final_text)
            .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');

        if let Some(p) = punct {
            self.last_contiguous = None;
            if Self::ends_sentence(p) {
                self.prev_word = None;
                self.context_ring.clear();
                self.lang_momentum.clear();
                self.at_sentence_start = true;
                let abbrs = engine
                    .lexicon_for(self.lang.as_str())
                    .map(|l| l.rules().casing.abbreviations.as_slice())
                    .unwrap_or(&[]);
                self.suppress_sentence_cap =
                    p == '.' && is_abbreviation_with_rules(last_word, abbrs);
                return;
            }
            // Non-sentence punctuation (`,`, `;`, `:`, `)`, `"`) breaks strict bigram/trigram adjacency
            self.prev_word = None;
            self.context_ring.clear();
            self.at_sentence_start = false;
            self.suppress_sentence_cap = false;
            return;
        }

        if has_space && !last_word.is_empty() {
            if self.profile != AppProfile::Bypass && !self.in_markdown_code {
                for tok in final_text.split_whitespace() {
                    self.context_ring.push(tok);
                }
            }
            self.prev_word = Some(last_word.to_string());
            self.at_sentence_start = false;
            self.suppress_sentence_cap = false;
        } else {
            self.prev_word = None;
            self.context_ring.clear();
            self.last_contiguous = None;
            self.at_sentence_start = false;
            self.suppress_sentence_cap = false;
        }
    }

    /// Processes a single key event on desktop (`fcitx5-lotus` / CLI REPL) BEFORE the key is
    /// forwarded to the client application.
    pub fn process_key(
        &mut self,
        engine: &mut SmartKeyEngine,
        key: KeyInput,
        now_ms: u64,
    ) -> SessionOutput {
        engine.default_eval_lang = self.lang.clone();
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.reset_state_only();
            return SessionOutput::passthrough();
        }
        if now_ms > 0 {
            self.last_key_ms = now_ms;
        }
        self.kinematics.record_key(
            now_ms,
            matches!(key, KeyInput::BackSpace | KeyInput::CtrlBackSpace),
        );

        match key {
            KeyInput::NavOrClick => {
                self.last_space_ms = None;
                let mut events = Vec::new();
                if matches!(
                    self.mode,
                    Mode::Idle | Mode::AfterWord { .. } | Mode::JustAutocorrected { .. }
                ) {
                    self.flush_pending_recent_word(engine);
                } else {
                    self.deferred.pending_recent_word = None;
                }
                self.flush_pending_split(engine, None, &mut events);
                if let Mode::EditingRestored {
                    ref raw_typed,
                    ref rejected,
                    ref buf,
                    is_snippet,
                    ref orig_lang,
                    ..
                } = self.mode
                {
                    if eq_ignore_unicode_case(buf, raw_typed) {
                        self.shield_restored_session_only(
                            engine,
                            orig_lang,
                            raw_typed,
                            rejected,
                            is_snippet,
                            &mut events,
                        );
                    }
                }
                self.flush_pending_unknown(engine, &mut events);
                self.mode = Mode::Idle;
                self.prev_word = None;
                self.context_ring.clear();
                self.last_contiguous = None;
                self.suppress_sentence_cap = false;
                SessionOutput::with_events(events)
            }
            KeyInput::Tab => {
                self.last_space_ms = None;
                let mut events = Vec::new();
                self.flush_pending_split(engine, None, &mut events);
                if matches!(self.mode, Mode::EditingRestored { .. }) {
                    self.commit_active_without_autocorrect(engine, &mut events);
                }
                self.flush_pending_unknown(engine, &mut events);
                self.flush_pending_recent_word(engine);
                self.mode = Mode::Idle;
                self.prev_word = None;
                self.context_ring.clear();
                self.last_contiguous = None;
                self.suppress_sentence_cap = false;
                SessionOutput::with_events(events)
            }
            KeyInput::FocusLost => {
                self.last_space_ms = None;
                let events = self.reset(engine);
                SessionOutput::with_events(events)
            }
            KeyInput::Enter => {
                self.last_space_ms = None;
                // Never mutate text on `Enter` so chat messages (Discord/Telegram/Slack) are never
                // unexpectedly altered at submit time without an undo opportunity.
                let mut events = Vec::new();
                self.flush_pending_split(engine, None, &mut events);
                self.commit_active_without_autocorrect(engine, &mut events);
                self.mode = Mode::Idle;
                self.prev_word = None;
                self.context_ring.clear();
                self.lang_momentum.clear();
                self.last_contiguous = None;
                self.at_sentence_start = true;
                self.suppress_sentence_cap = false;
                self.in_markdown_code = false;
                SessionOutput::with_events(events)
            }
            KeyInput::BackSpace => {
                self.last_space_ms = None;
                self.handle_backspace(engine, now_ms)
            }
            KeyInput::CtrlBackSpace => {
                self.last_space_ms = None;
                self.handle_ctrl_backspace(engine)
            }
            KeyInput::Char(ch) => self.handle_char(engine, ch, now_ms),
        }
    }

}

/// Pure helper that simulates client application buffer updates for REPLs and test harnesses.
/// Applies `PassThrough` and `Replace { delete_chars, insert }` onto `client_buf` using Unicode scalar chars.
pub fn apply_key_to_buffer(client_buf: &mut String, key: KeyInput, action: &SessionAction) {
    match action {
        SessionAction::Replace {
            delete_chars,
            insert,
        } => {
            for _ in 0..*delete_chars {
                client_buf.pop();
            }
            client_buf.push_str(insert);
        }
        SessionAction::PassThrough => match key {
            KeyInput::Char(ch) => client_buf.push(ch),
            KeyInput::BackSpace => {
                client_buf.pop();
            }
            KeyInput::CtrlBackSpace => {
                // Standard editor word-delete backward: trim trailing spaces, then non-spaces
                while client_buf.ends_with(' ') || client_buf.ends_with('\t') {
                    client_buf.pop();
                }
                while let Some(last) = client_buf.chars().next_back() {
                    if last == ' ' || last == '\t' || last == '\n' {
                        break;
                    }
                    client_buf.pop();
                }
            }
            KeyInput::Enter => client_buf.push('\n'),
            KeyInput::Tab => client_buf.push('\t'),
            KeyInput::NavOrClick | KeyInput::FocusLost => {}
        },
    }
}

