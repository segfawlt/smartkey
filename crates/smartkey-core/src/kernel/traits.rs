//! Language-agnostic kernel traits and behavioral signal seams.
//!
//! No language identifiers or language-engine imports belong in this module.

use std::collections::{BTreeMap, BTreeSet};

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
    fn personal_words(&self) -> Option<&BTreeSet<String>> {
        None
    }
    fn lang_personal_words(&self) -> Option<&BTreeSet<String>> {
        None
    }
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
    fn trouble_words(&self) -> Option<&BTreeMap<String, u32>> {
        None
    }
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

/// Pluggable language engine seam for future Phase 2 multi-engine registration.
pub trait LanguageEngine: LanguageScorer {
    fn lang_id(&self) -> &str;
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

/// Behavioral signal context passed across kernel boundaries (Phase 2 seam).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SignalContext {
    pub kinematics: SessionKinematics,
    pub layout: KeyboardLayout,
    pub profile: AppProfile,
}

/// Bounded online log-odds accumulator seam (Phase 2 seam).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OnlineLogOdds {
    pub logit: f32,
    pub weight: f32,
}

/// Cross-language code-switch arbitration seam (Phase 2 seam).
pub trait CodeSwitchArbiter {
    fn prefer_primary(&self, token: &str, ctx: &EvalContext<'_>) -> bool;
}
