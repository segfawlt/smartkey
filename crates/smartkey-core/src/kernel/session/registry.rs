use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::lexicon::{LexiconError, PackLexicon, PackTier};
use crate::traits::{EvalContext, LanguagePlugin, UserRuleView, VocabularyOracle, WordValidity};
use crate::types::{EvalOutcome, Explanation, MatchKind, ScorerConfig};

pub fn lexicon_ml_capability_rank(lex: &PackLexicon) -> u8 {
    let has_gbdt = !lex.gbdt_model().is_empty() || lex.parsed_gbdt_model().is_some();
    let has_neural = lex.neural_model().is_some();
    match (has_neural, has_gbdt) {
        (true, true) => 2,
        (_, true) => 1,
        _ => 0,
    }
}

struct PackVocabOracle {
    lexicon: Arc<PackLexicon>,
}

impl VocabularyOracle for PackVocabOracle {
    fn check_word(&self, lower_word: &str) -> WordValidity {
        if self.lexicon.contains_any_variant_or_elided(lower_word)
            || self.lexicon.is_slang_word(lower_word)
            || (!self.lexicon.syllable_dict().is_empty()
                && self
                    .lexicon
                    .syllable_dict()
                    .binary_search_by(|s| s.as_ref().cmp(lower_word))
                    .is_ok())
        {
            WordValidity::Valid
        } else {
            WordValidity::Invalid
        }
    }
}

/// Default pure-kernel plugin wrapper for packs when no language-specific builder is registered.
pub struct NoopPackPlugin {
    lexicon: Arc<PackLexicon>,
    oracle: PackVocabOracle,
}

impl NoopPackPlugin {
    pub fn new(lexicon: PackLexicon) -> Self {
        let lexicon = Arc::new(lexicon);
        let oracle = PackVocabOracle {
            lexicon: Arc::clone(&lexicon),
        };
        Self { lexicon, oracle }
    }
}

impl LanguagePlugin for NoopPackPlugin {
    fn lang_id(&self) -> &str {
        &self.lexicon.header().lang
    }

    fn ml_capability_rank(&self) -> u8 {
        lexicon_ml_capability_rank(&self.lexicon)
    }

    fn lexicon(&self) -> Option<&PackLexicon> {
        Some(&self.lexicon)
    }

    fn vocab_oracle(&self) -> &dyn VocabularyOracle {
        &self.oracle
    }

    fn evaluate(
        &self,
        _token: &str,
        _ctx: &EvalContext<'_>,
        _config: &ScorerConfig,
        _rules: &dyn UserRuleView,
    ) -> EvalOutcome {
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
        Explanation {
            input: token.to_string(),
            prev_word: ctx.prev_word.map(str::to_string),
            boundary_punct: ctx.boundary_punct,
            outcome: self.evaluate(token, ctx, config, rules),
            top_candidates: Vec::new(),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Process-wide registry of loaded `.skdict` v3 packs and open `LanguagePlugin`s keyed by language code.
pub struct LexiconRegistry {
    plugins: BTreeMap<String, Arc<dyn LanguagePlugin>>,
    disk_langs: BTreeSet<String>,
    pack_builder_fn: fn(PackLexicon) -> Arc<dyn LanguagePlugin>,
}

impl Default for LexiconRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LexiconRegistry {
    pub fn new() -> Self {
        Self {
            plugins: BTreeMap::new(),
            disk_langs: BTreeSet::new(),
            pack_builder_fn: crate::plugins::default_pack_plugin_builder,
        }
    }

    pub fn with_pack_builder(pack_builder_fn: fn(PackLexicon) -> Arc<dyn LanguagePlugin>) -> Self {
        Self {
            plugins: BTreeMap::new(),
            disk_langs: BTreeSet::new(),
            pack_builder_fn,
        }
    }

    pub fn set_pack_builder(&mut self, pack_builder_fn: fn(PackLexicon) -> Arc<dyn LanguagePlugin>) {
        self.pack_builder_fn = pack_builder_fn;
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
    pub fn scan_dirs_with_builder(
        dirs: &[PathBuf],
        pack_builder_fn: fn(PackLexicon) -> Arc<dyn LanguagePlugin>,
    ) -> (Self, Vec<(String, String)>) {
        let mut reg = Self::with_pack_builder(pack_builder_fn);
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
                        if !reg.plugins.contains_key(&lang) {
                            reg.disk_langs.insert(lang.clone());
                            let plugin = (reg.pack_builder_fn)(lex);
                            reg.plugins.insert(lang, plugin);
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

        (reg, notices)
    }

    pub fn register_plugin(&mut self, plugin: Arc<dyn LanguagePlugin>) {
        let lang = plugin.lang_id().to_string();
        self.plugins.insert(lang, plugin);
    }

    pub fn remove_disk_lang(&mut self, lang: &str) {
        self.disk_langs.remove(lang);
    }

    pub fn insert_pack(&mut self, lang: impl Into<String>, lexicon: PackLexicon) {
        let plugin = (self.pack_builder_fn)(lexicon);
        self.plugins.insert(lang.into(), plugin);
    }

    pub fn plugin(&self, lang: &str) -> Option<&Arc<dyn LanguagePlugin>> {
        self.plugins.get(lang)
    }

    pub fn lexicon(&self, lang: &str) -> Option<&PackLexicon> {
        self.plugins.get(lang).and_then(|p| p.lexicon())
    }

    pub fn has_disk_pack(&self) -> bool {
        !self.disk_langs.is_empty()
    }

    pub fn languages(&self) -> impl Iterator<Item = &str> {
        self.plugins.keys().map(String::as_str)
    }

    pub fn data_languages(&self) -> Vec<String> {
        self.plugins
            .iter()
            .filter_map(|(lang, plugin)| {
                let is_data = plugin
                    .lexicon()
                    .is_some_and(|l| l.header().tier == PackTier::Data);
                is_data.then(|| lang.clone())
            })
            .collect()
    }
}
