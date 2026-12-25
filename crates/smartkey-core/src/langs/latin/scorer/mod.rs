mod space_split;
#[cfg(test)]
mod tests;

pub use self::space_split::SpaceShiftCandidate;

use std::collections::HashMap;

use crate::casing::{analyze_token_with_rules, project_case, TokenAnalysis};
use crate::keyboard::{
    ascii_letter_mask, damerau_levenshtein_chars, multiset_overlap, weighted_keyboard_cost,
};
use crate::lexicon::{PackLexicon, ReplacementKind};
use crate::neural_ctx::{NeuralContextModel, MAX_SCORE_CANDIDATES};
use crate::reranker::{bundled_en_reranker, FeatureVec, MonotonicGbdt, NUM_FEATURES};
use crate::types::{
    Aggressiveness, AppProfile, Candidate, EvalOutcome, Explanation, MatchKind, ScorerConfig,
};

pub const RARE_POOL_MIN_FREQ_D1: u8 = 48;
pub const RARE_POOL_MIN_FREQ_D2: u8 = 58;
pub const RARE_CTX_MARGIN_T: f32 = 0.22;

pub use crate::lexicon::{
    allows_personal_proper_case, is_staged_rejection_pair, is_staged_rejection_pair_for,
    is_unconditional_contraction_pair, RARE_FUZZY_MIN_FREQ,
};
pub use crate::traits::{EmptyUserRules, EvalContext, LanguageScorer, UserRuleView};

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
        let model = if let Some(m) = self.gbdt_override.as_ref() {
            m
        } else if self.lexicon.header().lang == "en" {
            bundled_en_reranker()?
        } else {
            return None;
        };
        if model.version >= crate::reranker::RERANKER_VERSION
            && self.active_neural_model().is_none()
        {
            return None;
        }
        Some(model)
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
        let core_lower = token
            .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
            .to_lowercase();
        let prev_lower = prev
            .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
            .to_lowercase();
        if core_lower.chars().count() < 2 || prev_lower.is_empty() {
            return None;
        }
        let core_norm: std::borrow::Cow<'_, str> = if core_lower.contains('’') {
            std::borrow::Cow::Owned(core_lower.replace('’', "'"))
        } else {
            std::borrow::Cow::Borrowed(core_lower.as_str())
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
            cand_bgs[cand_len] = self.lexicon.bigram_score(&prev_lower, mapped);
            cand_len += 1;
        }
        if cand_len == 0 {
            return None;
        }

        let typed_bg = self.lexicon.bigram_score(&prev_lower, core_norm.as_ref());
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
        aggr.thresholds()
    }

    /// Collects Step 5 candidate `(cand_lower, FeatureVec)` pairs using the exact runtime
    /// feature extractor (with GBDT logits omitted) for offline reranker training.
    #[cfg(feature = "dev-tools")]
    pub fn collect_reranker_training_candidates(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Vec<(String, FeatureVec)> {
        let mut features_out = Vec::new();
        let _ = self.eval_internal_with_capture(
            token,
            ctx,
            config,
            rules,
            false,
            Some(&mut features_out),
        );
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
        self.eval_internal_with_capture(
            token,
            ctx,
            config,
            rules,
            collect_all,
            #[cfg(feature = "dev-tools")]
            None,
        )
    }

    fn eval_internal_with_capture(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
        collect_all: bool,
        #[cfg(feature = "dev-tools")] capture_features: Option<&mut Vec<(String, FeatureVec)>>,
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
        let prev_lower = ctx.prev_word.map(|p| p.to_lowercase());
        let prev2_lower = ctx.prev2_word.map(|p| p.to_lowercase());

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

        // Step 2b: Transposed apostrophes (`do'nt -> don't`, `does'nt -> doesn't`)
        if core_lower.contains('\'') && !is_mixed_case_word {
            for r in lang_rules
                .replacements
                .iter()
                .filter(|r| r.kind == ReplacementKind::TransposedApostrophe)
            {
                if core_lower == r.typed
                    && !rules.is_pair_blocked(&core_lower, &r.fix.to_lowercase())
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
        if in_personal || rules.is_undo_shielded(&core_lower) {
            if shift_slip_fixed {
                let canon_or_core = rules
                    .lookup_personal_canonical(&core_lower)
                    .filter(|c| c.chars().any(char::is_uppercase))
                    .unwrap_or(&core);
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
            if in_personal && !rules.is_undo_shielded(&core_lower) && config.fix_proper_nouns {
                if let Some(canon) = rules.lookup_personal_canonical(&core_lower) {
                    if canon.chars().any(char::is_uppercase)
                        && core != canon
                        && (rules.is_pinned(&core_lower)
                            || allows_personal_proper_case(Some(&self.lexicon), &core_lower, canon))
                        && !rules.is_pair_blocked(&core_lower, &canon.to_lowercase())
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
                if core_lower == r.typed {
                    let exp_lower = r.fix.to_lowercase();
                    if !rules.is_pair_blocked(&core_lower, &exp_lower) {
                        let projected = project_case(&r.fix, cap_initial);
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
                if core_lower == r.typed
                    && !rules.is_pair_blocked(&core_lower, &r.fix.to_lowercase())
                {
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
                    let projected = {
                        #[cfg(feature = "lang-vi")]
                        {
                            crate::casing::project_shorthand_case(&core, expanded, cap_initial)
                        }
                        #[cfg(not(feature = "lang-vi"))]
                        {
                            if core.len() > 1 && core.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
                                expanded.to_uppercase()
                            } else {
                                project_case(expanded, cap_initial)
                            }
                        }
                    };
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
            if sentence_cap && !user_title_case {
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

        // Check normalized apostrophe lookup (`that's` after `THat's` normalization)
        if core_lower.contains('’') {
            let ascii_apos = core_lower.replace('’', "'");
            if self.lexicon.contains_valid(&ascii_apos, config.dialect) {
                if shift_slip_fixed {
                    let rep = wrap(&core);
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
                return (
                    EvalOutcome::Unchanged {
                        reason: MatchKind::ValidWord,
                        do_not_learn: true,
                    },
                    Vec::new(),
                );
            }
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
            static_edit_cost: f32,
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
                              cand_lower: &str,
                              freq: u8,
                              bonus: f32,
                              kind: MatchKind,
                              custom_cost: Option<f32>| {
            if cand_lower == core_lower || rules.is_pair_blocked(&core_lower, cand_lower) {
                return;
            }
            // Keep true raw motor distance for SmashRescue even when `edit_cost` is scramble-clamped.
            let (edit_cost, raw_edit_cost) = match (kind, custom_cost) {
                (MatchKind::SmashRescue, Some(damped)) => {
                    (damped, weighted_keyboard_cost(&core_lower, cand_lower))
                }
                (_, Some(c)) => (c, c),
                (_, None) => {
                    let c = weighted_keyboard_cost(&core_lower, cand_lower);
                    (c, c)
                }
            };
            let bg = match prev_lower.as_deref() {
                Some(p) => {
                    let first_word = cand_lower.split(' ').next().unwrap_or(cand_lower);
                    self.lexicon.bigram_score(p, first_word)
                }
                None => 0.0,
            };
            let tg = match (prev2_lower.as_deref(), prev_lower.as_deref()) {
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
                } else {
                    wrap(&project_case(cand_lower, cap_initial))
                }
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
                static_edit_cost: weighted_keyboard_cost(&core_lower, cand_lower),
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
        if let Some(targets) = self.lexicon.lookup_known_typos(&core_lower) {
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
                let has_cooldown = rules.pair_cooldown_penalty(&core_lower, mapped) < 0.0;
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
            for collapsed in generate_chatter_collapses(&core_lower) {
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
            self.collect_space_splits(&core_lower, config, rules, &mut |c, f, b, k, cost| {
                push_candidate(&mut pool, c, f, b, k, cost);
            });
        }

        // 5d. Two-stage Damerau–Levenshtein FST search:
        // Stage 1: fast `d <= 1` (`< 15 µs`, catches 95% of unseen transpositions & adjacent slips like `woryr -> worry`).
        // Stage 2: `d <= 2` ONLY if Stage 1 produced no confident match!
        if char_len >= 3 && !skip_heavy_dfa {
            let run_stage = |dist: u8, pool: &mut HashMap<String, PooledEntry>| {
                let mut fuzzy_hits = Vec::new();
                self.lexicon
                    .search_fuzzy(&core_lower, dist, &mut fuzzy_hits);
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
                        let cost = weighted_keyboard_cost(&core_lower, mapped);
                        let bg = prev_lower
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
            if allow_d2 && best_d1 < 0.25 {
                run_stage(2, &mut pool);
            }
        }

        // 5e. `POPCNT` Character-Multiset Smash Rescue for heavy scrambles (`hstiautoin -> situation`)
        let best_so_far = pool
            .values()
            .map(|e| e.cand.score)
            .fold(f32::NEG_INFINITY, f32::max);
        if char_len >= 7 && core_lower.is_ascii() && best_so_far < 0.45 {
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
                if eb.is_empty() {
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
            let mut consider_pword = |pword: &str| {
                let plen = pword.chars().count();
                if plen < 3 || plen.abs_diff(char_len) > 2 {
                    return;
                }
                let dl = damerau_levenshtein_chars(&core_lower, pword);
                let overlap = if core_lower.is_ascii() && pword.is_ascii() {
                    multiset_overlap(&core_lower, pword)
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
                    return;
                }
                let cost = weighted_keyboard_cost(&core_lower, pword);
                if char_len == 3 && cost > 0.65 {
                    return;
                }
                if char_len == 4 && cost > 1.05 {
                    return;
                }
                if cost > 1.45 {
                    return;
                }
                push_candidate(
                    &mut pool,
                    pword,
                    rules.personal_word_freq(pword),
                    0.14,
                    MatchKind::PersonalDict,
                    Some(cost),
                );
            };
            rules.for_each_personal_word(&mut consider_pword);
            rules.for_each_lang_personal_word(&mut consider_pword);

            // `trouble_words >= 3` smash promotion for rare long lexicon words (`antigravity` `f=54 -> 135`)
            if core_lower.is_ascii() {
                rules.for_each_trouble_word(&mut |tw: &str, cnt: u32| {
                    if cnt < 3 || !tw.is_ascii() || rules.is_personal_word(tw) {
                        return;
                    }
                    let tw_len = tw.chars().count();
                    if tw_len < 7 || tw_len.abs_diff(char_len) > 2 {
                        return;
                    }
                    let Some(meta) = self.lexicon.lookup_word(tw) else {
                        return;
                    };
                    if meta.is_offensive() || !self.lexicon.is_valid_meta(meta, config.dialect) {
                        return;
                    }
                    let dl = damerau_levenshtein_chars(&core_lower, tw);
                    if dl > 3 {
                        return;
                    }
                    let overlap = multiset_overlap(&core_lower, tw);
                    let min_overlap = if char_len >= 10 { 0.78 } else { 0.80 };
                    if overlap < min_overlap {
                        return;
                    }
                    let raw_cost = weighted_keyboard_cost(&core_lower, tw);
                    if raw_cost > 1.75 {
                        return;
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
                });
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
                .map(|(k, e)| (k.clone(), e.static_edit_cost, e.heuristic_base))
                .collect();
            if !pre_stems.is_empty() {
                for (cand_key, entry) in pool.iter_mut() {
                    let mut cap: Option<f32> = None;
                    for (stem_key, stem_static_edit, stem_heur) in &pre_stems {
                        if is_english_inflection_of(stem_key, cand_key)
                            && entry.static_edit_cost >= *stem_static_edit + 0.45
                        {
                            let c = *stem_heur - min_margin - 0.01;
                            cap = Some(cap.map_or(c, |prev| prev.min(c)));
                        }
                    }
                    if let Some(max_heur) = cap {
                        let rescue_pos = entry.rescue_bonus.max(0.0);
                        entry.cand.bigram_boost = 0.0;
                        entry.trigram_boost = 0.0;
                        entry.bg_term = entry.bg_term.min(0.0);
                        entry.tg_term = entry.tg_term.min(0.0);
                        entry.rescue_bonus = entry.rescue_bonus.min(0.0);
                        entry.recency_term = entry.recency_term.min(0.0);
                        entry.motor_term = entry.motor_term.min(0.0);
                        entry.trouble_term = entry.trouble_term.min(0.0);
                        entry.stem_dominated = true;
                        entry.heuristic_base =
                            (entry.heuristic_no_ctx - rescue_pos + entry.bg_term + entry.tg_term)
                                .min(max_heur);
                        entry.cand.score = entry.heuristic_base
                            + entry.motor_term.min(0.0)
                            + entry.trouble_term.min(0.0)
                            + entry.cooldown_term.min(0.0);
                    }
                }
            }
        }

        // Pass 1.5: Step 5 Lazy Neural Context Scoring & Pre-Softmax Damping (`SKNC` v1).
        #[cfg(feature = "dev-tools")]
        let capturing = capture_features.is_some();
        #[cfg(not(feature = "dev-tools"))]
        let capturing = false;
        if !skip_heavy_dfa
            && !pool.is_empty()
            && (!ctx.recent_context.is_empty() || ctx.prev_word.is_some())
            && (capturing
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
                        .map(|(k, e)| {
                            (
                                k.as_str(),
                                e.heuristic_base + e.motor_term + e.trouble_term + e.cooldown_term,
                                e.cand.freq,
                            )
                        })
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
        let reranker = if capturing {
            None
        } else {
            self.active_reranker()
        };
        if !pool.is_empty() && (reranker.is_some() || capturing) {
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
            #[cfg(feature = "dev-tools")]
            let mut captured = capture_features;

            for (k, entry) in pool.iter_mut() {
                let cand_char_len = entry.cand_lower.chars().count();
                let len_diff = (char_len as i32 - cand_char_len as i32) as f32;
                let abs_len_diff = len_diff.abs();
                let overlap = if core_lower.is_ascii() && entry.cand_lower.is_ascii() {
                    multiset_overlap(&core_lower, &entry.cand_lower)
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
                let dl_dist = damerau_levenshtein_chars(&core_lower, &entry.cand_lower).min(4) as f32;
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

                #[cfg(feature = "dev-tools")]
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
                .map(|(k, e)| (k.clone(), e.static_edit_cost, e.cand.score))
                .collect();
            if !viable_stems.is_empty() {
                for (cand_key, entry) in pool.iter_mut() {
                    let mut cap: Option<f32> = None;
                    for (stem_key, stem_static_edit, stem_score) in &viable_stems {
                        if is_english_inflection_of(stem_key, cand_key)
                            && entry.static_edit_cost >= *stem_static_edit + 0.45
                        {
                            let c = *stem_score - min_margin - 0.01;
                            cap = Some(cap.map_or(c, |prev| prev.min(c)));
                        }
                    }
                    if let Some(max_score) = cap {
                        entry.cand.score -= entry.bg_term.max(0.0)
                            + entry.tg_term.max(0.0)
                            + entry.rescue_bonus.max(0.0)
                            + entry.recency_term.max(0.0)
                            + entry.motor_term.max(0.0)
                            + entry.trouble_term.max(0.0);
                        entry.bg_term = entry.bg_term.min(0.0);
                        entry.tg_term = entry.tg_term.min(0.0);
                        entry.rescue_bonus = entry.rescue_bonus.min(0.0);
                        entry.recency_term = entry.recency_term.min(0.0);
                        entry.motor_term = entry.motor_term.min(0.0);
                        entry.trouble_term = entry.trouble_term.min(0.0);
                        if entry.cand.score > max_score {
                            entry.cand.score = max_score;
                        }
                    }
                }
            }
        }

        struct RankedEntry {
            cand: Candidate,
            trigram_boost: f32,
            cooldown_term: f32,
            neural_margin: f32,
            neural_prob: f32,
            neural_vs_oov: f32,
        }
        let mut ranked_entries: Vec<RankedEntry> = pool
            .into_values()
            .map(|e| RankedEntry {
                cand: e.cand,
                trigram_boost: e.trigram_boost,
                cooldown_term: e.cooldown_term,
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
                    let top_lower = top
                        .replacement
                        .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
                        .to_lowercase();
                    let top_is_tech = self
                        .lexicon
                        .lookup_word(&top_lower)
                        .is_some_and(|m| m.is_tech());
                    let top_has_context = top.bigram_boost >= 0.35
                        || top_entry.trigram_boost >= 0.35
                        || (top_entry.neural_prob >= 0.55
                            && top_entry.neural_vs_oov >= 0.60
                            && top_entry.neural_margin >= 0.25);
                    top.freq >= RARE_FUZZY_MIN_FREQ
                        || (top_entry.cooldown_term >= 0.0
                            && (top_is_tech
                                || rules.is_recent_word(&top_lower)
                                || rules.is_personal_word(&top_lower)
                                || rules.trouble_word_boost(&top_lower) > 0.0
                                || (top_has_context && margin >= RARE_CTX_MARGIN_T)))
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
