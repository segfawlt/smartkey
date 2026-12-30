use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::casing::is_abbreviation_with_rules;
use crate::keyboard::damerau_levenshtein_chars;
use crate::learner::{
    record_manual_edit, record_manual_space_shift, record_manual_space_split,
    record_telex_passthrough_repair, record_undo_keep_verbatim, record_untouched_unknown,
    resolve_restored_edit, stage_telex_passthrough_candidate, LearnEvent,
};
use crate::lexicon::{LexiconError, PackLexicon, PackTier};
use crate::scorer::{EvalContext, LanguageScorer, LatinScorer, UserRuleView};
use crate::store::{RuleStore, UndoResolution};
use crate::types::{
    AppProfile, Candidate, EvalOutcome, Explanation, InputOrigin, LangId, MatchKind, UndoMode,
};

enum LoadedPack {
    Data(LatinScorer),
    Bridge(PackLexicon),
}

impl LoadedPack {
    fn from_lexicon(lex: PackLexicon) -> Self {
        match lex.header().tier {
            PackTier::Data => Self::Data(LatinScorer::new(lex)),
            PackTier::ImeBridge => Self::Bridge(lex),
        }
    }

    fn lexicon(&self) -> &PackLexicon {
        match self {
            Self::Data(s) => s.lexicon(),
            Self::Bridge(l) => l,
        }
    }

    fn scorer(&self) -> Option<&LatinScorer> {
        match self {
            Self::Data(s) => Some(s),
            Self::Bridge(_) => None,
        }
    }
}

/// Process-wide registry of loaded `.skdict` v3 packs keyed by language code (`"en"`, `"vi"`, `"es"`, ...).
pub struct LexiconRegistry {
    packs: BTreeMap<String, LoadedPack>,
    disk_langs: BTreeSet<String>,
}

impl Default for LexiconRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LexiconRegistry {
    pub fn new() -> Self {
        Self {
            packs: BTreeMap::new(),
            disk_langs: BTreeSet::new(),
        }
    }

    /// Priority-ordered dictionary search directories:
    /// `SMARTKEY_DICT_DIR` > user data dir > `/usr/local/share/smartkey/dicts` > `/usr/share/smartkey/dicts`.
    pub fn default_search_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Ok(env_dir) = std::env::var("SMARTKEY_DICT_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed));
            }
        }
        let user_dir = crate::lexicon::default_user_dict_dir();
        if !dirs.contains(&user_dir) {
            dirs.push(user_dir);
        }
        for sys in crate::lexicon::system_dict_dirs() {
            if !dirs.contains(&sys) {
                dirs.push(sys);
            }
        }
        dirs
    }

    /// Scans `dirs` in priority order (earliest directory wins on conflict for the same `lang`),
    /// collecting `"legacy_pack_ignored"` / `"invalid_pack_ignored"` notices for rejected `.skdict` files.
    /// Falls back to `bundled-en` when `"en"` was not loaded from disk and `bundled_en_fallback` is true.
    pub fn scan_dirs(dirs: &[PathBuf], bundled_fallback: bool) -> (Self, Vec<(String, String)>) {
        let mut reg = Self::new();
        let mut notices = Vec::new();

        for dir in dirs {
            let Ok(rd) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = rd
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "skdict") && p.is_file())
                .collect();
            paths.sort();

            for path in paths {
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        notices.push((
                            "invalid_pack_ignored".to_string(),
                            format!("{} ({e})", path.display()),
                        ));
                        continue;
                    }
                };
                match PackLexicon::from_owned_bytes(bytes) {
                    Ok(lex) => {
                        let lang = lex.header().lang.clone();
                        if !reg.packs.contains_key(&lang) {
                            reg.disk_langs.insert(lang.clone());
                            reg.packs.insert(lang, LoadedPack::from_lexicon(lex));
                        }
                    }
                    Err(LexiconError::LegacyFormat(ver)) => {
                        notices.push((
                            "legacy_pack_ignored".to_string(),
                            format!("{} (skdict v{ver})", path.display()),
                        ));
                    }
                    Err(e) => {
                        notices.push((
                            "invalid_pack_ignored".to_string(),
                            format!("{} ({e})", path.display()),
                        ));
                    }
                }
            }
        }

        if bundled_fallback && !reg.packs.contains_key("en") {
            #[cfg(feature = "bundled-en")]
            if let Ok(scorer) = LatinScorer::new_bundled() {
                reg.packs.insert("en".to_string(), LoadedPack::Data(scorer));
            }
        }
        if bundled_fallback && !reg.packs.contains_key("vi") {
            #[cfg(feature = "bundled-vi")]
            if let Ok(lex) = PackLexicon::from_bundled_vi() {
                reg.packs.insert("vi".to_string(), LoadedPack::Bridge(lex));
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

    pub fn insert(&mut self, lang: impl Into<String>, scorer: LatinScorer) {
        self.packs.insert(lang.into(), LoadedPack::Data(scorer));
    }

    pub fn insert_pack(&mut self, lang: impl Into<String>, lexicon: PackLexicon) {
        self.packs
            .insert(lang.into(), LoadedPack::from_lexicon(lexicon));
    }

    pub fn scorer(&self, lang: &str) -> Option<&LatinScorer> {
        self.packs.get(lang).and_then(LoadedPack::scorer)
    }

    pub fn lexicon(&self, lang: &str) -> Option<&PackLexicon> {
        self.packs.get(lang).map(LoadedPack::lexicon)
    }

    pub fn has_disk_pack(&self) -> bool {
        !self.disk_langs.is_empty()
    }

    pub fn languages(&self) -> impl Iterator<Item = &str> {
        self.packs.keys().map(String::as_str)
    }

    pub fn data_languages(&self) -> Vec<String> {
        self.packs
            .iter()
            .filter_map(|(lang, pack)| match pack {
                LoadedPack::Data(_) => Some(lang.clone()),
                LoadedPack::Bridge(_) => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
enum LexiconSource {
    AutoDefault,
    CustomDirs(Vec<PathBuf>),
    ExplicitInMemory,
}

/// Shared process-wide engine owning the zero-copy Layer 1 registry and comment-preserving `RuleStore`.
pub struct SmartKeyEngine {
    registry: LexiconRegistry,
    vi_runtime_syllables: Option<Vec<Box<str>>>,
    runtime_lotus_options: Option<crate::vi_telex::LotusOptions>,
    emitted_notices: BTreeSet<(String, String)>,
    lexicon_source: LexiconSource,
    custom_bundled_fallback: bool,
    store: RuleStore,
}

impl SmartKeyEngine {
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

    pub fn set_runtime_lotus_options(&mut self, opts: Option<crate::vi_telex::LotusOptions>) {
        self.runtime_lotus_options = opts;
    }

    pub fn effective_lotus_options(&self) -> crate::vi_telex::LotusOptions {
        self.runtime_lotus_options
            .unwrap_or_else(|| self.store.lotus_options())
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

    fn refresh_vi_authority(&mut self) {
        self.vi_runtime_syllables = None;
        let Some(path) = crate::vi_telex::resolve_lotus_dict_path() else {
            return;
        };
        let Some(lotus_syls) = crate::vi_telex::load_lotus_dict_from_path(&path) else {
            return;
        };
        if let Some(vi_pack) = self.registry.lexicon("vi") {
            let pack_syls = vi_pack.syllable_dict();
            if !pack_syls.is_empty() {
                let (added, removed) = crate::vi_telex::diff_syllable_sets(&lotus_syls, pack_syls);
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

    fn active_vi_syllables(&self) -> &[Box<str>] {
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

    fn active_vi_pack(&self) -> Option<&PackLexicon> {
        match self.registry.lexicon("vi") {
            Some(lex) => Some(lex),
            None => crate::lexicon::bundled_vi_lexicon(),
        }
    }

    pub fn is_vi_dict_word(&self, lower: &str) -> bool {
        crate::vi_telex::is_dict_word_in(self.active_vi_syllables(), lower)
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

    fn simulate_vi_lotus(
        &self,
        raw_keys: &str,
        opts: crate::vi_telex::LotusOptions,
    ) -> crate::vi_telex::LotusSimulation {
        crate::vi_telex::simulate_lotus_word_with_dict(raw_keys, opts, self.active_vi_syllables())
    }

    fn rescue_vi_telex(
        &self,
        raw_keys: &str,
        opts: crate::vi_telex::LotusOptions,
        prev_vi: Option<&str>,
    ) -> Option<crate::vi_telex::TelexRescue> {
        crate::vi_telex::rescue_telex_typo_ranked_with_dict(
            raw_keys,
            opts,
            self.active_vi_syllables(),
            self.active_vi_pack(),
            prev_vi,
        )
    }

    fn emit_notices(&mut self, notices: Vec<(String, String)>) {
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

    pub fn scorer(&self) -> Option<&LatinScorer> {
        self.registry.scorer("en")
    }

    pub fn lexicon(&self) -> Option<&PackLexicon> {
        self.registry.lexicon("en")
    }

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

    pub fn is_telex_passthrough(&self, raw_ascii: &str) -> bool {
        self.store
            .compiled()
            .telex_passthrough
            .contains(&raw_ascii.to_lowercase())
    }

    fn is_known_english_or_personal_for_passthrough(&self, lower: &str) -> bool {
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
        if crate::vi_telex::is_impossible_standalone_vi_syllable(composed_lower)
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

    fn evaluate_token_internal_with_config(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_active_on_word: bool,
    ) -> EvalOutcome {
        self.evaluate_token_for_lang_with_config(
            self.store.active_lang().as_str(),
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
        self.evaluate_token_for_lang_with_config_and_momentum(
            lang,
            token,
            ctx,
            config,
            lotus_active_on_word,
            0.0,
        )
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
        if !self.store.compiled().enabled
            || ctx.profile == AppProfile::Bypass
            || ctx.in_markdown_code
        {
            return EvalOutcome::Unchanged {
                reason: MatchKind::Bypass,
                do_not_learn: true,
            };
        }

        let rules = self.store.view_for(lang);
        if lang == "vi" && self.store.compiled().vi_lotus_enabled {
            return self.evaluate_vi_lotus_token_with_momentum(
                token,
                ctx,
                config,
                lotus_active_on_word,
                &rules,
                clause_log_odds,
            );
        }

        if let Some(scorer) = self.scorer_for(lang) {
            return scorer.evaluate(token, ctx, config, &rules);
        }

        self.evaluate_user_rules_only(token, ctx, &rules)
    }

    fn evaluate_user_rules_only(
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

    fn evaluate_vi_lotus_token_with_momentum(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
        lotus_composing: bool,
        rules: &dyn UserRuleView,
        clause_log_odds: f32,
    ) -> EvalOutcome {
        let lotus_opts = self.effective_lotus_options();
        let sim = self.simulate_vi_lotus(token, lotus_opts);

        // 1. User explicit rules (`[snippets]`, `[context_corrections]`, `[corrections]`, `[lang.vi.corrections]`)
        //    checked against both raw Telex keys (`"tieengs"`) and composed Vietnamese (`"tiếng"`).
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
        if lotus_composing && sim.committed_at_break != token {
            if let EvalOutcome::Autocorrect {
                replacement,
                kind,
                score,
                margin,
            } = self.evaluate_user_rules_only(&sim.committed_at_break, ctx, rules)
            {
                return EvalOutcome::Autocorrect {
                    replacement,
                    kind,
                    score,
                    margin,
                };
            }
        }

        let lower = token.to_lowercase();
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
                            replacement: crate::vi_telex::project_shorthand_case(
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
                        && !crate::vi_telex::has_vietnamese_mark(&rescue.replacement)
                    {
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
        self.explain_token_with_config(token, ctx, self.store.scorer_config())
    }

    pub fn explain_token_with_config(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
    ) -> Explanation {
        self.explain_token_for_lang_with_config(
            self.store.active_lang().as_str(),
            token,
            ctx,
            config,
        )
    }

    pub fn explain_token_for_lang_with_config(
        &self,
        lang: &str,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &crate::types::ScorerConfig,
    ) -> Explanation {
        let rules = self.store.view_for(lang);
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

        if let Some(scorer) = self.scorer_for(lang) {
            return scorer.explain(token, ctx, config, &rules);
        }
        Explanation {
            input: token.to_string(),
            prev_word: ctx.prev_word.map(str::to_string),
            boundary_punct: ctx.boundary_punct,
            outcome: self.evaluate_token_with_config(token, ctx, config),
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
                        || crate::vi_telex::rescue_telex_typo_with_dict(&lower, opts, vi_dict)
                            .is_some()
                    {
                        return LearnEvent::None;
                    }
                }
            }
        }
        let lex = self.registry.lexicon(lang.as_str());
        record_untouched_unknown(&mut self.store, lex, lang, word)
    }
}

/// Normalized input event delivered by the host adapter (`fcitx5`, CLI REPL, or test harness)
/// BEFORE the key reaches the client application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyInput {
    Char(char),
    BackSpace,
    CtrlBackSpace,
    Enter,
    Tab,
    NavOrClick,
    FocusLost,
}

/// Imperative host action returned by `SmartKeySession::process_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionAction {
    /// Do not filter the key event; let the client application handle it normally.
    PassThrough,
    /// Consume/filter the current key event, delete `delete_chars` Unicode scalar characters
    /// before the cursor, and insert `insert`.
    Replace { delete_chars: usize, insert: String },
}

/// Result of processing a single keystroke or mobile word hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOutput {
    pub action: SessionAction,
    pub matched_kind: Option<MatchKind>,
    pub learn_events: Vec<LearnEvent>,
}

impl SessionOutput {
    pub fn passthrough() -> Self {
        Self {
            action: SessionAction::PassThrough,
            matched_kind: None,
            learn_events: Vec::new(),
        }
    }

    fn with_events(learn_events: Vec<LearnEvent>) -> Self {
        Self {
            action: SessionAction::PassThrough,
            matched_kind: None,
            learn_events: learn_events
                .into_iter()
                .filter(|e| !matches!(e, LearnEvent::None))
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct ContiguousPrevWord {
    raw_typed: String,
    on_screen: String,
    prev_before: Option<String>,
    space_count: usize,
    at_sentence_start: bool,
}

#[derive(Debug, Clone)]
enum PendingSplit {
    ManualEdit {
        orig_word: String,
        prev_word_before: Option<String>,
        w1: String,
    },
    RestoredEdit {
        raw_typed: String,
        rejected: String,
        prev_word_before: Option<String>,
        w1: String,
        was_space_fix: bool,
        orig_lang: LangId,
    },
}

fn is_split_prose_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars().any(|c| c.is_alphabetic())
        && s.chars()
            .all(|c| c.is_alphabetic() || c == '\'' || c == '’')
}

fn should_defer_pending_split(lang: &LangId, is_pure_space: bool, orig: &str, w1: &str) -> bool {
    if lang.as_str() == "vi" || !is_pure_space {
        return false;
    }
    let orig_l = orig.trim().to_lowercase();
    let w1_l = w1.trim().to_lowercase();
    if !is_split_prose_token(&orig_l) || !is_split_prose_token(&w1_l) {
        return false;
    }
    let orig_chars: Vec<char> = orig_l.chars().collect();
    let w1_chars: Vec<char> = w1_l.chars().collect();
    if orig_chars.len() <= w1_chars.len() || !orig_chars.starts_with(&w1_chars) {
        return false;
    }
    let deleted = &orig_chars[w1_chars.len()..];
    deleted.len() >= 2 || matches!(deleted, ['a' | 'i'])
}

#[derive(Debug, Clone)]
struct PostAutocorrectOrigin {
    raw_typed: String,
    prev_word_before: Option<String>,
    is_snippet: bool,
    was_space_fix: bool,
    orig_lang: LangId,
}

fn eq_ignore_unicode_case(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

enum Mode {
    Idle,
    Composing {
        buf: String,
        peak_before_bs: Option<String>,
        origin: InputOrigin,
    },
    /// Saw `.` or `:` right after `word`; waiting 1 key to distinguish prose (`"chagnes. "`)
    /// from URLs/filenames/ports (`"teh.com"`, `"config.json."`, `"localhost:8080"`).
    PendingTrailingDot {
        word: String,
        peak_before_bs: Option<String>,
        dot_char: char,
        on_screen_word_chars: Option<usize>,
        lotus_composing: bool,
        post_autocorrect: Option<PostAutocorrectOrigin>,
    },
    /// Saw `;` right after `word`; waiting 1 key to distinguish pinky contraction slip (`"don;t"`)
    /// from prose semicolon (`"chagnes; "`).
    PendingSemicolon {
        word: String,
        peak_before_bs: Option<String>,
        on_screen_word_chars: Option<usize>,
        lotus_composing: bool,
        post_autocorrect: Option<PostAutocorrectOrigin>,
    },
    /// Word was just committed untouched followed by `trailing_spaces` spaces (`' '`),
    /// allowing post-Space `BackSpace` or `Ctrl+BackSpace` manual typo learning.
    AfterWord {
        word: String,
        prev_word_before: Option<String>,
        prev_pair: Option<(String, Option<String>)>,
        trailing_spaces: usize,
    },
    /// Word was just autocorrected (`raw_typed -> applied + trailing_boundaries`);
    /// post-correction `BackSpace` follows `settings.undo_mode` (`"step"`, `"immediate"`, `"off"`)
    /// within `undo_window_ms`.
    JustAutocorrected {
        raw_typed: String,
        applied: String,
        prev_word_before: Option<String>,
        trailing_boundaries: String,
        is_snippet: bool,
        corrected_at_ms: u64,
        was_space_fix: bool,
        orig_lang: LangId,
    },
    /// User pressed `1x BackSpace` on `JustAutocorrected`, restoring `buf = raw_typed`.
    EditingRestored {
        raw_typed: String,
        rejected: String,
        prev_word_before: Option<String>,
        buf: String,
        is_snippet: bool,
        was_space_fix: bool,
        orig_lang: LangId,
    },
    /// User backspaced across `Space` into the previously committed untouched word.
    EditingPrevious {
        orig_word: String,
        prev_word_before: Option<String>,
        prev_pair: Option<(String, Option<String>)>,
        buf: String,
    },
    /// User backspaced across a second `Space` into a `(word1, word2)` pair.
    EditingPreviousPair {
        orig_w1: String,
        orig_w2: String,
        prev_word_before: Option<String>,
        buf_w1: String,
        committed_w1: Option<String>,
        buf_w2: String,
    },
}

/// Zero-allocation borrowed snapshot of `SmartKeySession`'s live shadow buffer and mode
/// for the flight-recorder diagnostic trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionDebugSnapshot<'a> {
    pub mode: &'static str,
    pub active_buf: &'a str,
    pub aux_text: &'a str,
    pub prev_word: &'a str,
    pub trailing_count: usize,
    pub lotus_composing: bool,
}

/// Fixed-capacity stateless RAM ring buffer tracking up to 10 confirmed prose words
/// in the current clause for zero-allocation trigram and context lookups.
#[derive(Debug, Clone, Default)]
pub struct ContextRingBuffer {
    words: VecDeque<String>, // cap = 10, lowercased prose tokens
}

impl ContextRingBuffer {
    pub const CAPACITY: usize = 10;

    pub fn new() -> Self {
        Self {
            words: VecDeque::with_capacity(Self::CAPACITY),
        }
    }

    pub fn push(&mut self, word: &str) {
        let trimmed =
            word.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_lowercase();
        if self.words.len() == Self::CAPACITY {
            self.words.pop_front();
        }
        self.words.push_back(lower);
    }

    pub fn pop_last(&mut self) -> Option<String> {
        self.words.pop_back()
    }

    pub fn clear(&mut self) {
        self.words.clear();
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn words(&self) -> &VecDeque<String> {
        &self.words
    }

    /// Returns `(w_{t-2}, w_{t-1})` for zero-allocation trigram lookup.
    pub fn prev_pair(&self) -> (Option<&str>, Option<&str>) {
        let n = self.words.len();
        match n {
            0 => (None, None),
            1 => (None, Some(self.words[0].as_str())),
            _ => (Some(self.words[n - 2].as_str()), Some(self.words[n - 1].as_str())),
        }
    }

    /// Writes up to `Self::CAPACITY` (`10`) lowercased context words in chronological order
    /// (`oldest..=newest`) into `buf` with zero heap allocations and returns the count written.
    pub fn fill_slice<'a>(&'a self, buf: &mut [&'a str; Self::CAPACITY]) -> usize {
        let mut count = 0usize;
        for w in &self.words {
            if count >= Self::CAPACITY {
                break;
            }
            buf[count] = w.as_str();
            count += 1;
        }
        count
    }

    /// Reconstructs up to the last `10` alphabetic tokens in the current clause after
    /// `reconcile_surrounding` detects a cursor jump (`NavOrClick`).
    ///
    /// If `surrounding_before_cursor` is empty or ends with sentence/clause punctuation,
    /// clears the ring. If `surrounding_before_cursor` does NOT end with whitespace
    /// (cursor jumped mid-word, e.g. `"the qui"`), strips the trailing incomplete
    /// non-whitespace token before extracting up to 10 tokens after the nearest
    /// preceding clause/sentence boundary.
    pub fn reconcile_whitespace_jump(&mut self, surrounding_before_cursor: &str) {
        self.words.clear();
        if surrounding_before_cursor.is_empty() {
            return;
        }
        let completed_prefix = if surrounding_before_cursor
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
        {
            surrounding_before_cursor
        } else {
            match surrounding_before_cursor.rfind(char::is_whitespace) {
                Some(ws_idx) => &surrounding_before_cursor[..ws_idx],
                None => return,
            }
        };

        let trimmed_end = completed_prefix.trim_end();
        if trimmed_end.is_empty() {
            return;
        }
        if trimmed_end
            .chars()
            .next_back()
            .is_some_and(|c| matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | ')'))
        {
            return;
        }

        let clause = match trimmed_end.rfind(['.', '!', '?', ',', ';', ':', ')', '\n', '\r']) {
            Some(idx) => {
                let ch_len = trimmed_end[idx..].chars().next().map_or(1, char::len_utf8);
                &trimmed_end[idx + ch_len..]
            }
            None => trimmed_end,
        };

        let mut collected: Vec<&str> = Vec::new();
        for tok in clause.split_whitespace() {
            let core = tok.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');
            if !core.is_empty() {
                collected.push(core);
            }
        }
        let start = collected.len().saturating_sub(Self::CAPACITY);
        for tok in &collected[start..] {
            self.push(tok);
        }
    }
}

/// Per-window (`InputContext`) shadow-buffer state machine.
pub struct SmartKeySession {
    profile: AppProfile,
    lang: LangId,
    app: Option<String>,
    mode: Mode,
    prev_word: Option<String>,
    context_ring: ContextRingBuffer,
    lang_momentum: VecDeque<f32>,
    at_sentence_start: bool,
    suppress_sentence_cap: bool,
    in_markdown_code: bool,
    /// True when `fcitx5-lotus` is actively composing (false when Lotus is in `Off`/`Default` mode
    /// and forwarding raw ASCII keys without committing runes).
    lotus_composing: bool,
    /// Timestamp of the most recent key event processed on this session (guards `SurroundingText`
    /// reconciliation against asynchronous toolkit key-echo lag).
    last_key_ms: u64,
    /// Unknown non-word (`do_not_learn == false`) waiting for confirmation that the user moved on
    /// without backspacing it (`3x -> personal_dict`), tagged with the `AppProfile` active at commit.
    pending_unknown: Option<(LangId, String, AppProfile)>,
    /// Confirmed prose word waiting for the user to move on without backspacing before entering `RecentWordCache`.
    pending_recent_word: Option<(LangId, String)>,
    /// Tracks pending mobile `revertCommit` for HeliBoard word-level hooks.
    mobile_pending_undo: Option<(String, String, Option<String>)>,
    /// Contiguous single-word history before a single `' '` for cross-space resegmentation / rollback.
    last_contiguous: Option<ContiguousPrevWord>,
    /// Deferred manual edit waiting one word to detect `orig -> "w1 w2"` missed-space splits.
    pending_split: Option<PendingSplit>,
    /// Mobile runtime override for sentence-start auto-capitalization (`None` = defer to `rules.toml`).
    mobile_auto_cap_sentence: Option<bool>,
    /// Mobile runtime toggle for double-space period insertion (`"word  "` -> `"word. "`).
    mobile_double_space_period: bool,
    /// When true on mobile with `lang == "vi"`, SmartKey composes Vietnamese Telex directly inside
    /// `SmartKeySession` instead of delegating composition to an external IME like `fcitx5-lotus`.
    mobile_self_compose_vi: bool,
    /// Timestamp of the immediately preceding single space commit for double-space period detection.
    last_space_ms: Option<u64>,
    /// Deferred `resolve_pending_undo_log` calls queued by `set_lang` until `&mut SmartKeyEngine` is available.
    deferred_undo_aborts: Vec<(String, String, UndoResolution)>,
    /// Deferred `cancel_pending_unfixed_unknown` calls queued by `set_lang`.
    deferred_cancelled_unknowns: Vec<String>,
}

impl Default for SmartKeySession {
    fn default() -> Self {
        Self::new()
    }
}

impl SmartKeySession {
    pub fn new() -> Self {
        Self {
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
            pending_unknown: None,
            pending_recent_word: None,
            mobile_pending_undo: None,
            last_contiguous: None,
            pending_split: None,
            mobile_auto_cap_sentence: None,
            mobile_double_space_period: false,
            mobile_self_compose_vi: false,
            last_space_ms: None,
            deferred_undo_aborts: Vec::new(),
            deferred_cancelled_unknowns: Vec::new(),
        }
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
    fn is_self_composed_vi(&self, engine: &SmartKeyEngine) -> bool {
        self.mobile_self_compose_vi
            && self.lang.as_str() == "vi"
            && self.lotus_composing
            && engine.store.compiled().vi_lotus_enabled
            && !self.in_markdown_code
            && self.profile != AppProfile::Bypass
    }

    /// Returns the inline composing preedit string for mobile adapters (`fcitx5-android`),
    /// composing Vietnamese Telex on screen when self-composed mode is active.
    pub fn composing_preedit(&self, engine: &SmartKeyEngine) -> Option<String> {
        let self_vi = self.is_self_composed_vi(engine);
        match &self.mode {
            Mode::Composing { buf, .. } => Some(if self_vi {
                engine
                    .simulate_vi_lotus(buf, engine.effective_lotus_options())
                    .preedit_before_break
            } else {
                buf.clone()
            }),
            Mode::PendingTrailingDot {
                word,
                dot_char,
                post_autocorrect: None,
                ..
            } => {
                let mut out = if self_vi {
                    engine
                        .simulate_vi_lotus(word, engine.effective_lotus_options())
                        .committed_at_break
                } else {
                    word.clone()
                };
                out.push(*dot_char);
                Some(out)
            }
            Mode::PendingSemicolon {
                word,
                post_autocorrect: None,
                ..
            } => {
                let mut out = if self_vi {
                    engine
                        .simulate_vi_lotus(word, engine.effective_lotus_options())
                        .committed_at_break
                } else {
                    word.clone()
                };
                out.push(';');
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
                    .simulate_vi_lotus(buf, engine.effective_lotus_options())
                    .committed_at_break
            } else {
                buf.clone()
            }),
            Mode::PendingTrailingDot {
                word,
                dot_char,
                post_autocorrect: None,
                ..
            } => {
                let mut out = if self_vi {
                    engine
                        .simulate_vi_lotus(word, engine.effective_lotus_options())
                        .committed_at_break
                } else {
                    word.clone()
                };
                out.push(*dot_char);
                Some(out)
            }
            Mode::PendingSemicolon {
                word,
                post_autocorrect: None,
                ..
            } => {
                let mut out = if self_vi {
                    engine
                        .simulate_vi_lotus(word, engine.effective_lotus_options())
                        .committed_at_break
                } else {
                    word.clone()
                };
                out.push(';');
                Some(out)
            }
            _ => None,
        }
    }

    fn effective_scorer_config<'a>(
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
            self.pending_split = None;
            self.prev_word = None;
            self.last_contiguous = None;
            self.context_ring.clear();
            self.lang_momentum.clear();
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
                self.last_contiguous = None;
                self.prev_word = None;
                self.context_ring.clear();
                self.last_space_ms = None;
            } else {
                if let Some(PendingSplit::RestoredEdit {
                    raw_typed,
                    rejected,
                    ..
                }) = self.pending_split.take()
                {
                    self.deferred_undo_aborts.push((
                        raw_typed,
                        rejected,
                        UndoResolution::ClauseErased,
                    ));
                }
                if let Some((_, pending_w, _)) = self.pending_unknown.take() {
                    self.deferred_cancelled_unknowns.push(pending_w);
                }
                let prev_mode = std::mem::replace(&mut self.mode, Mode::Idle);
                match prev_mode {
                    Mode::EditingRestored {
                        raw_typed,
                        rejected,
                        ..
                    } => {
                        self.pending_recent_word = None;
                        self.deferred_undo_aborts.push((
                            raw_typed,
                            rejected,
                            UndoResolution::ClauseErased,
                        ));
                    }
                    Mode::EditingPrevious { .. } | Mode::EditingPreviousPair { .. } => {
                        self.pending_recent_word = None;
                    }
                    _ => {}
                }
                self.prev_word = None;
                self.last_contiguous = None;
                self.context_ring.clear();
                self.lang_momentum.clear();
                self.last_space_ms = None;
            }
        }
        self.lang = lang;
    }

    fn drain_deferred_store_cleanups(&mut self, engine: &mut SmartKeyEngine) {
        for (raw_typed, rejected, res) in self.deferred_undo_aborts.drain(..) {
            engine
                .store
                .resolve_pending_undo_log(&raw_typed, &rejected, res);
        }
        for pending_w in self.deferred_cancelled_unknowns.drain(..) {
            engine.store.cancel_pending_unfixed_unknown(&pending_w);
        }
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
            Mode::PendingTrailingDot {
                word,
                peak_before_bs,
                ..
            } => (
                "PendingDot",
                word.as_str(),
                peak_before_bs.as_deref().unwrap_or(""),
                1,
            ),
            Mode::PendingSemicolon {
                word,
                peak_before_bs,
                ..
            } => (
                "PendingSemi",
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

    fn reset_state_only(&mut self) {
        self.mode = Mode::Idle;
        self.prev_word = None;
        self.context_ring.clear();
        self.lang_momentum.clear();
        self.at_sentence_start = true;
        self.suppress_sentence_cap = false;
        self.in_markdown_code = false;
        self.lotus_composing = true;
        self.last_key_ms = 0;
        self.pending_unknown = None;
        self.pending_recent_word = None;
        self.mobile_pending_undo = None;
        self.last_contiguous = None;
        self.pending_split = None;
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
        self.drain_deferred_store_cleanups(engine);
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
                            .simulate_vi_lotus(buf, engine.effective_lotus_options())
                            .preedit_before_break;
                        !tail_token_matches(tail_token, buf)
                            && !tail_token_matches(tail_token, &preedit)
                    } else {
                        !tail_token_matches(tail_token, buf)
                    }
                }
            }
            Mode::PendingTrailingDot {
                word,
                dot_char,
                lotus_composing,
                post_autocorrect,
                ..
            } => {
                let mut expected = if post_autocorrect.is_none()
                    && self.lang.as_str() == "vi"
                    && *lotus_composing
                {
                    engine
                        .simulate_vi_lotus(word, engine.effective_lotus_options())
                        .committed_at_break
                } else {
                    word.clone()
                };
                expected.push(*dot_char);
                !ends_with_or_window_suffix(before, &expected)
            }
            Mode::PendingSemicolon {
                word,
                lotus_composing,
                post_autocorrect,
                ..
            } => {
                let mut expected = if post_autocorrect.is_none()
                    && self.lang.as_str() == "vi"
                    && *lotus_composing
                {
                    engine
                        .simulate_vi_lotus(word, engine.effective_lotus_options())
                        .committed_at_break
                } else {
                    word.clone()
                };
                expected.push(';');
                !ends_with_or_window_suffix(before, &expected)
            }
            _ => false,
        };
        if should_reset {
            self.pending_recent_word = None;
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
        self.drain_deferred_store_cleanups(engine);
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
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
            self.pending_recent_word = None;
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
        self.drain_deferred_store_cleanups(engine);
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        engine.store.reload_if_modified();
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.reset_state_only();
            return Vec::new();
        }
        if let Some(PendingSplit::RestoredEdit {
            raw_typed,
            rejected,
            ..
        }) = self.pending_split.take()
        {
            engine.store.resolve_pending_undo_log(
                &raw_typed,
                &rejected,
                UndoResolution::ClauseErased,
            );
        }
        if let Some((_, pending_w, _)) = self.pending_unknown.take() {
            engine.store.cancel_pending_unfixed_unknown(&pending_w);
        }
        if matches!(self.mode, Mode::JustAutocorrected { .. }) {
            self.flush_pending_recent_word(engine);
            let _ = engine.store.flush_dirty_state();
            self.lang_momentum.clear();
            self.last_contiguous = None;
            self.prev_word = None;
            self.context_ring.clear();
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
            self.pending_recent_word = None;
        } else {
            self.flush_pending_recent_word(engine);
        }
        let _ = engine.store.flush_dirty_state();
        self.mode = Mode::Idle;
        self.prev_word = None;
        self.context_ring.clear();
        self.lang_momentum.clear();
        self.lotus_composing = true;
        self.pending_unknown = None;
        self.pending_recent_word = None;
        self.mobile_pending_undo = None;
        self.last_contiguous = None;
        self.pending_split = None;
        self.last_space_ms = None;
        Vec::new()
    }

    fn stage_pending_recent_word(&mut self, engine: &mut SmartKeyEngine, text: &str) {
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
        self.pending_recent_word = Some((self.lang.clone(), trimmed.to_string()));
    }

    fn flush_pending_recent_word(&mut self, engine: &mut SmartKeyEngine) {
        if let Some((lang, text)) = self.pending_recent_word.take() {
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

    fn has_triple_ascii_repeat(lower: &str) -> bool {
        let bytes = lower.as_bytes();
        bytes.windows(3).any(|w| w[0] == w[1] && w[1] == w[2])
    }

    fn needs_an_for_english_word(lower: &str) -> Option<bool> {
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
    fn resolve_restored_non_snippet(
        engine: &mut SmartKeyEngine,
        lang: &LangId,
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
        let evs = resolve_restored_edit(
            &mut engine.store,
            lex,
            lang,
            prev_word_before,
            raw_typed,
            rejected,
            buf,
        );
        let is_self_confirm = evs
            .iter()
            .any(|e| matches!(e, LearnEvent::SelfConfirmCancelled));
        if was_space_fix && !is_self_confirm {
            engine.store.record_space_fix_undo();
        }
        events.extend(evs.into_iter().filter(|e| !matches!(e, LearnEvent::None)));
    }

    fn flush_pending_split(
        &mut self,
        engine: &mut SmartKeyEngine,
        w2_final: Option<&str>,
        events: &mut Vec<LearnEvent>,
    ) {
        let Some(ps) = self.pending_split.take() else {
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
                engine
                    .store
                    .add_session_word_shield(orig_lang.as_str(), &raw_lower);
                engine.store.add_session_pair_block(&raw_lower, &rej_lower);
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
                    let lex = engine.registry.lexicon(split_lang.as_str());
                    let rejected_ref = restored_info.as_ref().map(|(r, _, _)| r.as_str());
                    let evs = record_manual_space_split(
                        &mut engine.store,
                        lex,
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
                engine,
                &orig_lang,
                prev_before.as_deref(),
                &orig,
                &rejected,
                &w1,
                was_space_fix,
                events,
            );
        } else {
            let lex = engine.registry.lexicon(self.lang.as_str());
            let ev = record_manual_edit(
                &mut engine.store,
                lex,
                &self.lang,
                prev_before.as_deref(),
                &orig,
                &w1,
            );
            if !matches!(ev, LearnEvent::None) {
                events.push(ev);
            }
        }
    }

    fn shield_restored_session_only(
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
            engine
                .store
                .add_session_word_shield(orig_lang.as_str(), &raw_lower);
            engine.store.add_session_pair_block(&raw_lower, &rej_lower);
            events.push(LearnEvent::ShieldedWordSession { word: raw_lower });
        }
    }

    fn flush_pending_unknown(&mut self, engine: &mut SmartKeyEngine, events: &mut Vec<LearnEvent>) {
        if let Some((lang, word, typed_profile)) = self.pending_unknown.take() {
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
    fn is_immediate_boundary(ch: char) -> bool {
        matches!(
            ch,
            ' ' | '\t' | ',' | '!' | '?' | ')' | ']' | '}' | '"' | '”' | '»'
        )
    }

    #[inline]
    fn is_opening_delimiter_when_idle(ch: char) -> bool {
        matches!(ch, '(' | '[' | '{' | '"' | '“' | '¡' | '¿' | '«')
    }

    #[inline]
    fn ends_sentence(ch: char) -> bool {
        matches!(ch, '.' | '!' | '?')
    }

    fn push_clause_momentum(&mut self, score: f32) {
        if self.lang_momentum.len() == ContextRingBuffer::CAPACITY {
            self.lang_momentum.pop_front();
        }
        self.lang_momentum.push_back(score);
    }

    fn record_vi_clause_momentum(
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
            || engine.is_vi_dict_word(&lower)
            || engine.is_vi_slang_word(&lower)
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

    fn update_context_after_commit(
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
        self.drain_deferred_store_cleanups(engine);
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.reset_state_only();
            return SessionOutput::passthrough();
        }
        self.last_key_ms = now_ms;
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());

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
                    self.pending_recent_word = None;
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
                if matches!(
                    self.mode,
                    Mode::EditingRestored { .. }
                        | Mode::EditingPrevious { .. }
                        | Mode::EditingPreviousPair { .. }
                ) {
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
                if !matches!(
                    self.mode,
                    Mode::EditingRestored { .. }
                        | Mode::EditingPrevious { .. }
                        | Mode::EditingPreviousPair { .. }
                ) {
                    self.flush_pending_unknown(engine, &mut events);
                    self.flush_pending_recent_word(engine);
                }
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

    fn commit_active_without_autocorrect(
        &mut self,
        engine: &mut SmartKeyEngine,
        events: &mut Vec<LearnEvent>,
    ) {
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        match mode {
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                if !is_snippet && !buf.is_empty() {
                    Self::resolve_restored_non_snippet(
                        engine,
                        &orig_lang,
                        prev_word_before.as_deref(),
                        &raw_typed,
                        &rejected,
                        &buf,
                        was_space_fix,
                        events,
                    );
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
                } else {
                    engine.store.resolve_pending_undo_log(
                        &raw_typed,
                        &rejected,
                        UndoResolution::ClauseErased,
                    );
                }
                if !buf.is_empty() {
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq();
                }
            }
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                buf,
                ..
            } => {
                if !buf.is_empty() && !self.in_markdown_code {
                    self.maybe_record_vi_passthrough_repair(engine, &orig_word, &buf);
                    let lex = engine.registry.lexicon(self.lang.as_str());
                    let ev = record_manual_edit(
                        &mut engine.store,
                        lex,
                        &self.lang,
                        prev_word_before.as_deref(),
                        &orig_word,
                        &buf,
                    );
                    let check_unknown = matches!(
                        ev,
                        LearnEvent::Ignored(
                            crate::learner::SkipReason::TargetNotValidWord
                                | crate::learner::SkipReason::SameWord
                        )
                    );
                    if !matches!(ev, LearnEvent::None) {
                        events.push(ev);
                    }
                    if check_unknown {
                        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
                        let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
                        let ctx = EvalContext {
                            prev_word: prev_word_before.as_deref(),
                            prev2_word: self.context_ring.prev_pair().0,
                            recent_context: &ctx_buf[..ctx_len],
                            boundary_punct: None,
                            at_sentence_start: self.at_sentence_start,
                            suppress_sentence_cap: self.suppress_sentence_cap,
                            in_markdown_code: self.in_markdown_code,
                            profile: self.profile,
                        };
                        let eff_cfg = self.effective_scorer_config(engine.store.scorer_config());
                        if let EvalOutcome::Unchanged {
                            do_not_learn: false,
                            ..
                        } = engine.evaluate_token_for_lang_with_config_and_momentum(
                            self.lang.as_str(),
                            &buf,
                            &ctx,
                            &eff_cfg,
                            self.lotus_composing,
                            self.clause_log_odds(),
                        ) {
                            self.flush_pending_unknown(engine, events);
                            if engine
                                .store
                                .learning_config()
                                .allows_passive_unknown_in(self.profile)
                            {
                                self.pending_unknown =
                                    Some((self.lang.clone(), buf.clone(), self.profile));
                            }
                        }
                    }
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq();
                }
            }
            Mode::EditingPreviousPair {
                orig_w1,
                orig_w2,
                buf_w1,
                committed_w1,
                buf_w2,
                ..
            } => {
                if !self.in_markdown_code && self.profile != AppProfile::Bypass {
                    let lex = engine.registry.lexicon(self.lang.as_str());
                    if let Some(new_w1) = committed_w1 {
                        if !buf_w2.is_empty() {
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
                                events.push(ev);
                            }
                            if self.profile != AppProfile::Bypass {
                                engine.store.record_recent_word(&self.lang, &new_w1);
                            }
                            self.stage_pending_recent_word(engine, &buf_w2);
                            engine.store.bump_committed_word_seq();
                        } else if !new_w1.is_empty() && self.profile != AppProfile::Bypass {
                            engine.store.record_recent_word(&self.lang, &new_w1);
                        }
                    } else if !buf_w1.is_empty() {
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
                            events.push(ev);
                        }
                        self.stage_pending_recent_word(engine, &buf_w1);
                        engine.store.bump_committed_word_seq();
                    }
                }
            }
            Mode::PendingTrailingDot {
                word: buf,
                dot_char,
                post_autocorrect: Some(_),
                ..
            } => {
                if !buf.is_empty() {
                    self.update_context_after_commit(engine, &buf, Some(dot_char), false);
                }
            }
            Mode::PendingSemicolon {
                word: buf,
                post_autocorrect: Some(_),
                ..
            } => {
                if !buf.is_empty() {
                    self.update_context_after_commit(engine, &buf, Some(';'), false);
                }
            }
            Mode::PendingTrailingDot {
                word: buf,
                peak_before_bs,
                lotus_composing,
                post_autocorrect: None,
                ..
            }
            | Mode::PendingSemicolon {
                word: buf,
                peak_before_bs,
                lotus_composing,
                post_autocorrect: None,
                ..
            } if !buf.is_empty() => {
                if self.in_markdown_code {
                    self.flush_pending_recent_word(engine);
                } else {
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq();
                    self.record_active_buf_without_autocorrect(
                        engine,
                        buf,
                        peak_before_bs,
                        lotus_composing,
                        events,
                    );
                }
            }
            Mode::Composing {
                buf,
                peak_before_bs,
                ..
            } if !buf.is_empty() => {
                if self.in_markdown_code {
                    self.flush_pending_recent_word(engine);
                } else {
                    self.stage_pending_recent_word(engine, &buf);
                    engine.store.bump_committed_word_seq();
                    self.record_active_buf_without_autocorrect(
                        engine,
                        buf,
                        peak_before_bs,
                        self.lotus_composing,
                        events,
                    );
                }
            }
            _ => {}
        }
    }

    fn record_active_buf_without_autocorrect(
        &mut self,
        engine: &mut SmartKeyEngine,
        buf: String,
        peak_before_bs: Option<String>,
        lotus_active: bool,
        events: &mut Vec<LearnEvent>,
    ) {
        let check_unknown = if let Some(peak) = peak_before_bs {
            let lex = engine.registry.lexicon(self.lang.as_str());
            let ev = record_manual_edit(
                &mut engine.store,
                lex,
                &self.lang,
                self.prev_word.as_deref(),
                &peak,
                &buf,
            );
            let is_unk = matches!(
                ev,
                LearnEvent::Ignored(
                    crate::learner::SkipReason::TargetNotValidWord
                        | crate::learner::SkipReason::SameWord
                )
            );
            if !matches!(ev, LearnEvent::None) {
                events.push(ev);
            }
            is_unk
        } else {
            true
        };
        if check_unknown {
            let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
            let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
            let ctx = EvalContext {
                prev_word: self.prev_word.as_deref(),
                prev2_word: self.context_ring.prev_pair().0,
                recent_context: &ctx_buf[..ctx_len],
                boundary_punct: None,
                at_sentence_start: self.at_sentence_start,
                suppress_sentence_cap: self.suppress_sentence_cap,
                in_markdown_code: self.in_markdown_code,
                profile: self.profile,
            };
            let eff_cfg = self.effective_scorer_config(engine.store.scorer_config());
            if let EvalOutcome::Unchanged {
                do_not_learn: false,
                ..
            } = engine.evaluate_token_for_lang_with_config_and_momentum(
                self.lang.as_str(),
                &buf,
                &ctx,
                &eff_cfg,
                lotus_active,
                self.clause_log_odds(),
            ) {
                self.flush_pending_unknown(engine, events);
                if engine
                    .store
                    .learning_config()
                    .allows_passive_unknown_in(self.profile)
                {
                    self.pending_unknown = Some((self.lang.clone(), buf, self.profile));
                }
            }
        }
    }

    fn handle_backspace(&mut self, engine: &mut SmartKeyEngine, now_ms: u64) -> SessionOutput {
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        match mode {
            Mode::Idle => {
                self.pending_recent_word = None;
                if let Some((_, pending_w, _)) = self.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.prev_word = None;
                self.context_ring.clear();
                self.last_contiguous = None;
                SessionOutput::passthrough()
            }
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
                let (undo_window, undo_mode) = {
                    let c = engine.store.compiled();
                    (c.undo_window_ms, c.undo_mode)
                };
                let in_window = now_ms.saturating_sub(corrected_at_ms) <= undo_window;
                match undo_mode {
                    UndoMode::Immediate => {
                        if in_window {
                            self.pending_recent_word = None;
                            engine.store.log_backspace_undo(
                                &raw_typed,
                                &applied,
                                UndoResolution::Triggered,
                            );
                            let delete_chars =
                                applied.chars().count() + trailing_boundaries.chars().count();
                            let restored = raw_typed.clone();
                            for _ in applied.split_whitespace() {
                                self.context_ring.pop_last();
                            }
                            self.prev_word = prev_word_before.clone();
                            self.last_contiguous = None;
                            self.mode = Mode::EditingRestored {
                                raw_typed,
                                rejected: applied,
                                prev_word_before,
                                buf: restored.clone(),
                                is_snippet,
                                was_space_fix,
                                orig_lang,
                            };
                            SessionOutput {
                                action: SessionAction::Replace {
                                    delete_chars,
                                    insert: restored,
                                },
                                matched_kind: None,
                                learn_events: Vec::new(),
                            }
                        } else {
                            self.prev_word = None;
                            self.context_ring.clear();
                            self.last_contiguous = None;
                            SessionOutput::passthrough()
                        }
                    }
                    UndoMode::Step => {
                        if !in_window {
                            self.prev_word = None;
                            self.context_ring.clear();
                            self.last_contiguous = None;
                            SessionOutput::passthrough()
                        } else if !trailing_boundaries.is_empty() {
                            trailing_boundaries.pop();
                            self.last_contiguous = None;
                            if trailing_boundaries.is_empty() {
                                self.pending_recent_word = None;
                                self.at_sentence_start = false;
                                self.suppress_sentence_cap = false;
                            }
                            self.mode = Mode::JustAutocorrected {
                                raw_typed,
                                applied,
                                prev_word_before,
                                trailing_boundaries,
                                is_snippet,
                                corrected_at_ms: now_ms,
                                was_space_fix,
                                orig_lang,
                            };
                            SessionOutput::passthrough()
                        } else {
                            self.pending_recent_word = None;
                            engine.store.log_backspace_undo(
                                &raw_typed,
                                &applied,
                                UndoResolution::Triggered,
                            );
                            let delete_chars = applied.chars().count();
                            let restored = raw_typed.clone();
                            for _ in applied.split_whitespace() {
                                self.context_ring.pop_last();
                            }
                            self.prev_word = prev_word_before.clone();
                            self.last_contiguous = None;
                            self.mode = Mode::EditingRestored {
                                raw_typed,
                                rejected: applied,
                                prev_word_before,
                                buf: restored.clone(),
                                is_snippet,
                                was_space_fix,
                                orig_lang,
                            };
                            SessionOutput {
                                action: SessionAction::Replace {
                                    delete_chars,
                                    insert: restored,
                                },
                                matched_kind: None,
                                learn_events: Vec::new(),
                            }
                        }
                    }
                    UndoMode::Off => {
                        if in_window && !trailing_boundaries.is_empty() {
                            trailing_boundaries.pop();
                            self.last_contiguous = None;
                            if trailing_boundaries.is_empty() {
                                self.pending_recent_word = None;
                                self.at_sentence_start = false;
                                self.suppress_sentence_cap = false;
                            }
                            self.mode = Mode::JustAutocorrected {
                                raw_typed,
                                applied,
                                prev_word_before,
                                trailing_boundaries,
                                is_snippet,
                                corrected_at_ms: now_ms,
                                was_space_fix,
                                orig_lang,
                            };
                        } else if trailing_boundaries.is_empty() {
                            self.pending_recent_word = None;
                            self.last_contiguous = None;
                            for _ in applied.split_whitespace() {
                                self.context_ring.pop_last();
                            }
                            let mut buf = applied;
                            buf.pop();
                            if buf.is_empty() {
                                self.prev_word = None;
                                self.context_ring.clear();
                            } else {
                                self.prev_word = prev_word_before;
                                self.mode = Mode::Composing {
                                    buf,
                                    peak_before_bs: None,
                                    origin: InputOrigin::PlainAscii,
                                };
                            }
                        } else {
                            self.prev_word = None;
                            self.context_ring.clear();
                            self.last_contiguous = None;
                        }
                        SessionOutput::passthrough()
                    }
                }
            }
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                mut buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                self.pending_recent_word = None;
                if buf.is_empty() {
                    // Clause-Erase Cancel: user held BackSpace past index 0 into previous word!
                    engine.store.resolve_pending_undo_log(
                        &raw_typed,
                        &rejected,
                        UndoResolution::ClauseErased,
                    );
                    if was_space_fix {
                        engine.store.record_space_fix_undo();
                    }
                    self.prev_word = None;
                    self.context_ring.clear();
                    self.last_contiguous = None;
                } else {
                    buf.pop();
                    self.mode = Mode::EditingRestored {
                        raw_typed,
                        rejected,
                        prev_word_before,
                        buf,
                        is_snippet,
                        was_space_fix,
                        orig_lang,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::AfterWord {
                word,
                prev_word_before,
                prev_pair,
                trailing_spaces,
            } => {
                self.pending_recent_word = None;
                // Cancel untouched-unknown staging since user immediately backspaced into this word!
                if let Some((_, pending_w, _)) = self.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.last_contiguous = None;
                if trailing_spaces > 1 {
                    self.mode = Mode::AfterWord {
                        word,
                        prev_word_before,
                        prev_pair,
                        trailing_spaces: trailing_spaces - 1,
                    };
                } else if let Some(ps) = self.pending_split.take() {
                    self.context_ring.pop_last();
                    match ps {
                        PendingSplit::ManualEdit {
                            orig_word,
                            prev_word_before: pwb,
                            w1,
                        } => {
                            self.prev_word = pwb.clone();
                            self.mode = Mode::EditingPrevious {
                                orig_word,
                                prev_word_before: pwb,
                                prev_pair,
                                buf: w1,
                            };
                        }
                        PendingSplit::RestoredEdit {
                            raw_typed,
                            rejected,
                            prev_word_before: pwb,
                            w1,
                            was_space_fix,
                            orig_lang,
                        } => {
                            self.prev_word = pwb.clone();
                            self.mode = Mode::EditingRestored {
                                raw_typed,
                                rejected,
                                prev_word_before: pwb,
                                buf: w1,
                                is_snippet: false,
                                was_space_fix,
                                orig_lang,
                            };
                        }
                    }
                } else {
                    self.context_ring.pop_last();
                    self.prev_word = prev_word_before.clone();
                    self.mode = Mode::EditingPrevious {
                        orig_word: word.clone(),
                        prev_word_before,
                        prev_pair,
                        buf: word,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                prev_pair,
                mut buf,
            } => {
                self.pending_recent_word = None;
                self.last_contiguous = None;
                if buf.is_empty() {
                    if let Some((orig_w1, prev_before_w1)) = prev_pair {
                        self.context_ring.pop_last();
                        self.prev_word = prev_before_w1.clone();
                        self.mode = Mode::EditingPreviousPair {
                            orig_w1: orig_w1.clone(),
                            orig_w2: orig_word,
                            prev_word_before: prev_before_w1,
                            buf_w1: orig_w1,
                            committed_w1: None,
                            buf_w2: String::new(),
                        };
                    } else {
                        // Row 6: Backspaced past index 0 into a 2nd word -> ignore (`>1` word erase)!
                        self.prev_word = None;
                        self.context_ring.clear();
                    }
                } else {
                    buf.pop();
                    self.mode = Mode::EditingPrevious {
                        orig_word,
                        prev_word_before,
                        prev_pair,
                        buf,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::EditingPreviousPair {
                orig_w1,
                orig_w2,
                prev_word_before,
                mut buf_w1,
                mut committed_w1,
                mut buf_w2,
            } => {
                self.last_contiguous = None;
                if committed_w1.is_some() {
                    if buf_w2.is_empty() {
                        buf_w1 = committed_w1.take().unwrap_or_default();
                    } else {
                        buf_w2.pop();
                    }
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1,
                        committed_w1,
                        buf_w2,
                    };
                } else if buf_w1.is_empty() {
                    self.prev_word = None;
                    self.context_ring.clear();
                } else {
                    buf_w1.pop();
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1,
                        committed_w1,
                        buf_w2,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::PendingTrailingDot {
                word,
                peak_before_bs,
                lotus_composing,
                post_autocorrect,
                ..
            }
            | Mode::PendingSemicolon {
                word,
                peak_before_bs,
                lotus_composing,
                post_autocorrect,
                ..
            } => {
                // Backspace deletes the provisional `.`, `:`, or `;`
                if let Some(origin) = post_autocorrect {
                    self.at_sentence_start = false;
                    self.suppress_sentence_cap = false;
                    self.mode = Mode::JustAutocorrected {
                        raw_typed: origin.raw_typed,
                        applied: word,
                        prev_word_before: origin.prev_word_before,
                        trailing_boundaries: String::new(),
                        is_snippet: origin.is_snippet,
                        corrected_at_ms: now_ms,
                        was_space_fix: origin.was_space_fix,
                        orig_lang: origin.orig_lang,
                    };
                } else {
                    self.lotus_composing = lotus_composing;
                    self.mode = Mode::Composing {
                        buf: word,
                        peak_before_bs,
                        origin: InputOrigin::PlainAscii,
                    };
                }
                SessionOutput::passthrough()
            }
            Mode::Composing {
                mut buf,
                mut peak_before_bs,
                origin,
            } => {
                if buf.is_empty() {
                    self.prev_word = None;
                    self.context_ring.clear();
                } else {
                    let cur_chars = buf.chars().count();
                    if cur_chars >= 3 || self.lang.as_str() == "vi" {
                        let replace_peak = match &peak_before_bs {
                            None => true,
                            Some(prev_peak) => cur_chars > prev_peak.chars().count(),
                        };
                        if replace_peak {
                            peak_before_bs = Some(buf.clone());
                        }
                    }
                    if self.lang.as_str() == "vi" && self.lotus_composing {
                        let opts = engine.effective_lotus_options();
                        buf = crate::vi_telex::backspace_telex_keys(
                            &buf,
                            opts,
                            engine.active_vi_syllables(),
                        );
                    } else {
                        buf.pop();
                    }
                    if buf.is_empty() {
                        peak_before_bs = None;
                    }
                    if !(buf.is_empty() && self.lang.as_str() == "vi" && self.lotus_composing) {
                        self.mode = Mode::Composing {
                            buf,
                            peak_before_bs,
                            origin,
                        };
                    }
                }
                SessionOutput::passthrough()
            }
        }
    }

    fn handle_ctrl_backspace(&mut self, engine: &mut SmartKeyEngine) -> SessionOutput {
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        match mode {
            Mode::JustAutocorrected {
                raw_typed,
                applied,
                prev_word_before,
                trailing_boundaries,
                is_snippet,
                corrected_at_ms,
                was_space_fix,
                orig_lang,
            } => {
                self.pending_recent_word = None;
                let (undo_window, undo_mode) = {
                    let c = engine.store.compiled();
                    (c.undo_window_ms, c.undo_mode)
                };
                self.last_contiguous = None;
                let single_word_space = !applied.chars().any(char::is_whitespace)
                    && trailing_boundaries.chars().all(char::is_whitespace);
                if undo_mode == UndoMode::Off {
                    if single_word_space {
                        self.prev_word = prev_word_before;
                        self.context_ring.pop_last();
                    } else {
                        self.prev_word = None;
                        self.context_ring.clear();
                    }
                } else if self.last_key_ms.saturating_sub(corrected_at_ms) <= undo_window
                    && single_word_space
                {
                    engine.store.log_backspace_undo(
                        &raw_typed,
                        &applied,
                        UndoResolution::Triggered,
                    );
                    self.context_ring.pop_last();
                    self.prev_word = prev_word_before.clone();
                    self.mode = Mode::EditingRestored {
                        raw_typed,
                        rejected: applied,
                        prev_word_before,
                        buf: String::new(),
                        is_snippet,
                        was_space_fix,
                        orig_lang,
                    };
                } else {
                    self.prev_word = None;
                    self.context_ring.clear();
                }
            }
            Mode::AfterWord {
                word,
                prev_word_before,
                prev_pair,
                ..
            } => {
                self.pending_recent_word = None;
                if let Some((_, pending_w, _)) = self.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.last_contiguous = None;
                if let Some(ps) = self.pending_split.take() {
                    let mut dummy = Vec::new();
                    self.pending_split = Some(ps);
                    self.flush_pending_split(engine, None, &mut dummy);
                }
                self.context_ring.pop_last();
                self.prev_word = prev_word_before.clone();
                self.mode = Mode::EditingPrevious {
                    orig_word: word,
                    prev_word_before,
                    prev_pair,
                    buf: String::new(),
                };
            }
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                prev_pair,
                buf,
            } if !buf.is_empty() => {
                self.pending_recent_word = None;
                self.last_contiguous = None;
                self.mode = Mode::EditingPrevious {
                    orig_word,
                    prev_word_before,
                    prev_pair,
                    buf: String::new(),
                };
            }
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                self.pending_recent_word = None;
                self.last_contiguous = None;
                if buf.is_empty() {
                    engine.store.resolve_pending_undo_log(
                        &raw_typed,
                        &rejected,
                        UndoResolution::ClauseErased,
                    );
                    if was_space_fix {
                        engine.store.record_space_fix_undo();
                    }
                    self.prev_word = None;
                    self.context_ring.clear();
                } else {
                    self.mode = Mode::EditingRestored {
                        raw_typed,
                        rejected,
                        prev_word_before,
                        buf: String::new(),
                        is_snippet,
                        was_space_fix,
                        orig_lang,
                    };
                }
            }
            Mode::EditingPreviousPair {
                orig_w1,
                orig_w2,
                prev_word_before,
                buf_w1,
                committed_w1,
                buf_w2,
            } if committed_w1.is_some() => {
                self.pending_recent_word = None;
                self.last_contiguous = None;
                if !buf_w2.is_empty() {
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1,
                        committed_w1,
                        buf_w2: String::new(),
                    };
                } else {
                    self.mode = Mode::EditingPreviousPair {
                        orig_w1,
                        orig_w2,
                        prev_word_before,
                        buf_w1: String::new(),
                        committed_w1: None,
                        buf_w2: String::new(),
                    };
                }
            }
            Mode::EditingPreviousPair {
                orig_w1,
                orig_w2,
                prev_word_before,
                buf_w1,
                committed_w1: None,
                buf_w2,
            } if !buf_w1.is_empty() => {
                self.pending_recent_word = None;
                self.last_contiguous = None;
                self.mode = Mode::EditingPreviousPair {
                    orig_w1,
                    orig_w2,
                    prev_word_before,
                    buf_w1: String::new(),
                    committed_w1: None,
                    buf_w2,
                };
            }
            Mode::Composing { buf, origin, .. } if !buf.is_empty() => {
                self.mode = Mode::Composing {
                    buf: String::new(),
                    peak_before_bs: None,
                    origin,
                };
            }
            _ => {
                // Deleting past index 0 into previous word -> reset cleanly to Idle
                self.pending_recent_word = None;
                if let Some((_, pending_w, _)) = self.pending_unknown.take() {
                    engine.store.cancel_pending_unfixed_unknown(&pending_w);
                }
                self.prev_word = None;
                self.context_ring.clear();
            }
        }
        SessionOutput::passthrough()
    }

    fn finish_post_autocorrect_pending_punct(
        &mut self,
        engine: &SmartKeyEngine,
        word: String,
        punct_char: char,
        origin: PostAutocorrectOrigin,
        next_ch: char,
        now_ms: u64,
    ) -> SessionOutput {
        if Self::is_immediate_boundary(next_ch) {
            self.update_context_after_commit(engine, &word, Some(punct_char), false);
            let mut trailing_boundaries = String::with_capacity(4);
            trailing_boundaries.push(punct_char);
            trailing_boundaries.push(next_ch);
            self.mode = Mode::JustAutocorrected {
                raw_typed: origin.raw_typed,
                applied: word,
                prev_word_before: origin.prev_word_before,
                trailing_boundaries,
                is_snippet: origin.is_snippet,
                corrected_at_ms: now_ms,
                was_space_fix: origin.was_space_fix,
                orig_lang: origin.orig_lang,
            };
        } else {
            self.pending_recent_word = None;
            for _ in word.split_whitespace() {
                self.context_ring.pop_last();
            }
            self.prev_word = origin.prev_word_before;
            self.last_contiguous = None;
            let mut merged = word;
            merged.push(punct_char);
            merged.push(next_ch);
            self.mode = Mode::Composing {
                buf: merged,
                peak_before_bs: None,
                origin: InputOrigin::PlainAscii,
            };
        }
        SessionOutput::passthrough()
    }

    fn handle_char(&mut self, engine: &mut SmartKeyEngine, ch: char, now_ms: u64) -> SessionOutput {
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
                self.pending_recent_word = None;
            }
            self.mode = Mode::Idle;
            self.last_contiguous = None;
            self.prev_word = None;
            self.context_ring.clear();
            self.in_markdown_code = !self.in_markdown_code;
            return SessionOutput::with_events(learn_events);
        }

        let mut learn_events = Vec::new();
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);

        match mode {
            // 1. Resolve provisional `.` or `:` lookahead (`"chagnes. "` vs `"teh.com"` / `"localhost:8080"`)
            Mode::PendingTrailingDot {
                word,
                peak_before_bs,
                dot_char,
                on_screen_word_chars,
                lotus_composing,
                post_autocorrect,
            } => {
                if let Some(origin) = post_autocorrect {
                    return self.finish_post_autocorrect_pending_punct(
                        engine, word, dot_char, origin, ch, now_ms,
                    );
                }
                if Self::is_immediate_boundary(ch) {
                    return self.finish_token_at_boundary_inner(
                        engine,
                        word,
                        peak_before_bs,
                        Some(dot_char),
                        ch,
                        1, // `dot_char` is already in client buffer
                        on_screen_word_chars,
                        false,
                        lotus_composing,
                        now_ms,
                        learn_events,
                    );
                }
                // Followed by non-boundary (`teh.com`, `e.g`, `localhost:8080`, `...`): merge into token!
                let mut merged = word;
                merged.push(dot_char);
                merged.push(ch);
                self.mode = Mode::Composing {
                    buf: merged,
                    peak_before_bs,
                    origin: InputOrigin::PlainAscii,
                };
                return SessionOutput::passthrough();
            }

            // 2. Resolve provisional `;` lookahead (`"don;t "` vs `"chagnes; "`)
            Mode::PendingSemicolon {
                word,
                peak_before_bs,
                on_screen_word_chars,
                lotus_composing,
                post_autocorrect,
            } => {
                if let Some(origin) = post_autocorrect {
                    return self.finish_post_autocorrect_pending_punct(
                        engine, word, ';', origin, ch, now_ms,
                    );
                }
                if Self::is_immediate_boundary(ch) {
                    return self.finish_token_at_boundary_inner(
                        engine,
                        word,
                        peak_before_bs,
                        Some(';'),
                        ch,
                        1, // `';'` is already in client buffer
                        on_screen_word_chars,
                        false,
                        lotus_composing,
                        now_ms,
                        learn_events,
                    );
                }
                let mut merged = word;
                merged.push(';');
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
                            self.pending_split = Some(PendingSplit::RestoredEdit {
                                raw_typed,
                                rejected,
                                prev_word_before: prev_word_before.clone(),
                                w1: buf.clone(),
                                was_space_fix,
                                orig_lang: orig_lang.clone(),
                            });
                        } else {
                            Self::resolve_restored_non_snippet(
                                engine,
                                &orig_lang,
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
                    let prev_at_sentence_start =
                        self.at_sentence_start && !self.suppress_sentence_cap;
                    if !buf.is_empty() {
                        self.stage_pending_recent_word(engine, &buf);
                        engine.store.bump_committed_word_seq();
                    }
                    self.update_context_after_commit(engine, &buf, punct, is_space);
                    if is_pure_space && !buf.is_empty() && !buf.chars().any(char::is_whitespace)
                        && self.lang.as_str() != "vi"
                    {
                        self.last_contiguous = Some(ContiguousPrevWord {
                            raw_typed: buf.clone(),
                            on_screen: buf.clone(),
                            prev_before: prev_word_before.clone(),
                            space_count: 1,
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
                            self.pending_split = Some(PendingSplit::ManualEdit {
                                orig_word,
                                prev_word_before: prev_word_before.clone(),
                                w1: buf.clone(),
                            });
                        } else if !self.in_markdown_code {
                            self.maybe_record_vi_passthrough_repair(engine, &orig_word, &buf);
                            let lex = engine.registry.lexicon(self.lang.as_str());
                            let ev = record_manual_edit(
                                &mut engine.store,
                                lex,
                                &self.lang,
                                prev_word_before.as_deref(),
                                &orig_word,
                                &buf,
                            );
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
                                } = engine.evaluate_token_for_lang_with_config_and_momentum(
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
                                        self.pending_unknown =
                                            Some((self.lang.clone(), buf.clone(), self.profile));
                                    }
                                }
                            }
                        }
                    }
                    let prev_at_sentence_start =
                        self.at_sentence_start && !self.suppress_sentence_cap;
                    if !buf.is_empty() {
                        self.stage_pending_recent_word(engine, &buf);
                        engine.store.bump_committed_word_seq();
                    }
                    self.update_context_after_commit(engine, &buf, punct, is_space);
                    if is_pure_space && !buf.is_empty() && !buf.chars().any(char::is_whitespace)
                        && self.lang.as_str() != "vi"
                    {
                        self.last_contiguous = Some(ContiguousPrevWord {
                            raw_typed: buf.clone(),
                            on_screen: buf.clone(),
                            prev_before: prev_word_before.clone(),
                            space_count: 1,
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
                        if !buf_w2.is_empty()
                            && !self.in_markdown_code
                            && self.profile != AppProfile::Bypass
                        {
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
                        let prev_at_sentence_start =
                            self.at_sentence_start && !self.suppress_sentence_cap;
                        if !buf_w2.is_empty() {
                            if self.profile != AppProfile::Bypass && !self.in_markdown_code {
                                if punct.is_none() && is_space {
                                    self.context_ring.push(&new_w1);
                                }
                                engine.store.record_recent_word(&self.lang, &new_w1);
                            }
                            self.stage_pending_recent_word(engine, &buf_w2);
                            engine.store.bump_committed_word_seq();
                            self.update_context_after_commit(engine, &buf_w2, punct, is_space);
                            if ch == ' ' {
                                let pair_prev = Some((new_w1.clone(), prev_word_before));
                                self.last_contiguous = Some(ContiguousPrevWord {
                                    raw_typed: buf_w2.clone(),
                                    on_screen: buf_w2.clone(),
                                    prev_before: Some(new_w1.clone()),
                                    space_count: 1,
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
                        } else {
                            if self.profile != AppProfile::Bypass && !self.in_markdown_code {
                                if punct.is_none() && is_space {
                                    self.context_ring.push(&new_w1);
                                }
                                engine.store.record_recent_word(&self.lang, &new_w1);
                            }
                            self.update_context_after_commit(engine, &new_w1, punct, is_space);
                            self.last_contiguous = None;
                            if ch == ' ' {
                                self.mode = Mode::AfterWord {
                                    word: new_w1,
                                    prev_word_before,
                                    prev_pair: None,
                                    trailing_spaces: 2,
                                };
                            }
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
                            if !self.in_markdown_code && self.profile != AppProfile::Bypass {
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
                            let prev_at_sentence_start =
                                self.at_sentence_start && !self.suppress_sentence_cap;
                            self.stage_pending_recent_word(engine, &buf_w1);
                            engine.store.bump_committed_word_seq();
                            self.update_context_after_commit(engine, &buf_w1, None, true);
                            self.last_contiguous = Some(ContiguousPrevWord {
                                raw_typed: buf_w1.clone(),
                                on_screen: buf_w1.clone(),
                                prev_before: prev_word_before.clone(),
                                space_count: 1,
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
                    if !buf_w1.is_empty()
                        && buf_w1.to_lowercase() == concat_lower
                        && !self.in_markdown_code
                        && self.profile != AppProfile::Bypass
                    {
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
                        engine.store.bump_committed_word_seq();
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
                if buf.is_empty()
                    && (matches!(ch, '.' | ':' | ';')
                        || Self::is_immediate_boundary(ch)
                        || Self::is_opening_delimiter_when_idle(ch))
                {
                    self.flush_pending_split(engine, None, &mut learn_events);
                    self.last_contiguous = None;
                    if Self::ends_sentence(ch) {
                        self.prev_word = None;
                        self.context_ring.clear();
                        self.lang_momentum.clear();
                        self.at_sentence_start = true;
                        self.suppress_sentence_cap = false;
                    } else if ch != ' '
                        && ch != '\t'
                        && !Self::is_opening_delimiter_when_idle(ch)
                    {
                        self.prev_word = None;
                        self.context_ring.clear();
                    } else if ch == ' ' || ch == '\t' {
                        self.mode = Mode::Composing {
                            buf,
                            peak_before_bs: None,
                            origin,
                        };
                    }
                    return SessionOutput::with_events(learn_events);
                }
                if ch == '.' || ch == ':' {
                    let on_screen_word_chars = self.is_self_composed_vi(engine).then(|| {
                        engine
                            .simulate_vi_lotus(&buf, engine.effective_lotus_options())
                            .committed_at_break
                            .chars()
                            .count()
                    });
                    self.mode = Mode::PendingTrailingDot {
                        word: buf,
                        peak_before_bs,
                        dot_char: ch,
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
                    self.mode = Mode::PendingSemicolon {
                        word: buf,
                        peak_before_bs,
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
                                raw_typed: raw_typed.clone(),
                                on_screen: applied.clone(),
                                prev_before: prev_word_before.clone(),
                                space_count: 1,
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
                    if ch == '.' || ch == ':' {
                        let word_chars = applied.chars().count();
                        self.mode = Mode::PendingTrailingDot {
                            word: applied,
                            peak_before_bs: None,
                            dot_char: ch,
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
                    if ch == ';' {
                        let word_chars = applied.chars().count();
                        self.mode = Mode::PendingSemicolon {
                            word: applied,
                            peak_before_bs: None,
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
                        self.pending_recent_word = None;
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

    fn maybe_stage_vi_passthrough_candidate(
        engine: &mut SmartKeyEngine,
        cand_ascii: &str,
        composed_lower: &str,
    ) {
        if crate::vi_telex::is_impossible_standalone_vi_syllable(composed_lower) {
            return;
        }
        let cand_lower = cand_ascii.to_lowercase();
        if !engine.is_known_english_or_personal_for_passthrough(&cand_lower) {
            return;
        }
        let _ = stage_telex_passthrough_candidate(&mut engine.store, cand_ascii);
    }

    fn maybe_record_vi_passthrough_repair(
        &mut self,
        engine: &mut SmartKeyEngine,
        orig_word: &str,
        new_buf: &str,
    ) {
        if self.lang.as_str() != "vi" || !crate::vi_telex::has_any_vietnamese_rune(orig_word) {
            return;
        }
        let opts = engine.effective_lotus_options();
        let buf_sim = engine.simulate_vi_lotus(new_buf, opts);
        let cand_ascii =
            if !buf_sim.is_composed_vietnamese && buf_sim.preedit_before_break.is_ascii() {
                buf_sim.preedit_before_break.as_str()
            } else if !self.lotus_composing && new_buf.is_ascii() {
                new_buf
            } else {
                return;
            };
        if cand_ascii.len() < 2 {
            return;
        }
        let re_sim = engine.simulate_vi_lotus(cand_ascii, opts);
        if eq_ignore_unicode_case(&re_sim.committed_at_break, orig_word) {
            let composed_lower = re_sim.committed_at_break.to_lowercase();
            Self::maybe_stage_vi_passthrough_candidate(engine, cand_ascii, &composed_lower);
        }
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
        self.drain_deferred_store_cleanups(engine);
        if !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
            || !engine.store.compiled().vi_lotus_enabled
        {
            self.reset_state_only();
            return SessionOutput::passthrough();
        }
        self.last_key_ms = now_ms;
        self.lotus_composing = true;
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());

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
            Mode::PendingTrailingDot {
                word,
                dot_char,
                post_autocorrect: Some(origin),
                ..
            } if Self::is_immediate_boundary(boundary_ch) => {
                return self.finish_post_autocorrect_pending_punct(
                    engine, word, dot_char, origin, boundary_ch, now_ms,
                );
            }
            Mode::PendingSemicolon {
                word,
                post_autocorrect: Some(origin),
                ..
            } if Self::is_immediate_boundary(boundary_ch) => {
                return self.finish_post_autocorrect_pending_punct(
                    engine, word, ';', origin, boundary_ch, now_ms,
                );
            }
            Mode::PendingTrailingDot {
                word,
                peak_before_bs,
                dot_char,
                post_autocorrect: None,
                ..
            } if Self::is_immediate_boundary(boundary_ch) => {
                (word, peak_before_bs, Some(dot_char), 1usize)
            }
            Mode::PendingSemicolon {
                word,
                peak_before_bs,
                post_autocorrect: None,
                ..
            } if Self::is_immediate_boundary(boundary_ch) => {
                (word, peak_before_bs, Some(';'), 1usize)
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
            engine.store.bump_committed_word_seq();
            self.update_context_after_commit(
                engine,
                macro_body,
                punct,
                is_space && prior_punct.is_none(),
            );
            return SessionOutput::with_events(learn_events);
        }

        let committed_word_chars = sim.committed_at_break.chars().count();
        if prior_punct.is_none() && (boundary_ch == '.' || boundary_ch == ':') {
            self.mode = Mode::PendingTrailingDot {
                word,
                peak_before_bs,
                dot_char: boundary_ch,
                on_screen_word_chars: Some(committed_word_chars),
                lotus_composing: true,
                post_autocorrect: None,
            };
            return SessionOutput::passthrough();
        }
        if prior_punct.is_none() && boundary_ch == ';' {
            self.mode = Mode::PendingSemicolon {
                word,
                peak_before_bs,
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
    fn finish_token_at_boundary_inner(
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
            let is_vi_lotus =
                self.lang.as_str() == "vi" && engine.store.compiled().vi_lotus_enabled;
            let vi_sim = ((is_vi_lotus && lotus_active) || self_vi)
                .then(|| engine.simulate_vi_lotus(&word, engine.effective_lotus_options()));
            let is_valid_composed_vi = vi_sim
                .as_ref()
                .is_some_and(|s| s.is_valid_vietnamese && s.is_composed_vietnamese);
            let final_word = vi_sim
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
                    self.pending_split = Some(PendingSplit::ManualEdit {
                        orig_word: peak,
                        prev_word_before: prev_before.clone(),
                        w1: word.clone(),
                    });
                    false
                } else {
                    let lex = engine.registry.lexicon(self.lang.as_str());
                    let ev = record_manual_edit(
                        &mut engine.store,
                        lex,
                        &self.lang,
                        prev_before.as_deref(),
                        &peak,
                        &word,
                    );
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
                !is_valid_composed_vi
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
                } = engine.evaluate_token_for_lang_with_config_and_momentum(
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
                        self.pending_unknown =
                            Some((self.lang.clone(), final_word.clone(), self.profile));
                    }
                }
            }
            self.stage_pending_recent_word(engine, &final_word);
            engine.store.bump_committed_word_seq();
            self.record_vi_clause_momentum(engine, &final_word, is_valid_composed_vi);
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
                    raw_typed: final_word.clone(),
                    on_screen: final_word.clone(),
                    prev_before: prev_before.clone(),
                    space_count: 1,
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
            if self_vi {
                if let Some(sim) = vi_sim {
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
        let vi_sim = if is_vi_lotus
            && lotus_active
            && (!self.mobile_self_compose_vi || !self.in_markdown_code)
        {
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
            Some(sim)
        } else {
            None
        };

        let outcome = engine.evaluate_token_for_lang_with_config_and_momentum(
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
            if let (Some(last), Some(scorer)) = (
                self.last_contiguous.as_ref().filter(|lc| lc.space_count == 1),
                engine.scorer_for(self.lang.as_str()),
            ) {
                let prev_raw_opt = if last.on_screen != last.raw_typed {
                    Some(last.raw_typed.as_str())
                } else {
                    None
                };
                let rule_view = engine.store.view_for(self.lang.as_str());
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

                        engine.store.log_autocorrect_applied_with_context(
                            prev_before_pair.as_deref(),
                            &raw_pair,
                            &shift.replacement,
                            MatchKind::SpaceShift,
                        );
                        self.stage_pending_recent_word(engine, &shift.replacement);
                        engine.store.bump_committed_word_seq();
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
                        engine.store.bump_committed_word_seq();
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
                        if is_trigger_space && prior_punct.is_none() && !replacement.is_empty() {
                            if is_pure_space {
                                self.last_space_ms = Some(now_ms);
                            }
                            self.mode = Mode::AfterWord {
                                word: replacement,
                                prev_word_before: prev_before,
                                prev_pair: prev_pair_for_after,
                                trailing_spaces: 1,
                            };
                        }
                        return SessionOutput::with_events(learn_events);
                    }
                }

                engine.store.log_autocorrect_applied_with_context(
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
                engine.store.bump_committed_word_seq();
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
                        raw_typed: undo_raw_typed.clone(),
                        on_screen: replacement.clone(),
                        prev_before: prev_before.clone(),
                        space_count: 1,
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
                                        let rule_view = engine.store.view_for(self.lang.as_str());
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
                                            engine.store.log_autocorrect_applied_with_context(
                                                prev_before_pair.as_deref(),
                                                &raw_pair,
                                                &replacement_pair,
                                                MatchKind::DialectNormalization,
                                            );
                                            self.stage_pending_recent_word(engine, &replacement_pair);
                                            engine.store.bump_committed_word_seq();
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
                    if let Some(sim) = &vi_sim {
                        let composed_core = sim
                            .committed_at_break
                            .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
                            .to_lowercase();
                        if !composed_core.is_empty() && composed_core != core_lower {
                            engine
                                .store
                                .record_personal_word_use(&self.lang, &composed_core);
                        }
                    }
                }

                if !do_not_learn {
                    if engine
                        .store
                        .learning_config()
                        .allows_passive_unknown_in(self.profile)
                    {
                        self.pending_unknown =
                            Some((self.lang.clone(), word.clone(), self.profile));
                    }
                    if reason != MatchKind::ValidWord {
                        let (best_candidate, best_score, threshold) =
                            if let Some(scorer) = engine.scorer_for(self.lang.as_str()) {
                                let rule_view = engine.store.view_for(self.lang.as_str());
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
                        engine.store.log_unfixed_unknown(
                            &word,
                            best_candidate.as_deref(),
                            best_score,
                            threshold,
                        );
                    }
                } else {
                    if reason == MatchKind::ValidWord && engine.store.diagnostics().event_log {
                        if let (Some(prev), Some(scorer)) = (
                            prev_before.as_deref(),
                            engine.scorer_for(self.lang.as_str()),
                        ) {
                            if scorer.lexicon().header().tier == PackTier::Data {
                                let rule_view = engine.store.view_for(self.lang.as_str());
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
                        let logged_word = vi_sim
                            .as_ref()
                            .map(|s| s.committed_at_break.as_str())
                            .unwrap_or(&word);
                        engine.store.log_word_unchanged(logged_word, reason);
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
                engine.store.bump_committed_word_seq();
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
                        raw_typed: on_screen_final.clone(),
                        on_screen: on_screen_final.clone(),
                        prev_before: prev_before.clone(),
                        space_count: 1,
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

    // =========================================================================
    // Mobile Preedit Candidate Bar Helpers (`fcitx5-android` / candidate strip)
    // =========================================================================

    pub fn suggest_composing_candidates(
        &self,
        engine: &SmartKeyEngine,
        max_candidates: usize,
    ) -> Vec<String> {
        if max_candidates == 0
            || !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
            || self.in_markdown_code
        {
            return Vec::new();
        }
        let buf = match &self.mode {
            Mode::Composing { buf, .. }
            | Mode::EditingRestored { buf, .. }
            | Mode::EditingPrevious { buf, .. } => buf.as_str(),
            _ => return Vec::new(),
        };
        if buf.is_empty() {
            return Vec::new();
        }

        let self_vi_composing =
            self.is_self_composed_vi(engine) && matches!(self.mode, Mode::Composing { .. });
        let display_preedit: std::borrow::Cow<'_, str> = if self_vi_composing {
            std::borrow::Cow::Owned(
                engine
                    .simulate_vi_lotus(buf, engine.effective_lotus_options())
                    .preedit_before_break,
            )
        } else {
            std::borrow::Cow::Borrowed(buf)
        };

        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
        let ctx = EvalContext {
            prev_word: self.prev_word.as_deref(),
            prev2_word: self.context_ring.prev_pair().0,
            recent_context: &ctx_buf[..ctx_len],
            boundary_punct: None,
            at_sentence_start: self.at_sentence_start,
            suppress_sentence_cap: self.suppress_sentence_cap,
            in_markdown_code: self.in_markdown_code,
            profile: self.profile,
        };
        let eff_cfg = self.effective_scorer_config(engine.store.scorer_config());
        let rule_view = engine.store.view_for(self.lang.as_str());
        let exp = engine.explain_token_for_lang_with_config(
            self.lang.as_str(),
            buf,
            &ctx,
            &eff_cfg,
        );
        let buf_lower = buf.to_lowercase();
        let display_lower = display_preedit.to_lowercase();

        let mut out = Vec::with_capacity(max_candidates.min(32));
        if let EvalOutcome::Autocorrect { replacement, .. } = exp.outcome {
            if replacement != buf
                && replacement != display_preedit.as_ref()
                && !rule_view.is_pair_blocked(&buf_lower, &replacement.to_lowercase())
            {
                out.push(replacement);
            }
        }
        let known_english_escape = self_vi_composing
            && buf != display_preedit.as_ref()
            && engine.is_known_english_or_personal_for_passthrough(&buf_lower)
            && !rule_view.is_pair_blocked(&display_lower, &buf_lower);
        if known_english_escape && !out.iter().any(|existing| existing == buf) {
            out.push(buf.to_string());
        }
        for cand in exp.top_candidates {
            if out.len() >= max_candidates {
                break;
            }
            if cand.replacement == buf
                || cand.replacement == display_preedit.as_ref()
                || out.iter().any(|existing| existing == &cand.replacement)
                || rule_view.is_pair_blocked(&buf_lower, &cand.replacement.to_lowercase())
            {
                continue;
            }
            out.push(cand.replacement);
        }
        if self_vi_composing
            && !known_english_escape
            && buf != display_preedit.as_ref()
            && out.len() < max_candidates
            && !out.iter().any(|existing| existing == buf)
        {
            out.push(buf.to_string());
        }
        out.truncate(max_candidates);
        out
    }

    pub fn select_composing_candidate(
        &mut self,
        engine: &mut SmartKeyEngine,
        selected: &str,
        append_space: bool,
        now_ms: u64,
    ) -> Option<(usize, String)> {
        self.drain_deferred_store_cleanups(engine);
        if selected.is_empty()
            || !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
        {
            return None;
        }
        let self_vi_composing =
            self.is_self_composed_vi(engine) && matches!(self.mode, Mode::Composing { .. });
        let self_vi_punct = self.is_self_composed_vi(engine);
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        match mode {
            Mode::EditingRestored {
                raw_typed,
                rejected,
                prev_word_before,
                buf,
                is_snippet,
                was_space_fix,
                orig_lang,
            } => {
                engine.store.set_active_lang(self.lang.clone());
                engine.store.set_current_app(self.app.as_deref());
                let mut dummy = Vec::new();
                self.flush_pending_split(engine, None, &mut dummy);
                self.flush_pending_unknown(engine, &mut dummy);
                let delete_chars = buf.chars().count();
                if !is_snippet {
                    Self::resolve_restored_non_snippet(
                        engine,
                        &orig_lang,
                        prev_word_before.as_deref(),
                        &raw_typed,
                        &rejected,
                        selected,
                        was_space_fix,
                        &mut dummy,
                    );
                } else {
                    let res = if eq_ignore_unicode_case(selected, &raw_typed) {
                        UndoResolution::KeptVerbatim
                    } else if eq_ignore_unicode_case(selected, &rejected) {
                        UndoResolution::SelfConfirmCancelled
                    } else {
                        UndoResolution::EditedToThird {
                            final_word: selected.to_string(),
                        }
                    };
                    engine
                        .store
                        .resolve_pending_undo_log(&raw_typed, &rejected, res);
                }
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = if append_space {
                    Mode::AfterWord {
                        word: selected.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
                self.last_contiguous = None;
                self.last_key_ms = now_ms;
                self.last_space_ms = if append_space { Some(now_ms) } else { None };
                let _ = engine.store.flush_dirty_state();
                return Some((
                    delete_chars,
                    if append_space {
                        format!("{selected} ")
                    } else {
                        selected.to_string()
                    },
                ));
            }
            Mode::EditingPrevious {
                orig_word,
                prev_word_before,
                buf,
                ..
            } => {
                engine.store.set_active_lang(self.lang.clone());
                engine.store.set_current_app(self.app.as_deref());
                let mut dummy = Vec::new();
                self.flush_pending_split(engine, None, &mut dummy);
                self.flush_pending_unknown(engine, &mut dummy);
                let delete_chars = buf.chars().count();
                if selected != orig_word {
                    let lex = engine.registry.lexicon(self.lang.as_str());
                    let _ = record_manual_edit(
                        &mut engine.store,
                        lex,
                        &self.lang,
                        prev_word_before.as_deref(),
                        &orig_word,
                        selected,
                    );
                }
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = if append_space {
                    Mode::AfterWord {
                        word: selected.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
                self.last_contiguous = None;
                self.last_key_ms = now_ms;
                self.last_space_ms = if append_space { Some(now_ms) } else { None };
                let _ = engine.store.flush_dirty_state();
                return Some((
                    delete_chars,
                    if append_space {
                        format!("{selected} ")
                    } else {
                        selected.to_string()
                    },
                ));
            }
            other => {
                self.mode = other;
            }
        }
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        let (raw_typed, prev_word_before, delete_chars, eval_lang, pending_punct) = match mode {
            Mode::Composing { buf, .. } => {
                (buf, self.prev_word.clone(), 0, self.lang.clone(), None)
            }
            Mode::PendingTrailingDot {
                word,
                dot_char,
                post_autocorrect: None,
                ..
            } => (
                word,
                self.prev_word.clone(),
                0,
                self.lang.clone(),
                Some(dot_char),
            ),
            Mode::PendingSemicolon {
                word,
                post_autocorrect: None,
                ..
            } => (
                word,
                self.prev_word.clone(),
                0,
                self.lang.clone(),
                Some(';'),
            ),
            other => {
                self.mode = other;
                return None;
            }
        };

        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        let prev2_before = self.context_ring.prev_pair().0.map(str::to_string);
        let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
        let ctx_len = self.context_ring.fill_slice(&mut ctx_buf);
        let ctx = EvalContext {
            prev_word: prev_word_before.as_deref(),
            prev2_word: prev2_before.as_deref(),
            recent_context: &ctx_buf[..ctx_len],
            boundary_punct: pending_punct,
            at_sentence_start: self.at_sentence_start,
            suppress_sentence_cap: self.suppress_sentence_cap,
            in_markdown_code: self.in_markdown_code,
            profile: self.profile,
        };
        let eff_cfg = self
            .effective_scorer_config(engine.store.scorer_config())
            .into_owned();
        let auto_outcome = engine.evaluate_token_for_lang_with_config_and_momentum(
            eval_lang.as_str(),
            &raw_typed,
            &ctx,
            &eff_cfg,
            self_vi_composing || (pending_punct.is_some() && self_vi_punct),
            self.clause_log_odds(),
        );

        let mut dummy = Vec::new();
        self.flush_pending_split(engine, None, &mut dummy);
        self.flush_pending_unknown(engine, &mut dummy);
        self.last_key_ms = now_ms;
        self.last_contiguous = None;

        if let Some(punct_char) = pending_punct {
            let selected_word = selected.strip_suffix(punct_char).unwrap_or(selected);
            let punct_opt = selected.ends_with(punct_char).then_some(punct_char);
            let is_vi = self_vi_punct;
            let vi_sim = is_vi.then(|| {
                engine.simulate_vi_lotus(&raw_typed, engine.effective_lotus_options())
            });
            let matches_raw_or_vi = selected_word == raw_typed
                || vi_sim.as_ref().is_some_and(|sim| {
                    selected_word == sim.preedit_before_break
                        || selected_word == sim.committed_at_break
                });
            self.stage_pending_recent_word(engine, selected_word);
            engine.store.bump_committed_word_seq();
            if matches_raw_or_vi {
                if let EvalOutcome::Autocorrect { replacement, .. } = &auto_outcome {
                    if replacement != selected_word {
                        let _ = self.on_mobile_undo_keep(engine, &raw_typed, replacement);
                    }
                } else if !self.in_markdown_code
                    && engine
                        .store
                        .learning_config()
                        .allows_passive_unknown_in(self.profile)
                {
                    let should_record = if let Some(sim) = &vi_sim {
                        selected_word == raw_typed || !sim.is_valid_vietnamese
                    } else {
                        matches!(
                            auto_outcome,
                            EvalOutcome::Unchanged {
                                do_not_learn: false,
                                ..
                            }
                        )
                    };
                    if should_record {
                        let _ = engine.record_untouched_unknown_token(&eval_lang, selected_word);
                        let _ = engine.store.flush_dirty_state();
                    }
                }
                self.update_context_after_commit(engine, selected_word, punct_opt, append_space);
                self.mode = if punct_opt.is_none() && append_space {
                    Mode::AfterWord {
                        word: selected_word.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
            } else {
                self.update_context_after_commit(engine, selected_word, punct_opt, append_space);
                let mut trailing_boundaries = String::with_capacity(2);
                if let Some(p) = punct_opt {
                    trailing_boundaries.push(p);
                }
                if append_space {
                    trailing_boundaries.push(' ');
                }
                self.mode = Mode::JustAutocorrected {
                    raw_typed,
                    applied: selected_word.to_string(),
                    prev_word_before,
                    trailing_boundaries,
                    is_snippet: selected_word.contains(' '),
                    corrected_at_ms: now_ms,
                    was_space_fix: false,
                    orig_lang: eval_lang,
                };
                let _ = engine.store.flush_dirty_state();
            }
            self.last_space_ms = if append_space { Some(now_ms) } else { None };
            return Some((
                delete_chars,
                if append_space {
                    format!("{selected} ")
                } else {
                    selected.to_string()
                },
            ));
        }

        if self_vi_composing {
            let sim = engine.simulate_vi_lotus(&raw_typed, engine.effective_lotus_options());
            let preedit = sim.preedit_before_break;
            if selected == raw_typed && raw_typed != preedit {
                if sim.is_composed_vietnamese {
                    Self::maybe_stage_vi_passthrough_candidate(
                        engine,
                        &raw_typed,
                        &sim.committed_at_break.to_lowercase(),
                    );
                }
                if let EvalOutcome::Autocorrect { replacement, .. } = &auto_outcome {
                    if replacement != selected {
                        let _ = self.on_mobile_undo_keep(engine, &raw_typed, replacement);
                    }
                }
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = if append_space {
                    Mode::AfterWord {
                        word: selected.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
            } else if selected == preedit {
                if let EvalOutcome::Autocorrect { replacement, .. } = &auto_outcome {
                    if replacement != selected {
                        let _ = self.on_mobile_undo_keep(engine, &raw_typed, replacement);
                    }
                } else if !sim.is_valid_vietnamese
                    && engine
                        .store
                        .learning_config()
                        .allows_passive_unknown_in(self.profile)
                {
                    let _ = engine.record_untouched_unknown_token(&eval_lang, &preedit);
                    let _ = engine.store.flush_dirty_state();
                }
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = if append_space {
                    Mode::AfterWord {
                        word: selected.to_string(),
                        prev_word_before,
                        prev_pair: None,
                        trailing_spaces: 1,
                    }
                } else {
                    Mode::Idle
                };
            } else {
                let undo_raw = if sim.is_valid_vietnamese && sim.is_composed_vietnamese {
                    preedit
                } else {
                    raw_typed
                };
                self.stage_pending_recent_word(engine, selected);
                engine.store.bump_committed_word_seq();
                self.update_context_after_commit(engine, selected, None, append_space);
                self.mode = Mode::JustAutocorrected {
                    raw_typed: undo_raw,
                    applied: selected.to_string(),
                    prev_word_before,
                    trailing_boundaries: if append_space {
                        " ".to_string()
                    } else {
                        String::new()
                    },
                    is_snippet: selected.contains(' '),
                    corrected_at_ms: now_ms,
                    was_space_fix: false,
                    orig_lang: eval_lang,
                };
                let _ = engine.store.flush_dirty_state();
            }
        } else if selected == raw_typed {
            if let EvalOutcome::Autocorrect { replacement, .. } = auto_outcome {
                if replacement != raw_typed {
                    let _ = self.on_mobile_undo_keep(engine, &raw_typed, &replacement);
                }
            } else if matches!(
                auto_outcome,
                EvalOutcome::Unchanged {
                    do_not_learn: false,
                    ..
                }
            ) && engine
                .store
                .learning_config()
                .allows_passive_unknown_in(self.profile)
            {
                let _ = engine.record_untouched_unknown_token(&eval_lang, &raw_typed);
                let _ = engine.store.flush_dirty_state();
            }
            self.stage_pending_recent_word(engine, selected);
            engine.store.bump_committed_word_seq();
            self.update_context_after_commit(engine, selected, None, append_space);
            self.mode = if append_space {
                Mode::AfterWord {
                    word: selected.to_string(),
                    prev_word_before,
                    prev_pair: None,
                    trailing_spaces: 1,
                }
            } else {
                Mode::Idle
            };
        } else {
            self.stage_pending_recent_word(engine, selected);
            engine.store.bump_committed_word_seq();
            self.update_context_after_commit(engine, selected, None, append_space);
            self.mode = Mode::JustAutocorrected {
                raw_typed,
                applied: selected.to_string(),
                prev_word_before,
                trailing_boundaries: if append_space {
                    " ".to_string()
                } else {
                    String::new()
                },
                is_snippet: selected.contains(' '),
                corrected_at_ms: now_ms,
                was_space_fix: false,
                orig_lang: eval_lang,
            };
            let _ = engine.store.flush_dirty_state();
        }
        self.last_space_ms = if append_space { Some(now_ms) } else { None };

        Some((
            delete_chars,
            if append_space {
                format!("{selected} ")
            } else {
                selected.to_string()
            },
        ))
    }

    // =========================================================================
    // Portable Word-Level Learner API (for Android HeliBoard JNI & `fcitx5-lotus` Phase 2)
    // =========================================================================

    /// Filters blocked pairs, shields `personal_dict` words, and applies user rule / `trouble_words`
    /// boosts onto an external candidate list (such as HeliBoard's `SuggestedWords`).
    pub fn filter_and_rerank_candidates(
        &self,
        engine: &SmartKeyEngine,
        typed: &str,
        candidates: &mut Vec<Candidate>,
    ) {
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            return;
        }
        let view = engine.store.view_for(self.lang.as_str());
        let lower = typed.to_lowercase();
        candidates.retain(|c| !view.is_pair_blocked(&lower, &c.replacement.to_lowercase()));

        if let Some(prev) = self.prev_word.as_deref() {
            if let Some(ctx_target) = view.lookup_context_rule(&prev.to_lowercase(), &lower) {
                let ctx_lower = ctx_target.to_lowercase();
                candidates.retain(|c| c.replacement.to_lowercase() != ctx_lower);
                candidates.insert(
                    0,
                    Candidate {
                        replacement: ctx_target.to_string(),
                        score: 9.0,
                        edit_cost: 0.0,
                        freq: 255,
                        bigram_boost: 1.0,
                        kind: MatchKind::UserContextRule,
                    },
                );
            }
        }

        if let Some(corr) = view.lookup_correction(&lower) {
            let corr_lower = corr.to_lowercase();
            candidates.retain(|c| c.replacement.to_lowercase() != corr_lower);
            candidates.insert(
                0,
                Candidate {
                    replacement: corr.to_string(),
                    score: 8.5,
                    edit_cost: 0.0,
                    freq: 255,
                    bigram_boost: 0.0,
                    kind: MatchKind::UserCorrectionRule,
                },
            );
        }

        for cand in candidates.iter_mut() {
            cand.score += view.trouble_word_boost(&cand.replacement.to_lowercase());
        }

        if view.is_personal_word(&lower) {
            candidates.insert(
                0,
                Candidate {
                    replacement: typed.to_string(),
                    score: 100.0,
                    edit_cost: 0.0,
                    freq: 255,
                    bigram_boost: 0.0,
                    kind: MatchKind::ValidWord,
                },
            );
        }
    }

    /// HeliBoard hook: called when the mobile keyboard auto-commits `applied` in place of `raw_typed`.
    pub fn on_mobile_auto_commit(&mut self, raw_typed: &str, applied: &str) {
        if self.profile == AppProfile::Bypass {
            return;
        }
        let prev = self.prev_word.clone();
        self.mobile_pending_undo = Some((raw_typed.to_string(), applied.to_string(), prev));
        self.prev_word = Some(applied.to_string());
    }

    /// HeliBoard hook: called when `revertCommit` fires on `1x BackSpace`.
    /// Immediately applies the `1x` session shield if the user keeps the reverted word, or awaits edit resolution.
    pub fn on_mobile_undo_keep(
        &mut self,
        engine: &mut SmartKeyEngine,
        raw_typed: &str,
        rejected: &str,
    ) -> LearnEvent {
        self.drain_deferred_store_cleanups(engine);
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.mobile_pending_undo = None;
            return LearnEvent::None;
        }
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        self.mobile_pending_undo = None;
        self.prev_word = Some(raw_typed.to_string());
        engine
            .store
            .log_backspace_undo(raw_typed, rejected, UndoResolution::KeptVerbatim);
        let lex = if self.lang.as_str() == "vi" && raw_typed.is_ascii() && rejected.is_ascii() {
            engine
                .registry
                .lexicon("en")
                .or_else(|| engine.registry.lexicon(self.lang.as_str()))
        } else {
            engine.registry.lexicon(self.lang.as_str())
        };
        record_undo_keep_verbatim(&mut engine.store, lex, &self.lang, raw_typed, rejected)
    }

    /// HeliBoard hook: called when a user reverts an auto-commit and edits/commits `final_word`,
    /// OR manually edits `orig -> fixed` / taps a suggestion chip.
    pub fn on_mobile_manual_fix(
        &mut self,
        engine: &mut SmartKeyEngine,
        orig: &str,
        fixed: &str,
    ) -> Vec<LearnEvent> {
        self.drain_deferred_store_cleanups(engine);
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.mobile_pending_undo = None;
            self.pending_recent_word = None;
            self.pending_unknown = None;
            return Vec::new();
        }
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        let mut prior_events = Vec::new();
        if self.mobile_pending_undo.is_none()
            && self
                .pending_unknown
                .as_ref()
                .is_some_and(|(_, w, _)| eq_ignore_unicode_case(w, orig))
        {
            self.pending_recent_word = None;
            if let Some((_, pending_w, _)) = self.pending_unknown.take() {
                engine.store.cancel_pending_unfixed_unknown(&pending_w);
            }
        } else {
            self.flush_pending_recent_word(engine);
            self.flush_pending_unknown(engine, &mut prior_events);
        }
        engine.store.bump_committed_word_seq();
        if !self.in_markdown_code {
            engine.store.record_recent_word(&self.lang, fixed);
        }
        let lex = engine.registry.lexicon(self.lang.as_str());
        if let Some((raw_typed, rejected, prev_before)) = self.mobile_pending_undo.take() {
            if eq_ignore_unicode_case(&raw_typed, orig) {
                self.prev_word = Some(fixed.to_string());
                let undo_lex =
                    if self.lang.as_str() == "vi" && raw_typed.is_ascii() && rejected.is_ascii() {
                        engine.registry.lexicon("en").or(lex)
                    } else {
                        lex
                    };
                prior_events.extend(resolve_restored_edit(
                    &mut engine.store,
                    undo_lex,
                    &self.lang,
                    prev_before.as_deref(),
                    &raw_typed,
                    &rejected,
                    fixed,
                ));
                return prior_events;
            }
        }
        let prev = self.prev_word.clone();
        self.prev_word = Some(fixed.to_string());
        prior_events.push(record_manual_edit(
            &mut engine.store,
            lex,
            &self.lang,
            prev.as_deref(),
            orig,
            fixed,
        ));
        prior_events
    }

    /// HeliBoard hook: called when a word is committed untouched (stages `3x -> personal_dict` if unknown).
    /// Defers 1 word so an immediate `BackSpace` cancels recent-word and untouched-unknown staging;
    /// returns the `LearnEvent` produced by flushing the prior staged word (or `LearnEvent::None`).
    pub fn on_mobile_untouched_commit(
        &mut self,
        engine: &mut SmartKeyEngine,
        word: &str,
    ) -> LearnEvent {
        self.drain_deferred_store_cleanups(engine);
        if !engine.store.compiled().enabled || self.profile == AppProfile::Bypass {
            self.mobile_pending_undo = None;
            self.pending_recent_word = None;
            self.pending_unknown = None;
            return LearnEvent::None;
        }
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        let mut events = Vec::new();
        self.flush_pending_recent_word(engine);
        self.flush_pending_unknown(engine, &mut events);
        engine.store.bump_committed_word_seq();
        self.stage_pending_recent_word(engine, word);
        self.mobile_pending_undo = None;
        if !self.in_markdown_code
            && engine
                .store
                .learning_config()
                .allows_passive_unknown_in(self.profile)
        {
            self.pending_unknown = Some((self.lang.clone(), word.to_string(), self.profile));
        }
        self.prev_word = Some(word.to_string());
        events
            .into_iter()
            .find(|e| !matches!(e, LearnEvent::None))
            .unwrap_or(LearnEvent::None)
    }

    /// Phase 2 (`fcitx5-lotus`) hook: records a Telex-to-ASCII repair (`2x -> telex_passthrough`).
    pub fn on_lotus_passthrough_repair(
        &mut self,
        engine: &mut SmartKeyEngine,
        raw_ascii: &str,
    ) -> LearnEvent {
        self.drain_deferred_store_cleanups(engine);
        if !engine.store.compiled().enabled
            || self.profile == AppProfile::Bypass
            || self.in_markdown_code
            || !engine.store.learning_config().allows_fix_learning()
        {
            return LearnEvent::None;
        }
        let lower = raw_ascii.trim().to_lowercase();
        if !engine.is_known_english_or_personal_for_passthrough(&lower) {
            return LearnEvent::None;
        }
        engine.store.set_active_lang(self.lang.clone());
        engine.store.set_current_app(self.app.as_deref());
        record_telex_passthrough_repair(&mut engine.store, &lower)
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use fst::MapBuilder;

    use super::*;
    #[cfg(feature = "bundled-en")]
    use crate::event_log::EventLog;
    use crate::lexicon::{
        serialize_skdict_v3, CliticRules, LanguageRules, PackHeader, PackTier, SkdictV3Payload,
        WordMeta,
    };
    #[cfg(feature = "bundled-en")]
    use crate::store::DiagnosticEvent;
    use crate::store::Preset;

    fn unique_tmp_dir(tag: &str) -> std::path::PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "smartkey_session_test_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_synthetic_v3_bytes(
        lang: &str,
        version: [u8; 3],
        words: &[(&str, WordMeta)],
        shorthand: &[(&str, &str)],
        rules: LanguageRules,
    ) -> Vec<u8> {
        let mut sorted_words = words.to_vec();
        sorted_words.sort_by(|a, b| a.0.cmp(b.0));
        let mut wb = MapBuilder::memory();
        for (w, meta) in sorted_words {
            wb.insert(w.as_bytes(), meta.pack()).unwrap();
        }
        let mut sorted_short: Vec<(String, String)> = shorthand
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        sorted_short.sort_by(|a, b| a.0.cmp(&b.0));

        let header = PackHeader {
            lang: lang.to_string(),
            pack_version: version,
            tier: PackTier::Data,
            variants: vec![format!("{lang}_{}", lang.to_uppercase())],
            freq_slots: vec![0x01],
            default_variant_idx: 0,
            feature_flags: 0,
        };
        serialize_skdict_v3(&SkdictV3Payload {
            header: &header,
            words_fst: &wb.into_inner().unwrap(),
            shorthand: &sorted_short,
            rules: Some(&rules),
            ..Default::default()
        })
    }

    fn feed_text(session: &mut SmartKeySession, engine: &mut SmartKeyEngine, text: &str) -> String {
        let mut buf = String::new();
        for (idx, ch) in text.chars().enumerate() {
            let out = session.process_key(engine, KeyInput::Char(ch), (idx as u64 + 1) * 10);
            apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
        }
        buf
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn lexicon_registry_ignores_legacy_skdict02_emits_one_time_pack_notice_and_falls_back() {
        let dict_dir = unique_tmp_dir("legacy_reg");
        let log_dir = unique_tmp_dir("legacy_log");

        std::fs::write(dict_dir.join("en.skdict"), b"SKDICT02legacy_payload").unwrap();
        std::fs::write(dict_dir.join("fr.skdict"), b"NOT_A_PACK").unwrap();

        let store = RuleStore::in_memory(Preset::Balanced);
        let mut engine =
            SmartKeyEngine::new_from_dirs(std::slice::from_ref(&dict_dir), true, store);

        // Fallback to bundled-en succeeds; invalid fr pack is ignored.
        let en = engine.lexicon().expect("bundled en fallback");
        assert!(en.contains_valid("the", crate::types::Dialect::Mixed));
        assert!(engine.lexicon_for("fr").is_none());

        // PackNotice must NEVER pollute learner_state.json::recent_events.
        assert!(engine.store().state().recent_events.is_empty());

        // Emitting again with the same notice/detail deduplicates (one-time PackNotice).
        let (_, dup_notices) = LexiconRegistry::scan_dirs(std::slice::from_ref(&dict_dir), true);
        engine.emit_notices(dup_notices);

        // Simulates Fcitx5 startup order: set_log_dir arrives after SmartKeyEngine::new_auto.
        engine.store_mut().set_log_dir(Some(log_dir.clone()));

        let records = EventLog::read_records_in_range(&log_dir, None, None).unwrap();
        let legacy_count = records
            .iter()
            .filter(|r| {
                matches!(
                    &r.event,
                    DiagnosticEvent::PackNotice { notice, detail }
                        if notice == "legacy_pack_ignored" && detail.contains("skdict v2")
                )
            })
            .count();
        let invalid_count = records
            .iter()
            .filter(|r| {
                matches!(
                    &r.event,
                    DiagnosticEvent::PackNotice { notice, .. } if notice == "invalid_pack_ignored"
                )
            })
            .count();
        assert_eq!(legacy_count, 1, "records={records:?}");
        assert_eq!(invalid_count, 1, "records={records:?}");

        let _ = std::fs::remove_dir_all(&dict_dir);
        let _ = std::fs::remove_dir_all(&log_dir);
    }

    #[test]
    fn lexicon_registry_user_dir_overrides_system_dir() {
        let user_dir = unique_tmp_dir("user_prio");
        let sys_dir = unique_tmp_dir("sys_prio");

        let user_es = build_synthetic_v3_bytes(
            "es",
            [0, 3, 2],
            &[(
                "hola",
                WordMeta {
                    freq0: 210,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            )],
            &[],
            LanguageRules::default(),
        );
        let sys_es = build_synthetic_v3_bytes(
            "es",
            [0, 3, 0],
            &[(
                "adios",
                WordMeta {
                    freq0: 200,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            )],
            &[],
            LanguageRules::default(),
        );
        std::fs::write(user_dir.join("es.skdict"), user_es).unwrap();
        std::fs::write(sys_dir.join("es.skdict"), sys_es).unwrap();

        let (reg, notices) =
            LexiconRegistry::scan_dirs(&[user_dir.clone(), sys_dir.clone()], false);
        assert!(notices.is_empty());
        let es = reg.lexicon("es").expect("es pack loaded");
        assert_eq!(es.header().pack_version, [0, 3, 2]);
        assert!(es.contains_valid("hola", crate::types::Dialect::Mixed));
        assert!(!es.contains_valid("adios", crate::types::Dialect::Mixed));

        let _ = std::fs::remove_dir_all(&user_dir);
        let _ = std::fs::remove_dir_all(&sys_dir);
    }

    #[test]
    fn multilang_session_routes_es_and_fr_packs_and_guards_learner() {
        let es_lex = PackLexicon::from_owned_bytes(build_synthetic_v3_bytes(
            "es",
            [0, 3, 0],
            &[
                (
                    "hola",
                    WordMeta {
                        freq0: 210,
                        freq1: 0,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 1,
                    },
                ),
                (
                    "porque",
                    WordMeta {
                        freq0: 215,
                        freq1: 0,
                        variant_mask: 0x01,
                        flags: 0,
                        word_id: 2,
                    },
                ),
            ],
            &[("xq", "porque")],
            LanguageRules {
                capitalize_standalone_i: false,
                ..LanguageRules::default()
            },
        ))
        .unwrap();

        let fr_lex = PackLexicon::from_owned_bytes(build_synthetic_v3_bytes(
            "fr",
            [0, 3, 0],
            &[(
                "homme",
                WordMeta {
                    freq0: 220,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            )],
            &[],
            LanguageRules {
                clitics: CliticRules {
                    suffixes: Vec::new(),
                    prefixes: vec!["l".to_string()],
                },
                ..LanguageRules::default()
            },
        ))
        .unwrap();

        let mut reg = LexiconRegistry::new();
        reg.insert("es", LatinScorer::new(es_lex));
        reg.insert("fr", LatinScorer::new(fr_lex));

        let mut engine = SmartKeyEngine::from_registry(reg, RuleStore::in_memory(Preset::Balanced));
        let mut session = SmartKeySession::new();
        session.set_lang(LangId("es".to_string()));

        // Spanish shorthand expansion + capitalize_standalone_i=false routing:
        assert_eq!(feed_text(&mut session, &mut engine, "xq i "), "porque i ");

        // `explain_token` inspects active_lang ("es"):
        engine.store_mut().set_active_lang(LangId("es".to_string()));
        let exp = engine.explain_token("xq", &EvalContext::default());
        assert!(matches!(
            exp.outcome,
            EvalOutcome::Autocorrect {
                ref replacement,
                kind: MatchKind::ShorthandExpansion,
                ..
            } if replacement == "porque"
        ));

        // Valid Spanish word untouched 3x must NOT graduate into `[lang.es].personal_dict`:
        for _ in 0..3 {
            let ev = session.on_mobile_untouched_commit(&mut engine, "hola");
            assert_eq!(ev, LearnEvent::None);
        }

        // Non-ASCII accented edit in "es" (`cafe -> café`) MUST stay in `es`, never hijack to `vi`:
        session.on_mobile_manual_fix(&mut engine, "cafe", "café");
        let second = session.on_mobile_manual_fix(&mut engine, "cafe", "café");
        assert!(
            matches!(
                second.as_slice(),
                [LearnEvent::GraduatedCorrection { lang, orig, fixed }]
                    if lang == "es" && orig == "cafe" && fixed == "café"
            ),
            "got {second:?}"
        );

        // Switching to "fr" activates French clitic prefix elision shielding:
        session.set_lang(LangId("fr".to_string()));
        assert_eq!(feed_text(&mut session, &mut engine, "l'homme "), "l'homme ");
    }

    #[cfg(feature = "bundled-vi")]
    #[test]
    fn installed_vi_skdict_overrides_bundled_vi_and_legacy_vi_falls_back() {
        let dict_dir = unique_tmp_dir("vi_override");
        let header = PackHeader {
            lang: "vi".to_string(),
            pack_version: [0, 9, 0],
            tier: PackTier::ImeBridge,
            variants: vec!["vi".to_string()],
            freq_slots: vec![0x01],
            default_variant_idx: 0,
            feature_flags: 0,
        };
        let bytes = serialize_skdict_v3(&SkdictV3Payload {
            header: &header,
            shorthand: &[("zzz".to_string(), "dạ vâng".to_string())],
            slang_set: &["customvi".to_string()],
            syllable_dict: &["tiếng".to_string()],
            ..Default::default()
        });
        std::fs::write(dict_dir.join("vi.skdict"), bytes).unwrap();

        let engine = SmartKeyEngine::new_from_dirs(
            std::slice::from_ref(&dict_dir),
            true,
            RuleStore::in_memory(Preset::Balanced),
        );
        assert!(
            engine.scorer_for("vi").is_none(),
            "ImeBridge pack must not expose LatinScorer"
        );
        assert_eq!(engine.lookup_vi_shorthand("zzz"), Some("dạ vâng"));
        assert!(engine.is_vi_slang_word("customvi"));
        assert_eq!(engine.lookup_vi_shorthand("ko"), None);

        // Legacy v2 vi.skdict is ignored with PackNotice and falls back to bundled-vi.
        let legacy_dir = unique_tmp_dir("vi_legacy");
        let log_dir = unique_tmp_dir("vi_legacy_log");
        std::fs::write(legacy_dir.join("vi.skdict"), b"SKDICT02oldvi").unwrap();
        let mut store = RuleStore::in_memory(Preset::Balanced);
        store.set_log_dir(Some(log_dir.clone()));
        let legacy_eng =
            SmartKeyEngine::new_from_dirs(std::slice::from_ref(&legacy_dir), true, store);
        assert_eq!(legacy_eng.lookup_vi_shorthand("ko"), Some("không"));
        let records = EventLog::read_records_in_range(&log_dir, None, None).unwrap();
        assert!(records.iter().any(|r| matches!(
            &r.event,
            DiagnosticEvent::PackNotice { notice, detail }
                if notice == "legacy_pack_ignored" && detail.contains("skdict v2")
        )));

        let _ = std::fs::remove_dir_all(&dict_dir);
        let _ = std::fs::remove_dir_all(&legacy_dir);
        let _ = std::fs::remove_dir_all(&log_dir);
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn mobile_double_space_period_and_auto_cap_sentence_override() {
        fn feed_at(
            session: &mut SmartKeySession,
            engine: &mut SmartKeyEngine,
            buf: &mut String,
            text: &str,
            mut t_ms: u64,
        ) -> u64 {
            for ch in text.chars() {
                t_ms += 40;
                let out = session.process_key(engine, KeyInput::Char(ch), t_ms);
                apply_key_to_buffer(buf, KeyInput::Char(ch), &out.action);
            }
            t_ms
        }

        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();
        session.set_mobile_options(Some(true), true);

        let mut buf = String::new();
        let mut t = feed_at(&mut session, &mut engine, &mut buf, "hello  world ", 100);
        assert_eq!(buf, "Hello. World ");

        // Triple space must NOT emit a second period (`hello   ` -> `Hello.  `).
        buf.clear();
        session.reset(&mut engine);
        session.set_mobile_options(Some(true), true);
        t = feed_at(&mut session, &mut engine, &mut buf, "hello   ", t + 100);
        assert_eq!(buf, "Hello.  ");

        // Double space right after autocorrected word: `teh  ` -> `The. `
        buf.clear();
        session.reset(&mut engine);
        session.set_mobile_options(Some(true), true);
        t = feed_at(&mut session, &mut engine, &mut buf, "teh  next ", t + 100);
        assert_eq!(buf, "The. Next ");

        // Abbreviation suppresses sentence auto-cap after double-space period (`e.g  foo `).
        buf.clear();
        session.reset(&mut engine);
        session.set_mobile_options(Some(true), true);
        let _ = feed_at(&mut session, &mut engine, &mut buf, "e.g  foo ", t + 100);
        assert_eq!(buf, "e.g. foo ");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn mobile_pending_dot_preserves_domains_and_fixes_sentence_dot() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();

        assert_eq!(feed_text(&mut session, &mut engine, "teh.com "), "teh.com ");

        let mut buf = String::new();
        for (idx, ch) in "chagnes.".chars().enumerate() {
            let out = session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 10);
            apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
            assert_eq!(out.action, SessionAction::PassThrough);
        }
        let space_out = session.process_key(&mut engine, KeyInput::Char(' '), 500);
        assert_eq!(
            space_out.action,
            SessionAction::Replace {
                delete_chars: 8,
                insert: "changes. ".to_string(),
            }
        );
        apply_key_to_buffer(&mut buf, KeyInput::Char(' '), &space_out.action);
        assert_eq!(buf, "changes. ");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn mobile_candidate_suggestions_and_chip_selection_shield_and_undo() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();

        for (idx, ch) in "teh".chars().enumerate() {
            let out = session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 20);
            assert_eq!(out.action, SessionAction::PassThrough);
        }
        let cands = session.suggest_composing_candidates(&engine, 4);
        assert_eq!(cands.first().map(String::as_str), Some("the"));

        // Selecting Chip 0 (`"teh"` verbatim) immediately shields `teh -> the` in this session.
        let (del0, committed0) = session
            .select_composing_candidate(&mut engine, "teh", true, 200)
            .expect("selected chip 0");
        assert_eq!(del0, 0);
        assert_eq!(committed0, "teh ");
        assert_eq!(feed_text(&mut session, &mut engine, "teh "), "teh ");

        // Selecting Chip 1 (`"the"` for `"tge"`) supports immediate Step undo back to `"tge"`.
        for (idx, ch) in "tge".chars().enumerate() {
            let out =
                session.process_key(&mut engine, KeyInput::Char(ch), 300 + idx as u64 * 20);
            assert_eq!(out.action, SessionAction::PassThrough);
        }
        let cands2 = session.suggest_composing_candidates(&engine, 4);
        assert!(cands2.iter().any(|c| c == "the"));
        let (del1, committed1) = session
            .select_composing_candidate(&mut engine, "the", true, 400)
            .expect("selected chip 1");
        assert_eq!(del1, 0);
        assert_eq!(committed1, "the ");

        let bs1 = session.process_key(&mut engine, KeyInput::BackSpace, 450);
        assert_eq!(bs1.action, SessionAction::PassThrough);
        let bs2 = session.process_key(&mut engine, KeyInput::BackSpace, 470);
        assert_eq!(
            bs2.action,
            SessionAction::Replace {
                delete_chars: 3,
                insert: "tge".to_string(),
            }
        );
    }

    #[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
    #[test]
    fn mobile_self_composed_vi_typing_rescue_backspace_and_chips() {
        fn feed_vi(
            session: &mut SmartKeySession,
            engine: &mut SmartKeyEngine,
            committed: &mut String,
            preedit: &mut String,
            keys: &[KeyInput],
            t_ms: &mut u64,
        ) {
            for &k in keys {
                *t_ms += 30;
                if preedit.is_empty() {
                    let out = session.process_key(engine, k, *t_ms);
                    match &out.action {
                        SessionAction::Replace {
                            delete_chars,
                            insert,
                        } => {
                            for _ in 0..*delete_chars {
                                committed.pop();
                            }
                            committed.push_str(insert);
                        }
                        SessionAction::PassThrough => {
                            if let Some(p) = session.composing_preedit(engine) {
                                *preedit = p;
                            } else {
                                apply_key_to_buffer(committed, k, &SessionAction::PassThrough);
                            }
                        }
                    }
                    continue;
                }

                let pre_chars = preedit.chars().count();
                if k == KeyInput::BackSpace {
                    let _ = session.process_key(engine, k, *t_ms);
                    *preedit = session.composing_preedit(engine).unwrap_or_default();
                    continue;
                }
                let out = session.process_key(engine, k, *t_ms);
                match &out.action {
                    SessionAction::Replace {
                        delete_chars,
                        insert,
                    } => {
                        if *delete_chars == pre_chars {
                            preedit.clear();
                            committed.push_str(insert);
                        } else if *delete_chars < pre_chars {
                            let keep = pre_chars - *delete_chars;
                            let head: String = preedit.chars().take(keep).collect();
                            preedit.clear();
                            committed.push_str(&head);
                            committed.push_str(insert);
                        } else {
                            let extra = *delete_chars - pre_chars;
                            preedit.clear();
                            for _ in 0..extra {
                                committed.pop();
                            }
                            committed.push_str(insert);
                        }
                    }
                    SessionAction::PassThrough => {
                        if let Some(p) = session.composing_preedit(engine) {
                            *preedit = p;
                        } else if let KeyInput::Char(ch) = k {
                            committed.push_str(preedit);
                            preedit.clear();
                            committed.push(ch);
                        }
                    }
                }
            }
        }

        let char_keys = |s: &str| -> Vec<KeyInput> { s.chars().map(KeyInput::Char).collect() };

        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();
        session.set_lang(LangId::vi());
        session.set_mobile_vi_composing(true);
        session.set_mobile_options(Some(false), true);

        let mut committed = String::new();
        let mut preedit = String::new();
        let mut t = 100u64;

        // 1. Live Vietnamese Telex composition in preedit + Space commit:
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("vieetj"),
            &mut t,
        );
        assert_eq!(preedit, "việt");
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys(" "),
            &mut t,
        );
        assert_eq!(preedit, "");
        assert_eq!(committed, "việt ");

        // 2. Sentence-start auto-cap on Vietnamese word + 2x BackSpace undo preserves accents:
        session.reset(&mut engine);
        session.set_mobile_vi_composing(true);
        session.set_mobile_options(Some(true), true);
        committed.clear();
        preedit.clear();
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("chaof "),
            &mut t,
        );
        assert_eq!(committed, "Chào ");
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &[KeyInput::BackSpace, KeyInput::BackSpace],
            &mut t,
        );
        assert_eq!(committed, "chào");

        // 3. Double-space period + next-word auto-cap in Vietnamese mode:
        session.reset(&mut engine);
        session.set_mobile_vi_composing(true);
        session.set_mobile_options(Some(true), true);
        committed.clear();
        preedit.clear();
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("vieetj  nam "),
            &mut t,
        );
        assert_eq!(committed, "Việt. Nam ");

        // 4. Restore-class rescue, shorthand, non-VN auto-restore, URL shield, sentence dot:
        session.reset(&mut engine);
        session.set_mobile_vi_composing(true);
        session.set_mobile_options(Some(false), true);
        committed.clear();
        preedit.clear();
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("tienf tieeengs hoagfn ko duonxg issue "),
            &mut t,
        );
        assert_eq!(committed, "tiền tiếng hoàng không duonxg issue ");

        committed.clear();
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("vieetj.com tienf. "),
            &mut t,
        );
        assert_eq!(committed, "vieetj.com tiền. ");

        // 5. Mid-word BackSpace re-composition preserves tone/mark:
        committed.clear();
        preedit.clear();
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &[
                KeyInput::Char('v'),
                KeyInput::Char('i'),
                KeyInput::Char('e'),
                KeyInput::Char('e'),
                KeyInput::Char('t'),
                KeyInput::Char('j'),
                KeyInput::BackSpace,
                KeyInput::Char('c'),
                KeyInput::Char(' '),
            ],
            &mut t,
        );
        assert_eq!(committed, "việc ");

        // 6. Bilingual English-sentence momentum (`"hello is "` -> `"hello is "`, not `"hello í "`),
        //    raw-ASCII escape chip (`"of"` on `"ò"`), and Chip 0 composed pick (`"việt"` on `"vieetj"`):
        session.reset(&mut engine);
        session.set_mobile_vi_composing(true);
        session.set_mobile_options(Some(false), true);
        committed.clear();
        preedit.clear();
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("hello is "),
            &mut t,
        );
        assert_eq!(committed, "hello is ");

        // Standalone `"of"` composes `"ò"`, offers `"of"` escape chip, and commits `"of "`:
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("of"),
            &mut t,
        );
        assert_eq!(preedit, "ò");
        let cands = session.suggest_composing_candidates(&engine, 5);
        assert!(
            cands.iter().any(|c| c == "of"),
            "expected raw ASCII 'of' escape chip in {cands:?}"
        );
        let (del_of, picked) = session
            .select_composing_candidate(&mut engine, "of", true, t + 50)
            .expect("select of chip");
        assert_eq!(del_of, 0);
        assert_eq!(picked, "of ");

        // Selecting Chip 0 (`"việt"` for `"vieetj"`) commits `"việt "` and does not undo on BackSpace:
        preedit.clear();
        feed_vi(
            &mut session,
            &mut engine,
            &mut committed,
            &mut preedit,
            &char_keys("vieetj"),
            &mut t,
        );
        assert_eq!(preedit, "việt");
        let (del_vi, picked_vi) = session
            .select_composing_candidate(&mut engine, "việt", true, t + 80)
            .expect("select việt chip");
        assert_eq!(del_vi, 0);
        assert_eq!(picked_vi, "việt ");
        assert!(matches!(
            session.debug_snapshot().mode,
            "AfterWord"
        ));
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn reconcile_surrounding_disarms_pending_dot_and_semicolon_on_cursor_jump() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();
        let mut t = 100u64;
        for ch in "chagnes.".chars() {
            t += 20;
            let _ = session.process_key(&mut engine, KeyInput::Char(ch), t);
        }
        assert_eq!(session.debug_snapshot().mode, "PendingDot");

        // User clicked elsewhere where surrounding text does not end with `chagnes.`:
        session.reconcile_surrounding(&mut engine, "unrelated text", 14, t + 200);
        assert_eq!(session.debug_snapshot().mode, "Idle");

        let out = session.process_key(&mut engine, KeyInput::Char(' '), t + 240);
        assert_eq!(out.action, SessionAction::PassThrough);

        // Same for PendingSemicolon:
        for ch in "don;".chars() {
            t += 20;
            let _ = session.process_key(&mut engine, KeyInput::Char(ch), t);
        }
        assert_eq!(session.debug_snapshot().mode, "PendingSemi");
        session.reconcile_surrounding(&mut engine, "other place", 11, t + 200);
        assert_eq!(session.debug_snapshot().mode, "Idle");
    }

    #[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
    #[test]
    fn pending_dot_snapshots_lotus_composing_across_fcitx5_dot_reset() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();
        session.set_lang(LangId::vi());

        // Type `issue` while Lotus composed mid-word (`isue` on screen), then `.` arrives
        // (consuming Lotus activity so `lotus_composing` is cleared to `false` before Space).
        let mut t = 100u64;
        for ch in "issue".chars() {
            t += 20;
            session.set_lotus_composing(true);
            let _ = session.process_key(&mut engine, KeyInput::Char(ch), t);
        }
        t += 20;
        session.set_lotus_composing(true);
        let dot_out = session.process_key(&mut engine, KeyInput::Char('.'), t);
        assert_eq!(dot_out.action, SessionAction::PassThrough);
        assert_eq!(session.debug_snapshot().mode, "PendingDot");

        // Space arrives after Fcitx5 cleared `lotus_composing = false`:
        t += 20;
        session.set_lotus_composing(false);
        let space_out = session.process_key(&mut engine, KeyInput::Char(' '), t);
        assert_eq!(
            space_out.action,
            SessionAction::Replace {
                delete_chars: 5,
                insert: "issue. ".to_string(),
            }
        );
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn bypass_and_disabled_gate_mobile_hooks_candidate_select_and_reset() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();

        // Bypass profile blocks mobile hooks and candidate selection:
        session.set_profile(AppProfile::Bypass);
        session.on_mobile_auto_commit("teh", "the");
        assert!(matches!(
            session.on_mobile_undo_keep(&mut engine, "teh", "the"),
            LearnEvent::None
        ));
        assert!(session
            .on_mobile_manual_fix(&mut engine, "fomr", "from")
            .is_empty());
        assert!(matches!(
            session.on_mobile_untouched_commit(&mut engine, "secretpw"),
            LearnEvent::None
        ));
        assert!(session
            .select_composing_candidate(&mut engine, "the", true, 100)
            .is_none());
        assert!(!engine.store().is_pair_blocked("teh", "the"));
        assert!(!engine.store().state().untouched_unknowns.contains_key("en:secretpw"));

        // Disabled engine blocks reset flushes and mobile hooks:
        session.set_profile(AppProfile::Prose);
        let _ = feed_text(&mut session, &mut engine, "customtok ");
        engine.store_mut().set_settings_batch(&[("settings.enabled", "false")]).unwrap();
        let evs = session.reset(&mut engine);
        assert!(evs.is_empty());
        assert!(
            !engine
                .store()
                .state()
                .untouched_unknowns
                .contains_key("en:customtok"),
            "reset() with enabled=false must not flush pending_unknown: {:?}",
            engine.store().state().untouched_unknowns
        );
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn markdown_inline_code_shields_manual_edits_and_select_candidate_returns_delete_chars() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();

        // Manual edit inside backtick inline code must not learn or stage:
        let _ = feed_text(&mut session, &mut engine, "`fomr <CBS>from` ");
        assert!(engine.store().state().staged_corrections.is_empty());

        // Post-backspace EditingPrevious candidate selection returns non-zero delete_chars:
        let _ = feed_text(&mut session, &mut engine, "form ");
        for k in 0..5u64 {
            let _ = session.process_key(&mut engine, KeyInput::BackSpace, 300 + k * 20);
        }
        let _ = session.process_key(&mut engine, KeyInput::Char('t'), 420);
        let _ = session.process_key(&mut engine, KeyInput::Char('g'), 440);
        let _ = session.process_key(&mut engine, KeyInput::Char('e'), 460);
        let (del, insert) = session
            .select_composing_candidate(&mut engine, "the", true, 480)
            .expect("should select candidate in EditingPrevious");
        assert_eq!(del, 3);
        assert_eq!(insert, "the ");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn multi_lang_session_views_isolate_rules_and_bilingual_vi_stages_contractions() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        engine
            .store_mut()
            .add_correction(&LangId::en(), "teh", "the");
        engine
            .store_mut()
            .add_correction(&LangId("es".into()), "qeu", "que");
        engine.store_mut().set_active_lang(LangId("es".into()));

        // English session still sees `teh -> the` even though `engine.store.active_lang` is `"es"`:
        let mut en_session = SmartKeySession::new();
        en_session.set_lang(LangId::en());
        let mut cands = Vec::new();
        en_session.filter_and_rerank_candidates(&engine, "teh", &mut cands);
        assert_eq!(cands.first().map(|c| c.replacement.as_str()), Some("the"));

        // Bilingual `vi` mode requires 2x undo-keep for curated English contractions (`dont -> don't`):
        let mut vi_session = SmartKeySession::new();
        vi_session.set_lang(LangId::vi());
        vi_session.on_mobile_auto_commit("dont", "don't");
        let ev1 = vi_session.on_mobile_undo_keep(&mut engine, "dont", "don't");
        assert_eq!(
            ev1,
            LearnEvent::ShieldedWordSession {
                word: "dont".to_string()
            }
        );
        assert!(!engine.store().compiled().blocklist.contains(&("dont".to_string(), "don't".to_string())));
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn after_word_punctuation_clears_context_ring_and_sentence_momentum() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();
        session.set_lang(LangId::vi());
        let mut buf = String::new();
        // Build positive EN momentum and context words via AfterWord, then hit `,` and `.` from AfterWord:
        for ch in "the quick ".chars() {
            let out = session.process_key(&mut engine, KeyInput::Char(ch), 100);
            apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
        }
        assert_eq!(session.context_ring().prev_pair(), (Some("the"), Some("quick")));
        assert!(session.clause_log_odds() > 0.0);

        let comma_out = session.process_key(&mut engine, KeyInput::Char(','), 120);
        apply_key_to_buffer(&mut buf, KeyInput::Char(','), &comma_out.action);
        assert!(
            session.context_ring().is_empty(),
            "AfterWord + `,` must clear context_ring"
        );
        assert!(
            session.clause_log_odds() > 0.0,
            "non-sentence `,` preserves clause momentum"
        );

        for ch in " brown ".chars() {
            let out = session.process_key(&mut engine, KeyInput::Char(ch), 140);
            apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
        }
        assert_eq!(session.context_ring().prev_pair(), (None, Some("brown")));

        let period_out = session.process_key(&mut engine, KeyInput::Char('.'), 160);
        apply_key_to_buffer(&mut buf, KeyInput::Char('.'), &period_out.action);
        assert!(
            session.context_ring().is_empty(),
            "AfterWord + `.` must clear context_ring"
        );
        assert_eq!(
            session.clause_log_odds(),
            0.0,
            "AfterWord + `.` must clear lang_momentum"
        );
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn ctrl_backspace_on_just_autocorrected_cancels_pending_recent_word() {
        // 1. UndoMode::Off: CtrlBackSpace on JustAutocorrected must cancel pending_recent_word.
        let mut store_off = RuleStore::in_memory(crate::store::Preset::Balanced);
        store_off.set_setting("settings.undo_mode", "off").unwrap();
        let mut engine_off = SmartKeyEngine::new_bundled(store_off).unwrap();
        let mut sess_off = SmartKeySession::new();
        let _ = feed_text(&mut sess_off, &mut engine_off, "teh ");
        let _ = sess_off.process_key(&mut engine_off, KeyInput::CtrlBackSpace, 200);
        let _ = sess_off.reset(&mut engine_off);
        assert!(
            !engine_off.store().is_recent_word_for("en", "the"),
            "CtrlBackSpace under UndoMode::Off must cancel pending_recent_word"
        );

        // 2. Multi-word autocorrect (`a lot`): CtrlBackSpace must cancel pending_recent_word.
        let mut engine_multi = SmartKeyEngine::in_memory_default().unwrap();
        let mut sess_multi = SmartKeySession::new();
        let _ = feed_text(&mut sess_multi, &mut engine_multi, "alot ");
        let _ = sess_multi.process_key(&mut engine_multi, KeyInput::CtrlBackSpace, 200);
        let _ = sess_multi.reset(&mut engine_multi);
        assert!(
            !engine_multi.store().is_recent_word_for("en", "a"),
            "CtrlBackSpace on multi-word autocorrect must cancel pending_recent_word"
        );
        assert!(
            !engine_multi.store().is_recent_word_for("en", "lot"),
            "CtrlBackSpace on multi-word autocorrect must cancel pending_recent_word"
        );
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn article_phonology_is_en_only_and_skips_french_and_unix_j_glide() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut fr_session = SmartKeySession::new();
        fr_session.set_lang(LangId("fr".into()));
        let mut fr_buf = String::new();
        for (idx, ch) in "il a un ".chars().enumerate() {
            let out = fr_session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 20);
            apply_key_to_buffer(&mut fr_buf, KeyInput::Char(ch), &out.action);
        }
        assert_eq!(fr_buf, "il a un ", "French `il a un` must never rewrite to `an`");

        let mut en_session = SmartKeySession::new();
        en_session.set_lang(LangId::en());
        assert_eq!(feed_text(&mut en_session, &mut engine, "a unix "), "a unix ");
        assert_eq!(feed_text(&mut en_session, &mut engine, "a url "), "a url ");
        assert_eq!(feed_text(&mut en_session, &mut engine, "an unix "), "a unix ");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn undo_step_first_backspace_space_and_edit_do_not_leak_context_ring() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();

        // 1. `"united staets "` -> 1x BS (pops `' '`) -> `' '` (re-adds `' '`) -> `"postl "`
        //    must NOT push a duplicate `"states"` onto `context_ring`.
        let mut s1 = SmartKeySession::new();
        let mut b1 = String::new();
        let _ = feed_text(&mut s1, &mut engine, "united staets ");
        b1.push_str("united states ");
        assert_eq!(s1.context_ring().prev_pair(), (Some("united"), Some("states")));
        let bs = s1.process_key(&mut engine, KeyInput::BackSpace, 200);
        apply_key_to_buffer(&mut b1, KeyInput::BackSpace, &bs.action);
        let sp = s1.process_key(&mut engine, KeyInput::Char(' '), 220);
        apply_key_to_buffer(&mut b1, KeyInput::Char(' '), &sp.action);
        assert_eq!(
            s1.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["united", "states"],
            "re-inserting space after 1x Step BS must not duplicate `states` in context_ring"
        );
        let after = feed_text(&mut s1, &mut engine, "postl ");
        assert_eq!(after, "postal ");
        assert_eq!(
            s1.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["united", "states", "postal"]
        );

        // 2. `"united staets "` -> 1x BS -> `"man "` (`"statesman"`) must pop abandoned `"states"` from `context_ring`.
        let mut s2 = SmartKeySession::new();
        let _ = feed_text(&mut s2, &mut engine, "united staets ");
        let _ = s2.process_key(&mut engine, KeyInput::BackSpace, 300);
        let _ = feed_text(&mut s2, &mut engine, "man ");
        assert_eq!(
            s2.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["united", "statesman"],
            "editing un-undone autocorrect after 1x Step BS must not retain abandoned `states`"
        );

        // 3. `"in the fomr "` -> 1x BS -> `"s "` yields `["in", "the", "forms"]`.
        let mut s3 = SmartKeySession::new();
        let _ = feed_text(&mut s3, &mut engine, "in the fomr ");
        let _ = s3.process_key(&mut engine, KeyInput::BackSpace, 400);
        let _ = feed_text(&mut s3, &mut engine, "s ");
        assert_eq!(
            s3.context_ring().words().iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["in", "the", "forms"]
        );
    }

    #[test]
    fn context_ring_buffer_fill_slice_chronological_and_zero_alloc_wrap() {
        let mut ring = ContextRingBuffer::new();
        {
            let mut buf = [""; ContextRingBuffer::CAPACITY];
            assert_eq!(ring.fill_slice(&mut buf), 0);
        }

        ring.push("The");
        ring.push("Quick");
        ring.push("brown,");
        {
            let mut buf = [""; ContextRingBuffer::CAPACITY];
            let n = ring.fill_slice(&mut buf);
            assert_eq!(n, 3);
            assert_eq!(&buf[..n], &["the", "quick", "brown"]);
        }

        let extras = [
            "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India",
            "Juliet",
        ];
        for w in extras {
            ring.push(w);
        }
        {
            let mut buf = [""; ContextRingBuffer::CAPACITY];
            let n2 = ring.fill_slice(&mut buf);
            assert_eq!(n2, ContextRingBuffer::CAPACITY);
            assert_eq!(
                &buf[..n2],
                &[
                    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
                    "india", "juliet"
                ]
            );
        }
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn editing_previous_and_after_word_reflect_context_before_edited_token() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();
        let mut buf = String::new();
        for (idx, ch) in "the quick brown ".chars().enumerate() {
            let out = session.process_key(&mut engine, KeyInput::Char(ch), (idx as u64 + 1) * 20);
            apply_key_to_buffer(&mut buf, KeyInput::Char(ch), &out.action);
        }
        assert_eq!(session.debug_snapshot().mode, "AfterWord");

        {
            let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
            let n_after = session.context_ring().fill_slice(&mut ctx_buf);
            assert_eq!(&ctx_buf[..n_after], &["the", "quick", "brown"]);
        }

        // BackSpace across Space into `EditingPrevious` pops `brown` so context reflects
        // strictly the tokens BEFORE the edited word (`["the", "quick"]`).
        let bs = session.process_key(&mut engine, KeyInput::BackSpace, 500);
        apply_key_to_buffer(&mut buf, KeyInput::BackSpace, &bs.action);
        assert_eq!(session.debug_snapshot().mode, "EditingPrevious");
        {
            let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
            let n_edit = session.context_ring().fill_slice(&mut ctx_buf);
            assert_eq!(&ctx_buf[..n_edit], &["the", "quick"]);
        }

        // Mobile candidate suggestion while in EditingPrevious sees context before edited token:
        let cands = session.suggest_composing_candidates(&engine, 3);
        assert!(!cands.contains(&"brown".to_string()));

        // Re-commit edited token with Space pushes it back onto the ring.
        let sp = session.process_key(&mut engine, KeyInput::Char(' '), 540);
        apply_key_to_buffer(&mut buf, KeyInput::Char(' '), &sp.action);
        assert_eq!(session.debug_snapshot().mode, "AfterWord");
        {
            let mut ctx_buf = [""; ContextRingBuffer::CAPACITY];
            let n_recommit = session.context_ring().fill_slice(&mut ctx_buf);
            assert_eq!(&ctx_buf[..n_recommit], &["the", "quick", "brown"]);
        }
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn reload_dicts_preserves_explicit_in_memory_and_succeeds_with_bundled_auto() {
        // 1. ExplicitInMemory via `from_registry` / `new` preserves custom packs on reload_dicts().
        let es_lex = PackLexicon::from_owned_bytes(build_synthetic_v3_bytes(
            "zz",
            [0, 3, 0],
            &[(
                "zork",
                WordMeta {
                    freq0: 210,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            )],
            &[],
            LanguageRules::default(),
        ))
        .unwrap();
        let mut reg = LexiconRegistry::new();
        reg.insert("zz", LatinScorer::new(es_lex));
        let mut explicit_eng =
            SmartKeyEngine::from_registry(reg, RuleStore::in_memory(Preset::Balanced));
        assert!(explicit_eng.reload_dicts());
        assert!(
            explicit_eng.lexicon_for("zz").is_some(),
            "ExplicitInMemory must not overwrite caller-provided registry on reload_dicts"
        );
        assert!(
            explicit_eng.lexicon_for("en").is_none(),
            "ExplicitInMemory must not swap in load_default packs"
        );

        let mut empty_eng = SmartKeyEngine::new(None, RuleStore::in_memory(Preset::Balanced));
        assert!(
            !empty_eng.reload_dicts(),
            "empty ExplicitInMemory returns false when zero packs exist"
        );

        // 2. CustomDirs with empty dir + bundled_fallback=true returns true (bundled packs active).
        let empty_dir = unique_tmp_dir("reload_empty_custom");
        let mut custom_eng = SmartKeyEngine::new_from_dirs(
            std::slice::from_ref(&empty_dir),
            true,
            RuleStore::in_memory(Preset::Balanced),
        );
        assert!(custom_eng.reload_dicts());
        assert!(custom_eng.lexicon_for("en").is_some());

        // 3. CustomDirs with empty dir + bundled_fallback=false returns false (zero packs).
        let mut no_fallback_eng = SmartKeyEngine::new_from_dirs(
            std::slice::from_ref(&empty_dir),
            false,
            RuleStore::in_memory(Preset::Balanced),
        );
        assert!(!no_fallback_eng.reload_dicts());

        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
    #[test]
    fn lang_switch_preserves_just_autocorrected_undo_and_sentence_code_state() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();

        // 1. Mid-sentence autocorrect (`hello teh ` -> `hello the `), then switch en -> vi.
        let mut out_buf = feed_text(&mut session, &mut engine, "hello teh ");
        assert_eq!(out_buf, "hello the ");
        assert_eq!(session.debug_snapshot().mode, "JustAutocorrected");
        assert!(!session.at_sentence_start);

        session.set_lang(LangId::vi());
        let _ = session.reset_for_lang_switch(&mut engine);

        assert_eq!(session.debug_snapshot().mode, "JustAutocorrected");
        assert!(
            !session.at_sentence_start,
            "mid-sentence lang switch must preserve at_sentence_start = false"
        );

        // 2x BackSpace undo after lang switch still restores `teh`, and confirming with Space
        // shields/blocks `teh -> the` under original language `"en"`.
        let bs1 = session.process_key(&mut engine, KeyInput::BackSpace, 200);
        apply_key_to_buffer(&mut out_buf, KeyInput::BackSpace, &bs1.action);
        assert_eq!(bs1.action, SessionAction::PassThrough);
        let bs2 = session.process_key(&mut engine, KeyInput::BackSpace, 220);
        apply_key_to_buffer(&mut out_buf, KeyInput::BackSpace, &bs2.action);
        assert_eq!(out_buf, "hello teh");
        assert_eq!(session.debug_snapshot().mode, "EditingRestored");

        let sp = session.process_key(&mut engine, KeyInput::Char(' '), 240);
        apply_key_to_buffer(&mut out_buf, KeyInput::Char(' '), &sp.action);
        assert_eq!(out_buf, "hello teh ");
        assert!(
            engine.store().is_pair_blocked("teh", "the"),
            "undo resolution after en->vi switch must block pair in original language"
        );

        // 2. Abbreviation `e.g. ` suppresses sentence cap across lang switch, and markdown code stays active.
        let mut s2 = SmartKeySession::new();
        let _ = feed_text(&mut s2, &mut engine, "use e.g. `foo");
        assert!(s2.at_sentence_start);
        assert!(s2.suppress_sentence_cap);
        assert!(s2.in_markdown_code());

        s2.set_lang(LangId::vi());
        let _ = s2.reset_for_lang_switch(&mut engine);
        assert!(s2.at_sentence_start);
        assert!(s2.suppress_sentence_cap);
        assert!(s2.in_markdown_code());
    }

    #[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
    #[test]
    fn select_composing_candidate_commits_and_disarms_pending_dot_and_semicolon() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();

        // 1. PendingTrailingDot Chip 0 selection on Latin word (`"chagnes."`).
        for (i, ch) in "chagnes.".chars().enumerate() {
            let _ = session.process_key(&mut engine, KeyInput::Char(ch), (i as u64 + 1) * 20);
        }
        assert_eq!(session.debug_snapshot().mode, "PendingDot");
        let (del, committed) = session
            .select_composing_candidate(&mut engine, "chagnes.", true, 500)
            .expect("PendingTrailingDot Chip 0 should commit");
        assert_eq!(del, 0);
        assert_eq!(committed, "chagnes. ");
        assert_eq!(session.debug_snapshot().mode, "Idle");
        assert!(engine.store().is_pair_blocked("chagnes", "changes"));

        // 2. PendingSemicolon Chip 0 selection (`"hello;"`).
        for (i, ch) in "hello;".chars().enumerate() {
            let _ = session.process_key(&mut engine, KeyInput::Char(ch), 600 + i as u64 * 20);
        }
        assert_eq!(session.debug_snapshot().mode, "PendingSemi");
        let (del2, committed2) = session
            .select_composing_candidate(&mut engine, "hello;", true, 900)
            .expect("PendingSemicolon Chip 0 should commit");
        assert_eq!(del2, 0);
        assert_eq!(committed2, "hello; ");
        assert_eq!(session.debug_snapshot().mode, "Idle");

        // 3. Self-composed Vietnamese PendingTrailingDot Chip 0 selection (`"tieenf."` -> `"tiền."`).
        session.set_lang(LangId::vi());
        session.set_mobile_vi_composing(true);
        for (i, ch) in "tieenf.".chars().enumerate() {
            let _ = session.process_key(&mut engine, KeyInput::Char(ch), 1000 + i as u64 * 20);
        }
        assert_eq!(session.debug_snapshot().mode, "PendingDot");
        let (del3, committed3) = session
            .select_composing_candidate(&mut engine, "tiền.", true, 1300)
            .expect("Vi PendingTrailingDot Chip 0 should commit");
        assert_eq!(del3, 0);
        assert_eq!(committed3, "tiền. ");
        assert_eq!(session.debug_snapshot().mode, "Idle");

        // 4. Selecting a rescue replacement chip (`"tienf."` -> `"tiền."`) disarms PendingDot into JustAutocorrected.
        for (i, ch) in "tienf.".chars().enumerate() {
            let _ = session.process_key(&mut engine, KeyInput::Char(ch), 1400 + i as u64 * 20);
        }
        assert_eq!(session.debug_snapshot().mode, "PendingDot");
        let (del4, committed4) = session
            .select_composing_candidate(&mut engine, "tiền.", true, 1700)
            .expect("Vi PendingTrailingDot rescue chip should commit");
        assert_eq!(del4, 0);
        assert_eq!(committed4, "tiền. ");
        assert_eq!(session.debug_snapshot().mode, "JustAutocorrected");
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn stage_pending_recent_word_flushes_pre_backtick_word_before_markdown_check() {
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut session = SmartKeySession::new();
        let _ = feed_text(&mut session, &mut engine, "alpha `beta` gamma ");
        let _ = session.reset(&mut engine);
        assert!(
            engine.store().is_recent_word_for("en", "alpha"),
            "pre-backtick word must flush into RecentWordCache instead of being wiped by closing backtick"
        );
        assert!(
            !engine.store().is_recent_word_for("en", "beta"),
            "inline markdown code token must remain shielded from RecentWordCache"
        );
        assert!(engine.store().is_recent_word_for("en", "gamma"));
    }

    #[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
    #[test]
    fn cycle12_set_lang_cleanup_desktop_vi_backspace_composed_rules_and_markdown_space_guard() {
        // 1. set_lang in EditingRestored + pending_unknown queues deferred FocusAborted & cancels unknown.
        let mut engine = SmartKeyEngine::in_memory_default().unwrap();
        let mut s = SmartKeySession::new();
        let _ = feed_text(&mut s, &mut engine, "teh ");
        let _ = s.process_key(&mut engine, KeyInput::BackSpace, 500);
        let _ = s.process_key(&mut engine, KeyInput::BackSpace, 520);
        assert_eq!(s.debug_snapshot().mode, "EditingRestored");
        s.pending_unknown = Some((LangId::en(), "flurbz".to_string(), AppProfile::Prose));
        s.set_lang(LangId::vi());
        assert_eq!(s.debug_snapshot().mode, "Idle");
        assert!(!s.deferred_undo_aborts.is_empty());
        assert!(!s.deferred_cancelled_unknowns.is_empty());
        let _ = s.reset(&mut engine);
        assert!(s.deferred_undo_aborts.is_empty());
        assert!(s.deferred_cancelled_unknowns.is_empty());

        // 2. Desktop vi + lotus_composing BackSpace preserves Telex marks/tones (`vieetj` + BS + `c ` -> `việc`).
        let mut s_vi = SmartKeySession::new();
        s_vi.set_lang(LangId::vi());
        s_vi.set_lotus_composing(true);
        let mut t = 1_000u64;
        for ch in "vieetj".chars() {
            let _ = s_vi.process_key(&mut engine, KeyInput::Char(ch), t);
            t += 20;
        }
        let _ = s_vi.process_key(&mut engine, KeyInput::BackSpace, t);
        t += 20;
        let _ = s_vi.process_key(&mut engine, KeyInput::Char('c'), t);
        t += 20;
        let out = s_vi.process_key(&mut engine, KeyInput::Char(' '), t);
        assert!(
            matches!(out.action, SessionAction::PassThrough),
            "expected desktop vi backspace to preserve tone keys and compose việc cleanly, got {:?}",
            out.action
        );

        // 3. User `[lang.vi.corrections]` rule on composed Vietnamese syllable fires at word boundary.
        engine
            .store_mut()
            .set_user_correction(&LangId::vi(), "tiếng", "TIẾNG")
            .unwrap();
        let mut s_rule = SmartKeySession::new();
        s_rule.set_lang(LangId::vi());
        s_rule.set_lotus_composing(true);
        let mut t2 = 2_000u64;
        for ch in "tieengs".chars() {
            let _ = s_rule.process_key(&mut engine, KeyInput::Char(ch), t2);
            t2 += 20;
        }
        let out_rule = s_rule.process_key(&mut engine, KeyInput::Char(' '), t2);
        assert!(
            matches!(out_rule.action, SessionAction::Replace { ref insert, .. } if insert == "TIẾNG "),
            "expected composed vi rule to match tieengs -> tiếng -> TIẾNG, got {:?}",
            out_rule.action
        );

        // 4. EditingPreviousPair inside Markdown inline backticks does not increment space_habits.
        let before_extra = engine.store().state().space_habits.extra_space;
        let before_missed = engine.store().state().space_habits.missed_space;
        let mut s_md = SmartKeySession::new();
        s_md.in_markdown_code = true;
        s_md.mode = Mode::EditingPreviousPair {
            orig_w1: "th".to_string(),
            orig_w2: "e".to_string(),
            prev_word_before: None,
            buf_w1: "the".to_string(),
            committed_w1: None,
            buf_w2: String::new(),
        };
        let _ = s_md.process_key(&mut engine, KeyInput::Char(' '), 3_000);
        assert_eq!(engine.store().state().space_habits.extra_space, before_extra);
        assert_eq!(engine.store().state().space_habits.missed_space, before_missed);
    }

    #[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
    #[test]
    fn cycle16_mobile_vi_inline_code_and_tab_enter_boundary_flushes() {
        let mut engine = SmartKeyEngine::new_bundled(RuleStore::in_memory(Preset::Balanced)).unwrap();

        // 1. Mobile self-composed Vietnamese stays raw inside inline Markdown code and resumes after closing backtick.
        let mut s_vi = SmartKeySession::new();
        s_vi.set_lang(LangId::vi());
        s_vi.set_lotus_composing(true);
        s_vi.set_mobile_vi_composing(true);
        let mut t = 100u64;
        let _ = s_vi.process_key(&mut engine, KeyInput::Char('`'), t);
        t += 20;
        for ch in "vieetj".chars() {
            let _ = s_vi.process_key(&mut engine, KeyInput::Char(ch), t);
            t += 20;
        }
        assert_eq!(s_vi.composing_preedit(&engine).as_deref(), Some("vieetj"));
        let code_sp = s_vi.process_key(&mut engine, KeyInput::Char(' '), t);
        assert_eq!(code_sp.action, SessionAction::PassThrough);
        t += 20;
        let _ = s_vi.process_key(&mut engine, KeyInput::Char('`'), t);
        t += 20;
        for ch in "vieetj".chars() {
            let _ = s_vi.process_key(&mut engine, KeyInput::Char(ch), t);
            t += 20;
        }
        assert_eq!(s_vi.composing_preedit(&engine).as_deref(), Some("việt"));
        let prose_sp = s_vi.process_key(&mut engine, KeyInput::Char(' '), t);
        assert!(matches!(
            prose_sp.action,
            SessionAction::Replace { ref insert, .. } if insert == "việt "
        ));

        // 2. Tab commits edited EditingRestored (`teh` -> `the` -> BS BS BS `n` -> `ten` -> Tab)
        // resolving `pending_undo_log` via `record_pair_cooldown` (ambiguous competitor `the`/`ten`)
        // and commits EditingPrevious, while NOT staging ordinary Composing prefixes.
        let mut s_tab = SmartKeySession::new();
        t = 1_000;
        for ch in "teh ".chars() {
            let _ = s_tab.process_key(&mut engine, KeyInput::Char(ch), t);
            t += 20;
        }
        let _ = s_tab.process_key(&mut engine, KeyInput::BackSpace, t);
        t += 20;
        let _ = s_tab.process_key(&mut engine, KeyInput::BackSpace, t);
        t += 20;
        let _ = s_tab.process_key(&mut engine, KeyInput::BackSpace, t);
        t += 20;
        let _ = s_tab.process_key(&mut engine, KeyInput::Char('n'), t);
        t += 20;
        let _ = s_tab.process_key(&mut engine, KeyInput::Tab, t);
        assert!(engine.store().pair_cooldown_penalty("teh", "the") < 0.0);

        s_tab.set_lang(LangId::en());
        s_tab.mode = Mode::EditingPrevious {
            orig_word: "recieve".to_string(),
            prev_word_before: None,
            prev_pair: None,
            buf: "receive".to_string(),
        };
        let prev_tab = s_tab.process_key(&mut engine, KeyInput::Tab, t + 20);
        assert!(
            prev_tab.learn_events.iter().any(|e| matches!(
                e,
                LearnEvent::StagedCorrection { orig, fixed, .. }
                | LearnEvent::GraduatedCorrection { orig, fixed, .. }
                    if orig == "recieve" && fixed == "receive"
            )),
            "expected recieve -> receive staged or graduated on Tab, got {:?}",
            prev_tab.learn_events
        );

        for ch in "customprefix".chars() {
            t += 20;
            let _ = s_tab.process_key(&mut engine, KeyInput::Char(ch), t);
        }
        let _ = s_tab.process_key(&mut engine, KeyInput::Tab, t + 20);
        assert!(!engine
            .store()
            .state()
            .untouched_unknowns
            .contains_key("en:customprefix"));

        // 3. Enter flushes prior AfterWord pending_unknown before newline, while keeping just-typed word cancellable.
        let mut s_ent = SmartKeySession::new();
        t = 3_000;
        for ch in "customunk ".chars() {
            let _ = s_ent.process_key(&mut engine, KeyInput::Char(ch), t);
            t += 20;
        }
        let _ = s_ent.process_key(&mut engine, KeyInput::Enter, t);
        let _ = s_ent.process_key(&mut engine, KeyInput::BackSpace, t + 20);
        assert_eq!(
            engine
                .store()
                .state()
                .untouched_unknowns
                .get("en:customunk")
                .copied(),
            Some(1)
        );

        let mut s_ent2 = SmartKeySession::new();
        t = 4_000;
        for ch in "customtyop".chars() {
            let _ = s_ent2.process_key(&mut engine, KeyInput::Char(ch), t);
            t += 20;
        }
        let _ = s_ent2.process_key(&mut engine, KeyInput::Enter, t);
        let _ = s_ent2.process_key(&mut engine, KeyInput::BackSpace, t + 20);
        assert!(!engine
            .store()
            .state()
            .untouched_unknowns
            .contains_key("en:customtyop"));
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn cycle18_spanish_and_french_opening_closing_delimiters_boundary() {
        for (open, close, expected) in [('¡', '!', "the"), ('¿', '?', "the"), ('«', '»', "the")] {
            let mut engine = SmartKeyEngine::new_auto(RuleStore::in_memory(Preset::Balanced));
            let mut session = SmartKeySession::new();
            session.set_lang(LangId::en());
            let mut t = 100;
            assert_eq!(
                session.process_key(&mut engine, KeyInput::Char(open), t).action,
                SessionAction::PassThrough
            );
            for ch in "teh".chars() {
                t += 15;
                let _ = session.process_key(&mut engine, KeyInput::Char(ch), t);
            }
            let out = session.process_key(&mut engine, KeyInput::Char(close), t + 15);
            match out.action {
                SessionAction::Replace {
                    delete_chars,
                    insert,
                } => {
                    assert_eq!(delete_chars, 3, "open={open} close={close}");
                    assert_eq!(
                        insert.to_lowercase(),
                        format!("{expected}{close}"),
                        "open={open} close={close}"
                    );
                }
                other => panic!("expected Replace for {open}teh{close}, got {other:?}"),
            }
        }
    }
}
