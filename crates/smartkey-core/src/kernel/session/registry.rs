use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::lexicon::{LexiconError, PackLexicon, PackTier};
#[cfg(feature = "lang-latin")]
use crate::scorer::LatinScorer;

#[cfg(feature = "bundled-en")]
fn ml_capability_rank(lex: &PackLexicon) -> u8 {
    let has_gbdt = !lex.gbdt_model().is_empty();
    let has_neural = lex.neural_model().is_some();
    match (has_neural, has_gbdt) {
        (true, true) => 2,
        (_, true) => 1,
        _ => 0,
    }
}

pub(super) enum LoadedPack {
    #[cfg(feature = "lang-latin")]
    Data(LatinScorer),
    Bridge(PackLexicon),
}

impl LoadedPack {
    pub(super) fn from_lexicon(lex: PackLexicon) -> Self {
        match lex.header().tier {
            #[cfg(feature = "lang-latin")]
            PackTier::Data => Self::Data(LatinScorer::new(lex)),
            #[cfg(not(feature = "lang-latin"))]
            PackTier::Data => Self::Bridge(lex),
            PackTier::ImeBridge => Self::Bridge(lex),
        }
    }

    pub(super) fn lexicon(&self) -> &PackLexicon {
        match self {
            #[cfg(feature = "lang-latin")]
            Self::Data(s) => s.lexicon(),
            Self::Bridge(l) => l,
        }
    }

    #[cfg(feature = "lang-latin")]
    pub(super) fn scorer(&self) -> Option<&LatinScorer> {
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

        #[cfg(feature = "bundled-en")]
        if bundled_fallback {
            if let Ok(bundled) = LatinScorer::new_bundled() {
                let replace = match reg.packs.get("en") {
                    None => true,
                    Some(existing) => {
                        let ex_lex = existing.lexicon();
                        let b_lex = bundled.lexicon();
                        let ex_rank = ml_capability_rank(ex_lex);
                        let b_rank = ml_capability_rank(b_lex);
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
                    reg.disk_langs.remove("en");
                    reg.packs.insert("en".to_string(), LoadedPack::Data(bundled));
                }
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

    #[cfg(feature = "lang-latin")]
    pub fn insert(&mut self, lang: impl Into<String>, scorer: LatinScorer) {
        self.packs.insert(lang.into(), LoadedPack::Data(scorer));
    }

    pub fn insert_pack(&mut self, lang: impl Into<String>, lexicon: PackLexicon) {
        self.packs
            .insert(lang.into(), LoadedPack::from_lexicon(lexicon));
    }

    #[cfg(feature = "lang-latin")]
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

    #[cfg(feature = "lang-latin")]
    pub fn data_languages(&self) -> Vec<String> {
        self.packs
            .iter()
            .filter_map(|(lang, pack)| match pack {
                LoadedPack::Data(_) => Some(lang.clone()),
                LoadedPack::Bridge(_) => None,
            })
            .collect()
    }

    #[cfg(not(feature = "lang-latin"))]
    pub fn data_languages(&self) -> Vec<String> {
        Vec::new()
    }
}

