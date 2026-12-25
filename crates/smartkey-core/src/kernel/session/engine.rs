use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::learner::{record_untouched_unknown, LearnEvent};
use crate::lexicon::PackLexicon;
use crate::store::{FlushPolicy, RuleStore};
use crate::traits::{
    EvalContext, ExternalPreeditAdapter, LanguagePlugin, PreeditSimulation, UserRuleView,
};
use crate::types::{AppProfile, Candidate, EvalOutcome, Explanation, LangId, MatchKind};

use super::registry::LexiconRegistry;
use super::state_machine::SmartKeySession;

#[derive(Debug, Clone)]
pub(crate) enum LexiconSource {
    AutoDefault,
    CustomDirs(Vec<PathBuf>),
    ExplicitInMemory,
}

type ReloadBuilderFn = fn(&[PathBuf], bool) -> (LexiconRegistry, Vec<(String, String)>);

/// Shared process-wide engine owning the zero-copy Layer 1 registry and comment-preserving `RuleStore`.
pub struct SmartKeyEngine {
    pub(super) registry: LexiconRegistry,
    pub(super) emitted_notices: BTreeSet<(String, String)>,
    pub(crate) lexicon_source: LexiconSource,
    pub(crate) custom_bundled_fallback: bool,
    pub(crate) reload_builder: Option<ReloadBuilderFn>,
    pub(crate) default_eval_lang: LangId,
    pub(crate) store: RuleStore,
}

impl SmartKeyEngine {
    pub fn from_registry(registry: LexiconRegistry, store: RuleStore) -> Self {
        let mut engine = Self {
            registry,
            emitted_notices: BTreeSet::new(),
            lexicon_source: LexiconSource::ExplicitInMemory,
            custom_bundled_fallback: false,
            reload_builder: None,
            default_eval_lang: LangId::en(),
            store,
        };
        let langs: Vec<String> = engine.registry.languages().map(str::to_string).collect();
        for lang in langs {
            if let Some(plugin) = engine.registry.plugin(&lang).cloned() {
                plugin.init_store(&mut engine.store);
            }
        }
        engine.refresh_plugin_authorities();
        engine
    }

    pub fn loaded_data_langs(&self) -> Vec<String> {
        self.registry.data_languages()
    }

    pub(crate) fn preedit_adapter_for(&self, lang: &str) -> Option<&dyn ExternalPreeditAdapter> {
        self.registry
            .plugin(lang)
            .and_then(|p| p.preedit_adapter())
    }

    pub(super) fn simulate_preedit_for(&self, lang: &str, raw_keys: &str) -> PreeditSimulation {
        if let Some(adapter) = self.preedit_adapter_for(lang) {
            adapter.simulate_word(raw_keys)
        } else {
            PreeditSimulation {
                preedit_before_break: raw_keys.to_string(),
                committed_at_break: raw_keys.to_string(),
                screen_chars: raw_keys.chars().count(),
                is_valid: false,
                is_composed: false,
                needs_restore_on_break: false,
            }
        }
    }

    pub(super) fn preedit_backspace_buf(&self, lang: &str, buf: &str) -> String {
        if let Some(adapter) = self.preedit_adapter_for(lang) {
            adapter.backspace_preedit_buf(buf)
        } else {
            let mut s = buf.to_string();
            s.pop();
            s
        }
    }

    pub(super) fn preedit_has_script_rune(&self, lang: &str, s: &str) -> bool {
        self.preedit_adapter_for(lang)
            .is_some_and(|a| a.has_script_rune(s))
    }

    pub(super) fn preedit_is_impossible_standalone(&self, lang: &str, s: &str) -> bool {
        self.preedit_adapter_for(lang)
            .is_some_and(|a| a.is_impossible_standalone(s))
    }

    pub(crate) fn is_preedit_dict_word(&self, lang: &str, lower: &str) -> bool {
        self.preedit_adapter_for(lang)
            .is_some_and(|a| a.is_dict_word(lower))
    }

    pub(crate) fn is_preedit_slang_word(&self, lang: &str, lower: &str) -> bool {
        self.preedit_adapter_for(lang)
            .is_some_and(|a| a.is_slang_word(lower))
    }

    pub(crate) fn lookup_preedit_shorthand(&self, lang: &str, lower: &str) -> Option<&str> {
        self.preedit_adapter_for(lang)
            .and_then(|a| a.lookup_shorthand(lower))
    }

    pub(crate) fn preedit_has_active_dict(&self, lang: &str) -> bool {
        self.preedit_adapter_for(lang)
            .is_some_and(|a| a.has_active_dict())
    }

    pub(super) fn refresh_plugin_authorities(&mut self) {
        let mut notices = Vec::new();
        for lang in self.registry.languages().collect::<Vec<_>>() {
            if let Some(adapter) = self.registry.plugin(lang).and_then(|p| p.preedit_adapter()) {
                adapter.sync_store_options(&self.store);
                notices.extend(adapter.refresh_authority());
            }
        }
        self.emit_notices(notices);
    }

    pub(crate) fn emit_notices(&mut self, notices: Vec<(String, String)>) {
        for (notice, detail) in notices {
            if self
                .emitted_notices
                .insert((notice.clone(), detail.clone()))
            {
                self.store.log_pack_notice(&notice, &detail);
            }
        }
    }

    pub fn reload_dicts(&mut self) -> bool {
        self.store.reload_if_modified();
        match self.lexicon_source.clone() {
            LexiconSource::ExplicitInMemory => {
                self.refresh_plugin_authorities();
                self.registry.languages().next().is_some()
            }
            LexiconSource::AutoDefault => {
                if let Some(builder) = self.reload_builder {
                    let dirs = LexiconRegistry::default_search_dirs();
                    let (registry, notices) = builder(&dirs, self.custom_bundled_fallback);
                    self.emit_notices(notices);
                    self.registry = registry;
                }
                self.refresh_plugin_authorities();
                self.registry.has_disk_pack() || self.registry.languages().next().is_some()
            }
            LexiconSource::CustomDirs(dirs) => {
                if let Some(builder) = self.reload_builder {
                    let (registry, notices) = builder(&dirs, self.custom_bundled_fallback);
                    self.emit_notices(notices);
                    self.registry = registry;
                }
                self.refresh_plugin_authorities();
                self.registry.has_disk_pack() || self.registry.languages().next().is_some()
            }
        }
    }

    pub fn registry(&self) -> &LexiconRegistry {
        &self.registry
    }

    pub fn lexicon(&self) -> Option<&PackLexicon> {
        self.registry.lexicon("en")
    }

    pub fn lexicon_for(&self, lang: &str) -> Option<&PackLexicon> {
        self.registry.lexicon(lang)
    }

    pub fn store(&self) -> &RuleStore {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut RuleStore {
        &mut self.store
    }

    /// Releases a window's `SessionRuntimeSlot` when the host closes that InputContext.
    pub fn release_session(&mut self, session_id: u64) {
        self.store.release_session(session_id);
    }

    /// Clones `session` with a freshly allocated `session_id` and copies its runtime shields/blocks/cooldowns.
    pub fn clone_session(&mut self, session: &SmartKeySession) -> SmartKeySession {
        let cloned = session.clone();
        self.store
            .clone_session_slot(session.session_id(), cloned.session_id());
        cloned
    }

    /// Returns the active `FlushPolicy` for `learner_state.json`.
    pub fn flush_policy(&self) -> FlushPolicy {
        self.store.flush_policy()
    }

    /// Sets the `FlushPolicy` (`Immediate` or off-thread coalescing `Deferred`).
    pub fn set_flush_policy(&mut self, policy: FlushPolicy) {
        self.store.set_flush_policy(policy);
    }

    /// Waits until all enqueued deferred `learner_state.json` flushes complete.
    pub fn flush_now(&mut self) -> std::io::Result<()> {
        self.store.flush_now()
    }

    pub fn is_telex_passthrough(&self, raw_ascii: &str) -> bool {
        self.store
            .compiled()
            .telex_passthrough
            .contains(&raw_ascii.to_lowercase())
    }

    pub(super) fn is_known_english_or_personal_for_passthrough(&self, lower: &str) -> bool {
        if lower.len() < 2 || !lower.is_ascii() {
            return false;
        }
        if self.store.is_lang_only_personal_word("vi", lower)
            || self.is_preedit_slang_word("vi", lower)
        {
            return false;
        }
        if self.store.compiled().personal_dict.contains(lower) {
            return true;
        }
        let dialect = self.store.scorer_config().dialect;
        self.lexicon()
            .and_then(|lex| lex.lookup_word(lower))
            .is_some_and(|m| m.is_valid_for_dialect(dialect))
    }

    /// Returns true if a composed preedit syllable should be restored to raw ASCII `token`
    /// via explicit `telex_passthrough`, impossible standalone syllable check,
    /// or the bilingual English-Sentence Momentum Shield.
    pub fn should_passthrough_telex(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        composed_lower: &str,
    ) -> bool {
        self.should_passthrough_telex_with_momentum(token, ctx, composed_lower, 0.0)
    }

    pub fn should_passthrough_telex_with_momentum(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        composed_lower: &str,
        clause_log_odds: f32,
    ) -> bool {
        let lower = token.to_lowercase();
        if self.store.is_pair_blocked(&lower, &lower)
            || self.store.is_pair_blocked(composed_lower, &lower)
        {
            return false;
        }
        if self.is_telex_passthrough(token) {
            return true;
        }

        if self.preedit_is_impossible_standalone("vi", composed_lower)
            && self.is_known_english_or_personal_for_passthrough(&lower)
        {
            return true;
        }

        if ctx.prev_word.is_none()
            && ctx.at_sentence_start
            && matches!(token, "If" | "Of" | "Or")
            && !self.store.is_lang_only_personal_word("vi", &lower)
        {
            return true;
        }

        if self.store.is_lang_only_personal_word("vi", &lower) {
            return false;
        }
        let dialect = self.store.scorer_config().dialect;
        let Some(lex) = self.lexicon() else {
            return false;
        };
        if !token.is_ascii() || !(2..=6).contains(&lower.len()) {
            return false;
        }
        let Some(cur_meta) = lex.lookup_word(&lower) else {
            return false;
        };
        if !cur_meta.is_valid_for_dialect(dialect) || cur_meta.effective_freq(dialect) < 155 {
            return false;
        }
        let is_core_telex_collision = matches!(
            lower.as_str(),
            "of" | "is" | "as" | "or" | "if" | "was" | "has" | "for" | "her" | "his" | "our"
        );

        let prev_lower = ctx
            .prev_word
            .map(|p| p.trim().to_lowercase())
            .filter(|p| !p.is_empty());
        let prev_is_vi = prev_lower
            .as_deref()
            .is_some_and(|p| self.is_preedit_dict_word("vi", p) || self.is_preedit_slang_word("vi", p));
        let prev_is_english = prev_lower.as_deref().is_some_and(|p| {
            p.is_ascii()
                && !prev_is_vi
                && (self.store.compiled().personal_dict.contains(p)
                    || lex
                        .lookup_word(p)
                        .is_some_and(|m| m.is_valid_for_dialect(dialect)))
        });

        if prev_is_english {
            let prev = prev_lower.as_deref().unwrap_or("");
            let bg = lex.bigram_score(prev, &lower);
            if clause_log_odds <= -2.0 {
                return is_core_telex_collision && bg >= 0.20;
            }
            return is_core_telex_collision || bg >= 0.05;
        }

        clause_log_odds >= 1.5
            && !prev_is_vi
            && (is_core_telex_collision || cur_meta.effective_freq(dialect) >= 170)
    }

    pub fn evaluate_token(&self, token: &str, ctx: &EvalContext<'_>) -> EvalOutcome {
        self.evaluate_token_internal_with_config(token, ctx, self.store.scorer_config(), true)
    }

    pub fn evaluate_token_with_config(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
    ) -> EvalOutcome {
        self.evaluate_token_internal_with_config(token, ctx, config, true)
    }

    pub(super) fn evaluate_token_internal_with_config(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_active_on_word: bool,
    ) -> EvalOutcome {
        self.evaluate_token_in_session(
            0,
            self.default_eval_lang.as_str(),
            token,
            ctx,
            config,
            lotus_active_on_word,
        )
    }

    pub fn evaluate_token_for_lang_with_config(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_active_on_word: bool,
    ) -> EvalOutcome {
        self.evaluate_token_in_session(0, lang, token, ctx, config, lotus_active_on_word)
    }

    pub fn evaluate_token_for_lang_with_config_and_momentum(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_active_on_word: bool,
        clause_log_odds: f32,
    ) -> EvalOutcome {
        self.view_for_session(0).evaluate_token_with_momentum(
            lang,
            token,
            ctx,
            config,
            lotus_active_on_word,
            clause_log_odds,
        )
    }

    pub fn evaluate_token_in_session(
        &self,
        session_id: u64,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_active_on_word: bool,
    ) -> EvalOutcome {
        self.view_for_session(session_id)
            .evaluate_token_with_momentum(lang, token, ctx, config, lotus_active_on_word, 0.0)
    }

    pub fn view_for_session(&self, session_id: u64) -> EngineView<'_> {
        EngineView {
            engine: self,
            session_id,
        }
    }

    pub fn as_view(&self) -> EngineView<'_> {
        EngineView {
            engine: self,
            session_id: 0,
        }
    }

    pub(super) fn evaluate_user_rules_only(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        rules: &dyn UserRuleView,
    ) -> EvalOutcome {
        if let Some(snip) = rules.lookup_snippet(token) {
            return EvalOutcome::Autocorrect {
                replacement: snip.to_string(),
                kind: MatchKind::UserSnippet,
                score: 10.0,
                margin: 10.0,
            };
        }
        let lower = token.to_lowercase();
        if let Some(prev) = ctx.prev_word {
            let prev_lower = prev.to_lowercase();
            if let Some(target) = rules.lookup_context_rule(&prev_lower, &lower) {
                if !rules.is_pair_blocked(&lower, &target.to_lowercase()) {
                    return EvalOutcome::Autocorrect {
                        replacement: target.to_string(),
                        kind: MatchKind::UserContextRule,
                        score: 9.0,
                        margin: 9.0,
                    };
                }
            }
        }
        if let Some(target) = rules.lookup_correction(&lower) {
            if !rules.is_pair_blocked(&lower, &target.to_lowercase()) {
                return EvalOutcome::Autocorrect {
                    replacement: target.to_string(),
                    kind: MatchKind::UserCorrectionRule,
                    score: 8.5,
                    margin: 8.5,
                };
            }
        }
        let known = rules.is_personal_word(&lower);
        EvalOutcome::Unchanged {
            reason: if known {
                MatchKind::ValidWord
            } else {
                MatchKind::Bypass
            },
            do_not_learn: known,
        }
    }

    pub(super) fn evaluate_preedit_lang_with_momentum(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        rules: &dyn UserRuleView,
        (lotus_composing, clause_log_odds): (bool, f32),
    ) -> EvalOutcome {
        if let outcome @ EvalOutcome::Autocorrect { .. } =
            self.evaluate_user_rules_only(token, ctx, rules)
        {
            return outcome;
        }

        let Some(adapter) = self.preedit_adapter_for(lang) else {
            return EvalOutcome::Unchanged {
                reason: MatchKind::Bypass,
                do_not_learn: false,
            };
        };

        let lower = token.to_lowercase();
        let sim = adapter.simulate_word(token);
        let sentence_cap =
            ctx.at_sentence_start && !ctx.suppress_sentence_cap && config.auto_capitalize_sentence;

        if config.expand_shorthand {
            let char_len = token.chars().count();
            let is_all_caps_acronym = char_len >= 2
                && token
                    .chars()
                    .all(|c| !c.is_alphabetic() || c.is_uppercase());
            let is_single_upper_initial = char_len == 1
                && token.chars().next().is_some_and(char::is_uppercase)
                && !ctx.at_sentence_start;

            if !is_all_caps_acronym && !is_single_upper_initial {
                let committed_lower = sim.committed_at_break.to_lowercase();
                let exp = adapter.lookup_shorthand(&lower).or_else(|| {
                    if lotus_composing && committed_lower != lower {
                        adapter.lookup_shorthand(&committed_lower)
                    } else {
                        None
                    }
                });
                if let Some(expansion) = exp {
                    let exp_lower = expansion.to_lowercase();
                    if !rules.is_pair_blocked(&lower, &exp_lower)
                        && !rules.is_pair_blocked(&committed_lower, &exp_lower)
                    {
                        return EvalOutcome::Autocorrect {
                            replacement: crate::casing::project_shorthand_case(
                                token,
                                expansion,
                                sentence_cap,
                            ),
                            kind: MatchKind::ShorthandExpansion,
                            score: 9.4,
                            margin: 9.4,
                        };
                    }
                }
            }
        }

        if (lotus_composing && sim.is_valid)
            || adapter.is_dict_word(&lower)
            || adapter.is_slang_word(&lower)
        {
            let composed_lower = sim.committed_at_break.to_lowercase();
            if lotus_composing
                && sim.is_composed
                && self.should_passthrough_telex_with_momentum(
                    token,
                    ctx,
                    &composed_lower,
                    clause_log_odds,
                )
            {
                return EvalOutcome::Autocorrect {
                    replacement: token.to_string(),
                    kind: MatchKind::UserCorrectionRule,
                    score: 9.5,
                    margin: 9.5,
                };
            }
            if sentence_cap && ((lotus_composing && sim.is_valid) || adapter.is_dict_word(&lower)) {
                let base = if lotus_composing {
                    sim.committed_at_break.as_str()
                } else {
                    token
                };
                if !base.is_empty() && base.chars().all(|c| c.is_alphabetic() && c.is_lowercase()) {
                    let cap = crate::casing::project_case(base, true);
                    if cap != base
                        && !rules.is_pair_blocked(&base.to_lowercase(), &cap.to_lowercase())
                    {
                        return EvalOutcome::Autocorrect {
                            replacement: cap,
                            kind: MatchKind::ShiftSlip,
                            score: 3.5,
                            margin: 3.5,
                        };
                    }
                }
            }
            return EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: (lotus_composing && (sim.is_valid || sim.is_composed))
                    || adapter.is_dict_word(&lower)
                    || adapter.is_slang_word(&lower)
                    || rules.is_personal_word(&lower),
            };
        }

        let dialect = self.store.scorer_config().dialect;
        let screen_lower = sim.preedit_before_break.to_lowercase();
        let is_lexicon_english_raw = self
            .lexicon()
            .and_then(|lex| lex.lookup_word(&lower))
            .is_some_and(|meta| meta.is_valid_for_dialect(dialect));
        let is_lexicon_english_screen = lotus_composing
            && self
                .lexicon()
                .and_then(|lex| lex.lookup_word(&screen_lower))
                .is_some_and(|meta| meta.is_valid_for_dialect(dialect));
        let is_known_isolated_raw =
            is_lexicon_english_raw || self.store.is_lang_only_personal_word(lang, &lower);
        let is_known_isolated_screen = lotus_composing
            && (is_lexicon_english_screen
                || self.store.is_lang_only_personal_word(lang, &screen_lower));
        let is_known_isolated = is_known_isolated_raw || is_known_isolated_screen;

        if lotus_composing && is_known_isolated_raw && sim.preedit_before_break != token {
            return EvalOutcome::Autocorrect {
                replacement: token.to_string(),
                kind: MatchKind::ValidWord,
                score: 9.5,
                margin: 9.5,
            };
        }

        let can_rescue =
            lotus_composing || (!sim.is_composed && sim.preedit_before_break == token);
        if can_rescue && !is_known_isolated {
            if let Some(EvalOutcome::Autocorrect {
                replacement,
                kind,
                score,
                margin,
            }) = adapter.evaluate_boundary_commit(token, &sim.committed_at_break, ctx.prev_word)
            {
                if !rules.is_pair_blocked(&lower, &replacement.to_lowercase()) {
                    let has_midword_rune = sim.needs_restore_on_break || sim.is_composed;
                    if !has_midword_rune && !adapter.has_diacritic_or_mark(&replacement) {
                        if let Some(en_plugin) = self.registry.plugin("en") {
                            if let outcome @ EvalOutcome::Autocorrect {
                                kind: en_kind,
                                score: en_score,
                                ..
                            } = en_plugin.evaluate(token, ctx, config, rules)
                            {
                                let min_en_score = if en_kind == MatchKind::FuzzyLexicon {
                                    0.48
                                } else {
                                    0.34
                                };
                                if en_score >= min_en_score
                                    && !(token.chars().count() <= 3
                                        && en_kind == MatchKind::FuzzyLexicon)
                                {
                                    return outcome;
                                }
                            }
                        }
                    }
                    let mut final_rep = replacement;
                    if sentence_cap && token.chars().all(|c| c.is_alphabetic() && c.is_lowercase())
                    {
                        let capped = crate::casing::project_case(&final_rep, true);
                        if !rules.is_pair_blocked(&lower, &capped.to_lowercase()) {
                            final_rep = capped;
                        }
                    }
                    return EvalOutcome::Autocorrect {
                        replacement: final_rep,
                        kind,
                        score,
                        margin,
                    };
                }
            }
        }

        if lotus_composing && sim.screen_chars != token.chars().count() {
            return EvalOutcome::Unchanged {
                reason: if is_known_isolated {
                    MatchKind::ValidWord
                } else {
                    MatchKind::Bypass
                },
                do_not_learn: is_known_isolated,
            };
        }

        if let Some(en_plugin) = self.registry.plugin("en") {
            let outcome = en_plugin.evaluate(token, ctx, config, rules);
            if token.chars().count() <= 3
                && matches!(
                    outcome,
                    EvalOutcome::Autocorrect {
                        kind: MatchKind::FuzzyLexicon,
                        ..
                    }
                )
            {
                return EvalOutcome::Unchanged {
                    reason: MatchKind::Bypass,
                    do_not_learn: false,
                };
            }
            return outcome;
        }

        EvalOutcome::Unchanged {
            reason: if is_known_isolated {
                MatchKind::ValidWord
            } else {
                MatchKind::Bypass
            },
            do_not_learn: is_known_isolated,
        }
    }

    pub fn explain_token(&self, token: &str, ctx: &EvalContext<'_>) -> Explanation {
        self.explain_token_for_lang("en", token, ctx)
    }

    pub fn explain_token_for_lang(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
    ) -> Explanation {
        self.explain_token_for_lang_with_config(lang, token, ctx, self.store.scorer_config())
    }

    pub fn explain_token_with_config(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
    ) -> Explanation {
        self.explain_token_for_lang_with_config("en", token, ctx, config)
    }

    pub fn explain_token_for_lang_with_config(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
    ) -> Explanation {
        let rules = self.store.view_for_session(lang, 0);
        if let Some(adapter) = self.preedit_adapter_for(lang) {
            if !adapter.is_enabled(&self.store) {
                return Explanation {
                    input: token.to_string(),
                    prev_word: ctx.prev_word.map(str::to_string),
                    boundary_punct: ctx.boundary_punct,
                    outcome: self.evaluate_user_rules_only(token, ctx, &rules),
                    top_candidates: Vec::new(),
                };
            }
            let outcome =
                self.evaluate_token_for_lang_with_config(lang, token, ctx, config, true);
            let mut top_candidates = Vec::new();
            if let EvalOutcome::Autocorrect {
                ref replacement,
                kind: kind @ (MatchKind::VietnameseTelexRescue | MatchKind::ShorthandExpansion),
                score,
                ..
            } = outcome
            {
                top_candidates.push(Candidate {
                    replacement: replacement.clone(),
                    score,
                    edit_cost: 1.0,
                    freq: 250,
                    bigram_boost: 0.0,
                    kind,
                });
            }
            return Explanation {
                input: token.to_string(),
                prev_word: ctx.prev_word.map(str::to_string),
                boundary_punct: ctx.boundary_punct,
                outcome,
                top_candidates,
            };
        }

        if let Some(plugin) = self.registry.plugin(lang) {
            return plugin.explain(token, ctx, config, &rules);
        }
        Explanation {
            input: token.to_string(),
            prev_word: ctx.prev_word.map(str::to_string),
            boundary_punct: ctx.boundary_punct,
            outcome: self.evaluate_token_for_lang_with_config(lang, token, ctx, config, false),
            top_candidates: Vec::new(),
        }
    }

    /// Records an untouched unknown word into Layer 2 (`3x -> personal_dict`), skipping raw
    /// unswitched preedit syllables when typing without prior undo confirmation.
    pub fn record_untouched_unknown_token(&mut self, lang: &LangId, word: &str) -> LearnEvent {
        if let Some(adapter) = self.preedit_adapter_for(lang.as_str()) {
            let trimmed = word.trim();
            let lower = trimmed.to_lowercase();
            if trimmed.is_ascii() && !adapter.is_dict_word(&lower) && !adapter.is_slang_word(&lower)
            {
                let undo_prefix = format!("{}:{lower}->", lang.as_str());
                let has_prior_undo = self
                    .store
                    .state()
                    .staged_undo_keep
                    .iter()
                    .any(|(k, &v)| v >= 1 && k.starts_with(&undo_prefix));
                if !has_prior_undo {
                    let sim = adapter.simulate_word(&lower);
                    if sim.is_valid && sim.is_composed {
                        return LearnEvent::None;
                    }
                }
            }
        } else if lang.as_str() == "en" {
            let trimmed = word.trim();
            let lower = trimmed.to_lowercase();
            if trimmed.len() >= 4
                && trimmed.is_ascii()
                && !self.store.is_personal_word(&lower)
                && !self
                    .registry
                    .lexicon("en")
                    .is_some_and(|l| l.contains_any_variant_or_elided(&lower))
            {
                let undo_prefix = format!("en:{lower}->");
                let has_prior_undo = self
                    .store
                    .state()
                    .staged_undo_keep
                    .iter()
                    .any(|(k, &v)| v >= 1 && k.starts_with(&undo_prefix));
                if !has_prior_undo
                    && self
                        .preedit_adapter_for("vi")
                        .is_some_and(|a| a.is_composed_or_rescuable(&lower))
                {
                    return LearnEvent::None;
                }
            }
        }
        let Some(lex) = self.registry.lexicon(lang.as_str()) else {
            return LearnEvent::None;
        };
        record_untouched_unknown(&mut self.store, Some(lex), lang, word)
    }

    pub(super) fn plugin_for(&self, lang: &str) -> Option<&dyn LanguagePlugin> {
        self.registry.plugin(lang).map(|p| p.as_ref())
    }
}

/// Read-only view of `SmartKeyEngine` scoped to a specific session ID for pure evaluation.
pub struct EngineView<'a> {
    engine: &'a SmartKeyEngine,
    session_id: u64,
}

impl<'a> EngineView<'a> {
    pub fn store(&self) -> &RuleStore {
        &self.engine.store
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn evaluate_token_with_momentum(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_active_on_word: bool,
        clause_log_odds: f32,
    ) -> EvalOutcome {
        if !self.engine.store.compiled().enabled
            || ctx.profile == AppProfile::Bypass
            || ctx.in_markdown_code
        {
            return EvalOutcome::Unchanged {
                reason: MatchKind::Bypass,
                do_not_learn: true,
            };
        }

        let rules = self.engine.store.view_for_session(lang, self.session_id);
        if let Some(adapter) = self.engine.preedit_adapter_for(lang) {
            if adapter.is_enabled(&self.engine.store) {
                return self.engine.evaluate_preedit_lang_with_momentum(
                    lang,
                    token,
                    ctx,
                    config,
                    &rules,
                    (lotus_active_on_word, clause_log_odds),
                );
            }
            return self.engine.evaluate_user_rules_only(token, ctx, &rules);
        }

        if let Some(plugin) = self.engine.plugin_for(lang) {
            return plugin.evaluate(token, ctx, config, &rules);
        }

        self.engine.evaluate_user_rules_only(token, ctx, &rules)
    }

    pub fn explain_token_for_lang(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
    ) -> Explanation {
        self.engine.explain_token_for_lang(lang, token, ctx)
    }
}
