use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Resolves the installed `fcitx5-lotus` Vietnamese syllable dictionary path in priority order:
/// `SMARTKEY_LOTUS_DICT` -> `/usr/share/fcitx5/lotus/vietnamese.cm.dict` ->
/// `/usr/local/share/fcitx5/lotus/vietnamese.cm.dict` -> `~/.local/share/fcitx5/lotus/vietnamese.cm.dict`.
pub fn resolve_lotus_dict_path() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("SMARTKEY_LOTUS_DICT") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    for sys in [
        "/usr/share/fcitx5/lotus/vietnamese.cm.dict",
        "/usr/local/share/fcitx5/lotus/vietnamese.cm.dict",
    ] {
        let p = PathBuf::from(sys);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(home) = crate::event_log::resolve_home_dir() {
        let p = home.join(".local/share/fcitx5/lotus/vietnamese.cm.dict");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Reads and normalizes a `vietnamese.cm.dict` file into a sorted, deduplicated syllable set.
/// Returns `None` if unreadable or empty after stripping blanks/comments.
pub fn load_lotus_dict_from_path(path: &Path) -> Option<Vec<Box<str>>> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut words: Vec<Box<str>> = raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(|s| s.to_string().into_boxed_str())
        .collect();
    words.sort_unstable();
    words.dedup();
    if words.is_empty() {
        None
    } else {
        Some(words)
    }
}

/// Computes `(added, removed)` set difference between two sorted, deduplicated syllable slices.
pub fn diff_syllable_sets(lotus: &[Box<str>], pack: &[Box<str>]) -> (usize, usize) {
    let mut i = 0usize;
    let mut j = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    while i < lotus.len() && j < pack.len() {
        match lotus[i].as_ref().cmp(pack[j].as_ref()) {
            std::cmp::Ordering::Less => {
                added += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                removed += 1;
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    added += lotus.len().saturating_sub(i);
    removed += pack.len().saturating_sub(j);
    (added, removed)
}

#[inline]
pub fn is_dict_word_in(dict: &[Box<str>], word_lower: &str) -> bool {
    !word_lower.is_empty()
        && dict
            .binary_search_by(|w| w.as_ref().cmp(word_lower))
            .is_ok()
}

#[inline]
pub fn has_dict_prefix_in(dict: &[Box<str>], word_lower: &str) -> bool {
    if word_lower.is_empty() {
        return false;
    }
    let idx = dict.partition_point(|w| w.as_ref() < word_lower);
    dict.get(idx)
        .is_some_and(|w| w.as_ref().starts_with(word_lower))
}

fn cached_system_lotus_dict() -> Option<&'static [Box<str>]> {
    static SYSTEM_LOTUS: OnceLock<Option<Vec<Box<str>>>> = OnceLock::new();
    SYSTEM_LOTUS
        .get_or_init(|| {
            for sys in [
                "/usr/share/fcitx5/lotus/vietnamese.cm.dict",
                "/usr/local/share/fcitx5/lotus/vietnamese.cm.dict",
            ] {
                let p = PathBuf::from(sys);
                if p.is_file() {
                    if let Some(words) = load_lotus_dict_from_path(&p) {
                        return Some(words);
                    }
                }
            }
            if let Some(home) = crate::event_log::resolve_home_dir() {
                let p = home.join(".local/share/fcitx5/lotus/vietnamese.cm.dict");
                if p.is_file() {
                    if let Some(words) = load_lotus_dict_from_path(&p) {
                        return Some(words);
                    }
                }
            }
            None
        })
        .as_deref()
}

pub(super) enum ViSyllables {
    Borrowed(&'static [Box<str>]),
    Shared(Arc<[Box<str>]>),
}

impl Deref for ViSyllables {
    type Target = [Box<str>];

    fn deref(&self) -> &[Box<str>] {
        match self {
            ViSyllables::Borrowed(slice) => slice,
            ViSyllables::Shared(arc) => arc,
        }
    }
}

pub(super) fn cached_env_lotus_dict(path: &Path) -> Option<Arc<[Box<str>]>> {
    use std::time::{Duration, Instant};

    const ENV_LOTUS_TTL: Duration = Duration::from_millis(1000);
    type EnvLotusKey = (PathBuf, Option<std::time::SystemTime>, u64);
    type EnvLotusCache = Option<(EnvLotusKey, Instant, Arc<[Box<str>]>)>;
    static ENV_LOTUS: OnceLock<std::sync::Mutex<EnvLotusCache>> = OnceLock::new();

    let cache = ENV_LOTUS.get_or_init(|| std::sync::Mutex::new(None));
    let now = Instant::now();
    if let Ok(guard) = cache.lock() {
        if let Some((cached_key, cached_at, cached_words)) = guard.as_ref() {
            if cached_key.0 == path && now.duration_since(*cached_at) < ENV_LOTUS_TTL {
                return Some(Arc::clone(cached_words));
            }
        }
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let key = (path.to_path_buf(), meta.modified().ok(), meta.len());
    if let Ok(mut guard) = cache.lock() {
        if let Some((cached_key, cached_at, cached_words)) = guard.as_mut() {
            if *cached_key == key {
                *cached_at = now;
                return Some(Arc::clone(cached_words));
            }
        }
    }
    let words: Arc<[Box<str>]> = Arc::from(load_lotus_dict_from_path(path)?);
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((key, now, Arc::clone(&words)));
    }
    Some(words)
}

pub(super) fn resolve_default_vi_syllables() -> ViSyllables {
    if let Ok(env_path) = std::env::var("SMARTKEY_LOTUS_DICT") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if let Some(words) = cached_env_lotus_dict(&p) {
                return ViSyllables::Shared(words);
            }
        }
    }
    if let Some(sys) = cached_system_lotus_dict() {
        return ViSyllables::Borrowed(sys);
    }
    if let Some(lex) = crate::plugins::bundled_vi_lexicon() {
        return ViSyllables::Borrowed(lex.syllable_dict());
    }
    ViSyllables::Borrowed(&[])
}

/// Checks whether `word_lower` is an exact syllable in the active Lotus / Vietnamese dictionary.
pub fn is_vietnamese_dict_word(word_lower: &str) -> bool {
    if word_lower.is_empty() {
        return false;
    }
    let dict = resolve_default_vi_syllables();
    is_dict_word_in(&dict, word_lower)
}

/// Checks whether `word_lower` is in the bundled Vietnamese slang/loanword shield or shorthand trigger set.
/// Note: Kept completely separate from `vietnamese.cm.dict` so `simulate_lotus_word` remains 1:1 with `fcitx5-lotus`.
pub fn is_vietnamese_slang_word(word_lower: &str) -> bool {
    if word_lower.is_empty() {
        return false;
    }
    crate::plugins::bundled_vi_lexicon()
        .is_some_and(|lex| lex.is_slang_word(word_lower) || lex.lookup_shorthand(word_lower).is_some())
}

/// Looks up a curated unambiguous Vietnamese shorthand auto-expansion (`ko -> không`, `dc -> được`)
/// from the bundled v3 Vietnamese pack's `SHORTHAND` section.
pub fn lookup_vietnamese_shorthand(word_lower: &str) -> Option<&'static str> {
    if word_lower.is_empty() {
        return None;
    }
    crate::plugins::bundled_vi_lexicon()?.lookup_shorthand(word_lower)
}

pub(super) const VOWELS: [char; 72] = [
    'a', 'à', 'á', 'ả', 'ã', 'ạ', // 0..6
    'ă', 'ằ', 'ắ', 'ẳ', 'ẵ', 'ặ', // 6..12
    'â', 'ầ', 'ấ', 'ẩ', 'ẫ', 'ậ', // 12..18
    'e', 'è', 'é', 'ẻ', 'ẽ', 'ẹ', // 18..24
    'ê', 'ề', 'ế', 'ể', 'ễ', 'ệ', // 24..30
    'i', 'ì', 'í', 'ỉ', 'ĩ', 'ị', // 30..36
    'o', 'ò', 'ó', 'ỏ', 'õ', 'ọ', // 36..42
    'ô', 'ồ', 'ố', 'ổ', 'ỗ', 'ộ', // 42..48
    'ơ', 'ờ', 'ớ', 'ở', 'ỡ', 'ợ', // 48..54
    'u', 'ù', 'ú', 'ủ', 'ũ', 'ụ', // 54..60
    'ư', 'ừ', 'ứ', 'ử', 'ữ', 'ự', // 60..66
    'y', 'ỳ', 'ý', 'ỷ', 'ỹ', 'ỵ', // 66..72
];

pub(super) const FIRST_CONSONANTS: &[&str] = &[
    "b", "c", "ch", "d", "đ", "g", "gh", "gi", "h", "k", "kh", "kr", "l", "m", "n", "ng", "ngh",
    "nh", "p", "ph", "qu", "r", "s", "t", "th", "tr", "v", "x", "z",
];

pub(super) const VOWEL_ROWS: &[&[&str]] = &[
    &["ê", "i", "ua", "uê", "uy", "y"],
    &["a", "iê", "oa", "uyê", "yê"],
    &[
        "â", "ă", "e", "o", "oo", "ô", "ơ", "oe", "u", "ư", "uâ", "uô", "ươ",
    ],
    &["oă"],
    &["uơ"],
    &[
        "ai", "ao", "au", "âu", "ay", "ây", "eo", "êu", "ia", "iêu", "iu", "oai", "oao", "oay",
        "oeo", "oi", "ôi", "ơi", "ưa", "uây", "ui", "ưi", "uôi", "ươi", "ươu", "ưu", "uya", "uyu",
        "uêu", "yêu",
    ],
    &["ă", "u"],
    &["i"],
];

pub(super) const LAST_CONSONANT_ROWS: &[&[&str]] = &[
    &["ch", "nh"],
    &["c", "ng"],
    &["m", "n", "p", "t"],
    &["k"],
    &["c"],
];

pub(super) const VC_MATRIX: &[&[usize]] = &[&[0, 2], &[0, 1, 2], &[1, 2], &[1, 2], &[], &[], &[3], &[4]];


/// Checks whether `word_lower` is a word or prefix of any word in the active Lotus / Vietnamese dictionary
/// (1:1 with `lotus::Dictionary::hasWordOrPrefix`).
pub fn has_vietnamese_dict_prefix(word_lower: &str) -> bool {
    if word_lower.is_empty() {
        return false;
    }
    let dict = resolve_default_vi_syllables();
    has_dict_prefix_in(&dict, word_lower)
}

