use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::casing::{analyze_token_with_rules, project_case, TokenAnalysis};
use crate::keyboard::{
    ascii_letter_mask, damerau_levenshtein_chars, multiset_overlap, weighted_keyboard_cost,
};
use crate::lexicon::{PackLexicon, ReplacementKind};
use crate::neural_ctx::{NeuralContextModel, MAX_SCORE_CANDIDATES};
use crate::reranker::{bundled_en_reranker, FeatureVec, MonotonicGbdt, NUM_FEATURES};
use crate::types::{
    Aggressiveness, AppProfile, Candidate, EvalOutcome, Explanation, MatchKind, ScorerConfig,
    SpaceHabitKind,
};

pub const RARE_POOL_MIN_FREQ_D1: u8 = 48;
pub const RARE_POOL_MIN_FREQ_D2: u8 = 58;
pub const RARE_FUZZY_MIN_FREQ: u8 = 72;
pub const RARE_CTX_MARGIN_T: f32 = 0.22;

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
    /// True when the user pinned `lower_word` (`pinned = [...]` in `rules.toml`): its curated
    /// capitalization (`english -> English`) always applies, ignoring blocked pairs and undo shields.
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
    /// Bounded personal-dict usage frequency (`175..=225`) used by Step 5f fuzzy rescue.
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

/// Pluggable language-specific scorer (`lang::en` in Phase 1; `lang::vi` alongside `fcitx5-lotus` in Phase 2).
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

/// True when `(typed_lower, expanded_lower)` is one of the curated unconditional contraction
/// pairs in the bundled English pack (`dont -> don't`). These are near-100% corrections — the
/// typed form is never a valid word — so a single accidental rejection must not permanently block
/// them (see `learner::reject_pair_permanently` for the `2x` evidence requirement).
pub fn is_unconditional_contraction_pair(typed_lower: &str, expanded_lower: &str) -> bool {
    crate::lexicon::bundled_en_lexicon()
        .is_some_and(|lex| lex.is_contraction_pair(typed_lower, expanded_lower))
}

/// True when `candidate_cased` is eligible to hold canonical uppercase in `personal_dict`
/// (internal uppercase like `PyTorch`, non-ASCII initial uppercase like `Đắk`, novel OOV words
/// like `Domixi`, or lexicon `FLAG_TECH` words like `Hyprland`). Ordinary non-tech lexicon
/// prose words (`It`, `The`, `Hello`, `Polish`) return `false` so sentence-start TitleCase
/// never hijacks mid-sentence prose.
pub fn allows_personal_proper_case(
    lexicon: Option<&PackLexicon>,
    lower_word: &str,
    candidate_cased: &str,
) -> bool {
    let mut chars = candidate_cased.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !candidate_cased.chars().any(char::is_uppercase) {
        return false;
    }
    if chars.any(char::is_uppercase) {
        return true;
    }
    match lexicon {
        None => true,
        Some(lex) => {
            if lex.header().lang == "vi" && !first.is_ascii() && first.is_uppercase() {
                return true;
            }
            let norm: std::borrow::Cow<'_, str> =
                if lower_word.contains('’') || lower_word.contains('‘') {
                    std::borrow::Cow::Owned(lower_word.replace(['’', '‘'], "'"))
                } else {
                    std::borrow::Cow::Borrowed(lower_word)
                };
            let q = norm.as_ref();
            !lex.contains_any_variant_or_elided(q)
                || lex.lookup_word(q).is_some_and(|m| m.is_tech())
        }
    }
}

/// True when `(typed_lower, rejected_lower)` requires `2x` rejection evidence for the given pack:
/// curated contractions from `lexicon.rules()` (`dont -> don't`), standalone `i -> I`, and
/// curated proper nouns (`english -> English`) — NOT machine-learned `personal_dict` casing
/// (`domixi -> Domixi` or accidental `it -> It`), which must block at `1x`.
pub fn is_staged_rejection_pair_for(
    lexicon: Option<&PackLexicon>,
    lang: &str,
    typed_lower: &str,
    rejected_lower: &str,
) -> bool {
    let resolved_lex = match lexicon {
        Some(lex) => Some(lex),
        None if lang == "en" => crate::lexicon::bundled_en_lexicon(),
        None => None,
    };
    let Some(lex) = resolved_lex else {
        return false;
    };
    if typed_lower == rejected_lower {
        return (lex.rules().capitalize_standalone_i && typed_lower == "i")
            || lex.lookup_proper_noun(typed_lower).is_some();
    }
    lex.is_contraction_pair(typed_lower, rejected_lower)
}

/// Pairs whose permanent block needs `2x` rejection evidence instead of an immediate `1x` block:
/// curated contractions (`dont -> don't`) and curated case-only corrections (`english -> English`).
/// Both come from curated lists, so one accidental BackSpace must not permanently disable them
/// (see `learner::reject_pair_permanently`).
pub fn is_staged_rejection_pair(typed_lower: &str, rejected_lower: &str) -> bool {
    is_staged_rejection_pair_for(None, "en", typed_lower, rejected_lower)
}

/// Closed-set allowlist of English closed-class function-word confusion pairs
/// (plus `form <-> from`) evaluated by Path B (`find_real_word_context_alternative_with_ctx`).
/// Open-class content words (`rag`, `bot`, `git`, `seen`, `meant`) are strictly excluded.
pub(crate) const CONFUSABLE_FUNCTION_PAIRS: &[(&str, &str)] = &[
    ("form", "from"),
    ("from", "form"),
    ("there", "their"),
    ("their", "there"),
    ("there", "they're"),
    ("they're", "there"),
    ("their", "they're"),
    ("they're", "their"),
    ("your", "you're"),
    ("you're", "your"),
    ("its", "it's"),
    ("it's", "its"),
    ("were", "we're"),
    ("we're", "were"),
    ("were", "where"),
    ("where", "were"),
    ("we're", "where"),
    ("where", "we're"),
    ("than", "then"),
    ("then", "than"),
    ("to", "too"),
    ("too", "to"),
    ("to", "two"),
    ("two", "to"),
    ("too", "two"),
    ("two", "too"),
    ("or", "of"),
    ("of", "or"),
    ("of", "on"),
    ("on", "of"),
    ("of", "off"),
    ("off", "of"),
    ("in", "on"),
    ("on", "in"),
    ("in", "is"),
    ("is", "in"),
    ("in", "it"),
    ("it", "in"),
    ("is", "it"),
    ("it", "is"),
    ("it", "if"),
    ("if", "it"),
    ("is", "if"),
    ("if", "is"),
    ("as", "is"),
    ("is", "as"),
    ("as", "at"),
    ("at", "as"),
    ("an", "and"),
    ("and", "an"),
    ("an", "as"),
    ("as", "an"),
    ("no", "not"),
    ("not", "no"),
    ("no", "on"),
    ("on", "no"),
    ("whose", "who's"),
    ("who's", "whose"),
    ("for", "from"),
    ("from", "for"),
    ("our", "out"),
    ("out", "our"),
    ("though", "through"),
    ("through", "though"),
    ("who", "how"),
    ("how", "who"),
    ("he", "we"),
    ("we", "he"),
    ("by", "my"),
    ("my", "by"),
];

/// Layer 1 PC-first scorer backed by `PackLexicon`.
pub struct LatinScorer {
    lexicon: PackLexicon,
    gbdt_override: Option<MonotonicGbdt>,
    neural_override: Option<Box<NeuralContextModel>>,
}

/// Backwards-compatible alias for [`LatinScorer`].
pub type EnglishScorer = LatinScorer;

impl LatinScorer {
    pub fn new(lexicon: PackLexicon) -> Self {
        let gbdt_override = if !lexicon.gbdt_model().is_empty() {
            MonotonicGbdt::from_bytes(lexicon.gbdt_model()).ok()
        } else {
            None
        };
        Self {
            lexicon,
            gbdt_override,
            neural_override: None,
        }
    }

    #[inline]
    fn active_reranker(&self) -> Option<&MonotonicGbdt> {
        if let Some(m) = self.gbdt_override.as_ref() {
            return Some(m);
        }
        if self.lexicon.header().lang == "en" {
            return bundled_en_reranker();
        }
        None
    }

    #[inline]
    pub fn active_neural_model(&self) -> Option<&NeuralContextModel> {
        self.neural_override
            .as_deref()
            .or_else(|| self.lexicon.neural_model())
    }

    #[cfg(feature = "bundled-en")]
    pub fn new_bundled() -> Result<Self, crate::lexicon::LexiconError> {
        Ok(Self::new(PackLexicon::from_bundled()?))
    }

    pub fn lexicon(&self) -> &PackLexicon {
        &self.lexicon
    }

    pub fn with_reranker(mut self, model: MonotonicGbdt) -> Self {
        self.gbdt_override = Some(model);
        self
    }

    pub fn with_neural_model(mut self, model: NeuralContextModel) -> Self {
        self.neural_override = Some(Box::new(model));
        self
    }

    /// Evaluates whether a valid closed-class function word `token` committed after `prev` has
    /// a confusable alternative in `CONFUSABLE_FUNCTION_PAIRS` preferred by context.
    pub fn find_real_word_context_alternative(
        &self,
        token: &str,
        prev: &str,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Option<(String, f32, f32)> {
        self.find_real_word_context_alternative_with_ctx(token, prev, &[prev], config, rules)
    }

    /// Evaluates whether a valid closed-class function word `token` committed after
    /// `recent_context` (with immediate predecessor `prev`) has a confusable alternative in
    /// `CONFUSABLE_FUNCTION_PAIRS` preferred by bigram Guard 3 or neural context scoring.
    pub fn find_real_word_context_alternative_with_ctx(
        &self,
        token: &str,
        prev: &str,
        recent_context: &[&str],
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Option<(String, f32, f32)> {
        if self.lexicon.header().lang != "en" {
            return None;
        }
        let core_lower = token
            .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
            .to_lowercase();
        let prev_lower = prev
            .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
            .to_lowercase();
        if core_lower.chars().count() < 2 || prev_lower.is_empty() {
            return None;
        }
        let core_norm: std::borrow::Cow<'_, str> =
            if core_lower.contains('’') || core_lower.contains('‘') {
                std::borrow::Cow::Owned(core_lower.replace(['’', '‘'], "'"))
            } else {
                std::borrow::Cow::Borrowed(core_lower.as_str())
            };
        let prev_norm: std::borrow::Cow<'_, str> =
            if prev_lower.contains('’') || prev_lower.contains('‘') {
                std::borrow::Cow::Owned(prev_lower.replace(['’', '‘'], "'"))
            } else {
                std::borrow::Cow::Borrowed(prev_lower.as_str())
            };

        let mut cands = [""; MAX_SCORE_CANDIDATES];
        let mut cand_bgs = [0.0f32; MAX_SCORE_CANDIDATES];
        let mut cand_len = 0usize;
        for &(typed_pair, cand_pair) in CONFUSABLE_FUNCTION_PAIRS {
            if typed_pair != core_norm.as_ref() {
                continue;
            }
            if cand_len + 1 >= MAX_SCORE_CANDIDATES {
                break;
            }
            let mapped = self.lexicon.map_dialect(cand_pair, config.dialect);
            if mapped == core_lower
                || mapped == core_norm.as_ref()
                || mapped.contains(' ')
                || rules.is_pair_blocked(&core_lower, mapped)
                || rules.is_pair_blocked(core_norm.as_ref(), mapped)
            {
                continue;
            }
            let Some(meta) = self.lexicon.lookup_word(mapped) else {
                continue;
            };
            if meta.is_offensive() || !self.lexicon.is_valid_meta(meta, config.dialect) {
                continue;
            }
            if cands[..cand_len].contains(&mapped) {
                continue;
            }
            cands[cand_len] = mapped;
            cand_bgs[cand_len] = self.lexicon.bigram_score(prev_norm.as_ref(), mapped);
            cand_len += 1;
        }
        if cand_len == 0 {
            return None;
        }

        let typed_bg = self
            .lexicon
            .bigram_score(prev_norm.as_ref(), core_norm.as_ref());
        let neural_scores = self.active_neural_model().map(|nm| {
            let fallback = [prev];
            let eff_ctx = if !recent_context.is_empty() {
                recent_context
            } else {
                &fallback[..]
            };
            cands[cand_len] = core_norm.as_ref();
            nm.score_candidates(eff_ctx, &cands[..cand_len + 1])
        });

        let mut best: Option<(String, f32, f32, f32)> = None;
        for idx in 0..cand_len {
            let cand = cands[idx];
            let bg = cand_bgs[idx];
            let is_or_of = (core_norm.as_ref() == "or" && cand == "of")
                || (core_norm.as_ref() == "of" && cand == "or");

            if let Some(ns) = &neural_scores {
                let s_cand = ns.scores[idx];
                let s_typed = ns.scores[cand_len];
                if !s_cand.is_finite() || !s_typed.is_finite() || !ns.oov_score.is_finite() {
                    continue;
                }
                let neural_margin = s_cand - s_typed;
                let neural_vs_oov = s_cand - ns.oov_score;

                if is_or_of {
                    if bg >= 0.85 && typed_bg < 0.05 && neural_margin >= 2.0 {
                        let rank = bg + 0.1 * neural_margin;
                        if best.as_ref().is_none_or(|b| rank > b.3) {
                            best = Some((cand.to_string(), bg, typed_bg, rank));
                        }
                    }
                    continue;
                }

                let guard3_ok = typed_bg < 0.25 && bg >= 0.50 && (bg - typed_bg) >= 0.35;
                let neural_ok =
                    typed_bg < 0.45 && neural_margin >= 0.75 && neural_vs_oov >= 0.40;
                if !guard3_ok && !neural_ok {
                    continue;
                }
                let (cand_score, typed_score) = if guard3_ok {
                    (bg, typed_bg)
                } else {
                    let max_s = s_cand.max(s_typed).max(ns.oov_score);
                    let e_cand = (s_cand - max_s).exp();
                    let e_typed = (s_typed - max_s).exp();
                    let e_oov = (ns.oov_score - max_s).exp();
                    let denom = e_cand + e_typed + e_oov;
                    if denom.is_finite() && denom > 0.0 {
                        (e_cand / denom, e_typed / denom)
                    } else {
                        (0.0, 0.0)
                    }
                };
                let rank = if guard3_ok {
                    bg
                } else {
                    0.5 + neural_margin * 0.1
                };
                if rank.is_finite() && best.as_ref().is_none_or(|b| rank > b.3) {
                    best = Some((cand.to_string(), cand_score, typed_score, rank));
                }
            } else {
                if is_or_of {
                    continue;
                }
                if typed_bg < 0.25
                    && bg >= 0.50
                    && (bg - typed_bg) >= 0.35
                    && best.as_ref().is_none_or(|b| bg > b.3)
                {
                    best = Some((cand.to_string(), bg, typed_bg, bg));
                }
            }
        }

        best.map(|(c, cs, ts, _)| (c, cs, ts))
    }

    pub const fn thresholds(aggr: Aggressiveness) -> (f32, f32) {
        match aggr {
            Aggressiveness::Conservative => (0.24, 0.09),
            Aggressiveness::Balanced => (0.14, 0.05),
            Aggressiveness::Aggressive => (0.06, 0.03),
        }
    }

    /// Collects Step 5 candidate `(cand_lower, FeatureVec)` pairs using the exact runtime
    /// feature extractor (with GBDT logits omitted) for offline reranker training.
    pub fn collect_reranker_training_candidates(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Vec<(String, FeatureVec)> {
        let mut features_out = Vec::new();
        let _ = self.eval_internal_with_capture(token, ctx, config, rules, false, Some(&mut features_out));
        features_out
    }

    fn eval_internal(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
        collect_all: bool,
    ) -> (EvalOutcome, Vec<Candidate>) {
        self.eval_internal_with_capture(token, ctx, config, rules, collect_all, None)
    }

    fn eval_internal_with_capture(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
        collect_all: bool,
        capture_features: Option<&mut Vec<(String, FeatureVec)>>,
    ) -> (EvalOutcome, Vec<Candidate>) {
        if ctx.profile == AppProfile::Bypass || ctx.in_markdown_code {
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::Bypass,
                    do_not_learn: true,
                },
                Vec::new(),
            );
        }

        // Step 0: User snippets match raw trigger before casing/bypass rules if alphabetic
        if let Some(snip) = rules.lookup_snippet(token) {
            if snip != token {
                return (
                    EvalOutcome::Autocorrect {
                        replacement: snip.to_string(),
                        kind: MatchKind::UserSnippet,
                        score: 10.0,
                        margin: 10.0,
                    },
                    vec![Candidate {
                        replacement: snip.to_string(),
                        score: 10.0,
                        edit_cost: 0.0,
                        freq: 255,
                        bigram_boost: 0.0,
                        kind: MatchKind::UserSnippet,
                    }],
                );
            }
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    do_not_learn: true,
                },
                Vec::new(),
            );
        }

        let lang_rules = self.lexicon.rules();
        let analysis = analyze_token_with_rules(
            token,
            ctx.boundary_punct,
            ctx.at_sentence_start && !ctx.suppress_sentence_cap,
            config.fix_shift_slips,
            &lang_rules.casing,
            |w| self.lexicon.contains_any_variant_or_elided(w) || rules.is_personal_word(w),
        );

        let (
            leading_quotes,
            core,
            trailing_quotes,
            shift_slip_fixed,
            user_title_case,
            is_mixed_case_word,
        ) = match analysis {
            TokenAnalysis::Bypass => {
                return (
                    EvalOutcome::Unchanged {
                        reason: MatchKind::Bypass,
                        do_not_learn: true,
                    },
                    Vec::new(),
                )
            }
            TokenAnalysis::LeadingApostropheValid => {
                return (
                    EvalOutcome::Unchanged {
                        reason: MatchKind::ValidWord,
                        do_not_learn: true,
                    },
                    Vec::new(),
                )
            }
            TokenAnalysis::StretchedWord => {
                return (
                    EvalOutcome::Unchanged {
                        reason: MatchKind::StretchedWord,
                        do_not_learn: true,
                    },
                    Vec::new(),
                )
            }
            TokenAnalysis::MixedCaseWord {
                leading_quotes,
                core,
                trailing_quotes,
            } => (leading_quotes, core, trailing_quotes, false, false, true),
            TokenAnalysis::Evaluate {
                leading_quotes,
                core,
                trailing_quotes,
                shift_slip_fixed,
                user_title_case,
            } => (
                leading_quotes,
                core,
                trailing_quotes,
                shift_slip_fixed,
                user_title_case,
                false,
            ),
        };

        let wrap = |body: &str| -> String {
            if leading_quotes.is_empty() && trailing_quotes.is_empty() {
                body.to_string()
            } else {
                format!("{leading_quotes}{body}{trailing_quotes}")
            }
        };

        let sentence_cap =
            ctx.at_sentence_start && config.auto_capitalize_sentence && !ctx.suppress_sentence_cap;
        let cap_initial = user_title_case || sentence_cap;
        let explicit_title_case = user_title_case && !ctx.at_sentence_start;
        let core_lower = core.to_lowercase();
        let core_apos_norm: std::borrow::Cow<'_, str> =
            if core_lower.contains('’') || core_lower.contains('‘') {
                std::borrow::Cow::Owned(core_lower.replace(['’', '‘'], "'"))
            } else {
                std::borrow::Cow::Borrowed(&core_lower)
            };
        let prev_lower = ctx.prev_word.map(|p| p.to_lowercase());
        let prev2_lower = ctx.prev2_word.map(|p| p.to_lowercase());
        let prev_fst = prev_lower.as_deref().map(|p| {
            if p.contains('’') || p.contains('‘') {
                std::borrow::Cow::Owned(p.replace(['’', '‘'], "'"))
            } else {
                std::borrow::Cow::Borrowed(p)
            }
        });
        let prev2_fst = prev2_lower.as_deref().map(|p| {
            if p.contains('’') || p.contains('‘') {
                std::borrow::Cow::Owned(p.replace(['’', '‘'], "'"))
            } else {
                std::borrow::Cow::Borrowed(p)
            }
        });

        let format_rule_target = |target: &str| -> String {
            if target.chars().any(char::is_uppercase) {
                wrap(target)
            } else {
                wrap(&project_case(target, cap_initial))
            }
        };

        // Step 1: User contextual & unigram correction rules (`rules.toml`)
        if let Some(prev) = prev_lower.as_deref() {
            if let Some(target) = rules.lookup_context_rule(prev, &core_lower) {
                if !rules.is_pair_blocked(&core_lower, &target.to_lowercase()) {
                    let rep = format_rule_target(target);
                    if rep == token {
                        return (
                            EvalOutcome::Unchanged {
                                reason: MatchKind::ValidWord,
                                do_not_learn: true,
                            },
                            Vec::new(),
                        );
                    }
                    return (
                        EvalOutcome::Autocorrect {
                            replacement: rep.clone(),
                            kind: MatchKind::UserContextRule,
                            score: 9.0,
                            margin: 9.0,
                        },
                        vec![Candidate {
                            replacement: rep,
                            score: 9.0,
                            edit_cost: 0.0,
                            freq: 255,
                            bigram_boost: 1.0,
                            kind: MatchKind::UserContextRule,
                        }],
                    );
                }
            }
        }

        if let Some(target) = rules.lookup_correction(&core_lower) {
            if !rules.is_pair_blocked(&core_lower, &target.to_lowercase()) {
                let rep = format_rule_target(target);
                if rep == token {
                    return (
                        EvalOutcome::Unchanged {
                            reason: MatchKind::ValidWord,
                            do_not_learn: true,
                        },
                        Vec::new(),
                    );
                }
                return (
                    EvalOutcome::Autocorrect {
                        replacement: rep.clone(),
                        kind: MatchKind::UserCorrectionRule,
                        score: 8.5,
                        margin: 8.5,
                    },
                    vec![Candidate {
                        replacement: rep,
                        score: 8.5,
                        edit_cost: 0.0,
                        freq: 255,
                        bigram_boost: 0.0,
                        kind: MatchKind::UserCorrectionRule,
                    }],
                );
            }
        }

        // Step 2: Pinky semicolon slip (`don;t -> don't`, `i;m -> I'm`)
        if core_lower.contains(';') {
            if let Some((stem, suffix)) = core_lower.split_once(';') {
                if !stem.is_empty() && lang_rules.clitics.suffixes.iter().any(|s| s == suffix) {
                    let candidate_apos = format!("{stem}'{suffix}");
                    let resolved = if let Some(rule) = lang_rules.replacements.iter().find(|r| {
                        r.kind == ReplacementKind::Contraction && r.typed == candidate_apos
                    }) {
                        Some(rule.fix.clone())
                    } else if self.lexicon.contains_any_variant(&candidate_apos) {
                        Some(candidate_apos)
                    } else {
                        None
                    };
                    if let Some(res) = resolved {
                        if !rules.is_pair_blocked(&core_lower, &res.to_lowercase()) {
                            let rep = wrap(&project_case(&res, cap_initial));
                            return (
                                EvalOutcome::Autocorrect {
                                    replacement: rep.clone(),
                                    kind: MatchKind::SemicolonContraction,
                                    score: 5.0,
                                    margin: 5.0,
                                },
                                vec![Candidate {
                                    replacement: rep,
                                    score: 5.0,
                                    edit_cost: 0.4,
                                    freq: 200,
                                    bigram_boost: 0.0,
                                    kind: MatchKind::SemicolonContraction,
                                }],
                            );
                        }
                    }
                }
            }
            // Any other `;` inside a token is not a clitic contraction -> bypass cleanly
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::Bypass,
                    do_not_learn: true,
                },
                Vec::new(),
            );
        }

        // Step 2b: Transposed apostrophes (`do'nt -> don't`, `does'nt -> doesn't`, `do’nt -> don't`)
        if core_apos_norm.contains('\'') && !is_mixed_case_word {
            for r in lang_rules
                .replacements
                .iter()
                .filter(|r| r.kind == ReplacementKind::TransposedApostrophe)
            {
                if core_apos_norm.as_ref() == r.typed
                    && !rules.is_pair_blocked(&core_apos_norm, &r.fix.to_lowercase())
                    && (core_apos_norm.as_ref() == core_lower
                        || !rules.is_pair_blocked(&core_lower, &r.fix.to_lowercase()))
                {
                    let rep = wrap(&project_case(&r.fix, cap_initial));
                    return (
                        EvalOutcome::Autocorrect {
                            replacement: rep.clone(),
                            kind: MatchKind::TransposedApostrophe,
                            score: 5.0,
                            margin: 5.0,
                        },
                        vec![Candidate {
                            replacement: rep,
                            score: 5.0,
                            edit_cost: 0.45,
                            freq: 200,
                            bigram_boost: 0.0,
                            kind: MatchKind::TransposedApostrophe,
                        }],
                    );
                }
            }
        }

        // Step 3: Personal dictionary / undo shield check BEFORE contractions so user shields win!
        let in_personal = rules.is_personal_word(&core_lower);
        let is_pinned = rules.is_pinned(&core_lower);
        let undo_shielded = rules.is_undo_shielded(&core_lower);
        let pinned_proper_override = !in_personal
            && undo_shielded
            && is_pinned
            && config.fix_proper_nouns
            && self.lexicon.lookup_proper_noun(&core_lower).is_some();
        if in_personal || (undo_shielded && !pinned_proper_override) {
            if shift_slip_fixed {
                let canon_or_core = if in_personal
                    && (is_pinned || !undo_shielded)
                    && config.fix_proper_nouns
                {
                    rules
                        .lookup_personal_canonical(&core_lower)
                        .filter(|c| {
                            c.chars().any(char::is_uppercase)
                                && (is_pinned
                                    || !rules.is_pair_blocked(&core_lower, &c.to_lowercase()))
                        })
                        .unwrap_or(&core)
                } else {
                    &core
                };
                let rep = wrap(canon_or_core);
                if rep != token {
                    return (
                        EvalOutcome::Autocorrect {
                            replacement: rep,
                            kind: MatchKind::ShiftSlip,
                            score: 4.0,
                            margin: 4.0,
                        },
                        Vec::new(),
                    );
                }
            }
            if in_personal && (is_pinned || !undo_shielded) && config.fix_proper_nouns {
                if let Some(canon) = rules.lookup_personal_canonical(&core_lower) {
                    if canon.chars().any(char::is_uppercase)
                        && core != canon
                        && (is_pinned
                            || allows_personal_proper_case(Some(&self.lexicon), &core_lower, canon))
                        && (is_pinned
                            || !rules.is_pair_blocked(&core_lower, &canon.to_lowercase()))
                    {
                        let rep = wrap(canon);
                        if rep != token {
                            return (
                                EvalOutcome::Autocorrect {
                                    replacement: rep.clone(),
                                    kind: MatchKind::PersonalDict,
                                    score: 4.5,
                                    margin: 4.5,
                                },
                                vec![Candidate {
                                    replacement: rep,
                                    score: 4.5,
                                    edit_cost: 0.2,
                                    freq: 210,
                                    bigram_boost: 0.0,
                                    kind: MatchKind::PersonalDict,
                                }],
                            );
                        }
                    }
                }
            }
            if in_personal
                && !undo_shielded
                && !is_mixed_case_word
                && sentence_cap
                && !user_title_case
                && !rules.is_pair_blocked(&core_lower, &core_lower)
            {
                let rep = wrap(&project_case(&core, true));
                if rep != token {
                    return (
                        EvalOutcome::Autocorrect {
                            replacement: rep,
                            kind: MatchKind::ShiftSlip,
                            score: 3.5,
                            margin: 3.5,
                        },
                        Vec::new(),
                    );
                }
            }
            let allow_personal_case_upgrade = in_personal
                && !shift_slip_fixed
                && (is_mixed_case_word || explicit_title_case)
                && allows_personal_proper_case(Some(&self.lexicon), &core_lower, &core)
                && rules
                    .lookup_personal_canonical(&core_lower)
                    .is_some_and(|c| !c.chars().any(char::is_uppercase));
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    // If `in_personal` is already true, no need to stage it again unless upgrading
                    // a lowercase `personal_dict` entry to canonical case (`"domixi"` -> `"Domixi"`);
                    // if `1x` undo-shielded (`in_personal == false`), set `do_not_learn: false` so
                    // its next untouched use graduates it into `personal_dict`!
                    do_not_learn: in_personal && !allow_personal_case_upgrade,
                },
                Vec::new(),
            );
        }

        if is_mixed_case_word {
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    do_not_learn: false,
                },
                Vec::new(),
            );
        }

        // Step 3b: Standalone `i -> I`, missing-apostrophe contractions (`doesnt -> doesn't`, `im -> I'm`),
        // and unmerged compounds (`alot -> a lot`)
        if config.auto_capitalize_i
            && lang_rules.capitalize_standalone_i
            && core == "i"
            && !rules.is_pair_blocked("i", "i")
        {
            let rep = wrap("I");
            return (
                EvalOutcome::Autocorrect {
                    replacement: rep.clone(),
                    kind: MatchKind::Contraction,
                    score: 4.5,
                    margin: 4.5,
                },
                vec![Candidate {
                    replacement: rep,
                    score: 4.5,
                    edit_cost: 0.2,
                    freq: 220,
                    bigram_boost: 0.0,
                    kind: MatchKind::Contraction,
                }],
            );
        }

        if config.enable_contractions {
            for r in lang_rules
                .replacements
                .iter()
                .filter(|r| r.kind == ReplacementKind::Contraction)
            {
                if core_apos_norm.as_ref() == r.typed {
                    let raw_fix: std::borrow::Cow<'_, str> =
                        if core_lower.contains('’') && !core_lower.contains('\'') && r.fix.contains('\'')
                        {
                            std::borrow::Cow::Owned(r.fix.replace('\'', "’"))
                        } else {
                            std::borrow::Cow::Borrowed(&r.fix)
                        };
                    let exp_lower = r.fix.to_lowercase();
                    let raw_fix_lower = raw_fix.to_lowercase();
                    if !rules.is_pair_blocked(&core_apos_norm, &exp_lower)
                        && !rules.is_pair_blocked(&core_lower, &exp_lower)
                        && !rules.is_pair_blocked(&core_lower, &raw_fix_lower)
                    {
                        let projected = project_case(&raw_fix, cap_initial);
                        let rep = if leading_quotes.is_empty()
                            && !trailing_quotes.is_empty()
                            && r.fix.contains('\'')
                        {
                            projected
                        } else {
                            wrap(&projected)
                        };
                        if rep != token {
                            return (
                                EvalOutcome::Autocorrect {
                                    replacement: rep.clone(),
                                    kind: MatchKind::Contraction,
                                    score: 4.5,
                                    margin: 4.5,
                                },
                                vec![Candidate {
                                    replacement: rep,
                                    score: 4.5,
                                    edit_cost: 0.3,
                                    freq: 210,
                                    bigram_boost: 0.0,
                                    kind: MatchKind::Contraction,
                                }],
                            );
                        }
                    }
                }
            }
        }

        if config.enable_missed_space_split {
            for r in lang_rules
                .replacements
                .iter()
                .filter(|r| r.kind == ReplacementKind::UnmergedCompound)
            {
                if core_lower == r.typed && !rules.is_pair_blocked(&core_lower, &r.fix) {
                    let rep = wrap(&project_case(&r.fix, cap_initial));
                    return (
                        EvalOutcome::Autocorrect {
                            replacement: rep.clone(),
                            kind: MatchKind::UnmergedCompound,
                            score: 4.2,
                            margin: 4.2,
                        },
                        vec![Candidate {
                            replacement: rep,
                            score: 4.2,
                            edit_cost: 0.4,
                            freq: 200,
                            bigram_boost: 0.0,
                            kind: MatchKind::UnmergedCompound,
                        }],
                    );
                }
            }
        }

        // Step 3c: Built-in Shorthand Auto-Expansion (`pls -> please`, `rn -> right now`, `idk -> I don't know`)
        if config.expand_shorthand && !shift_slip_fixed {
            if let Some(expanded) = self.lexicon.lookup_shorthand(&core_lower) {
                let exp_lower = expanded.to_lowercase();
                if !rules.is_pair_blocked(&core_lower, &exp_lower) {
                    let projected =
                        crate::vi_telex::project_shorthand_case(&core, expanded, cap_initial);
                    let rep = wrap(&projected);
                    if rep != token {
                        return (
                            EvalOutcome::Autocorrect {
                                replacement: rep.clone(),
                                kind: MatchKind::ShorthandExpansion,
                                score: 4.4,
                                margin: 4.4,
                            },
                            vec![Candidate {
                                replacement: rep,
                                score: 4.4,
                                edit_cost: 0.2,
                                freq: 215,
                                bigram_boost: 0.0,
                                kind: MatchKind::ShorthandExpansion,
                            }],
                        );
                    }
                }
            }
        }

        // Step 4: Strict dialect rewrite (`EnUs`: `colour -> color`; `EnGb`: `color -> colour`)
        if let Some(dialect_target) = self
            .lexicon
            .strict_dialect_rewrite(&core_lower, config.dialect)
        {
            if dialect_target != core_lower && !rules.is_pair_blocked(&core_lower, dialect_target) {
                let rep = wrap(&project_case(dialect_target, cap_initial));
                return (
                    EvalOutcome::Autocorrect {
                        replacement: rep.clone(),
                        kind: MatchKind::DialectNormalization,
                        score: 4.0,
                        margin: 4.0,
                    },
                    vec![Candidate {
                        replacement: rep,
                        score: 4.0,
                        edit_cost: 0.3,
                        freq: 180,
                        bigram_boost: 0.0,
                        kind: MatchKind::DialectNormalization,
                    }],
                );
            }
        }

        // Step 4b: Valid-Word Fast Path (`0%` false-positive shield on real US/UK/tech/offensive words + clitic elisions)
        if self
            .lexicon
            .contains_valid_or_elided(&core_lower, config.dialect)
        {
            if shift_slip_fixed {
                let rep = wrap(&core);
                if rep != token {
                    return (
                        EvalOutcome::Autocorrect {
                            replacement: rep.clone(),
                            kind: MatchKind::ShiftSlip,
                            score: 4.0,
                            margin: 4.0,
                        },
                        vec![Candidate {
                            replacement: rep,
                            score: 4.0,
                            edit_cost: 0.2,
                            freq: 180,
                            bigram_boost: 0.0,
                            kind: MatchKind::ShiftSlip,
                        }],
                    );
                }
            }

            let word_meta = self.lexicon.lookup_word(&core_lower);
            let is_ambiguous_proper = word_meta.is_some_and(|m| m.is_ambiguous_proper());

            // Proper Noun auto-capitalization (english -> English, monday -> Monday)
            // Ambiguous lowercase words (`FLAG_AMBIGUOUS_PROPER`, e.g. `latin` or `march`) are skipped.
            if config.fix_proper_nouns && !shift_slip_fixed && !is_ambiguous_proper {
                if let Some(proper) = self.lexicon.lookup_proper_noun(&core_lower) {
                    if core != proper
                        && (rules.is_pinned(&core_lower)
                            || !rules.is_pair_blocked(&core_lower, &proper.to_lowercase()))
                    {
                        let rep = wrap(proper);
                        if rep != token {
                            return (
                                EvalOutcome::Autocorrect {
                                    replacement: rep.clone(),
                                    kind: MatchKind::ProperNoun,
                                    score: 4.5,
                                    margin: 4.5,
                                },
                                vec![Candidate {
                                    replacement: rep,
                                    score: 4.5,
                                    edit_cost: 0.2,
                                    freq: 200,
                                    bigram_boost: 0.0,
                                    kind: MatchKind::ProperNoun,
                                }],
                            );
                        }
                    }
                }
            }
            if sentence_cap && !user_title_case && !rules.is_pair_blocked(&core_lower, &core_lower) {
                let rep = wrap(&project_case(&core, true));
                if rep != token {
                    return (
                        EvalOutcome::Autocorrect {
                            replacement: rep,
                            kind: MatchKind::ShiftSlip,
                            score: 3.5,
                            margin: 3.5,
                        },
                        Vec::new(),
                    );
                }
            }
            let allow_title_case_learn = explicit_title_case
                && !shift_slip_fixed
                && !in_personal
                && (is_ambiguous_proper || self.lexicon.lookup_proper_noun(&core_lower).is_none())
                && word_meta.is_some_and(|m| m.is_tech());
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    do_not_learn: !allow_title_case_learn,
                },
                Vec::new(),
            );
        }

        // Check normalized apostrophe lookup (`that’s`, `don’t`, `i’m`, `l‘arbre` after curly normalization)
        if (core_lower.contains('’') || core_lower.contains('‘'))
            && self
                .lexicon
                .contains_valid_or_elided(&core_apos_norm, config.dialect)
        {
            let word_meta = self.lexicon.lookup_word(&core_apos_norm);
                let is_ambiguous_proper = word_meta.is_some_and(|m| m.is_ambiguous_proper());
                let format_apos_proper = |proper: &str| {
                    if core.contains('’') {
                        proper.replace('\'', "’")
                    } else if core.contains('‘') {
                        proper.replace('\'', "‘")
                    } else {
                        proper.to_string()
                    }
                };
                if word_meta.is_some_and(|m| m.is_cased_only())
                    && !user_title_case
                    && !rules.is_recent_word(&core_apos_norm)
                {
                    if config.enable_contractions
                        && core_apos_norm.starts_with("i'")
                        && !rules.is_pair_blocked(&core_apos_norm, &core_apos_norm)
                        && !rules.is_pair_blocked(&core_lower, &core_lower)
                    {
                        let rep = wrap(&project_case(&core, true));
                        if rep != token {
                            return (
                                EvalOutcome::Autocorrect {
                                    replacement: rep.clone(),
                                    kind: MatchKind::Contraction,
                                    score: 4.5,
                                    margin: 4.5,
                                },
                                vec![Candidate {
                                    replacement: rep,
                                    score: 4.5,
                                    edit_cost: 0.2,
                                    freq: 220,
                                    bigram_boost: 0.0,
                                    kind: MatchKind::Contraction,
                                }],
                            );
                        }
                    }
                    if config.fix_proper_nouns && !shift_slip_fixed && !is_ambiguous_proper {
                        if let Some(proper) = self.lexicon.lookup_proper_noun(&core_apos_norm) {
                            let proper_fmt = format_apos_proper(proper);
                            if core != proper_fmt
                                && (rules.is_pinned(&core_apos_norm)
                                    || rules.is_pinned(&core_lower)
                                    || (!rules.is_pair_blocked(
                                        &core_apos_norm,
                                        &proper.to_lowercase(),
                                    ) && !rules.is_pair_blocked(
                                        &core_lower,
                                        &proper_fmt.to_lowercase(),
                                    )))
                            {
                                let rep = wrap(&proper_fmt);
                                if rep != token {
                                    return (
                                        EvalOutcome::Autocorrect {
                                            replacement: rep.clone(),
                                            kind: MatchKind::ProperNoun,
                                            score: 4.5,
                                            margin: 4.5,
                                        },
                                        vec![Candidate {
                                            replacement: rep,
                                            score: 4.5,
                                            edit_cost: 0.2,
                                            freq: 200,
                                            bigram_boost: 0.0,
                                            kind: MatchKind::ProperNoun,
                                        }],
                                    );
                                }
                            }
                        }
                    }
                    return (
                        EvalOutcome::Unchanged {
                            reason: MatchKind::ValidWord,
                            do_not_learn: true,
                        },
                        Vec::new(),
                    );
                }

                if shift_slip_fixed {
                    let rep = wrap(&core);
                    if rep != token {
                        return (
                            EvalOutcome::Autocorrect {
                                replacement: rep.clone(),
                                kind: MatchKind::ShiftSlip,
                                score: 4.0,
                                margin: 4.0,
                            },
                            vec![Candidate {
                                replacement: rep,
                                score: 4.0,
                                edit_cost: 0.2,
                                freq: 180,
                                bigram_boost: 0.0,
                                kind: MatchKind::ShiftSlip,
                            }],
                        );
                    }
                }
                if config.fix_proper_nouns && !shift_slip_fixed && !is_ambiguous_proper {
                    if let Some(proper) = self.lexicon.lookup_proper_noun(&core_apos_norm) {
                        let proper_fmt = format_apos_proper(proper);
                        if core != proper_fmt
                            && (rules.is_pinned(&core_apos_norm)
                                || rules.is_pinned(&core_lower)
                                || (!rules
                                    .is_pair_blocked(&core_apos_norm, &proper.to_lowercase())
                                    && !rules.is_pair_blocked(
                                        &core_lower,
                                        &proper_fmt.to_lowercase(),
                                    )))
                        {
                            let rep = wrap(&proper_fmt);
                            if rep != token {
                                return (
                                    EvalOutcome::Autocorrect {
                                        replacement: rep.clone(),
                                        kind: MatchKind::ProperNoun,
                                        score: 4.5,
                                        margin: 4.5,
                                    },
                                    vec![Candidate {
                                        replacement: rep,
                                        score: 4.5,
                                        edit_cost: 0.2,
                                        freq: 200,
                                        bigram_boost: 0.0,
                                        kind: MatchKind::ProperNoun,
                                    }],
                                );
                            }
                        }
                    }
                }
                if sentence_cap
                    && !user_title_case
                    && !rules.is_pair_blocked(&core_apos_norm, &core_apos_norm)
                    && !rules.is_pair_blocked(&core_lower, &core_lower)
                {
                    let rep = wrap(&project_case(&core, true));
                    if rep != token {
                        return (
                            EvalOutcome::Autocorrect {
                                replacement: rep,
                                kind: MatchKind::ShiftSlip,
                                score: 3.5,
                                margin: 3.5,
                            },
                            Vec::new(),
                        );
                    }
                }
                let allow_title_case_learn = explicit_title_case
                    && !shift_slip_fixed
                    && !in_personal
                    && (is_ambiguous_proper
                        || self.lexicon.lookup_proper_noun(&core_apos_norm).is_none())
                    && word_meta.is_some_and(|m| m.is_tech());
                return (
                    EvalOutcome::Unchanged {
                        reason: MatchKind::ValidWord,
                        do_not_learn: !allow_title_case_learn,
                    },
                    Vec::new(),
                );
        }

        // Step 5: Non-Word Decoder
        let char_len = core_lower.chars().count();
        if char_len <= 1 {
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::Bypass,
                    do_not_learn: true,
                },
                Vec::new(),
            );
        }

        let length_damping = 1.0 / (1.0 + 0.10 * (char_len.saturating_sub(3).min(7) as f32));
        struct PooledEntry {
            cand: Candidate,
            cand_lower: String,
            raw_edit_cost: f32,
            damped_edit_cost: f32,
            raw_bg: f32,
            raw_tg: f32,
            bg_term: f32,
            tg_term: f32,
            trigram_boost: f32,
            rescue_bonus: f32,
            recency_term: f32,
            motor_term: f32,
            trouble_term: f32,
            cooldown_term: f32,
            heuristic_no_ctx: f32,
            heuristic_base: f32,
            is_anagram: bool,
            stem_dominated: bool,
            damped_neural_margin: f32,
            damped_neural_prob: f32,
            damped_neural_vs_oov: f32,
        }
        let mut pool: HashMap<String, PooledEntry> = HashMap::new();

        let push_candidate = |pool: &mut HashMap<String, PooledEntry>,
                              cand_raw: &str,
                              freq: u8,
                              bonus: f32,
                              kind: MatchKind,
                              custom_cost: Option<f32>| {
            let cand_has_upper = cand_raw.chars().any(char::is_uppercase);
            let cand_norm: std::borrow::Cow<'_, str> = if cand_has_upper {
                std::borrow::Cow::Owned(cand_raw.to_lowercase())
            } else {
                std::borrow::Cow::Borrowed(cand_raw)
            };
            let cand_lower = cand_norm.as_ref();
            if cand_lower == core_lower
                || cand_lower == core_apos_norm.as_ref()
                || rules.is_pair_blocked(&core_lower, cand_lower)
                || (core_apos_norm.as_ref() != core_lower
                    && rules.is_pair_blocked(&core_apos_norm, cand_lower))
            {
                return;
            }
            // Keep true raw motor distance for SmashRescue even when `edit_cost` is scramble-clamped.
            let (edit_cost, raw_edit_cost) = match (kind, custom_cost) {
                (MatchKind::SmashRescue, Some(damped)) => {
                    (damped, weighted_keyboard_cost(&core_apos_norm, cand_lower))
                }
                (_, Some(c)) => (c, c),
                (_, None) => {
                    let c = weighted_keyboard_cost(&core_apos_norm, cand_lower);
                    (c, c)
                }
            };
            let bg = match prev_fst.as_deref() {
                Some(p) => {
                    let first_word = cand_lower.split(' ').next().unwrap_or(cand_lower);
                    self.lexicon.bigram_score(p, first_word)
                }
                None => 0.0,
            };
            let tg = match (prev2_fst.as_deref(), prev_fst.as_deref()) {
                (Some(p2), Some(p1)) => {
                    let first_word = cand_lower.split(' ').next().unwrap_or(cand_lower);
                    self.lexicon.trigram_score(p2, p1, first_word)
                }
                _ => 0.0,
            };
            let trouble = rules.trouble_word_boost(cand_lower);
            let recency_term = rules.recency_boost(cand_lower);
            let cooldown_term = rules.pair_cooldown_penalty(&core_lower, cand_lower);
            let motor_term = rules.motor_edit_boost(&core_lower, cand_lower);
            let is_anagram = cand_lower.len() == core_lower.len()
                && core_lower.is_ascii()
                && cand_lower.is_ascii()
                && multiset_overlap(&core_lower, cand_lower) >= 0.999;
            let anagram_bonus = if is_anagram {
                0.20 * ((freq as f32 - 50.0) / 50.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let freq_term = 1.25 * (freq as f32 / 255.0);
            let bg_term = 0.95 * bg;
            let tg_term = 0.70 * tg;
            let rescue_bonus = if kind == MatchKind::SmashRescue {
                bonus
            } else {
                0.0
            };
            let damped_edit_cost = length_damping * edit_cost;
            let heuristic_no_ctx = freq_term + bonus + anagram_bonus - damped_edit_cost;
            let score = heuristic_no_ctx
                + bg_term
                + tg_term
                + trouble
                + recency_term
                + cooldown_term
                + motor_term;

            let formatted = if let Some(canon) = rules.lookup_personal_canonical(cand_lower) {
                if canon.chars().any(char::is_uppercase) {
                    wrap(canon)
                } else if cand_has_upper {
                    wrap(&project_case(cand_raw, cap_initial))
                } else {
                    wrap(&project_case(cand_lower, cap_initial))
                }
            } else if cand_has_upper {
                wrap(&project_case(cand_raw, cap_initial))
            } else {
                wrap(&project_case(cand_lower, cap_initial))
            };
            let make_entry = || PooledEntry {
                cand: Candidate {
                    replacement: formatted,
                    score,
                    edit_cost,
                    freq,
                    bigram_boost: bg,
                    kind,
                },
                cand_lower: cand_lower.to_string(),
                raw_edit_cost,
                damped_edit_cost,
                raw_bg: bg,
                raw_tg: tg,
                bg_term,
                tg_term,
                trigram_boost: tg,
                rescue_bonus,
                recency_term,
                motor_term,
                trouble_term: trouble,
                cooldown_term,
                heuristic_no_ctx,
                heuristic_base: heuristic_no_ctx + bg_term + tg_term,
                is_anagram,
                stem_dominated: false,
                damped_neural_margin: 0.0,
                damped_neural_prob: 0.0,
                damped_neural_vs_oov: 0.0,
            };
            match pool.get_mut(cand_lower) {
                Some(existing) => {
                    if score > existing.cand.score {
                        *existing = make_entry();
                    }
                }
                None => {
                    pool.insert(cand_lower.to_string(), make_entry());
                }
            }
        };

        // 5a. Curated human keyboard smashes (`crate-ci/typos` `95,924` pairs)
        let mut single_curated_hit = false;
        let mut any_curated_cooldown = false;
        if let Some(targets) = self.lexicon.lookup_known_typos(&core_apos_norm) {
            let raw_targets: Vec<&str> = targets.collect();
            single_curated_hit = raw_targets.len() == 1;
            for (rank_idx, raw_t) in raw_targets.iter().copied().enumerate() {
                let mapped = self.lexicon.map_dialect(raw_t, config.dialect);
                let Some(meta) = self.lexicon.lookup_word(mapped) else {
                    continue;
                };
                if meta.is_offensive() || !self.lexicon.is_valid_meta(meta, config.dialect) {
                    continue;
                }
                let freq = self.lexicon.effective_freq_meta(meta, config.dialect);
                if freq == 0 {
                    continue;
                }
                let has_cooldown = rules.pair_cooldown_penalty(&core_lower, mapped) < 0.0
                    || (core_apos_norm.as_ref() != core_lower
                        && rules.pair_cooldown_penalty(&core_apos_norm, mapped) < 0.0);
                if has_cooldown {
                    any_curated_cooldown = true;
                }
                let rank_bonus = if has_cooldown {
                    0.0
                } else if single_curated_hit {
                    0.50
                } else {
                    match rank_idx {
                        0 => 0.52,
                        1 => 0.50,
                        _ => 0.10,
                    }
                };
                push_candidate(
                    &mut pool,
                    mapped,
                    freq,
                    rank_bonus,
                    MatchKind::KnownTypoDict,
                    None,
                );
            }
        }

        // Fast-path: an unambiguous curated typo entry (`chagnes -> changes`, `soemtimes -> sometimes`)
        // does not need expensive distance-2 DFA scanning over 160k lexicon words, provided the
        // hit itself is motor-close so a clean uninflected stem cannot be skipped.
        let skip_heavy_dfa = single_curated_hit
            && !any_curated_cooldown
            && !collect_all
            && pool
                .values()
                .any(|e| e.cand.score >= 0.35 && e.raw_edit_cost <= 0.95);

        // For 2-char unknown words (`uh`, `ko`, `iu`), never run statistical fuzzy guessing!
        if char_len == 2 && pool.is_empty() {
            return (
                EvalOutcome::Unchanged {
                    reason: MatchKind::Bypass,
                    do_not_learn: false,
                },
                Vec::new(),
            );
        }

        // 5b. Mechanical switch chatter / key-bounce pre-filter (`thhe -> the`, `reallly -> really`, `wword -> word`)
        if char_len >= 3 && !skip_heavy_dfa {
            for collapsed in generate_chatter_collapses(&core_apos_norm) {
                let mapped = self.lexicon.map_dialect(&collapsed, config.dialect);
                if let Some(meta) = self.lexicon.lookup_word(mapped) {
                    if !meta.is_offensive() && self.lexicon.is_valid_meta(meta, config.dialect) {
                        if meta.is_cased_only()
                            && !explicit_title_case
                            && !rules.is_recent_word(mapped)
                        {
                            continue;
                        }
                        let mut freq = self.lexicon.effective_freq_meta(meta, config.dialect);
                        if !explicit_title_case && self.lexicon.lookup_proper_noun(mapped).is_some() {
                            freq = freq.min(110);
                        }
                        let admitted = freq >= RARE_POOL_MIN_FREQ_D1
                            || meta.is_tech()
                            || rules.is_recent_word(mapped)
                            || rules.is_personal_word(mapped)
                            || rules.trouble_word_boost(mapped) > 0.0;
                        if !admitted {
                            continue;
                        }
                        push_candidate(
                            &mut pool,
                            mapped,
                            freq,
                            0.24,
                            MatchKind::SwitchChatter,
                            Some(0.44),
                        );
                    }
                }
            }
        }

        // 5c. 2-word missed-space & thumb-spacebar bottom-row clips (`ofthe`, `inbthe -> in the`)
        if config.enable_missed_space_split
            && !skip_heavy_dfa
            && core_lower.is_ascii()
            && (4..=14).contains(&char_len)
        {
            self.collect_space_splits(
                &core_lower,
                explicit_title_case,
                config,
                rules,
                &mut |c, f, b, k, cost| {
                    push_candidate(&mut pool, c, f, b, k, cost);
                },
            );
        }

        // 5d. Two-stage Damerau–Levenshtein FST search:
        // Stage 1: fast `d <= 1` (`< 15 µs`, catches 95% of unseen transpositions & adjacent slips like `woryr -> worry`).
        // Stage 2: `d <= 2` ONLY if Stage 1 produced no confident match!
        if char_len >= 3 && !skip_heavy_dfa {
            let run_stage = |dist: u8, pool: &mut HashMap<String, PooledEntry>| {
                let mut fuzzy_hits = Vec::new();
                self.lexicon
                    .search_fuzzy(&core_apos_norm, dist, &mut fuzzy_hits);
                for (w, meta) in fuzzy_hits {
                    if meta.is_offensive() || !self.lexicon.is_valid_meta(meta, config.dialect) {
                        continue;
                    }
                    let mapped = self.lexicon.map_dialect(&w, config.dialect);
                    let mapped_meta = if mapped == w {
                        Some(meta)
                    } else {
                        self.lexicon.lookup_word(mapped)
                    };
                    if mapped_meta.is_some_and(|m| {
                        m.is_offensive() || !self.lexicon.is_valid_meta(m, config.dialect)
                    }) {
                        continue;
                    }
                    if mapped_meta.is_some_and(|m| m.is_cased_only())
                        && !explicit_title_case
                        && !rules.is_recent_word(mapped)
                    {
                        continue;
                    }
                    let mut freq = mapped_meta
                        .map(|m| self.lexicon.effective_freq_meta(m, config.dialect))
                        .unwrap_or_else(|| {
                            self.lexicon.effective_freq_meta(meta, config.dialect)
                        });
                    if !explicit_title_case && self.lexicon.lookup_proper_noun(mapped).is_some() {
                        freq = freq.min(110);
                    }
                    let pool_min = if dist <= 1 {
                        RARE_POOL_MIN_FREQ_D1
                    } else {
                        RARE_POOL_MIN_FREQ_D2
                    };
                    let is_tech = mapped_meta.is_some_and(|m| m.is_tech());
                    let admitted = freq >= pool_min
                        || is_tech
                        || rules.is_recent_word(mapped)
                        || rules.is_personal_word(mapped)
                        || rules.trouble_word_boost(mapped) > 0.0;
                    if !admitted {
                        continue;
                    }
                    if char_len <= 4 {
                        let cost = weighted_keyboard_cost(&core_apos_norm, mapped);
                        let bg = prev_fst
                            .as_deref()
                            .map(|p| self.lexicon.bigram_score(p, mapped))
                            .unwrap_or(0.0);
                        if char_len == 3 && cost > 0.65 && bg < 0.82 {
                            continue;
                        }
                        if char_len == 4 && cost > 1.05 && bg < 0.85 {
                            continue;
                        }
                    }
                    push_candidate(pool, mapped, freq, 0.0, MatchKind::FuzzyLexicon, None);
                }
            };

            run_stage(1, &mut pool);

            let best_d1 = pool
                .values()
                .map(|e| e.cand.score)
                .fold(f32::NEG_INFINITY, f32::max);
            let allow_d2 = char_len >= 5 || prev_lower.is_some();
            if allow_d2 && (best_d1 < 0.25 || collect_all) {
                run_stage(2, &mut pool);
            }
        }

        // 5e. `POPCNT` Character-Multiset Smash Rescue for heavy scrambles (`hstiautoin -> situation`)
        let best_so_far = pool
            .values()
            .map(|e| e.cand.score)
            .fold(f32::NEG_INFINITY, f32::max);
        if char_len >= 7 && core_lower.is_ascii() && (best_so_far < 0.45 || collect_all) {
            let q_mask = ascii_letter_mask(&core_lower);
            let q_len = char_len as i16;
            let q_bytes = core_lower.as_bytes();
            for entry in self.lexicon.smash_entries() {
                if ((entry.len as i16) - q_len).abs() > 2 {
                    continue;
                }
                if (q_mask ^ entry.mask).count_ones() > 2 {
                    continue;
                }
                let eb = entry.word.as_bytes();
                if eb.is_empty() || q_bytes.is_empty() {
                    continue;
                }
                let start_ok = eb[0] == q_bytes[0]
                    || (q_bytes.len() > 1 && eb[0] == q_bytes[1])
                    || (eb.len() > 1 && eb[1] == q_bytes[0]);
                if !start_ok {
                    continue;
                }
                let overlap = multiset_overlap(&core_lower, &entry.word);
                if overlap < 0.80 {
                    continue;
                }
                let max_dl = if char_len >= 8 && overlap >= 0.88 {
                    4
                } else {
                    3
                };
                let dl = damerau_levenshtein_chars(&core_lower, &entry.word);
                // Restrict short (7–9 char) dl <= 2 candidates from SmashRescue so high-frequency
                // words (freq >= 105, e.g. inflected forms) do not gain a +0.26 cliff over stems.
                if dl > max_dl || (dl < 3 && char_len < 10) {
                    continue;
                }
                let mapped = self.lexicon.map_dialect(&entry.word, config.dialect);
                let mapped_meta = self.lexicon.lookup_word(mapped);
                if mapped_meta
                    .is_some_and(|m| m.is_offensive() || !self.lexicon.is_valid_meta(m, config.dialect))
                {
                    continue;
                }
                if mapped_meta.is_some_and(|m| m.is_cased_only())
                    && !explicit_title_case
                    && !rules.is_recent_word(mapped)
                {
                    continue;
                }
                let mut freq = mapped_meta
                    .map(|m| self.lexicon.effective_freq_meta(m, config.dialect))
                    .unwrap_or(entry.freq);
                if !explicit_title_case && self.lexicon.lookup_proper_noun(mapped).is_some() {
                    freq = freq.min(110);
                }
                let pool_min = if dl <= 1 {
                    RARE_POOL_MIN_FREQ_D1
                } else {
                    RARE_POOL_MIN_FREQ_D2
                };
                let is_tech = mapped_meta.is_some_and(|m| m.is_tech());
                let admitted = freq >= pool_min
                    || is_tech
                    || rules.is_recent_word(mapped)
                    || rules.is_personal_word(mapped)
                    || rules.trouble_word_boost(mapped) > 0.0;
                if !admitted {
                    continue;
                }
                // When >=88% of letters match in a long word (`hstiautoin -> situation`), or >=85%
                // on 12+ char words (`implementintion -> implementation`), cap effective scramble cost
                // so multiple local slips don't drown out an unmistakable character-bag match.
                let raw_cost = weighted_keyboard_cost(&core_lower, mapped);
                let high_overlap = overlap >= 0.88 || (char_len >= 12 && overlap >= 0.85);
                let damped_scramble_cost = if high_overlap {
                    raw_cost.min(1.15)
                } else {
                    raw_cost
                };
                let rescue_bonus = 0.30 * overlap;
                push_candidate(
                    &mut pool,
                    mapped,
                    freq,
                    rescue_bonus,
                    MatchKind::SmashRescue,
                    Some(damped_scramble_cost),
                );
            }
        }

        // 5f. Personal dictionary words (`personal_dict` and `[lang.<id>].personal_dict` in `rules.toml`)
        if char_len >= 3 {
            let personal_iter = rules
                .personal_words()
                .into_iter()
                .flatten()
                .chain(rules.lang_personal_words().into_iter().flatten());
            for pword in personal_iter {
                let plen = pword.chars().count();
                if plen < 3 || plen.abs_diff(char_len) > 2 {
                    continue;
                }
                let pword_apos: std::borrow::Cow<'_, str> = if pword.contains(['’', '‘']) {
                    std::borrow::Cow::Owned(pword.replace(['’', '‘'], "'"))
                } else {
                    std::borrow::Cow::Borrowed(pword)
                };
                let dl = damerau_levenshtein_chars(&core_apos_norm, pword_apos.as_ref());
                let overlap = if core_apos_norm.is_ascii() && pword_apos.is_ascii() {
                    multiset_overlap(&core_apos_norm, pword_apos.as_ref())
                } else {
                    0.0
                };
                let max_dl = if char_len >= 8 && overlap >= 0.85 {
                    3
                } else if char_len >= 5 {
                    2
                } else {
                    1
                };
                if dl > max_dl {
                    continue;
                }
                let cost = weighted_keyboard_cost(&core_apos_norm, pword_apos.as_ref());
                if char_len == 3 && cost > 0.65 {
                    continue;
                }
                if char_len == 4 && cost > 1.05 {
                    continue;
                }
                if cost > 1.45 {
                    continue;
                }
                push_candidate(
                    &mut pool,
                    pword,
                    rules.personal_word_freq(pword),
                    0.14,
                    MatchKind::PersonalDict,
                    Some(cost),
                );
            }

            // `trouble_words >= 3` smash promotion for rare long lexicon words (`antigravity` `f=54 -> 135`)
            if core_lower.is_ascii() {
                if let Some(trouble_map) = rules.trouble_words() {
                    for (tw, &cnt) in trouble_map {
                        if cnt < 3 || !tw.is_ascii() || rules.is_personal_word(tw) {
                            continue;
                        }
                        let tw_len = tw.chars().count();
                        if tw_len < 7 || tw_len.abs_diff(char_len) > 2 {
                            continue;
                        }
                        let Some(meta) = self.lexicon.lookup_word(tw) else {
                            continue;
                        };
                        if meta.is_offensive() || !self.lexicon.is_valid_meta(meta, config.dialect) {
                            continue;
                        }
                        if meta.is_cased_only()
                            && !explicit_title_case
                            && !rules.is_recent_word(tw)
                        {
                            continue;
                        }
                        let dl = damerau_levenshtein_chars(&core_lower, tw);
                        if dl > 3 {
                            continue;
                        }
                        let overlap = multiset_overlap(&core_lower, tw);
                        let min_overlap = if char_len >= 10 { 0.78 } else { 0.80 };
                        if overlap < min_overlap {
                            continue;
                        }
                        let raw_cost = weighted_keyboard_cost(&core_lower, tw);
                        if raw_cost > 1.75 {
                            continue;
                        }
                        let lex_freq = self.lexicon.effective_freq_meta(meta, config.dialect);
                        let boosted_freq = lex_freq.max(135);
                        let damped_cost = if overlap >= 0.85 {
                            raw_cost.min(1.15)
                        } else {
                            raw_cost
                        };
                        push_candidate(
                            &mut pool,
                            tw,
                            boosted_freq,
                            0.30 * overlap,
                            MatchKind::SmashRescue,
                            Some(damped_cost),
                        );
                    }
                }
            }
        }

        let (t_auto, min_margin) = Self::thresholds(config.aggressiveness);

        // Pass 1: Two-pass `min_raw_edit` + Motor-Excess Damping for bigram, trigram, and recency
        // so GBDT features `[11]`–`[13]` and `[20]` receive pre-damped context values cleanly.
        let viable_min = pool
            .values()
            .filter(|e| e.cand.score >= t_auto)
            .map(|e| e.raw_edit_cost)
            .fold(f32::INFINITY, f32::min);
        let min_raw_edit = if viable_min.is_finite() {
            viable_min
        } else {
            pool.values()
                .map(|e| e.raw_edit_cost)
                .fold(f32::INFINITY, f32::min)
        };
        if min_raw_edit.is_finite() {
            for entry in pool.values_mut() {
                let excess = entry.raw_edit_cost - min_raw_edit;
                let keep = if excess > 0.45 {
                    (1.0 - (excess - 0.45) * 1.5).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if keep < 1.0 {
                    entry.cand.bigram_boost = entry.raw_bg * keep;
                    entry.trigram_boost = entry.raw_tg * keep;
                    entry.bg_term *= keep;
                    entry.tg_term *= keep;
                    entry.recency_term *= keep;
                }
                entry.heuristic_base = entry.heuristic_no_ctx + entry.bg_term + entry.tg_term;
                entry.cand.score = entry.heuristic_base
                    + entry.recency_term
                    + entry.motor_term
                    + entry.trouble_term
                    + entry.cooldown_term;
            }
        }

        // Pre-feature Stem-Dominance sanitization for English inflections (`raw_edit >= stem + 0.45`):
        // prevents an inflated high-edit inflection from stealing `top1_heur` / `top1_ctx` in Pass 2
        // and dragging the motor-clean stem's `heuristic_gap_vs_second` (`feat[21]`) negative.
        if self.lexicon.header().lang == "en" {
            let pre_stem_floor = t_auto.min(0.14);
            let pre_stems: Vec<(String, f32, f32)> = pool
                .iter()
                .filter(|(k, e)| k.len() >= 3 && e.heuristic_base >= pre_stem_floor)
                .map(|(k, e)| (k.clone(), e.raw_edit_cost, e.heuristic_base))
                .collect();
            if !pre_stems.is_empty() {
                for (cand_key, entry) in pool.iter_mut() {
                    let mut cap: Option<f32> = None;
                    for (stem_key, stem_raw_edit, stem_heur) in &pre_stems {
                        if is_english_inflection_of(stem_key, cand_key)
                            && entry.raw_edit_cost >= *stem_raw_edit + 0.45
                        {
                            let c = *stem_heur - min_margin - 0.01;
                            cap = Some(cap.map_or(c, |prev| prev.min(c)));
                        }
                    }
                    if let Some(max_heur) = cap {
                        let old_rescue = std::mem::take(&mut entry.rescue_bonus);
                        entry.cand.bigram_boost = 0.0;
                        entry.trigram_boost = 0.0;
                        entry.bg_term = 0.0;
                        entry.tg_term = 0.0;
                        entry.recency_term = 0.0;
                        entry.stem_dominated = true;
                        entry.heuristic_base = (entry.heuristic_no_ctx - old_rescue).min(max_heur);
                        entry.cand.score = entry.heuristic_base
                            + entry.motor_term
                            + entry.trouble_term
                            + entry.cooldown_term;
                    }
                }
            }
        }

        // Pass 1.5: Step 5 Lazy Neural Context Scoring & Pre-Softmax Damping (`SKNC` v1).
        if !skip_heavy_dfa
            && !pool.is_empty()
            && (!ctx.recent_context.is_empty() || ctx.prev_word.is_some())
            && (capture_features.is_some()
                || self.active_reranker().is_some()
                || self.active_neural_model().is_some())
        {
            if let Some(neural_model) = self.active_neural_model() {
                let mut fallback_ctx = [""; 2];
                let effective_ctx: &[&str] = if !ctx.recent_context.is_empty() {
                    ctx.recent_context
                } else {
                    match (ctx.prev2_word, ctx.prev_word) {
                        (Some(p2), Some(p1)) => {
                            fallback_ctx[0] = p2;
                            fallback_ctx[1] = p1;
                            &fallback_ctx[..2]
                        }
                        (None, Some(p1)) => {
                            fallback_ctx[0] = p1;
                            &fallback_ctx[..1]
                        }
                        _ => &[],
                    }
                };
                if !effective_ctx.is_empty() {
                    let mut ranked_keys: Vec<(&str, f32, u8)> = pool
                        .iter()
                        .map(|(k, e)| (k.as_str(), e.heuristic_base, e.cand.freq))
                        .collect();
                    ranked_keys.sort_by(|a, b| {
                        b.1.partial_cmp(&a.1)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| b.2.cmp(&a.2))
                            .then_with(|| a.0.cmp(b.0))
                    });
                    let k_len = ranked_keys.len().min(MAX_SCORE_CANDIDATES);
                    if k_len > 0 {
                        let mut top_cands = [""; MAX_SCORE_CANDIDATES];
                        let mut top_keys = [""; MAX_SCORE_CANDIDATES];
                        for idx in 0..k_len {
                            let key = ranked_keys[idx].0;
                            top_keys[idx] = key;
                            top_cands[idx] = pool[key].cand_lower.as_str();
                        }
                        let neural_scores =
                            neural_model.score_candidates(effective_ctx, &top_cands[..k_len]);
                        let s_oov = if neural_scores.oov_score.is_finite() {
                            neural_scores.oov_score
                        } else {
                            0.0
                        };
                        let mut adv = [0.0f32; MAX_SCORE_CANDIDATES];
                        for idx in 0..k_len {
                            let entry = &pool[top_keys[idx]];
                            let excess = if min_raw_edit.is_finite() {
                                (entry.raw_edit_cost - min_raw_edit).max(0.0)
                            } else {
                                0.0
                            };
                            let keep = if entry.stem_dominated {
                                0.0
                            } else if excess > 0.45 {
                                (1.0 - (excess - 0.45) * 1.5).clamp(0.0, 1.0)
                            } else {
                                1.0
                            };
                            let s_cand = if neural_scores.scores[idx].is_finite() {
                                neural_scores.scores[idx]
                            } else {
                                0.0
                            };
                            let diff = s_cand - s_oov;
                            let damped = if diff > 0.0 { diff * keep } else { diff };
                            adv[idx] = if damped.is_finite() { damped } else { 0.0 };
                        }
                        const NEURAL_SOFTMAX_TEMP: f32 = 0.25;
                        let inv_tau = 1.0 / NEURAL_SOFTMAX_TEMP;
                        let max_a = adv[..k_len].iter().copied().fold(0.0f32, f32::max);
                        let mut sum_exp = ((0.0f32 - max_a) * inv_tau).exp();
                        for &ak in &adv[..k_len] {
                            let term = ((ak - max_a) * inv_tau).exp();
                            if term.is_finite() {
                                sum_exp += term;
                            }
                        }
                        let inv_sum = if sum_exp.is_finite() && sum_exp > 0.0 {
                            1.0 / sum_exp
                        } else {
                            0.0
                        };
                        let mut probs = [0.0f32; MAX_SCORE_CANDIDATES];
                        let mut margins = [0.0f32; MAX_SCORE_CANDIDATES];
                        for idx in 0..k_len {
                            let p = ((adv[idx] - max_a) * inv_tau).exp() * inv_sum;
                            probs[idx] = if p.is_finite() { p } else { 0.0 };
                            let m = if k_len > 1 {
                                let best_other = adv[..k_len]
                                    .iter()
                                    .enumerate()
                                    .filter(|&(j, _)| j != idx)
                                    .map(|(_, &v)| v)
                                    .fold(f32::NEG_INFINITY, f32::max);
                                adv[idx] - best_other
                            } else {
                                0.0
                            };
                            margins[idx] = if m.is_finite() { m } else { 0.0 };
                        }
                        let mut key_copies: [String; MAX_SCORE_CANDIDATES] = Default::default();
                        for idx in 0..k_len {
                            key_copies[idx] = top_keys[idx].to_string();
                        }
                        for idx in 0..k_len {
                            if let Some(entry) = pool.get_mut(&key_copies[idx]) {
                                entry.damped_neural_margin = margins[idx];
                                entry.damped_neural_prob = probs[idx];
                                entry.damped_neural_vs_oov = adv[idx];
                            }
                        }
                    }
                }
            }
        }

        // Pass 2: Extract 25 static + damped neural features & apply calibrated monotonic GBDT residual reranker
        // (skipped cleanly for non-EN packs without `TAG_GBDT_MODEL` or `--no-default-features`).
        let reranker = if capture_features.is_some() {
            None
        } else {
            self.active_reranker()
        };
        if !pool.is_empty() && (reranker.is_some() || capture_features.is_some()) {
            let pool_len = pool.len();
            let pool_size_inv = 1.0 / (pool_len.max(1) as f32);
            let mut top1_heur = f32::NEG_INFINITY;
            let mut top2_heur = f32::NEG_INFINITY;
            let mut top1_heur_key = String::new();
            let mut top1_ctx = f32::NEG_INFINITY;
            let mut top2_ctx = f32::NEG_INFINITY;
            let mut top1_ctx_key = String::new();

            for (k, entry) in &pool {
                let h = entry.heuristic_base;
                if h > top1_heur {
                    top2_heur = top1_heur;
                    top1_heur = h;
                    top1_heur_key = k.clone();
                } else if h > top2_heur {
                    top2_heur = h;
                }
                let ctx_sum = entry.bg_term + entry.tg_term;
                if ctx_sum > top1_ctx {
                    top2_ctx = top1_ctx;
                    top1_ctx = ctx_sum;
                    top1_ctx_key = k.clone();
                } else if ctx_sum > top2_ctx {
                    top2_ctx = ctx_sum;
                }
            }

            let core_first = core_lower.chars().next();
            let core_last = core_lower.chars().next_back();
            let char_len_norm = (char_len as f32 / 16.0).clamp(0.0, 1.0);
            let mut captured = capture_features;

            for (k, entry) in pool.iter_mut() {
                let cand_char_len = entry.cand_lower.chars().count();
                let len_diff = (char_len as i32 - cand_char_len as i32) as f32;
                let abs_len_diff = len_diff.abs();
                let overlap = if core_apos_norm.is_ascii() && entry.cand_lower.is_ascii() {
                    multiset_overlap(&core_apos_norm, &entry.cand_lower)
                } else {
                    0.0
                };
                let same_first = if entry.cand_lower.chars().next() == core_first {
                    1.0
                } else {
                    0.0
                };
                let same_last = if entry.cand_lower.chars().next_back() == core_last {
                    1.0
                } else {
                    0.0
                };
                let dl_dist =
                    damerau_levenshtein_chars(&core_apos_norm, &entry.cand_lower).min(4) as f32;
                let other_best_ctx = if pool_len <= 1 {
                    0.0
                } else if k == &top1_ctx_key {
                    top2_ctx
                } else {
                    top1_ctx
                };
                let other_best_heur = if pool_len <= 1 {
                    0.0
                } else if k == &top1_heur_key {
                    top2_heur
                } else {
                    top1_heur
                };
                let motor_excess = if min_raw_edit.is_finite() {
                    (entry.raw_edit_cost - min_raw_edit).max(0.0)
                } else {
                    0.0
                };

                let mut feat: FeatureVec = [0.0; NUM_FEATURES];
                feat[0] = entry.cand.freq as f32 / 255.0;
                feat[1] = entry.raw_edit_cost;
                feat[2] = entry.damped_edit_cost;
                feat[3] = length_damping;
                feat[4] = char_len_norm;
                feat[5] = len_diff;
                feat[6] = abs_len_diff;
                feat[7] = overlap;
                feat[8] = same_first;
                feat[9] = same_last;
                feat[10] = dl_dist;
                feat[11] = entry.cand.bigram_boost;
                feat[12] = entry.trigram_boost;
                feat[13] = (entry.bg_term + entry.tg_term) - other_best_ctx;
                feat[14] = if entry.cand.kind == MatchKind::KnownTypoDict {
                    1.0
                } else {
                    0.0
                };
                feat[15] = if entry.cand.kind == MatchKind::SwitchChatter {
                    1.0
                } else {
                    0.0
                };
                feat[16] = if entry.cand.kind == MatchKind::SmashRescue {
                    1.0
                } else {
                    0.0
                };
                feat[17] = if matches!(
                    entry.cand.kind,
                    MatchKind::MissedSpaceSplit | MatchKind::SpaceShift
                ) {
                    1.0
                } else {
                    0.0
                };
                feat[18] = if entry.is_anagram { 1.0 } else { 0.0 };
                feat[19] = pool_size_inv;
                feat[20] = motor_excess;
                feat[21] = entry.heuristic_base - other_best_heur;
                feat[22] = entry.damped_neural_margin;
                feat[23] = entry.damped_neural_prob;
                feat[24] = entry.damped_neural_vs_oov;

                if let Some(out) = captured.as_deref_mut() {
                    out.push((entry.cand_lower.clone(), feat));
                }
                if let Some(model) = reranker {
                    let raw_logit = model.predict(&feat);
                    let gbdt_logit = if raw_logit.is_finite() {
                        raw_logit
                    } else {
                        0.0
                    };
                    entry.cand.score = entry.heuristic_base
                        + 0.25 * gbdt_logit.clamp(-2.0, 2.0)
                        + entry.recency_term
                        + entry.motor_term
                        + entry.trouble_term
                        + entry.cooldown_term;
                }
            }
        }

        // Pass 3: Post-reranker English Relational Stem-Dominance Guard: do not let a high-edit inflection (-ed/-d/-s/-es/-ies/-ied/-ing)
        // outrank or tie-block its own motor-clean viable base stem via bigram/trigram/SmashRescue/recency/GBDT boosts.
        if self.lexicon.header().lang == "en" {
            let viable_stems: Vec<(String, f32, f32)> = pool
                .iter()
                .filter(|(k, e)| k.len() >= 3 && e.cand.score >= t_auto)
                .map(|(k, e)| (k.clone(), e.raw_edit_cost, e.cand.score))
                .collect();
            if !viable_stems.is_empty() {
                for (cand_key, entry) in pool.iter_mut() {
                    let mut cap: Option<f32> = None;
                    for (stem_key, stem_raw_edit, stem_score) in &viable_stems {
                        if is_english_inflection_of(stem_key, cand_key)
                            && entry.raw_edit_cost >= *stem_raw_edit + 0.45
                        {
                            let c = *stem_score - min_margin - 0.01;
                            cap = Some(cap.map_or(c, |prev| prev.min(c)));
                        }
                    }
                    if let Some(max_score) = cap {
                        entry.cand.score -= entry.bg_term
                            + entry.tg_term
                            + entry.rescue_bonus
                            + entry.recency_term;
                        entry.bg_term = 0.0;
                        entry.tg_term = 0.0;
                        entry.rescue_bonus = 0.0;
                        entry.recency_term = 0.0;
                        if entry.cand.score > max_score {
                            entry.cand.score = max_score;
                        }
                    }
                }
            }
        }

        struct RankedEntry {
            cand: Candidate,
            cand_lower: String,
            trigram_boost: f32,
            neural_margin: f32,
            neural_prob: f32,
            neural_vs_oov: f32,
        }
        let mut ranked_entries: Vec<RankedEntry> = pool
            .into_values()
            .map(|e| RankedEntry {
                cand: e.cand,
                cand_lower: e.cand_lower,
                trigram_boost: e.trigram_boost,
                neural_margin: e.damped_neural_margin,
                neural_prob: e.damped_neural_prob,
                neural_vs_oov: e.damped_neural_vs_oov,
            })
            .collect();
        ranked_entries.sort_by(|a, b| {
            b.cand
                .score
                .partial_cmp(&a.cand.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.cand.freq.cmp(&a.cand.freq))
        });

        let mut ambiguous_high_score_tie = false;
        if let Some(top_entry) = ranked_entries.first() {
            let top = &top_entry.cand;
            let second_score = ranked_entries.get(1).map(|e| e.cand.score).unwrap_or(0.0);
            let margin = top.score - second_score.max(0.0);
            // Curated `KnownTypoDict` single-target fixes only need positive score, whereas fuzzy guesses require margin
            let passes_margin = margin >= min_margin
                || (top.kind == MatchKind::KnownTypoDict && (top.score - second_score) >= 0.04);
            if top.score >= t_auto && passes_margin {
                let requires_rare_unlock = matches!(
                    top.kind,
                    MatchKind::FuzzyLexicon | MatchKind::SwitchChatter | MatchKind::SmashRescue
                );
                let is_unlocked = if requires_rare_unlock {
                    let top_lower = top_entry.cand_lower.as_str();
                    let top_is_tech = self
                        .lexicon
                        .lookup_word(top_lower)
                        .is_some_and(|m| m.is_tech());
                    let top_has_context = top.bigram_boost >= 0.35
                        || top_entry.trigram_boost >= 0.35
                        || (top_entry.neural_prob >= 0.55
                            && top_entry.neural_vs_oov >= 0.60
                            && top_entry.neural_margin >= 0.25);
                    top.freq >= RARE_FUZZY_MIN_FREQ
                        || top_is_tech
                        || rules.is_recent_word(top_lower)
                        || rules.is_personal_word(top_lower)
                        || rules.trouble_word_boost(top_lower) > 0.0
                        || (top_has_context && margin >= RARE_CTX_MARGIN_T)
                } else {
                    true
                };
                if is_unlocked {
                    let outcome = EvalOutcome::Autocorrect {
                        replacement: top.replacement.clone(),
                        kind: top.kind,
                        score: top.score,
                        margin,
                    };
                    if !collect_all {
                        ranked_entries.truncate(5);
                    }
                    let ranked = ranked_entries.into_iter().map(|e| e.cand).collect();
                    return (outcome, ranked);
                }
                if !collect_all {
                    ranked_entries.truncate(5);
                }
                let ranked = ranked_entries.into_iter().map(|e| e.cand).collect();
                return (
                    EvalOutcome::Unchanged {
                        reason: MatchKind::Bypass,
                        do_not_learn: false,
                    },
                    ranked,
                );
            }
            if top.score >= t_auto && !passes_margin {
                ambiguous_high_score_tie = true;
            }
        }

        if !collect_all {
            ranked_entries.truncate(5);
        }
        let ranked = ranked_entries.into_iter().map(|e| e.cand).collect();
        (
            EvalOutcome::Unchanged {
                reason: MatchKind::Bypass,
                do_not_learn: ambiguous_high_score_tie,
            },
            ranked,
        )
    }

    fn collect_space_splits(
        &self,
        core_lower: &str,
        explicit_title_case: bool,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
        push_candidate: &mut impl FnMut(&str, u8, f32, MatchKind, Option<f32>),
    ) {
        let lang_rules = self.lexicon.rules();
        let is_func = |w: &str| lang_rules.function_words.iter().any(|fw| fw == w);
        let is_valid_w1_single = |w: &str| is_func(w) || (w == "i" && lang_rules.capitalize_standalone_i);
        let is_valid_w2_single = |w: &str| is_func(w);
        let n = core_lower.len();
        let habit_boost = rules.space_habit_boost(SpaceHabitKind::MissedSpace);
        // 1. Direct missed space: `w1 + w2` (`ofthe -> of the`, `inthe -> in the`, `herson -> her son`)
        for split in 1..n {
            if !core_lower.is_char_boundary(split) {
                continue;
            }
            let w1 = &core_lower[..split];
            let w2 = &core_lower[split..];
            if w1.chars().count() < 2 && !is_valid_w1_single(w1) {
                continue;
            }
            if w2.chars().count() < 2 && !is_valid_w2_single(w2) {
                continue;
            }
            let mut w1_contraction: Option<&str> = None;
            let m1 = match self.lexicon.lookup_word(w1) {
                Some(m) => m,
                None if config.enable_contractions => {
                    let Some(r) = lang_rules
                        .replacements
                        .iter()
                        .find(|r| r.kind == ReplacementKind::Contraction && r.typed == w1)
                    else {
                        continue;
                    };
                    w1_contraction = Some(r.fix.as_str());
                    let w1_lookup = r.fix.to_lowercase();
                    let Some(m) = self.lexicon.lookup_word(&w1_lookup) else {
                        continue;
                    };
                    m
                }
                None => continue,
            };
            let Some(m2) = self.lexicon.lookup_word(w2) else {
                continue;
            };
            if !self.lexicon.is_valid_meta(m1, config.dialect)
                || !self.lexicon.is_valid_meta(m2, config.dialect)
                || m1.is_offensive()
                || m2.is_offensive()
                || (m1.is_cased_only()
                    && w1_contraction.is_none()
                    && !(w1 == "i"
                        && config.auto_capitalize_i
                        && lang_rules.capitalize_standalone_i)
                    && !explicit_title_case
                    && !rules.is_recent_word(w1))
                || (m2.is_cased_only() && !rules.is_recent_word(w2))
            {
                continue;
            }
            let bg = self.lexicon.bigram_score_ids(m1.word_id, m2.word_id);
            let f1 = self.lexicon.effective_freq_meta(m1, config.dialect);
            let f2 = self.lexicon.effective_freq_meta(m2, config.dialect);
            let min_f = f1.min(f2);
            let w1_fmt: std::borrow::Cow<'_, str> = if let Some(fix) = w1_contraction {
                std::borrow::Cow::Owned(project_case(fix, false))
            } else if w1 == "i" && config.auto_capitalize_i && lang_rules.capitalize_standalone_i {
                std::borrow::Cow::Borrowed("I")
            } else {
                std::borrow::Cow::Borrowed(w1)
            };
            let joined = format!("{w1_fmt} {w2}");

            if !is_func(w1) && !is_func(w2) {
                let allow_non_func = w1.chars().count() >= 3
                    && w2.chars().count() >= 3
                    && !m1.is_tech()
                    && !m2.is_tech()
                    && if w1_contraction.is_some() {
                        f1 >= 145 && f2 >= 130 && bg >= 0.65
                    } else {
                        f1 >= 145 && f2 >= 145 && bg >= 0.45
                    };
                if allow_non_func {
                    push_candidate(
                        &joined,
                        min_f,
                        0.25 * bg,
                        MatchKind::MissedSpaceSplit,
                        Some(0.55),
                    );
                }
                continue;
            }

            if bg >= 0.72 {
                push_candidate(
                    &joined,
                    min_f,
                    0.25 * bg,
                    MatchKind::MissedSpaceSplit,
                    Some(0.55),
                );
            } else if !m1.is_offensive() && !m2.is_offensive() && !m2.is_tech() {
                let tier2a_thresh = (0.35 - habit_boost).clamp(0.22, 0.45);
                if bg >= tier2a_thresh && min_f >= 145 {
                    push_candidate(
                        &joined,
                        min_f,
                        0.18 * bg + habit_boost.max(0.0),
                        MatchKind::MissedSpaceSplit,
                        Some((0.62 - habit_boost * 0.5).clamp(0.55, 0.72)),
                    );
                } else if is_func(w1)
                    && w1.len() >= 2
                    && w2.len() >= 3
                    && f1 >= 150
                    && f2 >= 125
                    && !m1.is_tech()
                    && (bg >= 0.12
                        || (habit_boost > 0.0 && self.lexicon.has_bigrams())
                        || matches!(
                            w1,
                            "the"
                                | "her"
                                | "his"
                                | "our"
                                | "your"
                                | "their"
                                | "my"
                                | "can"
                                | "will"
                                | "would"
                                | "not"
                                | "this"
                                | "that"
                                | "to"
                                | "for"
                                | "from"
                                | "with"
                                | "have"
                                | "has"
                                | "had"
                                | "are"
                                | "was"
                                | "were"
                        ))
                {
                    push_candidate(
                        &joined,
                        min_f,
                        0.14 * bg + habit_boost.max(0.0),
                        MatchKind::MissedSpaceSplit,
                        Some((0.58 - habit_boost * 0.5).clamp(0.48, 0.66)),
                    );
                }
            }
        }

        // 2. Thumb-spacebar bottom-row clip: `w1 + [b|n|v|m|c] + w2` (`inbthe -> in the`, `andnthe -> and the`)
        let bytes = core_lower.as_bytes();
        for mid in 1..n.saturating_sub(1) {
            if !matches!(bytes[mid], b'b' | b'n' | b'v' | b'm' | b'c') {
                continue;
            }
            let w1 = &core_lower[..mid];
            let w2 = &core_lower[mid + 1..];
            if !is_func(w1) || !is_func(w2) {
                continue;
            }
            let (Some(m1), Some(m2)) = (self.lexicon.lookup_word(w1), self.lexicon.lookup_word(w2))
            else {
                continue;
            };
            if !self.lexicon.is_valid_meta(m1, config.dialect)
                || !self.lexicon.is_valid_meta(m2, config.dialect)
                || m1.is_offensive()
                || m2.is_offensive()
                || (m1.is_cased_only()
                    && !(w1 == "i"
                        && config.auto_capitalize_i
                        && lang_rules.capitalize_standalone_i)
                    && !explicit_title_case
                    && !rules.is_recent_word(w1))
                || (m2.is_cased_only() && !rules.is_recent_word(w2))
            {
                continue;
            }
            let bg = self.lexicon.bigram_score_ids(m1.word_id, m2.word_id);
            if bg < 0.75 {
                continue;
            }
            let min_f = self
                .lexicon
                .effective_freq_meta(m1, config.dialect)
                .min(self.lexicon.effective_freq_meta(m2, config.dialect));
            let w1_fmt = if w1 == "i"
                && config.auto_capitalize_i
                && lang_rules.capitalize_standalone_i
            {
                "I"
            } else {
                w1
            };
            let joined = format!("{w1_fmt} {w2}");
            push_candidate(
                &joined,
                min_f,
                0.28 * bg,
                MatchKind::MissedSpaceSplit,
                Some(0.52),
            );
        }
    }

    /// Evaluates whether `(prev_on_screen, curr)` is a ±1-char space-position slip (`addi n -> add in`,
    /// `theo ther -> the other`, `fo rme -> for me`, `cany ou -> can you`) or extra-space split (`th e -> the`).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_space_shift(
        &self,
        prev_on_screen: &str,
        prev_raw: Option<&str>,
        curr: &str,
        prev_prev: Option<&str>,
        prev_at_sentence_start: bool,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Option<SpaceShiftCandidate> {
        if !config.enable_missed_space_split {
            return None;
        }
        if prev_on_screen.is_empty()
            || curr.is_empty()
            || !curr.chars().all(|c| c.is_ascii_lowercase())
        {
            return None;
        }
        let mut prev_chars = prev_on_screen.chars();
        let first_prev = prev_chars.next()?;
        if !first_prev.is_ascii_alphabetic() || !prev_chars.all(|c| c.is_ascii_lowercase()) {
            return None;
        }
        let total_len = prev_on_screen.len() + curr.len();
        if !(3..=20).contains(&total_len) {
            return None;
        }

        let prev_lower = prev_on_screen.to_lowercase();
        let curr_lower = curr.to_lowercase();
        let lang_rules = self.lexicon.rules();
        let is_valid_single = |w: &str| {
            lang_rules.function_words.iter().any(|fw| fw == w)
                || (w == "i" && lang_rules.capitalize_standalone_i)
        };

        let is_valid_prose = |w: &str| -> bool {
            if w.chars().count() == 1 {
                is_valid_single(w)
            } else {
                self.lexicon.contains_valid(w, config.dialect) || rules.is_personal_word(w)
            }
        };

        let prev_valid = is_valid_prose(&prev_lower);
        let curr_valid = is_valid_prose(&curr_lower);
        if prev_valid && curr_valid {
            return None;
        }
        if rules.is_undo_shielded(&prev_lower) || rules.is_undo_shielded(&curr_lower) {
            return None;
        }

        let prev_on_screen_freq = if prev_lower.chars().count() == 1 && is_valid_single(&prev_lower) {
            255
        } else {
            self.lexicon
                .lookup_word(&prev_lower)
                .filter(|m| self.lexicon.is_valid_meta(*m, config.dialect))
                .map(|m| self.lexicon.effective_freq_meta(m, config.dialect))
                .unwrap_or(0)
        };

        let prev_prev_lower = prev_prev.map(str::to_lowercase);
        let typed_pair = format!("{prev_lower} {curr_lower}");
        let prev_was_title = first_prev.is_ascii_uppercase();
        let cap_first =
            prev_was_title || (prev_at_sentence_start && config.auto_capitalize_sentence);

        let mut sources: Vec<(String, String, bool)> =
            vec![(prev_lower.clone(), curr_lower.clone(), false)];
        if let Some(raw) = prev_raw {
            if raw.is_ascii() && raw.chars().all(|c| c.is_ascii_alphabetic()) {
                let raw_lower = raw.to_lowercase();
                if raw_lower != prev_lower {
                    sources.push((raw_lower, curr_lower.clone(), true));
                }
            }
        }

        let pair_thresh = match config.aggressiveness {
            Aggressiveness::Conservative => 0.78,
            Aggressiveness::Balanced => 0.62,
            Aggressiveness::Aggressive => 0.50,
        };
        let merge_thresh = match config.aggressiveness {
            Aggressiveness::Conservative => 0.80,
            Aggressiveness::Balanced => 0.65,
            Aggressiveness::Aggressive => 0.55,
        };

        let mut best: Option<SpaceShiftCandidate> = None;

        for (p, c, used_prev_raw) in sources {
            let eff_prev_valid = if used_prev_raw {
                is_valid_prose(&p)
            } else {
                prev_valid
            };

            let mut two_word_moves: Vec<(SpaceHabitKind, String, String)> = Vec::new();
            if p.len() >= 2 {
                let w1 = &p[..p.len() - 1];
                let w2 = format!("{}{}", &p[p.len() - 1..], c);
                two_word_moves.push((SpaceHabitKind::LateSpace, w1.to_string(), w2));
            }
            if c.len() >= 2 {
                let w1 = format!("{}{}", p, &c[..1]);
                let w2 = &c[1..];
                two_word_moves.push((SpaceHabitKind::EarlySpace, w1, w2.to_string()));
            }

            for (habit, w1, w2) in two_word_moves {
                if (w1.chars().count() < 2 && !is_valid_single(&w1))
                    || (w2.chars().count() < 2
                        && !lang_rules.function_words.iter().any(|fw| fw == &w2))
                {
                    continue;
                }
                let (Some(m1), Some(m2)) =
                    (self.lexicon.lookup_word(&w1), self.lexicon.lookup_word(&w2))
                else {
                    continue;
                };
                if m1.is_offensive()
                    || m2.is_offensive()
                    || !self.lexicon.is_valid_meta(m1, config.dialect)
                    || !self.lexicon.is_valid_meta(m2, config.dialect)
                    || (m1.is_cased_only() && !prev_was_title && !rules.is_recent_word(&w1))
                    || (m2.is_cased_only() && !rules.is_recent_word(&w2))
                {
                    continue;
                }
                let cand_lower = format!("{w1} {w2}");
                if rules.is_pair_blocked(&typed_pair, &cand_lower) {
                    continue;
                }
                let f1 = self.lexicon.effective_freq_meta(m1, config.dialect);
                let f2 = self.lexicon.effective_freq_meta(m2, config.dialect);
                let min_f = f1.min(f2);
                let avg_f = (f1 as f32 + f2 as f32) * 0.5;
                let has_invalid_orphan = (!curr_valid && c.len() == 1) || (!eff_prev_valid && p.len() == 1);
                let weak_prev_and_orphan =
                    !curr_valid && c.len() == 1 && eff_prev_valid && prev_on_screen_freq < 110;
                if min_f < if weak_prev_and_orphan { 120 } else { 135 }
                    && !(!eff_prev_valid && !curr_valid && min_f >= 110)
                {
                    continue;
                }
                let bg_12 = self.lexicon.bigram_score_ids(m1.word_id, m2.word_id);
                if !eff_prev_valid && !curr_valid {
                    if avg_f < 145.0 && bg_12 < 0.25 {
                        continue;
                    }
                } else if bg_12 < 0.30
                    && avg_f < 195.0
                    && !used_prev_raw
                    && !(weak_prev_and_orphan && avg_f >= 170.0)
                {
                    continue;
                }

                let bg_01 = prev_prev_lower
                    .as_deref()
                    .map(|pp| self.lexicon.bigram_score(pp, &w1))
                    .unwrap_or(0.0);
                let habit_boost = rules.space_habit_boost(habit);
                let orphan_boost = if has_invalid_orphan { 0.12 } else { 0.0 };
                let penalty = if eff_prev_valid || curr_valid {
                    0.12
                } else {
                    0.0
                };
                let score = 0.85 * (avg_f / 255.0)
                    + 0.55 * bg_12
                    + 0.25 * bg_01
                    + orphan_boost
                    + habit_boost
                    - penalty;
                if score < pair_thresh {
                    continue;
                }

                let w1_fmt =
                    if w1 == "i" && config.auto_capitalize_i && lang_rules.capitalize_standalone_i {
                        "I".to_string()
                    } else {
                        project_case(&w1, cap_first)
                    };
                let replacement = format!("{w1_fmt} {w2}");
                if best.as_ref().is_none_or(|b| score > b.score) {
                    best = Some(SpaceShiftCandidate {
                        replacement,
                        habit,
                        score,
                        used_prev_raw,
                        bg_12,
                        avg_freq: avg_f,
                        prev_on_screen_valid: prev_valid,
                        prev_on_screen_freq,
                    });
                }
            }

            // Extra-space merge (`th e -> the`, `ha ve -> have`)
            if prev_on_screen != "I" {
                let merged = format!("{p}{c}");
                if merged.len() >= 3 && !rules.is_pair_blocked(&typed_pair, &merged) {
                    if let Some(meta) = self.lexicon.lookup_word(&merged) {
                        if !meta.is_offensive()
                            && !meta.is_tech()
                            && self.lexicon.is_valid_meta(meta, config.dialect)
                            && !(meta.is_cased_only()
                                && !prev_was_title
                                && !rules.is_recent_word(&merged))
                        {
                            let f = self.lexicon.effective_freq_meta(meta, config.dialect);
                            let one_char_side = p.len() == 1 || c.len() == 1;
                            let min_merge_f = if one_char_side { 150 } else { 170 };
                            if f >= min_merge_f {
                                let bg_01 = prev_prev_lower
                                    .as_deref()
                                    .map(|pp| self.lexicon.bigram_score(pp, &merged))
                                    .unwrap_or(0.0);
                                let habit_boost =
                                    rules.space_habit_boost(SpaceHabitKind::ExtraSpace);
                                let penalty = if (eff_prev_valid && prev_on_screen_freq >= 150)
                                    || curr_valid
                                {
                                    0.18
                                } else if eff_prev_valid {
                                    0.06
                                } else {
                                    0.0
                                };
                                let score =
                                    1.05 * (f as f32 / 255.0) + 0.30 * bg_01 + habit_boost - penalty;
                                if score >= merge_thresh
                                    && best.as_ref().is_none_or(|b| score > b.score)
                                {
                                    let replacement = if config.fix_proper_nouns
                                        && !meta.is_ambiguous_proper()
                                    {
                                        if let Some(proper) =
                                            self.lexicon.lookup_proper_noun(&merged)
                                        {
                                            if rules.is_pinned(&merged)
                                                || !rules.is_pair_blocked(
                                                    &merged,
                                                    &proper.to_lowercase(),
                                                )
                                            {
                                                proper.to_string()
                                            } else {
                                                project_case(&merged, cap_first)
                                            }
                                        } else {
                                            project_case(&merged, cap_first)
                                        }
                                    } else {
                                        project_case(&merged, cap_first)
                                    };
                                    best = Some(SpaceShiftCandidate {
                                        replacement,
                                        habit: SpaceHabitKind::ExtraSpace,
                                        score,
                                        used_prev_raw,
                                        bg_12: 0.0,
                                        avg_freq: f as f32,
                                        prev_on_screen_valid: prev_valid,
                                        prev_on_screen_freq,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        best
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpaceShiftCandidate {
    pub replacement: String,
    pub habit: SpaceHabitKind,
    pub score: f32,
    pub used_prev_raw: bool,
    pub bg_12: f32,
    pub avg_freq: f32,
    pub prev_on_screen_valid: bool,
    pub prev_on_screen_freq: u8,
}

impl LanguageScorer for LatinScorer {
    fn evaluate(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> EvalOutcome {
        self.eval_internal(token, ctx, config, rules, false).0
    }

    fn explain(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Explanation {
        let (outcome, top_candidates) = self.eval_internal(token, ctx, config, rules, true);
        Explanation {
            input: token.to_string(),
            prev_word: ctx.prev_word.map(str::to_string),
            boundary_punct: ctx.boundary_punct,
            outcome,
            top_candidates,
        }
    }
}

/// Generates switch-chatter / key-bounce deduplicated variants (`wword -> word`, `thhe -> the`, `reallly -> really`).
fn generate_chatter_collapses(lower: &str) -> Vec<String> {
    let chars: Vec<char> = lower.chars().collect();
    let n = chars.len();
    let mut out = Vec::new();
    if n < 3 {
        return out;
    }

    // 1. Collapse word-initial double consonant (`wword -> word`, `nnext -> next`, `tthe -> the`)
    if chars[0] == chars[1] && !matches!(chars[0], 'a' | 'e' | 'i' | 'o' | 'u') {
        out.push(chars[1..].iter().collect());
    }

    // 2. Collapse any `>= 3` run down to 2 chars (`reallly -> really`) and 1 char (`thhhe -> the`)
    let mut collapsed_to_2 = String::with_capacity(n);
    let mut collapsed_to_1 = String::with_capacity(n);
    let mut had_triple = false;
    let mut i = 0;
    while i < n {
        let ch = chars[i];
        let mut run = 1;
        while i + run < n && chars[i + run] == ch {
            run += 1;
        }
        if run >= 3 {
            had_triple = true;
            collapsed_to_2.push(ch);
            collapsed_to_2.push(ch);
            collapsed_to_1.push(ch);
        } else {
            for _ in 0..run {
                collapsed_to_2.push(ch);
                collapsed_to_1.push(ch);
            }
        }
        i += run;
    }
    if had_triple {
        out.push(collapsed_to_2);
        out.push(collapsed_to_1);
    }

    // 3. Collapse each single adjacent double-char run one at a time (`thhe -> the`, `ttoally` no, `prooblem -> problem`)
    for idx in 0..(n - 1) {
        if chars[idx] == chars[idx + 1] {
            let mut s = String::with_capacity(n - 1);
            for (k, &c) in chars.iter().enumerate() {
                if k != idx {
                    s.push(c);
                }
            }
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }

    out
}

/// Returns `true` when `cand` is a regular English inflection (`-s`, `-es`, `-ies`, `-d`, `-ed`,
/// `-ied`, `-ing`, or doubled final consonant + `-ed`/`-ing`) of ASCII base `stem` (`len >= 3`).
pub(crate) fn is_english_inflection_of(stem: &str, cand: &str) -> bool {
    if stem.len() < 3 || cand.len() <= stem.len() || !stem.is_ascii() || !cand.is_ascii() {
        return false;
    }
    if let Some(suf) = cand.strip_prefix(stem) {
        if matches!(suf, "s" | "es" | "ed" | "ing") || (suf == "d" && stem.ends_with('e')) {
            return true;
        }
        let last = stem.as_bytes()[stem.len() - 1];
        if last.is_ascii_alphabetic()
            && !matches!(last, b'a' | b'e' | b'i' | b'o' | b'u' | b'w' | b'x' | b'y')
        {
            let sb = suf.as_bytes();
            if sb.first() == Some(&last) && (&sb[1..] == b"ed" || &sb[1..] == b"ing") {
                return true;
            }
        }
    }
    if let Some(root) = stem.strip_suffix('y') {
        if let Some(suf) = cand.strip_prefix(root) {
            if matches!(suf, "ies" | "ied") {
                return true;
            }
        }
    }
    if stem.ends_with('e') && !stem.ends_with("ee") {
        let root = &stem[..stem.len() - 1];
        if cand.strip_prefix(root) == Some("ing") {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use fst::MapBuilder;

    use super::*;
    use crate::lexicon::{
        serialize_skdict_v3, CliticRules, LanguageRules, PackHeader, PackTier, SkdictV3Payload,
        WordMeta, FLAG_AMBIGUOUS_PROPER,
    };

    fn synthetic_lexicon(
        lang: &str,
        words: &[(&str, WordMeta)],
        proper_nouns: &[(&str, &str)],
        shorthand: &[(&str, &str)],
        rules: LanguageRules,
    ) -> PackLexicon {
        let mut sorted_words = words.to_vec();
        sorted_words.sort_by(|a, b| a.0.cmp(b.0));
        let mut wb = MapBuilder::memory();
        for (w, meta) in sorted_words {
            wb.insert(w.as_bytes(), meta.pack()).unwrap();
        }
        let mut sorted_proper: Vec<(String, String)> = proper_nouns
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        sorted_proper.sort_by(|a, b| a.0.cmp(&b.0));

        let mut sorted_short: Vec<(String, String)> = shorthand
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        sorted_short.sort_by(|a, b| a.0.cmp(&b.0));

        let header = PackHeader {
            lang: lang.to_string(),
            pack_version: [0, 3, 0],
            tier: PackTier::Data,
            variants: vec![format!("{lang}_{}", lang.to_uppercase())],
            freq_slots: vec![0x01],
            default_variant_idx: 0,
            feature_flags: 0,
        };

        let bytes = serialize_skdict_v3(&SkdictV3Payload {
            header: &header,
            words_fst: &wb.into_inner().unwrap(),
            proper_nouns: &sorted_proper,
            shorthand: &sorted_short,
            rules: Some(&rules),
            ..Default::default()
        });
        PackLexicon::from_owned_bytes(bytes).expect("valid synthetic v3 pack")
    }

    #[test]
    fn custom_shorthand_section_works_without_binary_consts() {
        let lex = synthetic_lexicon(
            "es",
            &[(
                "porque",
                WordMeta {
                    freq0: 210,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            )],
            &[],
            &[("xq", "porque")],
            LanguageRules::default(),
        );
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig::default();
        let ctx = EvalContext::default();

        let out = scorer.evaluate("xq", &ctx, &cfg, &EmptyUserRules);
        assert_eq!(
            out,
            EvalOutcome::Autocorrect {
                replacement: "porque".to_string(),
                kind: MatchKind::ShorthandExpansion,
                score: 4.4,
                margin: 4.4,
            }
        );

        // English binary shorthand ("pls") does NOT trigger on a synthetic Spanish pack.
        let out_pls = scorer.evaluate("pls", &ctx, &cfg, &EmptyUserRules);
        assert!(matches!(out_pls, EvalOutcome::Unchanged { .. }));
    }

    #[test]
    fn ambiguous_proper_flag_suppresses_step_4b_capitalization() {
        let lex = synthetic_lexicon(
            "en",
            &[
                (
                    "latin",
                    WordMeta {
                        freq0: 190,
                        freq1: 190,
                        variant_mask: 0x01,
                        flags: FLAG_AMBIGUOUS_PROPER,
                        word_id: 1,
                    },
                ),
                (
                    "monday",
                    WordMeta {
                        freq0: 210,
                        freq1: 210,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 2,
                    },
                ),
            ],
            &[("latin", "Latin"), ("monday", "Monday")],
            &[],
            LanguageRules::default(),
        );
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig::default();
        let ctx = EvalContext::default();

        assert_eq!(
            scorer.evaluate("latin", &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            }
        );
        assert_eq!(
            scorer.evaluate("monday", &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Autocorrect {
                replacement: "Monday".to_string(),
                kind: MatchKind::ProperNoun,
                score: 4.5,
                margin: 4.5,
            }
        );
    }

    #[test]
    fn clitic_prefixes_elision_shields_valid_stems_and_rejects_one_char_stems() {
        let lex = synthetic_lexicon(
            "fr",
            &[
                (
                    "a",
                    WordMeta {
                        freq0: 240,
                        freq1: 0,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 1,
                    },
                ),
                (
                    "accord",
                    WordMeta {
                        freq0: 210,
                        freq1: 0,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 2,
                    },
                ),
                (
                    "homme",
                    WordMeta {
                        freq0: 220,
                        freq1: 0,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 3,
                    },
                ),
                (
                    "il",
                    WordMeta {
                        freq0: 245,
                        freq1: 0,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 4,
                    },
                ),
            ],
            &[],
            &[],
            LanguageRules {
                clitics: CliticRules {
                    suffixes: Vec::new(),
                    prefixes: vec!["l".to_string(), "d".to_string(), "qu".to_string()],
                },
                ..LanguageRules::default()
            },
        );
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig::default();
        let ctx = EvalContext::default();

        for valid_elided in ["l'homme", "qu'il", "d’accord", "L'homme"] {
            assert_eq!(
                scorer.evaluate(valid_elided, &ctx, &cfg, &EmptyUserRules),
                EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    do_not_learn: true,
                },
                "expected ValidWord shield for {valid_elided}"
            );
        }

        // 1-char stem "a" must NOT pass the elision ValidWord shield (min 2 chars).
        assert_ne!(
            scorer.evaluate("l'a", &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            }
        );
    }

    #[test]
    fn capitalize_standalone_i_false_leaves_lowercase_i_untouched() {
        let lex = synthetic_lexicon(
            "es",
            &[(
                "y",
                WordMeta {
                    freq0: 250,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            )],
            &[],
            &[],
            LanguageRules {
                capitalize_standalone_i: false,
                ..LanguageRules::default()
            },
        );
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig {
            auto_capitalize_i: true,
            ..ScorerConfig::default()
        };
        let ctx = EvalContext::default();

        assert!(matches!(
            scorer.evaluate("i", &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged { .. }
        ));
    }

    #[test]
    fn english_inflection_helper_recognizes_regular_forms_and_rejects_unrelated_words() {
        for (stem, cand) in [
            ("disable", "disabled"),
            ("disable", "disables"),
            ("disable", "disabling"),
            ("observe", "observed"),
            ("compile", "compiled"),
            ("compile", "compiling"),
            ("require", "required"),
            ("require", "requires"),
            ("plan", "planned"),
            ("plan", "planning"),
            ("stop", "stopped"),
            ("apply", "applied"),
            ("apply", "applies"),
            ("process", "processes"),
            ("process", "processed"),
            ("process", "processing"),
            ("implementation", "implementations"),
        ] {
            assert!(
                is_english_inflection_of(stem, cand),
                "expected {cand:?} to be recognized as inflection of {stem:?}"
            );
        }

        for (stem, cand) in [
            ("go", "goes"),
            ("plan", "planner"),
            ("plane", "planned"),
            ("tree", "trings"),
            ("speed", "spede"),
            ("disable", "disable"),
        ] {
            assert!(
                !is_english_inflection_of(stem, cand),
                "did not expect {cand:?} to be recognized as inflection of {stem:?}"
            );
        }
    }

    #[test]
    fn space_shift_shields_spanish_one_char_function_words() {
        let meta = |freq: u8, id: u16| WordMeta {
            freq0: freq,
            freq1: 0,
            variant_mask: 0x01,
            flags: 0,
            word_id: id,
        };
        let lex = synthetic_lexicon(
            "es",
            &[
                ("y", meta(250, 1)),
                ("o", meta(240, 2)),
                ("ahora", meta(220, 3)),
                ("ya", meta(230, 4)),
                ("hora", meta(220, 5)),
                ("di", meta(210, 6)),
                ("dio", meta(220, 7)),
            ],
            &[],
            &[],
            LanguageRules {
                capitalize_standalone_i: false,
                function_words: vec!["a".into(), "e".into(), "o".into(), "u".into(), "y".into()],
                ..LanguageRules::default()
            },
        );
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig::default();

        assert!(
            scorer
                .evaluate_space_shift("y", None, "ahora", None, false, &cfg, &EmptyUserRules)
                .is_none(),
            "Spanish `y ahora` must not be merged/shifted into `ya hora`"
        );
        assert!(
            scorer
                .evaluate_space_shift("di", None, "o", None, false, &cfg, &EmptyUserRules)
                .is_none(),
            "Spanish `di o` must not be merged into `dio`"
        );
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn space_shift_preserves_english_addi_n_and_th_e() {
        let lex = PackLexicon::from_bundled().unwrap();
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig::default();

        let shift1 = scorer
            .evaluate_space_shift("addi", None, "n", None, false, &cfg, &EmptyUserRules)
            .expect("addi n should shift to add in");
        assert_eq!(shift1.replacement, "add in");

        let shift2 = scorer
            .evaluate_space_shift("th", None, "e", None, false, &cfg, &EmptyUserRules)
            .expect("th e should merge to the");
        assert_eq!(shift2.replacement, "the");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn non_function_high_bigram_splits_and_closed_compounds() {
        let lex = PackLexicon::from_bundled().unwrap();
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig::default();
        let ctx = EvalContext::default();

        for (typed, expected) in [
            ("rightaway", "right away"),
            ("dontthink", "don't think"),
            ("allgood", "all good"),
        ] {
            match scorer.evaluate(typed, &ctx, &cfg, &EmptyUserRules) {
                EvalOutcome::Autocorrect {
                    replacement,
                    kind: MatchKind::MissedSpaceSplit,
                    ..
                } => assert_eq!(replacement, expected),
                other => panic!("expected MissedSpaceSplit({expected:?}) for {typed:?}, got {other:?}"),
            }
        }

        for closed in [
            "something",
            "everyone",
            "keyboard",
            "someone",
            "afternoon",
            "inside",
        ] {
            assert!(
                matches!(
                    scorer.evaluate(closed, &ctx, &cfg, &EmptyUserRules),
                    EvalOutcome::Unchanged {
                        reason: MatchKind::ValidWord,
                        ..
                    }
                ),
                "closed compound {closed:?} must stay unchanged"
            );
        }

        for oov_compound in ["fastfood", "smartkey", "notebook", "github", "website"] {
            let out = scorer.evaluate(oov_compound, &ctx, &cfg, &EmptyUserRules);
            assert!(
                matches!(out, EvalOutcome::Unchanged { .. }),
                "OOV/tech compound {oov_compound:?} must stay Unchanged, got {out:?}"
            );
        }
    }

    fn build_controlled_neural_model(
        word_scores: &[(&str, f32)],
        oov_score: f32,
    ) -> NeuralContextModel {
        use crate::neural_ctx::{
            AFFIX_BUCKETS, CONV_KERNEL, EMBED_DIM, MAX_CONTEXT_LEN, NEURAL_MAGIC, NEURAL_VERSION,
            NUM_CONV_BLOCKS,
        };

        let mut sorted: Vec<(&str, f32)> = word_scores.to_vec();
        sorted.sort_by(|a, b| a.0.cmp(b.0));
        sorted.dedup_by(|a, b| a.0 == b.0);
        let vocab_size = sorted.len();

        let mut mb = MapBuilder::memory();
        for (idx, (w, _)) in sorted.iter().enumerate() {
            mb.insert(w.as_bytes(), idx as u64).unwrap();
        }
        let fst_bytes = mb.into_inner().unwrap();

        let mut bytes = Vec::new();
        bytes.extend_from_slice(&NEURAL_MAGIC);
        bytes.push(NEURAL_VERSION);
        bytes.push(EMBED_DIM as u8);
        bytes.push(MAX_CONTEXT_LEN as u8);
        bytes.push(NUM_CONV_BLOCKS as u8);
        bytes.extend_from_slice(&(vocab_size as u32).to_le_bytes());
        bytes.extend_from_slice(&(AFFIX_BUCKETS as u32).to_le_bytes());
        bytes.extend_from_slice(&(fst_bytes.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0.01f32.to_le_bytes()); // pos_scale
        bytes.extend_from_slice(&0.05f32.to_le_bytes()); // oov_scale
        bytes.extend_from_slice(&oov_score.to_le_bytes()); // oov_bias
        bytes.extend_from_slice(&fst_bytes);

        // word_emb: put channel 0 = 100 (`+5.0` before L2 norm -> `h_ctx = [1.0, 0, ...]`),
        // and put exact target scores in `word_biases` while keeping channel 0 = 100 for context words
        // and channel 0 = 0 for target words (or channel 0 = 0 + word_biases = exact target score!).
        // Wait: if `h_ctx` comes from ctx word having ch0 = 100, and target words have ch0 = 0,
        // then `dot(h_ctx, target_emb) == 0.0` and `score(target) == word_biases[target]`!
        // If a word is used as BOTH context and candidate, set ch0 = 20 (`dot = 1.0`) and subtract 1.0 from bias,
        // OR simply put ch0 = 100 only on `"the"`, `"i"`, `"think"`, `"is"`, `"cup"`, `"sent"`, `"fill"`, `"out"`.
        for (w, _) in &sorted {
            let mut row = [0i8; EMBED_DIM];
            if matches!(
                *w,
                "the" | "i" | "think" | "is" | "cup" | "sent" | "fill" | "out"
            ) {
                row[0] = 100;
            }
            bytes.extend(row.iter().map(|&v| v as u8));
        }
        for _ in 0..EMBED_DIM {
            bytes.extend_from_slice(&0.05f32.to_le_bytes());
        }
        for (_, score) in &sorted {
            bytes.extend_from_slice(&score.to_le_bytes());
        }
        // affix_emb (zeros) + affix_channel_scales
        bytes.resize(bytes.len() + AFFIX_BUCKETS * EMBED_DIM, 0u8);
        for _ in 0..EMBED_DIM {
            bytes.extend_from_slice(&0.01f32.to_le_bytes());
        }
        // oov_vec (zeros -> oov_score == oov_bias) + pos_emb (zeros)
        bytes.resize(bytes.len() + EMBED_DIM + MAX_CONTEXT_LEN * EMBED_DIM, 0u8);

        // 2 residual RMSNorm-identity blocks (`dw_scale = 0`, `pw_row_scales = 0`, `norm_gamma = 1`)
        for _ in 0..NUM_CONV_BLOCKS {
            bytes.resize(bytes.len() + CONV_KERNEL * EMBED_DIM, 0u8); // dw_weights
            bytes.extend_from_slice(&0.0f32.to_le_bytes()); // dw_scale
            for _ in 0..EMBED_DIM {
                bytes.extend_from_slice(&0.0f32.to_le_bytes()); // dw_bias
            }
            bytes.resize(bytes.len() + EMBED_DIM * EMBED_DIM, 0u8); // pw_weights
            for _ in 0..EMBED_DIM {
                bytes.extend_from_slice(&0.0f32.to_le_bytes()); // pw_row_scales
            }
            for _ in 0..EMBED_DIM {
                bytes.extend_from_slice(&0.0f32.to_le_bytes()); // pw_bias
            }
            for _ in 0..EMBED_DIM {
                bytes.extend_from_slice(&1.0f32.to_le_bytes()); // norm_gamma
            }
        }

        NeuralContextModel::from_bytes(&bytes).expect("controlled SKNC model valid")
    }

    fn build_synthetic_pack_with_extras(
        words: &[(&str, WordMeta)],
        known_typos: &[(&str, &str)],
        bigrams: &[(&str, &str, u8)],
    ) -> PackLexicon {
        let mut sorted_words = words.to_vec();
        sorted_words.sort_by(|a, b| a.0.cmp(b.0));
        let mut wb = MapBuilder::memory();
        let mut word_ids = HashMap::new();
        for (w, meta) in &sorted_words {
            wb.insert(w.as_bytes(), meta.pack()).unwrap();
            word_ids.insert(*w, meta.word_id);
        }

        let mut sorted_typos = known_typos.to_vec();
        sorted_typos.sort_by(|a, b| a.0.cmp(b.0));
        let mut tb = MapBuilder::memory();
        let mut typo_pool = Vec::new();
        for (typo, target) in sorted_typos {
            let offset = typo_pool.len() as u64;
            typo_pool.extend_from_slice(target.as_bytes());
            let len = target.len() as u64;
            tb.insert(typo.as_bytes(), (len << 32) | offset).unwrap();
        }

        let mut bg_map = BTreeMap::new();
        for (prev, cand, score) in bigrams {
            let id1 = word_ids[prev];
            let id2 = word_ids[cand];
            bg_map.insert(((id1 as u32) << 16) | (id2 as u32), *score);
        }

        let header = PackHeader {
            lang: "en".to_string(),
            pack_version: [0, 4, 2],
            tier: PackTier::Data,
            variants: vec!["en_US".to_string(), "en_GB".to_string()],
            freq_slots: vec![0x01, 0x02],
            default_variant_idx: 0,
            feature_flags: 0,
        };
        let bytes = serialize_skdict_v3(&SkdictV3Payload {
            header: &header,
            words_fst: &wb.into_inner().unwrap(),
            typos_fst: &tb.into_inner().unwrap(),
            typo_pool: &typo_pool,
            bigrams: &bg_map,
            rules: Some(&LanguageRules::default()),
            ..Default::default()
        });
        PackLexicon::from_owned_bytes(bytes).expect("valid synthetic pack")
    }

    fn meta_en(freq: u8, id: u16) -> WordMeta {
        WordMeta {
            freq0: freq,
            freq1: freq,
            variant_mask: 0x03,
            flags: 0,
            word_id: id,
        }
    }

    fn synthetic_v2_neural_gbdt() -> MonotonicGbdt {
        use crate::reranker::{FlatNode, MonotonicTree, RERANKER_VERSION};
        // Splits on feat[23] (`damped_neural_prob > 0.55` -> +2.5 leaf, else -0.5 leaf).
        MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 1.0,
            trees: vec![MonotonicTree {
                nodes: vec![
                    FlatNode {
                        feature_idx: 23,
                        threshold_or_leaf: 0.55,
                        left_child: 1,
                        right_child: 2,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: -0.5,
                        left_child: 0,
                        right_child: 0,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 2.0,
                        left_child: 0,
                        right_child: 0,
                    },
                ],
            }],
        }
    }

    #[test]
    fn step5_lazy_neural_gate_skips_fast_paths_skip_heavy_dfa_and_empty_context() {
        let lex = build_synthetic_pack_with_extras(
            &[
                ("hello", meta_en(210, 1)),
                ("recency", meta_en(62, 2)),
                ("recent", meta_en(144, 3)),
                ("the", meta_en(250, 4)),
            ],
            &[("teh", "the")],
            &[],
        );
        let neural = build_controlled_neural_model(
            &[("the", 0.0), ("recency", 3.0), ("recent", 0.5)],
            0.0,
        );
        let scorer = LatinScorer::new(lex).with_neural_model(neural);
        let cfg = ScorerConfig::default();

        // 1. Step 4b ValidWord & Step 5a `skip_heavy_dfa` (`teh -> the`) must leave neural features 0.0.
        let valid_feats = scorer.collect_reranker_training_candidates(
            "hello",
            &EvalContext {
                recent_context: &["the"],
                ..EvalContext::default()
            },
            &cfg,
            &EmptyUserRules,
        );
        assert!(valid_feats.is_empty());

        let teh_feats = scorer.collect_reranker_training_candidates(
            "teh",
            &EvalContext {
                recent_context: &["the"],
                ..EvalContext::default()
            },
            &cfg,
            &EmptyUserRules,
        );
        assert_eq!(teh_feats.len(), 1);
        assert_eq!(teh_feats[0].1[22], 0.0);
        assert_eq!(teh_feats[0].1[23], 0.0);
        assert_eq!(teh_feats[0].1[24], 0.0);

        // 2. Empty context (`recent_context = &[]`, `prev_word = None`) leaves neural features 0.0.
        let cold_feats = scorer.collect_reranker_training_candidates(
            "recenyc",
            &EvalContext::default(),
            &cfg,
            &EmptyUserRules,
        );
        for (_, f) in &cold_feats {
            assert_eq!(f[22], 0.0);
            assert_eq!(f[23], 0.0);
            assert_eq!(f[24], 0.0);
        }

        // 3. `recent_context: &["the"]` vs fallback `prev_word: Some("the")` produce identical feat[22..=24].
        let ctx_ring_feats = scorer.collect_reranker_training_candidates(
            "recenyc",
            &EvalContext {
                prev_word: Some("the"),
                recent_context: &["the"],
                ..EvalContext::default()
            },
            &cfg,
            &EmptyUserRules,
        );
        let ctx_prev_feats = scorer.collect_reranker_training_candidates(
            "recenyc",
            &EvalContext {
                prev_word: Some("the"),
                ..EvalContext::default()
            },
            &cfg,
            &EmptyUserRules,
        );
        let rec_ring = ctx_ring_feats
            .iter()
            .find(|(c, _)| c == "recency")
            .expect("recency candidate")
            .1;
        let rec_prev = ctx_prev_feats
            .iter()
            .find(|(c, _)| c == "recency")
            .expect("recency candidate")
            .1;
        let recent_excess = ctx_ring_feats
            .iter()
            .find(|(c, _)| c == "recent")
            .map(|(_, f)| f[20])
            .unwrap_or(0.0);
        let expected_recent_keep = if recent_excess > 0.45 {
            (1.0 - (recent_excess - 0.45) * 1.5).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let expected_margin = 3.0 - 0.5 * expected_recent_keep;
        assert!(
            (rec_ring[22] - expected_margin).abs() < 1e-4,
            "margin={} expected={}",
            rec_ring[22],
            expected_margin
        );
        assert!(rec_ring[23] > 0.99, "prob={}", rec_ring[23]);
        assert!((rec_ring[24] - 3.0).abs() < 1e-4, "vs_oov={}", rec_ring[24]);
        assert!((rec_ring[22] - rec_prev[22]).abs() < 1e-6);
        assert!((rec_ring[23] - rec_prev[23]).abs() < 1e-6);
        assert!((rec_ring[24] - rec_prev[24]).abs() < 1e-6);
    }

    #[test]
    fn step5_pre_softmax_damped_advantage_monotonicity_and_stem_zeroing() {
        // Test motor-excess damping `keep` across increasing `excess` and `stem_dominated = true`.
        // `"the"` + `"traim"`:
        // - `"train"` (`dl=1` adjacent `m->n`, `raw_edit = 0.68 -> excess = 0.0, keep = 1.0`, `score ~ 0.193 < 0.25` so Stage 2 runs)
        // - `"trail"` (`dl=1` non-adjacent `m->l`, `raw_edit = 1.45 -> excess = 0.77, keep = 0.52`)
        // - `"trains"` (`dl=2` inflection of `"train"` with `excess >= 0.45 -> stem_dominated = true, keep = 0.0`).
        let lex = build_synthetic_pack_with_extras(
            &[
                ("the", meta_en(250, 1)),
                ("train", meta_en(155, 2)),
                ("trail", meta_en(155, 3)),
                ("trains", meta_en(180, 4)),
            ],
            &[],
            &[],
        );
        let neural = build_controlled_neural_model(
            &[
                ("the", 0.0),
                ("train", 2.0),
                ("trail", 2.0),
                ("trains", 4.0),
            ],
            0.0,
        );
        let scorer = LatinScorer::new(lex).with_neural_model(neural);
        let cfg = ScorerConfig::default();
        let ctx = EvalContext {
            prev_word: Some("the"),
            recent_context: &["the"],
            ..EvalContext::default()
        };

        let feats =
            scorer.collect_reranker_training_candidates("traim", &ctx, &cfg, &EmptyUserRules);
        let f_train = feats.iter().find(|(c, _)| c == "train").unwrap().1;
        let f_trail = feats.iter().find(|(c, _)| c == "trail").unwrap().1;
        let f_trains = feats.iter().find(|(c, _)| c == "trains").unwrap().1;

        assert!(f_train[20] <= 0.45, "train should have no excess damping");
        assert!(
            f_trail[20] > 0.45,
            "trail should have excess > 0.45: {}",
            f_trail[20]
        );
        assert!(
            (f_train[24] - 2.0).abs() < 1e-4,
            "undamped vs_oov expected 2.0, got {}",
            f_train[24]
        );
        assert!(
            f_trail[24] < f_train[24] && f_trail[24] > 0.0,
            "excess damping must strictly decay damped_neural_vs_oov: 0 < trail={} < train={}",
            f_trail[24],
            f_train[24]
        );
        assert!(
            f_trail[23] < f_train[23],
            "excess damping must strictly reduce damped_neural_prob: trail={} < train={}",
            f_trail[23],
            f_train[23]
        );
        // `trains` is stem-dominated by `train` (`keep = 0.0`, so positive advantage is zeroed).
        assert_eq!(f_trains[24], 0.0);

        let excess = f_trail[20];
        let expected_keep = (1.0 - (excess - 0.45) * 1.5).clamp(0.0, 1.0);
        assert!(
            (f_trail[24] - 2.0 * expected_keep).abs() < 1e-4,
            "expected damped_vs_oov={}, got {}",
            2.0 * expected_keep,
            f_trail[24]
        );
    }

    #[test]
    fn step5_synthetic_neural_rare_word_unlock_cold_unchanged_and_stem_guard() {
        let lex = build_synthetic_pack_with_extras(
            &[
                ("the", meta_en(250, 1)),
                ("recency", meta_en(62, 2)),
                ("recent", meta_en(144, 3)),
                ("nitration", meta_en(57, 4)),
                ("is", meta_en(250, 5)),
                ("disable", meta_en(150, 6)),
                ("disabled", meta_en(170, 7)),
            ],
            &[],
            &[],
        );
        let neural = build_controlled_neural_model(
            &[
                ("the", 0.0),
                ("recency", 3.0),
                ("recent", 0.4),
                ("nitration", 0.2),
                ("is", 0.0),
                ("disable", 0.0),
                ("disabled", 4.0),
            ],
            0.0,
        );
        let scorer = LatinScorer::new(lex)
            .with_neural_model(neural)
            .with_reranker(synthetic_v2_neural_gbdt());
        let cfg = ScorerConfig::default();

        // 1. Cold `recenyc` and `intration` stay Unchanged (no context unlock).
        assert!(matches!(
            scorer.evaluate("recenyc", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged { .. }
        ));
        assert!(matches!(
            scorer.evaluate("intration", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged { .. }
        ));

        // 2. Context `"the"` unlocks rare word `recency` (`freq=62 < 72`) via neural gate + v2 GBDT.
        let ctx_the = EvalContext {
            prev_word: Some("the"),
            recent_context: &["the"],
            ..EvalContext::default()
        };
        match scorer.evaluate("recenyc", &ctx_the, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "recency"),
            other => panic!("expected `the recenyc -> recency`, got {other:?}"),
        }

        // 3. `is dsaible -> disable` across all 3 Aggressiveness presets even when neural prefers `disabled`.
        let ctx_is = EvalContext {
            prev_word: Some("is"),
            recent_context: &["is"],
            ..EvalContext::default()
        };
        for aggr in [
            Aggressiveness::Conservative,
            Aggressiveness::Balanced,
            Aggressiveness::Aggressive,
        ] {
            let acfg = ScorerConfig {
                aggressiveness: aggr,
                ..ScorerConfig::default()
            };
            match scorer.evaluate("dsaible", &ctx_is, &acfg, &EmptyUserRules) {
                EvalOutcome::Autocorrect { replacement, .. } => {
                    assert_eq!(replacement, "disable", "aggr={aggr:?}");
                }
                other => panic!("expected `is dsaible -> disable` for {aggr:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn path_b_closed_allowlist_dl2_open_class_rejected_and_or_of_gated() {
        let lex = build_synthetic_pack_with_extras(
            &[
                ("sent", meta_en(200, 1)),
                ("form", meta_en(210, 2)),
                ("from", meta_en(240, 3)),
                ("i", meta_en(250, 4)),
                ("think", meta_en(210, 5)),
                ("there", meta_en(230, 6)),
                ("their", meta_en(230, 7)),
                ("they're", meta_en(210, 8)),
                ("your", meta_en(230, 9)),
                ("you're", meta_en(210, 10)),
                ("cup", meta_en(180, 11)),
                ("or", meta_en(240, 12)),
                ("of", meta_en(250, 13)),
                ("rag", meta_en(150, 14)),
                ("tag", meta_en(160, 15)),
                ("bot", meta_en(150, 16)),
                ("not", meta_en(240, 17)),
                ("git", meta_en(150, 18)),
                ("get", meta_en(240, 19)),
                ("seen", meta_en(210, 20)),
                ("been", meta_en(230, 21)),
                ("meant", meta_en(190, 22)),
                ("mean", meta_en(210, 23)),
            ],
            &[("rag", "tag"), ("bot", "not")],
            &[
                ("sent", "from", 200),
                ("cup", "of", 230),
                ("sent", "tag", 240),
                ("sent", "not", 240),
                ("sent", "get", 240),
                ("sent", "been", 240),
                ("sent", "mean", 240),
            ],
        );
        let cfg = ScorerConfig::default();

        // 1. Without neural model: `sent form -> from` passes Guard 3; `or <-> of` is blocked;
        //    open-class words (`rag`, `bot`, `git`, `seen`, `meant`) are ALWAYS rejected.
        let scorer_no_neural = LatinScorer::new(lex);
        let (cand, cand_s, typed_s) = scorer_no_neural
            .find_real_word_context_alternative("form", "sent", &cfg, &EmptyUserRules)
            .expect("sent form -> from should trigger Guard 3");
        assert_eq!(cand, "from");
        assert!(cand_s > typed_s);

        assert!(
            scorer_no_neural
                .find_real_word_context_alternative("or", "cup", &cfg, &EmptyUserRules)
                .is_none(),
            "or <-> of must not trigger without neural_margin >= 2.0"
        );
        for open_word in ["rag", "bot", "git", "seen", "meant"] {
            assert!(
                scorer_no_neural
                    .find_real_word_context_alternative(open_word, "sent", &cfg, &EmptyUserRules)
                    .is_none(),
                "open-class word {open_word:?} must never trigger Path B"
            );
        }

        // 2. With neural model where `neural_margin("of" - "or") = 1.5 < 2.0`: `cup or` stays None;
        //    `i think there` (DL >= 2, weighted_keyboard_cost > 1.25) resolves to `they're`.
        let neural_mid = build_controlled_neural_model(
            &[
                ("think", 0.0),
                ("cup", 0.0),
                ("there", 0.0),
                ("their", -0.2),
                ("they're", 2.0),
                ("your", 0.0),
                ("you're", 2.0),
                ("or", 0.0),
                ("of", 1.5),
            ],
            0.0,
        );
        let scorer_mid = scorer_no_neural.with_neural_model(neural_mid);
        let (cand_dl2, c_s, t_s) = scorer_mid
            .find_real_word_context_alternative_with_ctx(
                "there",
                "think",
                &["i", "think"],
                &cfg,
                &EmptyUserRules,
            )
            .expect("DL >= 2 function pair there -> they're should fire via neural context");
        assert_eq!(cand_dl2, "they're");
        assert!(c_s > t_s);

        let (cand_your, _, _) = scorer_mid
            .find_real_word_context_alternative_with_ctx(
                "your",
                "think",
                &["i", "think"],
                &cfg,
                &EmptyUserRules,
            )
            .expect("DL >= 2 function pair your -> you're should fire");
        assert_eq!(cand_your, "you're");

        assert!(
            scorer_mid
                .find_real_word_context_alternative_with_ctx(
                    "or",
                    "cup",
                    &["cup"],
                    &cfg,
                    &EmptyUserRules,
                )
                .is_none(),
            "or <-> of with neural_margin=1.5 (< 2.0) must remain gated"
        );

        // 3. With `neural_margin("of" - "or") = 2.5 >= 2.0` and `bg >= 0.85 && typed_bg < 0.05`: `cup or -> of` fires.
        let neural_strong = build_controlled_neural_model(
            &[("cup", 0.0), ("or", 0.0), ("of", 2.5)],
            0.0,
        );
        let scorer_strong = scorer_mid.with_neural_model(neural_strong);
        let (cand_of, bg_of, bg_or) = scorer_strong
            .find_real_word_context_alternative_with_ctx(
                "or",
                "cup",
                &["cup"],
                &cfg,
                &EmptyUserRules,
            )
            .expect("cup or -> of must fire when bg >= 0.85, typed_bg < 0.05, neural_margin >= 2.0");
        assert_eq!(cand_of, "of");
        assert!(bg_of >= 0.85 && bg_or < 0.05);
    }

    #[test]
    fn step5_sub_threshold_min_raw_edit_fallback_and_softmax_temp_quarter() {
        // When ALL candidates score `< t_auto (0.14)`, `min_raw_edit` must fall back to the
        // cleanest motor candidate (`recency`), damping high-edit `regency`/`recent`, and
        // `NEURAL_SOFTMAX_TEMP = 0.25` must lift a `+0.70` winner above `prob >= 0.55`.
        let lex = build_synthetic_pack_with_extras(
            &[
                ("the", meta_en(250, 1)),
                ("recency", meta_en(63, 2)),
                ("recent", meta_en(144, 3)),
                ("regency", meta_en(80, 4)),
                ("decency", meta_en(90, 5)),
            ],
            &[],
            &[],
        );
        // Set `recency = +0.70`, competitors `= +0.0` (before damping), `oov = 0.0`.
        // At `T = 1.0`, `exp(0.70) / (exp(0.70) + 4) = 0.334 < 0.55`.
        // At `T = 0.25`, `exp(2.80) / (exp(2.80) + 4) = 0.804 >= 0.55`.
        let neural = build_controlled_neural_model(
            &[
                ("the", 0.0),
                ("recency", 0.70),
                ("recent", 0.40),
                ("regency", 0.80),
                ("decency", 0.60),
            ],
            0.0,
        );
        let scorer = LatinScorer::new(lex)
            .with_neural_model(neural)
            .with_reranker(synthetic_v2_neural_gbdt());
        let cfg = ScorerConfig::default();
        let ctx = EvalContext {
            prev_word: Some("the"),
            recent_context: &["the"],
            ..EvalContext::default()
        };

        let feats =
            scorer.collect_reranker_training_candidates("recenyc", &ctx, &cfg, &EmptyUserRules);
        let f_recency = feats.iter().find(|(c, _)| c == "recency").unwrap().1;
        let f_regency = feats.iter().find(|(c, _)| c == "regency").unwrap().1;
        let f_decency = feats.iter().find(|(c, _)| c == "decency").unwrap().1;

        assert_eq!(f_recency[20], 0.0, "recency is the motor anchor");
        assert!(f_regency[20] > 0.45, "regency excess={}", f_regency[20]);
        assert!(f_decency[20] > 0.45, "decency excess={}", f_decency[20]);
        assert!(
            f_regency[24] < 0.80,
            "regency must be damped below 0.80 even when all heuristic scores < t_auto: {}",
            f_regency[24]
        );
        assert!(
            f_decency[24] < 0.60,
            "decency must be damped below 0.60: {}",
            f_decency[24]
        );
        assert!(
            f_recency[23] >= 0.55 && f_recency[24] >= 0.60 && f_recency[22] >= 0.25,
            "expected T=0.25 softmax unlock thresholds met: prob={}, vs_oov={}, margin={}",
            f_recency[23],
            f_recency[24],
            f_recency[22]
        );

        match scorer.evaluate("recenyc", &ctx, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "recency"),
            other => panic!("expected `the recenyc -> recency`, got {other:?}"),
        }
    }

    #[test]
    fn sentence_start_title_case_does_not_unmask_cased_only_or_proper_noun_cap() {
        use crate::lexicon::{FLAG_CASED_ONLY, FLAG_SHIELD};

        let meta_cased = WordMeta {
            freq0: 210,
            freq1: 210,
            variant_mask: 0x03,
            flags: FLAG_CASED_ONLY,
            word_id: 1,
        };
        let meta_tech = WordMeta {
            freq0: 190,
            freq1: 190,
            variant_mask: 0x03,
            flags: FLAG_SHIELD,
            word_id: 2,
        };
        let lex = synthetic_lexicon(
            "en",
            &[
                ("rio", meta_cased),
                ("the", meta_en(250, 3)),
                ("marton", meta_en(160, 4)),
                ("margon", meta_en(140, 5)),
                ("hyprland", meta_tech),
            ],
            &[("marton", "Marton")],
            &[],
            LanguageRules::default(),
        );
        let scorer = LatinScorer::new(lex);
        let cfg = ScorerConfig {
            auto_capitalize_sentence: false,
            ..ScorerConfig::default()
        };
        let sent_start = EvalContext {
            at_sentence_start: true,
            ..EvalContext::default()
        };
        let mid_sentence = EvalContext {
            at_sentence_start: false,
            ..EvalContext::default()
        };

        // 1. `"Teh "` at sentence start with `auto_capitalize_sentence == false` still projects `"The"`.
        match scorer.evaluate("Teh", &sent_start, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "The"),
            other => panic!("expected sentence-start Teh -> The, got {other:?}"),
        }

        // 2. `"Roi"` / `"Densi"` at sentence start must NOT unmask FLAG_CASED_ONLY `"Rio"` / `"Denis"`,
        //    while mid-sentence TitleCase DOES unmask them.
        assert!(
            matches!(
                scorer.evaluate("Roi", &sent_start, &cfg, &EmptyUserRules),
                EvalOutcome::Unchanged { .. }
            ),
            "sentence-start Roi must not unmask FLAG_CASED_ONLY Rio"
        );
        match scorer.evaluate("Roi", &mid_sentence, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "Rio"),
            other => panic!("expected mid-sentence Roi -> Rio, got {other:?}"),
        }

        // 3. Proper-noun freq.min(110) cap stays active at sentence start (`Maryon -> Margon`),
        //    while mid-sentence `Maryon` unlocks full freq `160` -> `Marton`.
        match scorer.evaluate("Maryon", &sent_start, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "Margon"),
            other => panic!("expected sentence-start Maryon -> Margon, got {other:?}"),
        }
        match scorer.evaluate("Maryon", &mid_sentence, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "Marton"),
            other => panic!("expected mid-sentence Maryon -> Marton, got {other:?}"),
        }

        // 4. `allow_title_case_learn`: FLAG_TECH word at sentence start must have `do_not_learn: true`,
        //    whereas mid-sentence TitleCase allows learning (`do_not_learn: false`).
        assert_eq!(
            scorer.evaluate("Hyprland", &sent_start, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            }
        );
        assert_eq!(
            scorer.evaluate("Hyprland", &mid_sentence, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: false,
            }
        );
    }

    #[test]
    fn scorer_guards_against_nan_gbdt_and_extreme_neural_scores() {
        use crate::reranker::{FlatNode, MonotonicTree, RERANKER_VERSION};

        let lex = build_synthetic_pack_with_extras(
            &[
                ("the", meta_en(250, 1)),
                ("recent", meta_en(180, 2)),
                ("recency", meta_en(120, 3)),
            ],
            &[],
            &[],
        );
        let nan_gbdt = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: f32::NAN,
            learning_rate: 1.0,
            trees: vec![MonotonicTree {
                nodes: vec![FlatNode {
                    feature_idx: -1,
                    threshold_or_leaf: f32::INFINITY,
                    left_child: 0,
                    right_child: 0,
                }],
            }],
        };
        let mut extreme_neural = build_controlled_neural_model(
            &[("the", 0.0), ("recent", 1.0), ("recency", 2.0)],
            0.0,
        );
        // Inject a huge bias via override is not possible directly, so use a high-magnitude bias
        // via build_controlled_neural_model (`9999.0` -> triggers softmax exp overflow without clamping).
        let _ = &mut extreme_neural;
        let overflow_neural = build_controlled_neural_model(
            &[("the", 0.0), ("recent", 100.0), ("recency", 9999.0)],
            -9999.0,
        );

        let scorer = LatinScorer::new(lex)
            .with_reranker(nan_gbdt)
            .with_neural_model(overflow_neural);
        let cfg = ScorerConfig::default();
        let ctx = EvalContext {
            prev_word: Some("the"),
            recent_context: &["the"],
            ..EvalContext::default()
        };
        let exp = scorer.explain("recenyc", &ctx, &cfg, &EmptyUserRules);
        assert!(!exp.top_candidates.is_empty());
        for cand in &exp.top_candidates {
            assert!(cand.score.is_finite(), "non-finite cand score: {:?}", cand);
        }
        if let EvalOutcome::Autocorrect { score, margin, .. } = exp.outcome {
            assert!(score.is_finite() && margin.is_finite());
        }
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn scorer_noop_self_rules_pinned_override_quoted_unlock_and_thumb_split_guards() {
        use crate::lexicon::{FLAG_CASED_ONLY, FLAG_OFFENSIVE};

        struct TestRules {
            corrections: HashMap<String, String>,
            context_rules: HashMap<(String, String), String>,
            snippets: HashMap<String, String>,
            personal: BTreeMap<String, String>,
            shielded: BTreeSet<String>,
            pinned: BTreeSet<String>,
            blocked: BTreeSet<(String, String)>,
            recent: BTreeSet<String>,
        }
        impl UserRuleView for TestRules {
            fn lookup_snippet(&self, trigger: &str) -> Option<&str> {
                self.snippets.get(trigger).map(String::as_str)
            }
            fn lookup_context_rule(&self, prev_lower: &str, typed_lower: &str) -> Option<&str> {
                self.context_rules
                    .get(&(prev_lower.to_string(), typed_lower.to_string()))
                    .map(String::as_str)
            }
            fn lookup_correction(&self, typed_lower: &str) -> Option<&str> {
                self.corrections.get(typed_lower).map(String::as_str)
            }
            fn is_personal_word(&self, lower_word: &str) -> bool {
                self.personal.contains_key(lower_word)
            }
            fn lookup_personal_canonical(&self, lower_word: &str) -> Option<&str> {
                self.personal.get(lower_word).map(String::as_str)
            }
            fn is_undo_shielded(&self, lower_word: &str) -> bool {
                self.shielded.contains(lower_word)
            }
            fn is_pair_blocked(&self, typed_lower: &str, candidate_lower: &str) -> bool {
                self.blocked
                    .contains(&(typed_lower.to_string(), candidate_lower.to_string()))
            }
            fn is_pinned(&self, lower_word: &str) -> bool {
                self.pinned.contains(lower_word)
            }
            fn is_recent_word(&self, lower_word: &str) -> bool {
                self.recent.contains(lower_word)
            }
            fn recency_boost(&self, lower_word: &str) -> f32 {
                if self.recent.contains(lower_word) {
                    0.20
                } else {
                    0.0
                }
            }
        }

        let lex = build_synthetic_pack_with_extras(
            &[
                ("english", meta_en(180, 1)),
                (
                    "domixi",
                    WordMeta {
                        freq0: 60,
                        freq1: 0,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 2,
                    },
                ),
                (
                    "in",
                    WordMeta {
                        freq0: 250,
                        freq1: 250,
                        variant_mask: 0x03,
                        flags: 0,
                        word_id: 3,
                    },
                ),
                (
                    "the",
                    WordMeta {
                        freq0: 250,
                        freq1: 250,
                        variant_mask: 0x03,
                        flags: FLAG_OFFENSIVE,
                        word_id: 4,
                    },
                ),
                (
                    "be",
                    WordMeta {
                        freq0: 240,
                        freq1: 240,
                        variant_mask: 0x03,
                        flags: FLAG_CASED_ONLY,
                        word_id: 5,
                    },
                ),
            ],
            &[],
            &[],
        );
        // Also test with bundled English pack for proper noun & function words.
        let bundled = LatinScorer::new_bundled().unwrap();
        let cfg = ScorerConfig::default();

        // (a) No-op self-replacement rules return Unchanged:
        let rules_noop = TestRules {
            corrections: [("github".to_string(), "GitHub".to_string())].into(),
            context_rules: [((String::from("on"), String::from("github")), "GitHub".to_string())]
                .into(),
            snippets: [("ok".to_string(), "ok".to_string())].into(),
            personal: BTreeMap::new(),
            shielded: BTreeSet::new(),
            pinned: BTreeSet::new(),
            blocked: BTreeSet::new(),
            recent: BTreeSet::new(),
        };
        assert_eq!(
            bundled.evaluate("GitHub", &EvalContext::default(), &cfg, &rules_noop),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            }
        );
        assert_eq!(
            bundled.evaluate(
                "GitHub",
                &EvalContext {
                    prev_word: Some("on"),
                    ..EvalContext::default()
                },
                &cfg,
                &rules_noop
            ),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            }
        );
        assert_eq!(
            bundled.evaluate("ok", &EvalContext::default(), &cfg, &rules_noop),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            }
        );

        // (b) is_pinned overrides is_undo_shielded & blocklist for both curated proper nouns and personal_dict:
        let rules_pinned = TestRules {
            corrections: HashMap::new(),
            context_rules: HashMap::new(),
            snippets: HashMap::new(),
            personal: BTreeMap::new(),
            shielded: ["english".to_string()].into(),
            pinned: ["english".to_string()].into(),
            blocked: [("english".to_string(), "english".to_string())].into(),
            recent: BTreeSet::new(),
        };
        assert!(matches!(
            bundled.evaluate("english", &EvalContext::default(), &cfg, &rules_pinned),
            EvalOutcome::Autocorrect {
                ref replacement,
                kind: MatchKind::ProperNoun,
                ..
            } if replacement == "English"
        ));

        let rules_pinned_personal = TestRules {
            corrections: HashMap::new(),
            context_rules: HashMap::new(),
            snippets: HashMap::new(),
            personal: [("mybrand".to_string(), "MyBrand".to_string())].into(),
            shielded: ["mybrand".to_string()].into(),
            pinned: ["mybrand".to_string()].into(),
            blocked: [("mybrand".to_string(), "mybrand".to_string())].into(),
            recent: BTreeSet::new(),
        };
        assert!(matches!(
            bundled.evaluate("mybrand", &EvalContext::default(), &cfg, &rules_pinned_personal),
            EvalOutcome::Autocorrect {
                ref replacement,
                kind: MatchKind::PersonalDict,
                ..
            } if replacement == "MyBrand"
        ));

        // (c) Single-quoted rare recent word unlocks properly (`'domixi'` <- `'doimxi'`):
        let rare_scorer = LatinScorer::new(lex).with_reranker(MonotonicGbdt::neutral());
        let rules_recent = TestRules {
            corrections: HashMap::new(),
            context_rules: HashMap::new(),
            snippets: HashMap::new(),
            personal: BTreeMap::new(),
            shielded: BTreeSet::new(),
            pinned: BTreeSet::new(),
            blocked: BTreeSet::new(),
            recent: ["domixi".to_string()].into(),
        };
        let quoted_exp = rare_scorer.explain("'doimxi'", &EvalContext::default(), &cfg, &rules_recent);
        assert!(
            matches!(
                quoted_exp.outcome,
                EvalOutcome::Autocorrect {
                    ref replacement,
                    kind: MatchKind::FuzzyLexicon,
                    ..
                } if replacement == "'domixi'"
            ),
            "quoted_exp={quoted_exp:?}"
        );

        // (d) Thumb-spacebar split rejects offensive and cased-only words on lowercase input:
        let mut split_pool = Vec::new();
        let rules_with_funcs = crate::lexicon::LanguageRules {
            function_words: vec!["in".to_string(), "the".to_string(), "be".to_string()],
            ..Default::default()
        };
        let split_lex = crate::lexicon::PackLexicon::from_owned_bytes(
            crate::lexicon::serialize_skdict_v3(&crate::lexicon::SkdictV3Payload {
                header: &crate::lexicon::PackHeader {
                    lang: "en".to_string(),
                    pack_version: [0, 4, 2],
                    tier: crate::lexicon::PackTier::Data,
                    variants: vec!["en_US".to_string(), "en_GB".to_string()],
                    freq_slots: vec![0x01, 0x02],
                    default_variant_idx: 0,
                    feature_flags: 0,
                },
                words_fst: &{
                    let mut mb = fst::MapBuilder::memory();
                    mb.insert(
                        b"be",
                        WordMeta {
                            freq0: 240,
                            freq1: 240,
                            variant_mask: 0x03,
                            flags: FLAG_CASED_ONLY,
                            word_id: 1,
                        }
                        .pack(),
                    )
                    .unwrap();
                    mb.insert(
                        b"in",
                        WordMeta {
                            freq0: 250,
                            freq1: 250,
                            variant_mask: 0x03,
                            flags: 0,
                            word_id: 2,
                        }
                        .pack(),
                    )
                    .unwrap();
                    mb.insert(
                        b"the",
                        WordMeta {
                            freq0: 250,
                            freq1: 250,
                            variant_mask: 0x03,
                            flags: FLAG_OFFENSIVE,
                            word_id: 3,
                        }
                        .pack(),
                    )
                    .unwrap();
                    mb.into_inner().unwrap()
                },
                bigrams: &[
                    (((2u32) << 16) | 3u32, 240u8),
                    (((2u32) << 16) | 1u32, 240u8),
                ]
                .into_iter()
                .collect(),
                rules: Some(&rules_with_funcs),
                ..Default::default()
            }),
        )
        .unwrap();
        let split_scorer = LatinScorer::new(split_lex);
        split_scorer.collect_space_splits(
            "inbthe",
            false,
            &cfg,
            &EmptyUserRules,
            &mut |c, _, _, _, _| split_pool.push(c.to_string()),
        );
        split_scorer.collect_space_splits(
            "inbbe",
            false,
            &cfg,
            &EmptyUserRules,
            &mut |c, _, _, _, _| split_pool.push(c.to_string()),
        );
        assert!(split_pool.is_empty(), "expected offensive/cased-only thumb splits blocked, got {split_pool:?}");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn space_split_i_respects_lowercase_blocklist_and_curly_prev_apostrophe_scores_bigrams() {
        struct BlockIam;
        impl UserRuleView for BlockIam {
            fn is_pair_blocked(&self, typed_lower: &str, candidate_lower: &str) -> bool {
                typed_lower == "iam" && candidate_lower == "i am"
            }
        }

        let en_scorer = LatinScorer::new_bundled().unwrap();
        let cfg = ScorerConfig::default();
        assert!(matches!(
            en_scorer.evaluate("iam", &EvalContext::default(), &cfg, &BlockIam),
            EvalOutcome::Unchanged { .. }
        ));
        let asc = en_scorer.find_real_word_context_alternative_with_ctx(
            "their",
            "they're",
            &[],
            &cfg,
            &EmptyUserRules,
        );
        let cur = en_scorer.find_real_word_context_alternative_with_ctx(
            "their",
            "they’re",
            &[],
            &cfg,
            &EmptyUserRules,
        );
        assert_eq!(asc, cur);

        // Mid-sentence contraction split (`ivegot` -> `I've got`), curly `i’m` / `don’t` sentence cap,
        // and ExtraSpace proper-noun merge (`pa ris` -> `Paris`).
        assert!(matches!(
            en_scorer.evaluate("ivegot", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Autocorrect { ref replacement, .. } if replacement == "I've got"
        ));
        assert!(matches!(
            en_scorer.evaluate("i’m", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Autocorrect { ref replacement, .. } if replacement == "I’m"
        ));
        let cap_cfg = ScorerConfig {
            auto_capitalize_sentence: true,
            ..ScorerConfig::default()
        };
        assert!(matches!(
            en_scorer.evaluate(
                "don’t",
                &EvalContext {
                    at_sentence_start: true,
                    ..EvalContext::default()
                },
                &cap_cfg,
                &EmptyUserRules
            ),
            EvalOutcome::Autocorrect { ref replacement, .. } if replacement == "Don’t"
        ));
        let merged = en_scorer.evaluate_space_shift(
            "pa",
            None,
            "ris",
            None,
            false,
            &cfg,
            &EmptyUserRules,
        );
        if let Some(cand) = merged {
            assert_eq!(cand.replacement, "Paris");
        }

        let es_lex = crate::lexicon::PackLexicon::from_owned_bytes(
            crate::lexicon::serialize_skdict_v3(&crate::lexicon::SkdictV3Payload {
                header: &crate::lexicon::PackHeader {
                    lang: "es".to_string(),
                    pack_version: [0, 4, 2],
                    tier: crate::lexicon::PackTier::Data,
                    variants: vec!["es".to_string()],
                    freq_slots: vec![0x01],
                    default_variant_idx: 0,
                    feature_flags: 0,
                },
                ..Default::default()
            }),
        )
        .unwrap();
        let es_scorer = LatinScorer::new(es_lex);
        assert!(es_scorer
            .find_real_word_context_alternative_with_ctx(
                "their",
                "they're",
                &[],
                &cfg,
                &EmptyUserRules,
            )
            .is_none());
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn cycle13_curly_apos_fuzzy_and_blocklist_and_thumb_clip_i_cap() {
        struct BlockCurlyIm;
        impl UserRuleView for BlockCurlyIm {
            fn is_pair_blocked(&self, typed_lower: &str, candidate_lower: &str) -> bool {
                typed_lower == "i’m" && candidate_lower == "i’m"
            }
        }
        let en = LatinScorer::new_bundled().unwrap();
        let cfg = ScorerConfig::default();

        // 1. Curly-apostrophe blocklist entry (`i’m -> i’m`) suppresses `i’m -> I’m`.
        assert!(matches!(
            en.evaluate("i’m", &EvalContext::default(), &cfg, &BlockCurlyIm),
            EvalOutcome::Unchanged { .. }
        ));

        // 2. Curly-apostrophe fuzzy lookup repairs `don’ts -> don't`.
        assert!(matches!(
            en.evaluate("don’ts", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Autocorrect { ref replacement, .. } if replacement == "don't"
        ));

        // 3. `allows_personal_proper_case` normalizes curly apostrophes before lexicon lookup.
        assert!(!allows_personal_proper_case(Some(en.lexicon()), "don’t", "Don’t"));

        // 4. Thumb-spacebar clip formats `w1 == "i"` as `"I"` when `i` is in `function_words`.
        let rules = crate::lexicon::LanguageRules {
            capitalize_standalone_i: true,
            function_words: vec!["i".to_string(), "was".to_string()],
            ..Default::default()
        };
        let clip_lex = crate::lexicon::PackLexicon::from_owned_bytes(
            crate::lexicon::serialize_skdict_v3(&crate::lexicon::SkdictV3Payload {
                header: &crate::lexicon::PackHeader {
                    lang: "en".to_string(),
                    pack_version: [0, 4, 2],
                    tier: crate::lexicon::PackTier::Data,
                    variants: vec!["en-US".to_string()],
                    freq_slots: vec![0x01],
                    default_variant_idx: 0,
                    feature_flags: 0,
                },
                words_fst: &{
                    let mut mb = fst::MapBuilder::memory();
                    mb.insert(
                        b"i",
                        WordMeta {
                            freq0: 220,
                            freq1: 220,
                            variant_mask: 0x01,
                            flags: 0,
                            word_id: 1,
                        }
                        .pack(),
                    )
                    .unwrap();
                    mb.insert(
                        b"was",
                        WordMeta {
                            freq0: 220,
                            freq1: 220,
                            variant_mask: 0x01,
                            flags: 0,
                            word_id: 2,
                        }
                        .pack(),
                    )
                    .unwrap();
                    mb.into_inner().unwrap()
                },
                bigrams: &[(((1u32) << 16) | 2u32, 230u8)].into_iter().collect(),
                rules: Some(&rules),
                ..Default::default()
            }),
        )
        .unwrap();
        let clip_scorer = LatinScorer::new(clip_lex);
        let mut hits = Vec::new();
        clip_scorer.collect_space_splits(
            "ibwas",
            false,
            &cfg,
            &EmptyUserRules,
            &mut |c, _, _, _, _| hits.push(c.to_string()),
        );
        assert!(hits.contains(&"I was".to_string()), "got hits={hits:?}");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn cycle16_curly_apos_chatter_personal_fuzzy_and_contraction_pair() {
        struct PersonalApostrophe(BTreeSet<String>);
        impl UserRuleView for PersonalApostrophe {
            fn personal_words(&self) -> Option<&BTreeSet<String>> {
                Some(&self.0)
            }
            fn personal_word_freq(&self, _lower_word: &str) -> u8 {
                220
            }
            fn is_personal_word(&self, lower_word: &str) -> bool {
                self.0.contains(lower_word)
            }
        }
        let mut pwords = BTreeSet::new();
        pwords.insert("d'artagnan".to_string());
        let rules = PersonalApostrophe(pwords);
        let en = LatinScorer::new_bundled().unwrap();
        let cfg = ScorerConfig::default();

        assert!(matches!(
            en.evaluate("donn’t", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Autocorrect {
                ref replacement,
                kind: MatchKind::SwitchChatter,
                ..
            } if replacement == "don't"
        ));
        assert!(matches!(
            en.evaluate("d’artagnna", &EvalContext::default(), &cfg, &rules),
            EvalOutcome::Autocorrect { ref replacement, .. } if replacement == "d'artagnan"
        ));
        assert!(en.lexicon().is_contraction_pair("dont", "don’t"));
        assert!(en.lexicon().is_contraction_pair("i’m", "i'm"));
    }

    #[test]
    fn cycle18_proper_case_and_curly_apostrophe_fast_path_parity() {
        let mut fr_rules = crate::lexicon::LanguageRules::default();
        fr_rules.clitics.prefixes = vec!["l".to_string()];
        let mut fr_words = vec!["arbre", "o'brien", "été"];
        fr_words.sort_unstable();
        let mut mb = fst::MapBuilder::memory();
        for w in fr_words {
            let flags = if w == "o'brien" {
                crate::lexicon::FLAG_CASED_ONLY
            } else {
                0
            };
            mb.insert(
                w,
                crate::lexicon::WordMeta {
                    freq0: 200,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags,
                    word_id: 0,
                }
                .pack(),
            )
            .unwrap();
        }
        let fr_lex = PackLexicon::from_owned_bytes(crate::lexicon::serialize_skdict_v3(
            &crate::lexicon::SkdictV3Payload {
                header: &crate::lexicon::PackHeader {
                    lang: "fr".to_string(),
                    pack_version: [0, 4, 2],
                    tier: crate::lexicon::PackTier::Data,
                    variants: vec!["fr".to_string()],
                    freq_slots: vec![0x01],
                    default_variant_idx: 0,
                    feature_flags: 0,
                },
                words_fst: &mb.into_inner().unwrap(),
                proper_nouns: &[("o'brien".to_string(), "O'Brien".to_string())],
                rules: Some(&fr_rules),
                ..Default::default()
            },
        ))
        .unwrap();
        assert!(!allows_personal_proper_case(Some(&fr_lex), "été", "Été"));
        assert!(allows_personal_proper_case(Some(&fr_lex), "đắk", "Đắk"));

        let mut vi_mb = fst::MapBuilder::memory();
        vi_mb
            .insert(
                "đắk",
                crate::lexicon::WordMeta {
                    freq0: 180,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 0,
                }
                .pack(),
            )
            .unwrap();
        let vi_lex = PackLexicon::from_owned_bytes(crate::lexicon::serialize_skdict_v3(
            &crate::lexicon::SkdictV3Payload {
                header: &crate::lexicon::PackHeader {
                    lang: "vi".to_string(),
                    pack_version: [0, 4, 2],
                    tier: crate::lexicon::PackTier::Data,
                    variants: vec!["vi".to_string()],
                    freq_slots: vec![0x01],
                    default_variant_idx: 0,
                    feature_flags: 0,
                },
                words_fst: &vi_mb.into_inner().unwrap(),
                ..Default::default()
            },
        ))
        .unwrap();
        assert!(allows_personal_proper_case(Some(&vi_lex), "đắk", "Đắk"));

        let fr_scorer = LatinScorer::new(fr_lex);
        let cfg = ScorerConfig::default();
        assert!(matches!(
            fr_scorer.evaluate("l‘arbre", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                ..
            }
        ));
        assert!(matches!(
            fr_scorer.evaluate("o’brien", &EvalContext::default(), &cfg, &EmptyUserRules),
            EvalOutcome::Autocorrect {
                ref replacement,
                kind: MatchKind::ProperNoun,
                ..
            } if replacement == "O’Brien"
        ));

        #[cfg(feature = "bundled-en")]
        {
            let en = LatinScorer::new_bundled().unwrap();
            let no_contr = ScorerConfig {
                enable_contractions: false,
                ..ScorerConfig::default()
            };
            assert!(matches!(
                en.evaluate("i’m", &EvalContext::default(), &no_contr, &EmptyUserRules),
                EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    ..
                }
            ));
        }
    }
}
