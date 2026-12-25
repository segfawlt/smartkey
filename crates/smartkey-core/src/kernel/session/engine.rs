use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::learner::{record_untouched_unknown, LearnEvent};
use crate::lexicon::PackLexicon;
#[cfg(feature = "lang-latin")]
use crate::scorer::LatinScorer;
use crate::store::{FlushPolicy, RuleStore};
#[cfg(feature = "lang-latin")]
use crate::traits::LanguageScorer;
use crate::traits::{EvalContext, UserRuleView};
use crate::types::{AppProfile, Candidate, EvalOutcome, Explanation, LangId, MatchKind};

use super::registry::LexiconRegistry;
use super::state_machine::SmartKeySession;
use super::vi_telex;

#[derive(Debug, Clone)]
pub(super) enum LexiconSource {
    AutoDefault,
    CustomDirs(Vec<PathBuf>),
    ExplicitInMemory,
}

/// Shared process-wide engine owning the zero-copy Layer 1 registry and comment-preserving `RuleStore`.
pub struct SmartKeyEngine {
    pub(super) registry: LexiconRegistry,
    pub(super) vi_runtime_syllables: Option<Vec<Box<str>>>,
    #[cfg(feature = "lang-vi")]
    pub(super) runtime_lotus_options: Option<vi_telex::LotusOptions>,
    pub(super) emitted_notices: BTreeSet<(String, String)>,
    pub(super) lexicon_source: LexiconSource,
    pub(super) custom_bundled_fallback: bool,
    pub(super) store: RuleStore,
}

impl SmartKeyEngine {
    #[cfg(feature = "lang-latin")]
    pub fn new(scorer: Option<LatinScorer>, store: RuleStore) -> Self {
        let mut registry = LexiconRegistry::new();
        if let Some(s) = scorer {
            let lang = s.lexicon().header().lang.clone();
            registry.insert(lang, s);
        }
        Self::from_registry(registry, store)
    }

    pub fn from_registry(registry: LexiconRegistry, store: RuleStore) -> Self {
        let mut engine = Self {
            registry,
            vi_runtime_syllables: None,
            #[cfg(feature = "lang-vi")]
            runtime_lotus_options: None,
            emitted_notices: BTreeSet::new(),
            lexicon_source: LexiconSource::ExplicitInMemory,
            custom_bundled_fallback: cfg!(any(feature = "bundled-en", feature = "bundled-vi")),
            store,
        };
        engine.refresh_vi_authority();
        engine
    }

    pub fn new_from_dirs(dirs: &[PathBuf], bundled_fallback: bool, store: RuleStore) -> Self {
        let (registry, notices) = LexiconRegistry::scan_dirs(dirs, bundled_fallback);
        let mut engine = Self::from_registry(registry, store);
        engine.lexicon_source = LexiconSource::CustomDirs(dirs.to_vec());
        engine.custom_bundled_fallback = bundled_fallback;
        engine.emit_notices(notices);
        engine
    }

    pub fn new_with_dict_dirs(
        dirs: Vec<PathBuf>,
        store: RuleStore,
        bundled_fallback: bool,
    ) -> Self {
        Self::new_from_dirs(&dirs, bundled_fallback, store)
    }

    pub fn loaded_data_langs(&self) -> Vec<String> {
        self.registry.data_languages()
    }

    #[cfg(feature = "lang-vi")]
    pub fn set_runtime_lotus_options(&mut self, opts: Option<vi_telex::LotusOptions>) {
        self.runtime_lotus_options = opts;
    }

    #[cfg(feature = "lang-vi")]
    pub fn effective_lotus_options(&self) -> vi_telex::LotusOptions {
        self.runtime_lotus_options
            .unwrap_or_else(|| self.store.lotus_options())
    }

    #[cfg(not(feature = "lang-vi"))]
    pub(super) fn effective_lotus_options(&self) -> vi_telex::LotusOptions {
        vi_telex::LotusOptions
    }

    pub fn has_vi_pack(&self) -> bool {
        !self.active_vi_syllables().is_empty()
    }

    #[cfg(feature = "bundled-en")]
    pub fn new_bundled(store: RuleStore) -> Result<Self, crate::lexicon::LexiconError> {
        let mut registry = LexiconRegistry::new();
        let scorer = LatinScorer::new_bundled()?;
        registry.insert("en", scorer);
        #[cfg(feature = "bundled-vi")]
        if let Ok(vi_lex) = PackLexicon::from_bundled_vi() {
            registry.insert_pack("vi", vi_lex);
        }
        Ok(Self::from_registry(registry, store))
    }

    #[cfg(feature = "bundled-en")]
    pub fn in_memory_default() -> Result<Self, crate::lexicon::LexiconError> {
        Self::new_bundled(RuleStore::in_memory(crate::store::Preset::Balanced))
    }

    pub fn new_auto(store: RuleStore) -> Self {
        let (registry, notices) = LexiconRegistry::load_default();
        let mut engine = Self::from_registry(registry, store);
        engine.lexicon_source = LexiconSource::AutoDefault;
        engine.emit_notices(notices);
        engine
    }

    pub(super) fn refresh_vi_authority(&mut self) {
        self.vi_runtime_syllables = None;
        let Some(path) = vi_telex::resolve_lotus_dict_path() else {
            return;
        };
        let Some(lotus_syls) = vi_telex::load_lotus_dict_from_path(&path) else {
            return;
        };
        if let Some(vi_pack) = self.registry.lexicon("vi") {
            let pack_syls = vi_pack.syllable_dict();
            if !pack_syls.is_empty() {
                let (added, removed) = vi_telex::diff_syllable_sets(&lotus_syls, pack_syls);
                if added > 0 || removed > 0 {
                    self.emit_notices(vec![(
                        "lotus_dict_drift".to_string(),
                        format!(
                            "{} (+{added} -{removed} syllables vs vi pack)",
                            path.display()
                        ),
                    )]);
                }
            }
        }
        self.vi_runtime_syllables = Some(lotus_syls);
    }

    pub(super) fn active_vi_syllables(&self) -> &[Box<str>] {
        if let Some(syls) = &self.vi_runtime_syllables {
            return syls;
        }
        if let Some(vi_lex) = self.registry.lexicon("vi") {
            let syls = vi_lex.syllable_dict();
            if !syls.is_empty() {
                return syls;
            }
        }
        crate::lexicon::bundled_vi_lexicon()
            .map(PackLexicon::syllable_dict)
            .unwrap_or(&[])
    }

    pub(super) fn active_vi_pack(&self) -> Option<&PackLexicon> {
        match self.registry.lexicon("vi") {
            Some(lex) => Some(lex),
            None => crate::lexicon::bundled_vi_lexicon(),
        }
    }

    pub fn is_vi_dict_word(&self, lower: &str) -> bool {
        vi_telex::is_dict_word_in(self.active_vi_syllables(), lower)
    }

    pub fn is_vi_slang_word(&self, lower: &str) -> bool {
        !lower.is_empty()
            && self
                .active_vi_pack()
                .is_some_and(|l| l.is_slang_word(lower) || l.lookup_shorthand(lower).is_some())
    }

    pub fn lookup_vi_shorthand(&self, lower: &str) -> Option<&str> {
        if lower.is_empty() {
            return None;
        }
        self.active_vi_pack()?.lookup_shorthand(lower)
    }

    pub(super) fn simulate_vi_lotus(
        &self,
        raw_keys: &str,
        opts: vi_telex::LotusOptions,
    ) -> vi_telex::LotusSimulation {
        vi_telex::simulate_lotus_word_with_dict(raw_keys, opts, self.active_vi_syllables())
    }

    pub(super) fn rescue_vi_telex(
        &self,
        raw_keys: &str,
        opts: vi_telex::LotusOptions,
        prev_vi: Option<&str>,
    ) -> Option<vi_telex::TelexRescue> {
        vi_telex::rescue_telex_typo_ranked_with_dict(
            raw_keys,
            opts,
            self.active_vi_syllables(),
            self.active_vi_pack(),
            prev_vi,
        )
    }

    pub(super) fn emit_notices(&mut self, notices: Vec<(String, String)>) {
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
        match &self.lexicon_source {
            LexiconSource::ExplicitInMemory => {
                self.refresh_vi_authority();
                self.registry.languages().next().is_some()
            }
            LexiconSource::AutoDefault => {
                let (registry, notices) = LexiconRegistry::load_default();
                self.emit_notices(notices);
                self.registry = registry;
                self.refresh_vi_authority();
                self.registry.has_disk_pack() || self.registry.languages().next().is_some()
            }
            LexiconSource::CustomDirs(dirs) => {
                let dirs = dirs.clone();
                let (registry, notices) =
                    LexiconRegistry::scan_dirs(&dirs, self.custom_bundled_fallback);
                self.emit_notices(notices);
                self.registry = registry;
                self.refresh_vi_authority();
                self.registry.has_disk_pack() || self.registry.languages().next().is_some()
            }
        }
    }

    pub fn registry(&self) -> &LexiconRegistry {
        &self.registry
    }

    #[cfg(feature = "lang-latin")]
    pub fn scorer(&self) -> Option<&LatinScorer> {
        self.registry.scorer("en")
    }

    pub fn lexicon(&self) -> Option<&PackLexicon> {
        self.registry.lexicon("en")
    }

    #[cfg(feature = "lang-latin")]
    pub fn scorer_for(&self, lang: &str) -> Option<&LatinScorer> {
        self.registry.scorer(lang)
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
        if self.store.is_lang_only_personal_word("vi", lower) || self.is_vi_slang_word(lower) {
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

    /// Returns true if a Lotus-composed Vietnamese syllable (`"ò"` from `"of"`, `"í"` from `"is"`,
    /// `"ảu"` from `"aur"`) should be restored to raw ASCII `token` via explicit `telex_passthrough`,
    /// Tier 1 impossible standalone Vietnamese syllables (`"ắ"` from `"aws"`),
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

        // Tier 1: phonologically impossible toned open `ă`/`â` syllables (`ắ`, `ằ`, `ấ`, ...)
        // that come from a known English/tech/personal word (`aws`) auto-restore to raw ASCII
        // in any context without requiring manual `telex_passthrough` entry.
        if vi_telex::is_impossible_standalone_vi_syllable(composed_lower)
            && self.is_known_english_or_personal_for_passthrough(&lower)
        {
            return true;
        }

        // Safe sentence-start TitleCase passthrough for English words whose Telex-composed
        // lowercase forms (`ò`, `ì`, `ỏ`) are not standalone Vietnamese sentence starters.
        // (`As` -> `Á`, `Is` -> `Í`, `Was` -> `Ứa`, `Has` -> `Há`, `His` -> `Hí` stay
        // Vietnamese at sentence start because those are real Vietnamese sentence starters.)
        if ctx.prev_word.is_none()
            && ctx.at_sentence_start
            && matches!(token, "If" | "Of" | "Or")
            && !self.store.is_lang_only_personal_word("vi", &lower)
        {
            return true;
        }

        // Rolling 10-word EN/VI clause log-odds momentum: strong Vietnamese clause suppresses
        // marginal English passthrough unless backed by a strong English bigram.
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
            .is_some_and(|p| self.is_vi_dict_word(p) || self.is_vi_slang_word(p));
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

        // Strong positive EN clause momentum bridges across neutral intervening words (numbers, OOVs).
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
        self.evaluate_token_in_session(0, "en", token, ctx, config, lotus_active_on_word)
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

    pub(super) fn evaluate_vi_lotus_token_with_momentum(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_composing: bool,
        rules: &dyn UserRuleView,
        clause_log_odds: f32,
    ) -> EvalOutcome {
        // 1. User explicit rules (`[snippets]`, `[context_corrections]`, `[corrections]`, `[lang.vi.corrections]`)
        if let EvalOutcome::Autocorrect {
            replacement,
            kind,
            score,
            margin,
        } = self.evaluate_user_rules_only(token, ctx, rules)
        {
            return EvalOutcome::Autocorrect {
                replacement,
                kind,
                score,
                margin,
            };
        }

        let lower = token.to_lowercase();
        let lotus_opts = self.effective_lotus_options();
        let sim = self.simulate_vi_lotus(token, lotus_opts);
        let sentence_cap =
            ctx.at_sentence_start && !ctx.suppress_sentence_cap && config.auto_capitalize_sentence;

        // 1b. Built-in Vietnamese Shorthand Auto-Expansion (`ko -> không`, `dc -> được`, `ntn -> như thế nào`)
        //     Enabled when `expand_shorthand = true` (default). `1x BackSpace` reverts the entire expanded
        //     phrase back to the raw shorthand trigger (`is_snippet = true` when expansion contains spaces).
        if config.expand_shorthand {
            let char_len = token.chars().count();
            let is_all_caps_acronym = char_len >= 2
                && token
                    .chars()
                    .all(|c| !c.is_alphabetic() || c.is_uppercase());
            // For 1-char Vietnamese shorthand (`j -> gì`, `k -> không`, `h -> giờ`, `r -> rồi`, `uh / u -> ừ`),
            // skip uppercase single letters mid-sentence (`J`, `S`, `H`) so middle initials are untouched.
            let is_single_upper_initial = char_len == 1
                && token.chars().next().is_some_and(char::is_uppercase)
                && !ctx.at_sentence_start;

            if !is_all_caps_acronym && !is_single_upper_initial {
                let committed_lower = sim.committed_at_break.to_lowercase();
                let exp = self.lookup_vi_shorthand(&lower).or_else(|| {
                    if lotus_composing && committed_lower != lower {
                        self.lookup_vi_shorthand(&committed_lower)
                    } else {
                        None
                    }
                });
                if let Some(expansion) = exp {
                    let exp_lower = expansion.to_lowercase();
                    if !rules.is_pair_blocked(&lower, &exp_lower)
                        && !rules.is_pair_blocked(&committed_lower, &exp_lower)
                    {
                        let cap_initial = ctx.at_sentence_start
                            && !ctx.suppress_sentence_cap
                            && config.auto_capitalize_sentence;
                        return EvalOutcome::Autocorrect {
                            replacement: crate::casing::project_shorthand_case(
                                token,
                                expansion,
                                cap_initial,
                            ),
                            kind: MatchKind::ShorthandExpansion,
                            score: 9.4,
                            margin: 9.4,
                        };
                    }
                }
            }
        }

        // 2. If Lotus composed this into Vietnamese, or if it is a valid Vietnamese syllable
        //    (including toneless Vietnamese words like `anh`, `em`, `nha`, `con`, `cho`) or
        //    conversational Vietnamese slang (`ib`, `rep`, `onl`, `uk`, `uhm`, `okela`, `bt`, `nc`):
        if (lotus_composing && sim.is_valid_vietnamese)
            || self.is_vi_dict_word(&lower)
            || self.is_vi_slang_word(&lower)
        {
            let composed_lower = sim.committed_at_break.to_lowercase();
            if lotus_composing
                && sim.is_composed_vietnamese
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
            if sentence_cap && ((lotus_composing && sim.is_valid_vietnamese) || self.is_vi_dict_word(&lower))
            {
                let base = if lotus_composing {
                    sim.committed_at_break.as_str()
                } else {
                    token
                };
                if !base.is_empty() && base.chars().all(|c| c.is_alphabetic() && c.is_lowercase()) {
                    let cap = crate::casing::project_case(base, true);
                    if cap != base
                        && !rules
                            .is_pair_blocked(&base.to_lowercase(), &cap.to_lowercase())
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
                do_not_learn: (lotus_composing
                    && (sim.is_valid_vietnamese || sim.is_composed_vietnamese))
                    || self.is_vi_dict_word(&lower)
                    || self.is_vi_slang_word(&lower)
                    || rules.is_personal_word(&lower),
            };
        }

        // 3. Valid English word shield (`personal_dict` + `EnglishLexicon` on both raw keys and
        //    Lotus's on-screen preedit after 3-key Telex escape like `seee -> see`, `tooo -> too`):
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
        let is_known_vi_isolated_raw =
            is_lexicon_english_raw || self.store.is_lang_only_personal_word("vi", &lower);
        let is_known_vi_isolated_screen = lotus_composing
            && (is_lexicon_english_screen
                || self.store.is_lang_only_personal_word("vi", &screen_lower));
        let is_known_vi_isolated = is_known_vi_isolated_raw || is_known_vi_isolated_screen;

        // If the user typed a valid English word containing doubled Telex keys (`issue`, `off`,
        // `boss`, `less`, `process`, `success`) where Lotus's tone-undo ate one `s`/`f` leaving
        // a truncated non-Vietnamese string (`isue`, `of`, `bos`, `les`, `proces`) on screen,
        // automatically restore the full English word (only when Lotus actually composed!).
        if lotus_composing && is_known_vi_isolated_raw && sim.preedit_before_break != token {
            return EvalOutcome::Autocorrect {
                replacement: token.to_string(),
                kind: MatchKind::ValidWord,
                score: 9.5,
                margin: 9.5,
            };
        }

        // 4. Vietnamese Telex Typo Rescue (prioritized over fuzzy English matching;
        //    only `[lang.vi].personal_dict` + real English lexicon words block rescue, so global
        //    English `personal_dict` entries cannot accidentally silence Vietnamese Telex rescue).
        //    Note: pure-ASCII fallback typos like `"ttieengs"` forward every key without a mid-word
        //    Lotus commit even in active Uinput mode (`sim.preedit_before_break == token && !sim.is_composed_vietnamese`),
        //    so rescue remains eligible whenever either `lotus_composing` is true OR `sim` itself expected
        //    zero mid-word mutations!
        let can_rescue_vi =
            lotus_composing || (!sim.is_composed_vietnamese && sim.preedit_before_break == token);
        let shield_from_vi_rescue = is_known_vi_isolated;
        if can_rescue_vi && !shield_from_vi_rescue {
            if let Some(rescue) = self.rescue_vi_telex(token, lotus_opts, ctx.prev_word) {
                if !rules.is_pair_blocked(&lower, &rescue.replacement.to_lowercase()) {
                    let has_midword_vi_rune =
                        sim.needs_uinput_restore_on_break || sim.is_composed_vietnamese;
                    if !has_midword_vi_rune
                        && !vi_telex::has_vietnamese_mark(&rescue.replacement)
                    {
                        #[cfg(feature = "lang-latin")]
                        if let Some(scorer) = self.scorer() {
                            if let outcome @ EvalOutcome::Autocorrect { kind, score, .. } =
                                scorer.evaluate(token, ctx, config, rules)
                            {
                                let min_en_score = if kind == MatchKind::FuzzyLexicon {
                                    0.48
                                } else {
                                    0.34
                                };
                                if score >= min_en_score
                                    && !(token.chars().count() <= 3
                                        && kind == MatchKind::FuzzyLexicon)
                                {
                                    return outcome;
                                }
                            }
                        }
                    }
                    let mut final_rep = rescue.replacement;
                    if sentence_cap && token.chars().all(|c| c.is_alphabetic() && c.is_lowercase())
                    {
                        let capped = crate::casing::project_case(&final_rep, true);
                        if !rules.is_pair_blocked(&lower, &capped.to_lowercase()) {
                            final_rep = capped;
                        }
                    }
                    return EvalOutcome::Autocorrect {
                        replacement: final_rep,
                        kind: MatchKind::VietnameseTelexRescue,
                        score: 9.2,
                        margin: 9.2,
                    };
                }
            }
        }

        // If Lotus's 3x mark undo changed the on-screen character count (`tieeeng` or `feeel -> feel`),
        // do not run fuzzy English guesses on the raw keystrokes. But when the token is not a known
        // English word, still let it be learned/logged (`do_not_learn: false`) so uinput-restore
        // words that no rescue candidate matched (e.g. `duonxg`) feed `log_unfixed_unknown` and
        // `3x -> personal_dict` staging exactly like the forwarded-gibberish path does.
        if lotus_composing && sim.screen_chars != token.chars().count() {
            return EvalOutcome::Unchanged {
                reason: if is_known_vi_isolated {
                    MatchKind::ValidWord
                } else {
                    MatchKind::Bypass
                },
                do_not_learn: is_known_vi_isolated,
            };
        }

        // 5. Fallback to Layer 1 English scorer (`dont -> don't`, `teh -> the`, `chagnes -> changes`):
        //    In `vi` mode, suppress `<= 3`-char statistical `FuzzyLexicon` guesses (`cno -> con`,
        //    `cso -> soc`, `nso -> son`, `ceo -> eco`, `prm -> rpm`) while preserving `KnownTypoDict`,
        //    contractions, shorthands, shift-slips, and `PersonalDict`.
        #[cfg(feature = "lang-latin")]
        if let Some(scorer) = self.scorer() {
            let outcome = scorer.evaluate(token, ctx, config, rules);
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
            reason: if is_known_vi_isolated {
                MatchKind::ValidWord
            } else {
                MatchKind::Bypass
            },
            do_not_learn: is_known_vi_isolated,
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
        #[cfg(feature = "lang-latin")]
        let rules = self.store.view_for_session(lang, 0);
        if lang == "vi" && self.store.compiled().vi_lotus_enabled {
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
            #[cfg(feature = "lang-latin")]
            if let Some(scorer) = self.scorer() {
                let en_exp = scorer.explain(token, ctx, config, &rules);
                top_candidates.extend(en_exp.top_candidates);
            }
            return Explanation {
                input: token.to_string(),
                prev_word: ctx.prev_word.map(str::to_string),
                boundary_punct: ctx.boundary_punct,
                outcome,
                top_candidates,
            };
        }

        #[cfg(feature = "lang-latin")]
        if let Some(scorer) = self.scorer_for(lang) {
            return scorer.explain(token, ctx, config, &rules);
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
    /// unswitched Vietnamese Telex syllables (`>= 4` ASCII chars that compose to a valid accented
    /// Vietnamese word) when typing in English mode without prior undo confirmation.
    pub fn record_untouched_unknown_token(&mut self, lang: &LangId, word: &str) -> LearnEvent {
        if lang.as_str() == "vi" {
            let trimmed = word.trim();
            let lower = trimmed.to_lowercase();
            if trimmed.is_ascii() && !self.is_vi_dict_word(&lower) && !self.is_vi_slang_word(&lower)
            {
                let undo_prefix = format!("vi:{lower}->");
                let has_prior_undo = self
                    .store
                    .state()
                    .staged_undo_keep
                    .iter()
                    .any(|(k, &v)| v >= 1 && k.starts_with(&undo_prefix));
                if !has_prior_undo {
                    let sim = self.simulate_vi_lotus(&lower, self.effective_lotus_options());
                    if sim.is_valid_vietnamese && sim.is_composed_vietnamese {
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
                if !has_prior_undo {
                    let opts = self.effective_lotus_options();
                    let sim = self.simulate_vi_lotus(&lower, opts);
                    let vi_dict = self.active_vi_syllables();
                    if sim.is_composed_vietnamese
                        || sim.needs_uinput_restore_on_break
                        || vi_telex::rescue_telex_typo_with_dict(&lower, opts, vi_dict)
                            .is_some()
                    {
                        return LearnEvent::None;
                    }
                }
            }
        }
        let Some(lex) = self.registry.lexicon(lang.as_str()) else {
            let _ = crate::traits::VocabularyOracle::check_word(
                &crate::traits::UnavailableVocabOracle,
                &word.to_lowercase(),
            );
            return LearnEvent::None;
        };
        record_untouched_unknown(&mut self.store, Some(lex), lang, word)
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
        if lang == "vi" && self.engine.store.compiled().vi_lotus_enabled {
            return self.engine.evaluate_vi_lotus_token_with_momentum(
                token,
                ctx,
                config,
                lotus_active_on_word,
                &rules,
                clause_log_odds,
            );
        }

        #[cfg(feature = "lang-latin")]
        if let Some(scorer) = self.engine.scorer_for(lang) {
            return scorer.evaluate(token, ctx, config, &rules);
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


