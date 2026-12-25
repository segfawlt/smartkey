#[cfg(any(feature = "lang-latin", feature = "lang-vi"))]
use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(any(feature = "bundled-en", feature = "bundled-vi"))]
use std::sync::OnceLock;

use crate::kernel::session::registry::NoopPackPlugin;
#[cfg(any(feature = "bundled-en", feature = "lang-latin", feature = "lang-vi"))]
use crate::kernel::session::registry::lexicon_ml_capability_rank;
use crate::kernel::session::{LexiconRegistry, LexiconSource, SmartKeyEngine};
use crate::kernel::store::RuleStore;
#[cfg(feature = "lang-vi")]
use crate::kernel::store::FileStamp;
#[cfg(feature = "bundled-en")]
use crate::kernel::store::Preset;
#[cfg(any(feature = "bundled-en", feature = "bundled-vi"))]
use crate::lexicon::LexiconError;
use crate::lexicon::{PackLexicon, PackTier};
use crate::reranker::MonotonicGbdt;
use crate::traits::LanguagePlugin;
#[cfg(any(feature = "lang-latin", feature = "lang-vi"))]
use crate::traits::{EvalContext, UserRuleView, VocabularyOracle, WordValidity};
#[cfg(feature = "lang-vi")]
use crate::traits::{ExternalPreeditAdapter, PreeditSimulation};
#[cfg(feature = "lang-latin")]
use crate::traits::{SpaceShiftQuery, SpaceShiftResult};
#[cfg(any(feature = "lang-latin", feature = "lang-vi"))]
use crate::types::{EvalOutcome, Explanation, ScorerConfig};
#[cfg(feature = "lang-vi")]
use crate::types::MatchKind;

#[cfg(feature = "bundled-en")]
const BUNDLED_EN_RERANKER_BYTES: &[u8] = include_bytes!("../assets/en_reranker.bin");

/// Returns the embedded English GBDT reranker when compiled with the `bundled-en` feature.
pub fn bundled_en_reranker() -> Option<&'static MonotonicGbdt> {
    #[cfg(feature = "bundled-en")]
    {
        static MODEL: OnceLock<Option<MonotonicGbdt>> = OnceLock::new();
        MODEL
            .get_or_init(|| MonotonicGbdt::from_bytes(BUNDLED_EN_RERANKER_BYTES).ok())
            .as_ref()
    }
    #[cfg(not(feature = "bundled-en"))]
    {
        None
    }
}

#[cfg(feature = "bundled-en")]
pub(crate) fn bundled_en_lexicon() -> Option<&'static PackLexicon> {
    static BUNDLED_LEX: OnceLock<Option<PackLexicon>> = OnceLock::new();
    BUNDLED_LEX
        .get_or_init(|| PackLexicon::from_bundled().ok())
        .as_ref()
}

#[cfg(not(feature = "bundled-en"))]
pub(crate) fn bundled_en_lexicon() -> Option<&'static PackLexicon> {
    None
}

#[cfg(feature = "bundled-vi")]
pub(crate) fn bundled_vi_lexicon() -> Option<&'static PackLexicon> {
    static BUNDLED_VI_LEX: OnceLock<Option<PackLexicon>> = OnceLock::new();
    BUNDLED_VI_LEX
        .get_or_init(|| PackLexicon::from_bundled_vi().ok())
        .as_ref()
}

#[cfg(all(not(feature = "bundled-vi"), feature = "lang-vi"))]
pub(crate) fn bundled_vi_lexicon() -> Option<&'static PackLexicon> {
    None
}

/// Looks up a curated unambiguous English shorthand auto-expansion (`pls -> please`, `rn -> right now`)
/// from the bundled v3 English pack's `SHORTHAND` section.
pub fn lookup_english_shorthand(lower_word: &str) -> Option<&'static str> {
    bundled_en_lexicon()?.lookup_shorthand(lower_word)
}

/// True when `(typed_lower, expanded_lower)` is one of the curated unconditional contraction
/// pairs in the bundled English pack (`dont -> don't`).
pub fn is_unconditional_contraction_pair(typed_lower: &str, expanded_lower: &str) -> bool {
    bundled_en_lexicon().is_some_and(|lex| lex.is_contraction_pair(typed_lower, expanded_lower))
}

impl PackLexicon {
    /// Loads the bundled English `.skdict` dictionary when compiled with `feature = "bundled-en"`.
    #[cfg(feature = "bundled-en")]
    pub fn from_bundled() -> Result<Self, LexiconError> {
        static BUNDLED: &[u8] = include_bytes!("../assets/en_lexicon.skdict");
        let lex = Self::from_static_bytes(BUNDLED)?;
        if lex.parsed_gbdt_model().is_none() {
            if let Ok(model) = MonotonicGbdt::from_bytes(BUNDLED_EN_RERANKER_BYTES) {
                return Ok(lex.with_parsed_gbdt_model(Arc::new(model)));
            }
        }
        Ok(lex)
    }

    /// Loads the bundled Vietnamese `.skdict` pack when compiled with `feature = "bundled-vi"`.
    #[cfg(feature = "bundled-vi")]
    pub fn from_bundled_vi() -> Result<Self, LexiconError> {
        static BUNDLED_VI: &[u8] = include_bytes!("../assets/vi_lexicon.skdict");
        Self::from_static_bytes(BUNDLED_VI)
    }

    #[inline]
    pub fn contains_any_english(&self, lower_word: &str) -> bool {
        self.contains_any_variant(lower_word)
    }
}

pub type EnglishLexicon = PackLexicon;

#[cfg(feature = "lang-latin")]
mod latin_plugin {
    use super::*;
    use crate::langs::latin::scorer::{is_english_inflection_of, LatinScorer};
    use crate::traits::LanguageScorer;

    struct LatinOracle;
    impl VocabularyOracle for LatinOracle {
        fn check_word(&self, _lower_word: &str) -> WordValidity {
            WordValidity::Unavailable
        }
    }

    static LATIN_ORACLE_FALLBACK: LatinOracle = LatinOracle;

    impl LatinScorer {
        #[cfg(feature = "bundled-en")]
        pub fn new_bundled() -> Result<Self, LexiconError> {
            Ok(Self::new(PackLexicon::from_bundled()?))
        }
    }

    impl LanguagePlugin for LatinScorer {
        fn lang_id(&self) -> &str {
            &self.lexicon().header().lang
        }

        fn ml_capability_rank(&self) -> u8 {
            lexicon_ml_capability_rank(self.lexicon())
        }

        fn lexicon(&self) -> Option<&PackLexicon> {
            Some(self.lexicon())
        }

        fn vocab_oracle(&self) -> &dyn VocabularyOracle {
            &LATIN_ORACLE_FALLBACK
        }

        fn init_store(&self, store: &mut RuleStore) {
            install_store_inflection_hook(store);
        }

        fn evaluate(
            &self,
            token: &str,
            ctx: &EvalContext<'_>,
            config: &ScorerConfig,
            rules: &dyn UserRuleView,
        ) -> EvalOutcome {
            <Self as LanguageScorer>::evaluate(self, token, ctx, config, rules)
        }

        fn explain(
            &self,
            token: &str,
            ctx: &EvalContext<'_>,
            config: &ScorerConfig,
            rules: &dyn UserRuleView,
        ) -> Explanation {
            <Self as LanguageScorer>::explain(self, token, ctx, config, rules)
        }

        fn evaluate_space_shift(
            &self,
            query: &SpaceShiftQuery<'_>,
            config: &ScorerConfig,
            rules: &dyn UserRuleView,
        ) -> Option<SpaceShiftResult> {
            let cand = self.evaluate_space_shift(
                query.prev_on_screen,
                query.prev_raw,
                query.word,
                query.prev_before,
                query.prev_at_sentence_start,
                config,
                rules,
            )?;
            Some(SpaceShiftResult {
                replacement: cand.replacement,
                prev_on_screen_valid: cand.prev_on_screen_valid,
                used_prev_raw: cand.used_prev_raw,
                prev_on_screen_freq: cand.prev_on_screen_freq,
                bg_12: cand.bg_12,
                avg_freq: cand.avg_freq,
            })
        }

        fn find_real_word_context_alternative(
            &self,
            token: &str,
            prev: &str,
            recent_context: &[&str],
            config: &ScorerConfig,
            rules: &dyn UserRuleView,
        ) -> Option<(String, f32, f32)> {
            self.find_real_word_context_alternative_with_ctx(
                token,
                prev,
                recent_context,
                config,
                rules,
            )
        }

        fn is_inflection_pair(&self, a: &str, b: &str) -> bool {
            is_english_inflection_of(a, b) || is_english_inflection_of(b, a)
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    pub(super) fn install_store_inflection_hook(store: &mut RuleStore) {
        store.set_plugin_config(
            "inflection_pair",
            crate::kernel::learner::InflectionPairHook(is_english_inflection_of),
        );
    }

    impl LexiconRegistry {
        pub fn insert(&mut self, lang: impl Into<String>, scorer: LatinScorer) {
            let _ = lang.into();
            self.register_plugin(Arc::new(scorer));
        }

        pub fn scorer(&self, lang: &str) -> Option<&LatinScorer> {
            self.plugin(lang)
                .and_then(|p| p.as_any().downcast_ref::<LatinScorer>())
        }
    }

    impl SmartKeyEngine {
        pub fn new(scorer: Option<LatinScorer>, mut store: RuleStore) -> Self {
            install_store_hooks(&mut store);
            let mut registry = LexiconRegistry::with_pack_builder(default_pack_plugin_builder);
            if let Some(s) = scorer {
                let lang = s.lexicon().header().lang.clone();
                registry.insert(lang, s);
            }
            Self::from_registry(registry, store)
        }

        pub fn scorer(&self) -> Option<&LatinScorer> {
            self.registry().scorer("en")
        }

        pub fn scorer_for(&self, lang: &str) -> Option<&LatinScorer> {
            self.registry().scorer(lang)
        }
    }
}

#[cfg(feature = "lang-vi")]
mod vi_plugin {
    use std::fs;
    use std::sync::RwLock;

    use super::*;
    use crate::langs::vi::vi_telex::{self, LotusOptions, LotusSimulation};

    const LOTUS_PLUGIN_KEY: &str = "vi_lotus_conf";

    #[derive(Debug, Clone)]
    struct LotusConfState {
        conf_path: Option<PathBuf>,
        last_stamp: Option<FileStamp>,
        options: LotusOptions,
        runtime_options: Option<LotusOptions>,
    }

    #[derive(Clone)]
    struct LotusConfHandle(Arc<RwLock<LotusConfState>>);

    fn discover_lotus_conf_path(store: &RuleStore) -> Option<PathBuf> {
        store
            .rules_path()
            .and_then(|rp| rp.parent())
            .and_then(|p| p.parent())
            .map(|cfg_root| cfg_root.join("fcitx5/conf/lotus.conf"))
    }

    fn load_lotus_conf_state(store: &RuleStore) -> LotusConfState {
        let conf_path = discover_lotus_conf_path(store);
        let (options, last_stamp) = match conf_path.as_deref() {
            Some(lp) if lp.exists() => {
                let opts = fs::read_to_string(lp)
                    .map(|s| LotusOptions::from_fcitx5_conf_str(&s))
                    .unwrap_or_default();
                (opts, FileStamp::of(lp))
            }
            _ => (LotusOptions::default(), None),
        };
        LotusConfState {
            conf_path,
            last_stamp,
            options,
            runtime_options: None,
        }
    }

    fn ensure_lotus_conf_handle(store: &mut RuleStore) -> LotusConfHandle {
        if let Some(handle) = store.plugin_config::<LotusConfHandle>(LOTUS_PLUGIN_KEY) {
            return handle.clone();
        }
        let handle = LotusConfHandle(Arc::new(RwLock::new(load_lotus_conf_state(store))));
        store.set_plugin_config(LOTUS_PLUGIN_KEY, handle.clone());
        handle
    }

    fn sync_lotus_conf_hook(store: &mut RuleStore) {
        let handle = ensure_lotus_conf_handle(store);
        let (conf_path, prev_stamp) = {
            let st = handle.0.read().unwrap_or_else(|e| e.into_inner());
            (st.conf_path.clone(), st.last_stamp)
        };
        let Some(lp) = conf_path.as_deref() else {
            return;
        };
        let cur_stamp = FileStamp::of(lp);
        if cur_stamp != prev_stamp {
            let options = match cur_stamp {
                Some(_) => fs::read_to_string(lp)
                    .map(|s| LotusOptions::from_fcitx5_conf_str(&s))
                    .unwrap_or_default(),
                None => LotusOptions::default(),
            };
            let mut st = handle.0.write().unwrap_or_else(|e| e.into_inner());
            st.last_stamp = cur_stamp;
            st.options = options;
        }
    }

    fn is_unswitched_vi_oov(store: &RuleStore, lower: &str) -> bool {
        let undo_prefix = format!("en:{lower}->");
        let has_prior_undo = store
            .state()
            .staged_undo_keep
            .iter()
            .any(|(k, &v)| v >= 1 && k.starts_with(&undo_prefix));
        if has_prior_undo {
            return false;
        }
        let opts = store.lotus_options();
        let sim = vi_telex::simulate_lotus_word_with_options(lower, opts);
        sim.is_composed_vietnamese
            || sim.needs_uinput_restore_on_break
            || vi_telex::rescue_telex_typo_with_options(lower, opts).is_some()
    }

    pub(super) fn ensure_store_vi_hooks(store: &mut RuleStore) {
        if store
            .plugin_config::<LotusConfHandle>(LOTUS_PLUGIN_KEY)
            .is_none()
        {
            let handle = LotusConfHandle(Arc::new(RwLock::new(load_lotus_conf_state(store))));
            store.set_plugin_config(LOTUS_PLUGIN_KEY, handle);
        }
        store.set_on_reload_hook(sync_lotus_conf_hook);
        store.set_plugin_config(
            "unswitched_preedit_oov",
            crate::kernel::learner::UnswitchedPreeditOovHook(is_unswitched_vi_oov),
        );
    }

    impl RuleStore {
        pub fn lotus_options(&self) -> LotusOptions {
            if let Some(handle) = self.plugin_config::<LotusConfHandle>(LOTUS_PLUGIN_KEY) {
                return handle
                    .0
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .options;
            }
            discover_lotus_conf_path(self)
                .filter(|lp| lp.exists())
                .and_then(|lp| fs::read_to_string(lp).ok())
                .map(|s| LotusOptions::from_fcitx5_conf_str(&s))
                .unwrap_or_default()
        }

        pub fn set_lotus_options(&mut self, opts: LotusOptions) {
            let handle = ensure_lotus_conf_handle(self);
            handle
                .0
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .options = opts;
            self.set_on_reload_hook(sync_lotus_conf_hook);
        }
    }

    #[derive(Default)]
    struct ViRuntimeState {
        runtime_syllables: Option<Vec<Box<str>>>,
        runtime_options: Option<LotusOptions>,
        store_conf: Option<Arc<RwLock<LotusConfState>>>,
    }

    struct ViOracle;
    impl VocabularyOracle for ViOracle {
        fn check_word(&self, _lower_word: &str) -> WordValidity {
            WordValidity::Unavailable
        }
    }
    static VI_ORACLE: ViOracle = ViOracle;

    pub struct ViLotusPlugin {
        lexicon: Option<PackLexicon>,
        runtime: RwLock<ViRuntimeState>,
    }

    impl ViLotusPlugin {
        pub fn new(lexicon: PackLexicon) -> Self {
            let plugin = Self {
                lexicon: Some(lexicon),
                runtime: RwLock::new(ViRuntimeState::default()),
            };
            let _ = plugin.refresh_authority();
            plugin
        }

        fn active_pack(&self) -> Option<&PackLexicon> {
            match self.lexicon.as_ref() {
                Some(lex) => Some(lex),
                None => bundled_vi_lexicon(),
            }
        }

        fn with_syllables<R>(&self, f: impl FnOnce(&[Box<str>]) -> R) -> R {
            let guard = self.runtime.read().unwrap_or_else(|e| e.into_inner());
            if let Some(ref syls) = guard.runtime_syllables {
                return f(syls);
            }
            if let Some(ref lex) = self.lexicon {
                let syls = lex.syllable_dict();
                if !syls.is_empty() {
                    return f(syls);
                }
            }
            let fallback = bundled_vi_lexicon()
                .map(PackLexicon::syllable_dict)
                .unwrap_or(&[]);
            f(fallback)
        }

        fn effective_options(&self) -> LotusOptions {
            let guard = self.runtime.read().unwrap_or_else(|e| e.into_inner());
            if let Some(ref handle) = guard.store_conf {
                let st = handle.read().unwrap_or_else(|e| e.into_inner());
                return st.runtime_options.unwrap_or(st.options);
            }
            guard.runtime_options.unwrap_or_default()
        }

        pub fn set_runtime_options(&self, opts: Option<LotusOptions>) {
            let mut guard = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            guard.runtime_options = opts;
            if let Some(ref handle) = guard.store_conf {
                handle
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .runtime_options = opts;
            }
        }

        pub fn simulate_lotus(&self, raw_keys: &str, opts: LotusOptions) -> LotusSimulation {
            self.with_syllables(|syls| vi_telex::simulate_lotus_word_with_dict(raw_keys, opts, syls))
        }
    }

    impl ExternalPreeditAdapter for ViLotusPlugin {
        fn simulate_word(&self, raw_ascii: &str) -> PreeditSimulation {
            let opts = self.effective_options();
            let sim = self.simulate_lotus(raw_ascii, opts);
            PreeditSimulation {
                preedit_before_break: sim.preedit_before_break,
                committed_at_break: sim.committed_at_break,
                screen_chars: sim.screen_chars,
                is_valid: sim.is_valid_vietnamese,
                is_composed: sim.is_composed_vietnamese,
                needs_restore_on_break: sim.needs_uinput_restore_on_break,
            }
        }

        fn backspace_keys(&self, raw_ascii: &str) -> usize {
            let opts = self.effective_options();
            let next = self.with_syllables(|syls| vi_telex::backspace_telex_keys(raw_ascii, opts, syls));
            raw_ascii.chars().count().saturating_sub(next.chars().count())
        }

        fn backspace_preedit_buf(&self, buf: &str) -> String {
            let opts = self.effective_options();
            self.with_syllables(|syls| vi_telex::backspace_telex_keys(buf, opts, syls))
        }

        fn evaluate_boundary_commit(
            &self,
            raw_ascii: &str,
            _committed_text: &str,
            prev_word: Option<&str>,
        ) -> Option<EvalOutcome> {
            let opts = self.effective_options();
            let rescue = self.with_syllables(|syls| {
                vi_telex::rescue_telex_typo_ranked_with_dict(
                    raw_ascii,
                    opts,
                    syls,
                    self.active_pack(),
                    prev_word,
                )
            })?;
            Some(EvalOutcome::Autocorrect {
                replacement: rescue.replacement,
                kind: MatchKind::VietnameseTelexRescue,
                score: 9.2,
                margin: 9.2,
            })
        }

        fn is_dict_word(&self, lower_word: &str) -> bool {
            self.with_syllables(|syls| vi_telex::is_dict_word_in(syls, lower_word))
        }

        fn is_slang_word(&self, lower_word: &str) -> bool {
            !lower_word.is_empty()
                && self
                    .active_pack()
                    .is_some_and(|l| l.is_slang_word(lower_word) || l.lookup_shorthand(lower_word).is_some())
        }

        fn lookup_shorthand(&self, lower_word: &str) -> Option<&str> {
            if lower_word.is_empty() {
                return None;
            }
            self.active_pack()?.lookup_shorthand(lower_word)
        }

        fn has_diacritic_or_mark(&self, s: &str) -> bool {
            vi_telex::has_vietnamese_mark(s)
        }

        fn has_script_rune(&self, s: &str) -> bool {
            vi_telex::has_any_vietnamese_rune(s)
        }

        fn is_composed_or_rescuable(&self, lower: &str) -> bool {
            let opts = self.effective_options();
            self.with_syllables(|syls| {
                let sim = vi_telex::simulate_lotus_word_with_dict(lower, opts, syls);
                sim.is_composed_vietnamese
                    || sim.needs_uinput_restore_on_break
                    || vi_telex::rescue_telex_typo_with_dict(lower, opts, syls).is_some()
            })
        }

        fn is_impossible_standalone(&self, s: &str) -> bool {
            vi_telex::is_impossible_standalone_vi_syllable(s)
        }

        fn refresh_authority(&self) -> Vec<(String, String)> {
            let mut notices = Vec::new();
            let mut loaded = None;
            if let Some(path) = vi_telex::resolve_lotus_dict_path() {
                if let Some(lotus_syls) = vi_telex::load_lotus_dict_from_path(&path) {
                    if let Some(vi_pack) = self.lexicon.as_ref() {
                        let pack_syls = vi_pack.syllable_dict();
                        if !pack_syls.is_empty() {
                            let (added, removed) =
                                vi_telex::diff_syllable_sets(&lotus_syls, pack_syls);
                            if added > 0 || removed > 0 {
                                notices.push((
                                    "lotus_dict_drift".to_string(),
                                    format!(
                                        "{} (+{added} -{removed} syllables vs vi pack)",
                                        path.display()
                                    ),
                                ));
                            }
                        }
                    }
                    loaded = Some(lotus_syls);
                }
            }
            let mut guard = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            guard.runtime_syllables = loaded;
            notices
        }

        fn has_active_dict(&self) -> bool {
            self.with_syllables(|syls| !syls.is_empty())
        }

        fn is_enabled(&self, store: &RuleStore) -> bool {
            store.compiled().vi_lotus_enabled
        }

        fn sync_store_options(&self, store: &RuleStore) {
            let conf = store
                .plugin_config::<LotusConfHandle>(LOTUS_PLUGIN_KEY)
                .map(|h| Arc::clone(&h.0));
            let mut guard = self.runtime.write().unwrap_or_else(|e| e.into_inner());
            guard.store_conf = conf;
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl LanguagePlugin for ViLotusPlugin {
        fn lang_id(&self) -> &str {
            "vi"
        }

        fn ml_capability_rank(&self) -> u8 {
            self.lexicon
                .as_ref()
                .map(lexicon_ml_capability_rank)
                .unwrap_or(0)
        }

        fn lexicon(&self) -> Option<&PackLexicon> {
            self.lexicon.as_ref()
        }

        fn vocab_oracle(&self) -> &dyn VocabularyOracle {
            &VI_ORACLE
        }

        fn evaluate(
            &self,
            token: &str,
            ctx: &EvalContext<'_>,
            _config: &ScorerConfig,
            rules: &dyn UserRuleView,
        ) -> EvalOutcome {
            let lower = token.to_lowercase();
            if self.is_dict_word(&lower) || self.is_slang_word(&lower) {
                return EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    do_not_learn: true,
                };
            }
            if let Some(outcome) = self.evaluate_boundary_commit(token, token, ctx.prev_word) {
                let blocked = match &outcome {
                    EvalOutcome::Autocorrect { replacement, .. } => {
                        rules.is_pair_blocked(&lower, &replacement.to_lowercase())
                    }
                    _ => false,
                };
                if !blocked {
                    return outcome;
                }
            }
            EvalOutcome::Unchanged {
                reason: MatchKind::Bypass,
                do_not_learn: false,
            }
        }

        fn explain(
            &self,
            token: &str,
            ctx: &EvalContext<'_>,
            config: &ScorerConfig,
            rules: &dyn UserRuleView,
        ) -> Explanation {
            let outcome = self.evaluate(token, ctx, config, rules);
            let mut top_candidates = Vec::new();
            if let EvalOutcome::Autocorrect {
                ref replacement,
                kind: kind @ (MatchKind::VietnameseTelexRescue | MatchKind::ShorthandExpansion),
                score,
                ..
            } = outcome
            {
                top_candidates.push(crate::types::Candidate {
                    replacement: replacement.clone(),
                    score,
                    edit_cost: 1.0,
                    freq: 250,
                    bigram_boost: 0.0,
                    kind,
                });
            }
            Explanation {
                input: token.to_string(),
                prev_word: ctx.prev_word.map(str::to_string),
                boundary_punct: ctx.boundary_punct,
                outcome,
                top_candidates,
            }
        }

        fn preedit_adapter(&self) -> Option<&dyn ExternalPreeditAdapter> {
            Some(self)
        }

        fn init_store(&self, store: &mut RuleStore) {
            ensure_store_vi_hooks(store);
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl SmartKeyEngine {
        pub fn set_runtime_lotus_options(&mut self, opts: Option<LotusOptions>) {
            let handle = ensure_lotus_conf_handle(self.store_mut());
            handle
                .0
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .runtime_options = opts;
            if let Some(plugin) = self
                .registry()
                .plugin("vi")
                .and_then(|p| p.as_any().downcast_ref::<ViLotusPlugin>())
            {
                plugin.set_runtime_options(opts);
            }
        }

        pub fn effective_lotus_options(&self) -> LotusOptions {
            if let Some(handle) = self.store().plugin_config::<LotusConfHandle>(LOTUS_PLUGIN_KEY) {
                let st = handle.0.read().unwrap_or_else(|e| e.into_inner());
                return st.runtime_options.unwrap_or(st.options);
            }
            self.store().lotus_options()
        }

        pub fn simulate_vi_lotus(&self, raw_keys: &str, opts: LotusOptions) -> LotusSimulation {
            if let Some(plugin) = self
                .registry()
                .plugin("vi")
                .and_then(|p| p.as_any().downcast_ref::<ViLotusPlugin>())
            {
                plugin.simulate_lotus(raw_keys, opts)
            } else {
                vi_telex::simulate_lotus_word_with_dict(raw_keys, opts, &[])
            }
        }
    }
}

impl SmartKeyEngine {
    pub fn has_vi_pack(&self) -> bool {
        self.preedit_has_active_dict("vi")
    }

    pub fn is_vi_dict_word(&self, lower: &str) -> bool {
        self.is_preedit_dict_word("vi", lower)
    }

    pub fn is_vi_slang_word(&self, lower: &str) -> bool {
        self.is_preedit_slang_word("vi", lower)
    }

    pub fn lookup_vi_shorthand(&self, lower: &str) -> Option<&str> {
        self.lookup_preedit_shorthand("vi", lower)
    }
}

pub(crate) fn install_store_hooks(store: &mut RuleStore) {
    #[cfg(feature = "lang-latin")]
    latin_plugin::install_store_inflection_hook(store);
    #[cfg(feature = "lang-vi")]
    vi_plugin::ensure_store_vi_hooks(store);
    let _ = store;
}

pub fn default_pack_plugin_builder(lex: PackLexicon) -> Arc<dyn LanguagePlugin> {
    match lex.header().tier {
        #[cfg(feature = "lang-latin")]
        PackTier::Data => Arc::new(crate::langs::latin::scorer::LatinScorer::new(lex)),
        #[cfg(not(feature = "lang-latin"))]
        PackTier::Data => Arc::new(NoopPackPlugin::new(lex)),
        #[cfg(feature = "lang-vi")]
        PackTier::ImeBridge if lex.header().lang == "vi" => {
            Arc::new(vi_plugin::ViLotusPlugin::new(lex))
        }
        PackTier::ImeBridge => Arc::new(NoopPackPlugin::new(lex)),
    }
}

impl LexiconRegistry {
    pub fn scan_dirs(dirs: &[PathBuf], bundled_fallback: bool) -> (Self, Vec<(String, String)>) {
        #[cfg(feature = "bundled-en")]
        let (mut reg, mut notices) =
            Self::scan_dirs_with_builder(dirs, default_pack_plugin_builder);
        #[cfg(all(not(feature = "bundled-en"), feature = "bundled-vi"))]
        let (mut reg, notices) =
            Self::scan_dirs_with_builder(dirs, default_pack_plugin_builder);
        #[cfg(not(any(feature = "bundled-en", feature = "bundled-vi")))]
        let (reg, notices) = Self::scan_dirs_with_builder(dirs, default_pack_plugin_builder);
        #[cfg(not(any(feature = "bundled-en", feature = "bundled-vi")))]
        let _ = bundled_fallback;

        #[cfg(feature = "bundled-en")]
        if bundled_fallback {
            if let Ok(bundled) = crate::langs::latin::scorer::LatinScorer::new_bundled() {
                let replace = match reg.lexicon("en") {
                    None => true,
                    Some(ex_lex) => {
                        let b_lex = bundled.lexicon();
                        let ex_rank = lexicon_ml_capability_rank(ex_lex);
                        let b_rank = lexicon_ml_capability_rank(b_lex);
                        let ex_ver = ex_lex.header().pack_version;
                        let b_ver = b_lex.header().pack_version;
                        if ex_rank < b_rank || (ex_rank == b_rank && ex_ver < b_ver) {
                            notices.push((
                                "pack_downgrade_ignored".to_string(),
                                format!(
                                    "en disk pack v{}.{}.{} (ml_rank={ex_rank}) shadowed by bundled v{}.{}.{} (ml_rank={b_rank})",
                                    ex_ver[0], ex_ver[1], ex_ver[2], b_ver[0], b_ver[1], b_ver[2]
                                ),
                            ));
                            true
                        } else {
                            false
                        }
                    }
                };
                if replace {
                    reg.remove_disk_lang("en");
                    reg.register_plugin(Arc::new(bundled));
                }
            }
        }
        if bundled_fallback && reg.plugin("vi").is_none() {
            #[cfg(feature = "bundled-vi")]
            if let Ok(lex) = PackLexicon::from_bundled_vi() {
                reg.insert_pack("vi", lex);
            }
        }

        let _ = bundled_fallback;
        (reg, notices)
    }

    pub fn load_default() -> (Self, Vec<(String, String)>) {
        Self::scan_dirs(
            &Self::default_search_dirs(),
            cfg!(any(feature = "bundled-en", feature = "bundled-vi")),
        )
    }
}

impl SmartKeyEngine {
    pub fn new_from_dirs(dirs: &[PathBuf], bundled_fallback: bool, mut store: RuleStore) -> Self {
        install_store_hooks(&mut store);
        let (registry, notices) = LexiconRegistry::scan_dirs(dirs, bundled_fallback);
        let mut engine = Self::from_registry(registry, store);
        engine.lexicon_source = LexiconSource::CustomDirs(dirs.to_vec());
        engine.custom_bundled_fallback = bundled_fallback;
        engine.reload_builder = Some(LexiconRegistry::scan_dirs);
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

    pub fn new_auto(mut store: RuleStore) -> Self {
        install_store_hooks(&mut store);
        let (registry, notices) = LexiconRegistry::load_default();
        let mut engine = Self::from_registry(registry, store);
        engine.lexicon_source = LexiconSource::AutoDefault;
        engine.custom_bundled_fallback = cfg!(any(feature = "bundled-en", feature = "bundled-vi"));
        engine.reload_builder = Some(LexiconRegistry::scan_dirs);
        engine.emit_notices(notices);
        engine
    }

    #[cfg(feature = "bundled-en")]
    pub fn new_bundled(mut store: RuleStore) -> Result<Self, LexiconError> {
        install_store_hooks(&mut store);
        let mut registry = LexiconRegistry::with_pack_builder(default_pack_plugin_builder);
        let scorer = crate::langs::latin::scorer::LatinScorer::new_bundled()?;
        registry.insert("en", scorer);
        #[cfg(feature = "bundled-vi")]
        if let Ok(vi_lex) = PackLexicon::from_bundled_vi() {
            registry.insert_pack("vi", vi_lex);
        }
        Ok(Self::from_registry(registry, store))
    }

    #[cfg(feature = "bundled-en")]
    pub fn in_memory_default() -> Result<Self, LexiconError> {
        Self::new_bundled(RuleStore::in_memory(Preset::Balanced))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bundled_en_reranker_feature_gate() {
        assert_eq!(
            bundled_en_reranker().is_some(),
            cfg!(feature = "bundled-en"),
            "bundled_en_reranker presence must match bundled-en feature flag"
        );
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn from_bundled_attaches_gbdt_reranker_and_loads_lexicon() {
        let lex = PackLexicon::from_bundled().expect("bundled lexicon loads");
        assert!(lex.parsed_gbdt_model().is_some());
        assert!(lex.lookup_word("the").is_some());
        assert!(lex.lookup_known_typos("teh").is_some());
    }
}
