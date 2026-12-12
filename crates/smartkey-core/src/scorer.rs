use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::casing::{analyze_token_with_rules, project_case, TokenAnalysis};
use crate::keyboard::{
    ascii_letter_mask, damerau_levenshtein_chars, multiset_overlap, weighted_keyboard_cost,
};
use crate::lexicon::{PackLexicon, ReplacementKind};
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
    if chars.any(char::is_uppercase) || (!first.is_ascii() && first.is_uppercase()) {
        return true;
    }
    match lexicon {
        None => true,
        Some(lex) => {
            !lex.contains_any_variant_or_elided(lower_word)
                || lex.lookup_word(lower_word).is_some_and(|m| m.is_tech())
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

/// Layer 1 PC-first scorer backed by `PackLexicon`.
pub struct LatinScorer {
    lexicon: PackLexicon,
    gbdt_override: Option<MonotonicGbdt>,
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

    /// Evaluates whether a valid English word `token` committed after `prev` has a close
    /// keyboard/transposition neighbor (`known_typos` or `d <= 1`) that context strongly prefers.
    ///
    /// Returns `Some((candidate_lower, candidate_bigram, typed_bigram))` when Guard 3 asymmetry
    /// holds (`typed_bg < 0.25`, `cand_bg >= 0.50`, `cand_bg - typed_bg >= 0.35`).
    pub fn find_real_word_context_alternative(
        &self,
        token: &str,
        prev: &str,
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
        let typed_bg = self.lexicon.bigram_score(&prev_lower, &core_lower);
        if typed_bg >= 0.25 {
            return None;
        }

        let mut best: Option<(String, f32)> = None;
        let mut consider = |cand_lower: &str| {
            if cand_lower == core_lower
                || cand_lower.contains(' ')
                || rules.is_pair_blocked(&core_lower, cand_lower)
            {
                return;
            }
            if weighted_keyboard_cost(&core_lower, cand_lower) > 1.25 {
                return;
            }
            let bg = self.lexicon.bigram_score(&prev_lower, cand_lower);
            if bg >= 0.50
                && (bg - typed_bg) >= 0.35
                && best.as_ref().is_none_or(|(_, best_bg)| bg > *best_bg)
            {
                best = Some((cand_lower.to_string(), bg));
            }
        };

        if let Some(targets) = self.lexicon.lookup_known_typos(&core_lower) {
            for raw_t in targets {
                let mapped = self.lexicon.map_dialect(raw_t, config.dialect);
                consider(mapped);
            }
        }

        let mut fuzzy_hits = Vec::new();
        self.lexicon.search_fuzzy(&core_lower, 1, &mut fuzzy_hits);
        for (w, meta) in fuzzy_hits {
            if meta.is_offensive() || !self.lexicon.is_valid_meta(meta, config.dialect) {
                continue;
            }
            let mapped = self.lexicon.map_dialect(&w, config.dialect);
            consider(mapped);
        }

        best.map(|(cand, cand_bg)| (cand, cand_bg, typed_bg))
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
                && (is_mixed_case_word || (user_title_case && !ctx.at_sentence_start))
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
            let allow_title_case_learn = user_title_case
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
            for collapsed in generate_chatter_collapses(&core_lower) {
                let mapped = self.lexicon.map_dialect(&collapsed, config.dialect);
                if let Some(meta) = self.lexicon.lookup_word(mapped) {
                    if !meta.is_offensive() && self.lexicon.is_valid_meta(meta, config.dialect) {
                        if meta.is_cased_only()
                            && !user_title_case
                            && !rules.is_recent_word(mapped)
                        {
                            continue;
                        }
                        let mut freq = self.lexicon.effective_freq_meta(meta, config.dialect);
                        if !user_title_case && self.lexicon.lookup_proper_noun(mapped).is_some() {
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
                    if mapped_meta.is_some_and(|m| m.is_cased_only())
                        && !user_title_case
                        && !rules.is_recent_word(mapped)
                    {
                        continue;
                    }
                    let mut freq = mapped_meta
                        .map(|m| self.lexicon.effective_freq_meta(m, config.dialect))
                        .unwrap_or_else(|| {
                            self.lexicon.effective_freq_meta(meta, config.dialect)
                        });
                    if !user_title_case && self.lexicon.lookup_proper_noun(mapped).is_some() {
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
                    && !user_title_case
                    && !rules.is_recent_word(mapped)
                {
                    continue;
                }
                let mut freq = mapped_meta
                    .map(|m| self.lexicon.effective_freq_meta(m, config.dialect))
                    .unwrap_or(entry.freq);
                if !user_title_case && self.lexicon.lookup_proper_noun(mapped).is_some() {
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
                    continue;
                }
                let cost = weighted_keyboard_cost(&core_lower, pword);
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
        let min_raw_edit = pool
            .values()
            .filter(|e| e.cand.score >= t_auto)
            .map(|e| e.raw_edit_cost)
            .fold(f32::INFINITY, f32::min);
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
                        entry.cand.bigram_boost = 0.0;
                        entry.trigram_boost = 0.0;
                        entry.bg_term = 0.0;
                        entry.tg_term = 0.0;
                        entry.rescue_bonus = 0.0;
                        entry.recency_term = 0.0;
                        entry.heuristic_base = (entry.heuristic_no_ctx).min(max_heur);
                        entry.cand.score = entry.heuristic_base
                            + entry.motor_term
                            + entry.trouble_term
                            + entry.cooldown_term;
                    }
                }
            }
        }

        // Pass 2: Extract 22 static features & apply calibrated monotonic GBDT residual reranker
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

                if let Some(out) = captured.as_deref_mut() {
                    out.push((entry.cand_lower.clone(), feat));
                }
                if let Some(model) = reranker {
                    let gbdt_logit = model.predict(&feat);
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

        let mut ranked_entries: Vec<(Candidate, f32)> = pool
            .into_values()
            .map(|e| (e.cand, e.trigram_boost))
            .collect();
        ranked_entries.sort_by(|(a, _), (b, _)| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.freq.cmp(&a.freq))
        });

        let mut ambiguous_high_score_tie = false;
        if let Some((top, top_trigram_boost)) = ranked_entries.first() {
            let second_score = ranked_entries.get(1).map(|(c, _)| c.score).unwrap_or(0.0);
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
                    let top_has_context =
                        top.bigram_boost >= 0.35 || *top_trigram_boost >= 0.35;
                    top.freq >= RARE_FUZZY_MIN_FREQ
                        || top_is_tech
                        || rules.is_recent_word(&top_lower)
                        || rules.is_personal_word(&top_lower)
                        || rules.trouble_word_boost(&top_lower) > 0.0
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
                    let ranked = ranked_entries.into_iter().map(|(c, _)| c).collect();
                    return (outcome, ranked);
                }
                if !collect_all {
                    ranked_entries.truncate(5);
                }
                let ranked = ranked_entries.into_iter().map(|(c, _)| c).collect();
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
        let ranked = ranked_entries.into_iter().map(|(c, _)| c).collect();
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
                        || habit_boost > 0.0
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
            let bg = self.lexicon.bigram_score_ids(m1.word_id, m2.word_id);
            if bg < 0.75 {
                continue;
            }
            let min_f = self
                .lexicon
                .effective_freq_meta(m1, config.dialect)
                .min(self.lexicon.effective_freq_meta(m2, config.dialect));
            let joined = format!("{w1} {w2}");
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
                                    let replacement = project_case(&merged, cap_first);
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
}
