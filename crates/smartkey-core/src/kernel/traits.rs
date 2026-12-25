//! Language-agnostic kernel traits and behavioral signal seams.
//!
//! No language identifiers or language-engine imports belong in this module.

use std::any::Any;

use crate::lexicon::PackLexicon;
use crate::types::{
    AppProfile, EvalOutcome, Explanation, ScorerConfig, SpaceHabitKind,
};

/// Result of querying a dictionary oracle for a word's attestation status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordValidity {
    Valid,
    Invalid,
    Unavailable,
}

/// Abstract vocabulary check implemented by loaded lexicons.
pub trait VocabularyOracle {
    fn check_word(&self, lower_word: &str) -> WordValidity;
}

/// Fail-closed oracle used when no dictionary pack is loaded for a language.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableVocabOracle;

impl VocabularyOracle for UnavailableVocabOracle {
    fn check_word(&self, _lower_word: &str) -> WordValidity {
        WordValidity::Unavailable
    }
}

/// Read-only view of user-learned rules (`rules.toml` + session shields) queried during Layer 1 evaluation.
pub trait UserRuleView {
    fn lookup_snippet(&self, trigger: &str) -> Option<&str> {
        let _ = trigger;
        None
    }
    fn lookup_context_rule(&self, prev_lower: &str, typed_lower: &str) -> Option<&str> {
        let _ = (prev_lower, typed_lower);
        None
    }
    fn lookup_correction(&self, typed_lower: &str) -> Option<&str> {
        let _ = typed_lower;
        None
    }
    fn is_personal_word(&self, lower_word: &str) -> bool {
        let _ = lower_word;
        false
    }
    fn lookup_personal_canonical(&self, lower_word: &str) -> Option<&str> {
        let _ = lower_word;
        None
    }
    fn is_undo_shielded(&self, lower_word: &str) -> bool {
        let _ = lower_word;
        false
    }
    fn is_pair_blocked(&self, typed_lower: &str, candidate_lower: &str) -> bool {
        let _ = (typed_lower, candidate_lower);
        false
    }
    fn is_pinned(&self, lower_word: &str) -> bool {
        let _ = lower_word;
        false
    }
    fn trouble_word_boost(&self, candidate_lower: &str) -> f32 {
        let _ = candidate_lower;
        0.0
    }
    fn space_habit_boost(&self, habit: SpaceHabitKind) -> f32 {
        let _ = habit;
        0.0
    }
    fn personal_word_freq(&self, lower_word: &str) -> u8 {
        let _ = lower_word;
        175
    }
    fn has_personal_words(&self) -> bool {
        false
    }
    fn for_each_personal_word(&self, _f: &mut dyn FnMut(&str)) {}
    fn for_each_lang_personal_word(&self, _f: &mut dyn FnMut(&str)) {}
    fn is_recent_word(&self, lower_word: &str) -> bool {
        let _ = lower_word;
        false
    }
    fn recency_boost(&self, lower_word: &str) -> f32 {
        let _ = lower_word;
        0.0
    }
    fn pair_cooldown_penalty(&self, typed_lower: &str, candidate_lower: &str) -> f32 {
        let _ = (typed_lower, candidate_lower);
        0.0
    }
    fn trouble_word_count(&self, candidate_lower: &str) -> u32 {
        let _ = candidate_lower;
        0
    }
    fn for_each_trouble_word(&self, _f: &mut dyn FnMut(&str, u32)) {}
    fn motor_edit_boost(&self, typed_lower: &str, cand_lower: &str) -> f32 {
        let _ = (typed_lower, cand_lower);
        0.0
    }
}

/// Default empty user-rule set for standalone Layer 1 evaluation and benchmarks.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyUserRules;
impl UserRuleView for EmptyUserRules {}

/// Context passed into `LanguageScorer::evaluate` at a word boundary.
#[derive(Debug, Clone, Default)]
pub struct EvalContext<'a> {
    pub prev_word: Option<&'a str>,
    pub prev2_word: Option<&'a str>,
    pub recent_context: &'a [&'a str],
    pub boundary_punct: Option<char>,
    pub at_sentence_start: bool,
    pub suppress_sentence_cap: bool,
    pub in_markdown_code: bool,
    pub profile: AppProfile,
}

/// Pluggable language-specific scorer.
pub trait LanguageScorer {
    fn evaluate(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> EvalOutcome;

    fn explain(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Explanation;
}

/// Query passed to `LanguagePlugin::evaluate_space_shift`.
#[derive(Debug, Clone, Copy)]
pub struct SpaceShiftQuery<'a> {
    pub prev_on_screen: &'a str,
    pub prev_raw: Option<&'a str>,
    pub word: &'a str,
    pub prev_before: Option<&'a str>,
    pub prev_at_sentence_start: bool,
}

/// Candidate returned when shifting a space between two adjacent words.
#[derive(Debug, Clone, PartialEq)]
pub struct SpaceShiftResult {
    pub replacement: String,
    pub prev_on_screen_valid: bool,
    pub used_prev_raw: bool,
    pub prev_on_screen_freq: u8,
    pub bg_12: f32,
    pub avg_freq: f32,
}

/// Snapshot of an external preedit engine's simulated word composition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreeditSimulation {
    pub preedit_before_break: String,
    pub committed_at_break: String,
    pub screen_chars: usize,
    pub is_valid: bool,
    pub is_composed: bool,
    pub needs_restore_on_break: bool,
}

/// Optional adapter seam for languages driven by an external preedit engine.
pub trait ExternalPreeditAdapter: Send + Sync {
    fn simulate_word(&self, raw_ascii: &str) -> PreeditSimulation;
    fn backspace_keys(&self, raw_ascii: &str) -> usize;
    fn backspace_preedit_buf(&self, buf: &str) -> String {
        let mut s = buf.to_string();
        s.pop();
        s
    }
    fn evaluate_boundary_commit(
        &self,
        raw_ascii: &str,
        committed_text: &str,
        prev_word: Option<&str>,
    ) -> Option<EvalOutcome>;
    fn is_dict_word(&self, lower_word: &str) -> bool;
    fn is_slang_word(&self, lower_word: &str) -> bool;
    fn lookup_shorthand(&self, _lower_word: &str) -> Option<&str> {
        None
    }
    fn has_diacritic_or_mark(&self, _s: &str) -> bool {
        false
    }
    fn has_script_rune(&self, _s: &str) -> bool {
        false
    }
    fn is_composed_or_rescuable(&self, _lower: &str) -> bool {
        false
    }
    fn is_impossible_standalone(&self, _s: &str) -> bool {
        false
    }
    fn refresh_authority(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn has_active_dict(&self) -> bool {
        true
    }
    fn is_enabled(&self, store: &crate::store::RuleStore) -> bool {
        let _ = store;
        true
    }
    fn sync_store_options(&self, _store: &crate::store::RuleStore) {}
    fn as_any(&self) -> &dyn Any;
}

/// Open language plugin seam implemented outside the kernel.
pub trait LanguagePlugin: Send + Sync {
    fn lang_id(&self) -> &str;
    fn ml_capability_rank(&self) -> u8;
    fn lexicon(&self) -> Option<&PackLexicon>;
    fn vocab_oracle(&self) -> &dyn VocabularyOracle;
    fn init_store(&self, store: &mut crate::store::RuleStore) {
        let _ = store;
    }
    fn evaluate(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> EvalOutcome;
    fn explain(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Explanation;
    fn preedit_adapter(&self) -> Option<&dyn ExternalPreeditAdapter> {
        None
    }
    fn evaluate_space_shift(
        &self,
        _query: &SpaceShiftQuery<'_>,
        _config: &ScorerConfig,
        _rules: &dyn UserRuleView,
    ) -> Option<SpaceShiftResult> {
        None
    }
    fn find_real_word_context_alternative(
        &self,
        _token: &str,
        _prev: &str,
        _recent_context: &[&str],
        _config: &ScorerConfig,
        _rules: &dyn UserRuleView,
    ) -> Option<(String, f32, f32)> {
        None
    }
    fn is_inflection_pair(&self, _a: &str, _b: &str) -> bool {
        false
    }
    fn as_any(&self) -> &dyn Any;
}

/// Physical keyboard layout geometry seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardLayout {
    #[default]
    AnsiQwerty,
}

/// Per-session typing kinematics seam (Phase 2 behavioral learning).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionKinematics {
    pub mean_iki_ms: f32,
    pub burst_len: u32,
    pub total_keys: u32,
    pub backspace_count: u32,
    pub last_key_ms: u64,
}

impl SessionKinematics {
    /// Updates running inter-key interval (EMA), burst length, and backspace counters.
    /// Zero or non-monotonic timestamps never overwrite a valid `last_key_ms`.
    pub fn record_key(&mut self, now_ms: u64, is_backspace: bool) {
        self.total_keys = self.total_keys.saturating_add(1);
        if is_backspace {
            self.backspace_count = self.backspace_count.saturating_add(1);
            self.burst_len = 0;
        } else {
            self.burst_len = self.burst_len.saturating_add(1);
        }
        if now_ms > 0 {
            if self.last_key_ms > 0 && now_ms >= self.last_key_ms {
                let dt = now_ms - self.last_key_ms;
                if dt <= 2_000 {
                    let dt_f = dt as f32;
                    self.mean_iki_ms = if self.mean_iki_ms <= 0.0 || !self.mean_iki_ms.is_finite() {
                        dt_f
                    } else {
                        self.mean_iki_ms * 0.85 + dt_f * 0.15
                    };
                } else {
                    self.burst_len = u32::from(!is_backspace);
                }
            }
            self.last_key_ms = now_ms;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
