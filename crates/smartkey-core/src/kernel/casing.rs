/// Mixed-case technical, scientific, and brand tokens that must NEVER be altered.
pub const CASING_EXCLUSIONS: &[&str] = &[
    "iOS",
    "macOS",
    "tvOS",
    "watchOS",
    "pH",
    "mRNA",
    "tRNA",
    "rRNA",
    "dsRNA",
    "ssRNA",
    "cDNA",
    "eBay",
    "iPad",
    "iPhone",
    "iMac",
    "iPod",
    "iCloud",
    "dBi",
    "dBm",
    "dBA",
    "kHz",
    "MHz",
    "GHz",
    "THz",
    "kB",
    "mB",
    "gB",
    "tB",
    "KiB",
    "MiB",
    "GiB",
    "TiB",
    "mA",
    "mV",
    "mW",
    "kW",
    "MW",
    "GitHub",
    "GitLab",
    "YouTube",
    "JavaScript",
    "TypeScript",
    "PostgreSQL",
    "MySQL",
    "FastAPI",
    "GraphQL",
    "Neovim",
    "HeliBoard",
    "OpenBoard",
    "FlorisBoard",
    "SwiftKey",
    "Gboard",
    "SmartKey",
    "Wayland",
    "XWayland",
    "OpenGL",
    "WebGL",
    "WebGPU",
    "SQLite",
    "PyTorch",
    "TensorFlow",
    "mMap",
    "iNode",
    "vTable",
    "oAuth",
];

/// Two-letter `xY` units/notations excluded from 2-char Caps Lock inversion (`iS -> Is`).
const TWO_CHAR_CAPSLOCK_EXCLUSIONS: &[&str] = &[
    "pH", "dB", "kB", "mB", "gB", "tB", "mA", "mV", "mW", "kW", "kV", "nM", "uM", "mM", "iO",
    "aI", "oS",
];

use crate::lexicon::CasingRules;

/// Returns true if `punct` requires holding `Shift` on standard ANSI/ISO keyboards.
#[inline]
pub fn is_shifted_punctuation(punct: char) -> bool {
    matches!(
        punct,
        ':' | '!'
            | '?'
            | '"'
            | ')'
            | '}'
            | ']'
            | '~'
            | '+'
            | '*'
            | '&'
            | '%'
            | '$'
            | '@'
            | '^'
            | '<'
            | '>'
            | '|'
            | '_'
    )
}

/// Returns true if `word` (without trailing `.`) is an abbreviation in `abbreviations`
/// that suppresses automatic next-sentence capitalization.
pub fn is_abbreviation_with_rules(word: &str, abbreviations: &[String]) -> bool {
    let trimmed = word.trim_end_matches('.');
    if trimmed.is_empty() || abbreviations.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();
    abbreviations.iter().any(|a| a == &lower)
}

const CORE_ABBREVIATIONS: &[&str] = &[
    "e.g", "eg", "i.e", "ie", "etc", "vs", "mr", "mrs", "ms", "dr", "prof", "inc", "ltd", "jr",
    "sr", "st", "ave", "approx", "dept", "fig", "vol", "al", "jan", "feb", "mar", "apr", "jun",
    "jul", "aug", "sep", "sept", "oct", "nov", "dec",
];

/// Returns true if `word` (without trailing `.`) is a common English abbreviation that suppresses
/// automatic next-sentence capitalization.
pub fn is_abbreviation(word: &str) -> bool {
    let trimmed = word.trim_end_matches('.');
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();
    CORE_ABBREVIATIONS.contains(&lower.as_str())
}

/// Result of pre-processing a raw token for outer quotes, bypass guards, and Shift/CapsLock slips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenAnalysis {
    /// Code, URL, number, acronym, or short unit notation: skip completely (`do_not_learn = true`).
    Bypass,
    /// Valid colloquial leading-apostrophe token (`'90s`, `'em`, `'cause`).
    LeadingApostropheValid,
    /// Expressive trailing character stretch (`soooo`, `trờiiii`): keep verbatim, do not learn.
    StretchedWord,
    /// Intentional mixed-case word (`PyTorch`, `FastAPI`, `OpenClaw`): keep untouched unless matched
    /// by an explicit user rule, and allow `3x` untouched graduation into `personal_dict`.
    MixedCaseWord {
        leading_quotes: String,
        core: String,
        trailing_quotes: String,
    },
    /// Prose candidate ready for Layer 1 evaluation.
    Evaluate {
        leading_quotes: String,
        core: String,
        trailing_quotes: String,
        /// True if `core` already had a physical Shift/CapsLock slip corrected relative to input.
        shift_slip_fixed: bool,
        /// True if input started with surface TitleCase (`Apple`, `Chagnes`), including sentence-start
        /// capitalization (`"Teh "`). Callers gating proper-noun unmasking must additionally check
        /// `!at_sentence_start` (`explicit_title_case`).
        user_title_case: bool,
    },
}

/// Strips outer single quotes (`'apple'` -> `("'", "apple", "'")`) while preserving valid
/// leading-apostrophe contractions from `leading_apostrophes` and trailing possessives/clitics.
pub fn split_outer_single_quotes_with_rules<'a>(
    raw: &'a str,
    leading_apostrophes: &[String],
) -> (&'a str, &'a str, &'a str) {
    let lower = raw.to_lowercase();
    if leading_apostrophes.iter().any(|s| s == &lower) {
        return ("", raw, "");
    }

    let mut start = 0usize;
    let mut end = raw.len();

    // Strip leading single quotes (`'` or `‘`)
    while start < end {
        let ch = raw[start..].chars().next().unwrap();
        if ch == '\'' || ch == '‘' {
            let rem_lower = raw[start..end].to_lowercase();
            if leading_apostrophes.iter().any(|s| s == &rem_lower) {
                break;
            }
            start += ch.len_utf8();
        } else {
            break;
        }
    }

    // Strip trailing single quotes (`'` or `’`)
    // Note: if there was a leading quote (`'apple'`), strip matching trailing quote cleanly;
    // also strip lone trailing quote (`apple'`) unless part of `'n'`.
    while end > start {
        let ch = raw[start..end].chars().next_back().unwrap();
        if ch == '\'' || ch == '’' {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }

    if start >= end {
        return ("", raw, "");
    }

    (&raw[..start], &raw[start..end], &raw[end..])
}

/// Strips outer single quotes using empty leading-apostrophe rules (or use `split_outer_single_quotes_with_rules`).
pub fn split_outer_single_quotes(raw: &str) -> (&str, &str, &str) {
    split_outer_single_quotes_with_rules(raw, &[])
}

/// Returns true if `core` is a pluralized acronym like `IDs`, `PRs`, `UIs`, `OSes`, `URLs`, `VMs`.
fn is_plural_acronym(chars: &[char]) -> bool {
    let n = chars.len();
    if n < 3 {
        return false;
    }
    // Check `...S` -> `...[A-Z]{2,}s`
    if chars[n - 1] == 's' && chars[..n - 1].iter().all(|c| c.is_uppercase()) {
        return true;
    }
    // Check `...es` -> `...[A-Z]{2,}es` (e.g. `OSes`)
    if n >= 4
        && chars[n - 2] == 'e'
        && chars[n - 1] == 's'
        && chars[..n - 2].iter().all(|c| c.is_uppercase())
    {
        return true;
    }
    false
}

/// 5-step expressive stretch stemmer (`soooo`, `trờiiii`, `yessss`, `noooo`).
/// Collapses a trailing run of `>= 3` identical alphabetic characters down to 1 or 2 characters
/// to check if the stem is a valid word (or non-ASCII Unicode word like Vietnamese `trời`).
pub fn is_expressive_stretch(core: &str, is_valid_word: impl Fn(&str) -> bool) -> bool {
    let chars: Vec<char> = core.chars().collect();
    let n = chars.len();
    if n < 4 {
        return false;
    }
    let last_lower = chars[n - 1].to_lowercase().next().unwrap_or(chars[n - 1]);
    if !last_lower.is_alphabetic() {
        return false;
    }

    let mut run_len = 1usize;
    while run_len < n {
        let prev = chars[n - 1 - run_len];
        let prev_lower = prev.to_lowercase().next().unwrap_or(prev);
        if prev_lower == last_lower {
            run_len += 1;
        } else {
            break;
        }
    }

    if run_len < 3 {
        return false;
    }

    let prefix_len = n - run_len;
    if prefix_len == 0 {
        return false;
    }

    let stem_1: String = chars[..prefix_len + 1]
        .iter()
        .collect::<String>()
        .to_lowercase();
    let stem_2: String = chars[..prefix_len + 2]
        .iter()
        .collect::<String>()
        .to_lowercase();

    // Non-ASCII alphabetic words (e.g. Vietnamese `trờiiii -> trời`) pass immediately!
    if stem_1.chars().any(|c| !c.is_ascii() && c.is_alphabetic()) && prefix_len + 1 >= 2 {
        return true;
    }

    is_valid_word(&stem_1) || is_valid_word(&stem_2)
}

/// Analyzes a token for code/URL bypasses, outer quotes, stretched tails, and physical Shift/CapsLock slips
/// using the active language pack's `CasingRules`.
pub fn analyze_token_with_rules(
    raw: &str,
    boundary_punct: Option<char>,
    at_sentence_start: bool,
    fix_shift_slips: bool,
    casing_rules: &CasingRules,
    is_valid_word: impl Fn(&str) -> bool,
) -> TokenAnalysis {
    if raw.is_empty() {
        return TokenAnalysis::Bypass;
    }

    // Prefix symbol guards (`@mention`, `#channel`, `/boost`, `~/path`, `./script`)
    let first_raw = raw.chars().next().unwrap();
    if matches!(first_raw, '@' | '#' | '/' | '~' | '.' | '\\' | '`') {
        return TokenAnalysis::Bypass;
    }

    let (leading_q, inner, trailing_q) =
        split_outer_single_quotes_with_rules(raw, &casing_rules.leading_apostrophes);
    let inner_lower = inner.to_lowercase();
    if casing_rules
        .leading_apostrophes
        .iter()
        .any(|s| s == &inner_lower)
    {
        return TokenAnalysis::LeadingApostropheValid;
    }

    if CASING_EXCLUSIONS.contains(&inner) || casing_rules.exclusions.iter().any(|e| e == inner) {
        let alpha_count = inner.chars().filter(|c| c.is_alphabetic()).count();
        if alpha_count >= 4
            && !matches!(inner, "mRNA" | "tRNA" | "rRNA" | "dsRNA" | "ssRNA" | "cDNA")
        {
            return TokenAnalysis::MixedCaseWord {
                leading_quotes: leading_q.to_string(),
                core: inner.to_string(),
                trailing_quotes: trailing_q.to_string(),
            };
        }
        return TokenAnalysis::Bypass;
    }

    // Check internal characters: allow alphabetic, `'`, `’`, and provisional `;` (for `don;t`).
    // Any digit, underscore, dot, slash, hyphen, or code operator bypasses cleanly.
    let mut alpha_chars: Vec<char> = Vec::new();
    let mut semicolon_count = 0usize;
    for ch in inner.chars() {
        if ch.is_alphabetic() {
            alpha_chars.push(ch);
        } else if ch == '\'' || ch == '’' {
            continue;
        } else if ch == ';' {
            semicolon_count += 1;
            if semicolon_count > 1 {
                return TokenAnalysis::Bypass;
            }
        } else {
            return TokenAnalysis::Bypass;
        }
    }

    if alpha_chars.is_empty() {
        return TokenAnalysis::Bypass;
    }

    // Pluralized acronyms (`IDs`, `PRs`, `OSes`, `URLs`, `VMs`) -> Bypass
    if is_plural_acronym(&alpha_chars) {
        return TokenAnalysis::Bypass;
    }

    // `ALL_CAPS` (`len >= 2`: `API`, `TODO`, `NVME`, `NEVER`) -> Bypass
    if alpha_chars.len() >= 2 && alpha_chars.iter().all(|c| c.is_uppercase()) {
        return TokenAnalysis::Bypass;
    }

    // Expressive trailing stretch (`soooo`, `trờiiii`) -> Keep verbatim, never learn
    if semicolon_count == 0 && is_expressive_stretch(inner, &is_valid_word) {
        return TokenAnalysis::StretchedWord;
    }

    // Inspect casing pattern across characters of `inner`
    let inner_chars: Vec<char> = inner.chars().collect();
    let alpha_len = alpha_chars.len();

    // Case 1: Pure lowercase (`apple`, `github`, `chagnes`, `don;t`)
    if alpha_chars.iter().all(|c| c.is_lowercase()) {
        return TokenAnalysis::Evaluate {
            leading_quotes: leading_q.to_string(),
            core: inner.to_string(),
            trailing_quotes: trailing_q.to_string(),
            shift_slip_fixed: false,
            user_title_case: false,
        };
    }

    // Case 2: Clean TitleCase (1st char uppercase, all remaining alphabetic chars lowercase: `Apple`, `Chagnes`, `I`)
    if inner_chars[0].is_alphabetic()
        && inner_chars[0].is_uppercase()
        && alpha_chars[1..].iter().all(|c| c.is_lowercase())
    {
        return TokenAnalysis::Evaluate {
            leading_quotes: leading_q.to_string(),
            core: inner.to_string(),
            trailing_quotes: trailing_q.to_string(),
            shift_slip_fixed: false,
            user_title_case: alpha_len >= 2,
        };
    }

    if !fix_shift_slips {
        if semicolon_count == 0 && alpha_len >= 4 {
            return TokenAnalysis::MixedCaseWord {
                leading_quotes: leading_q.to_string(),
                core: inner.to_string(),
                trailing_quotes: trailing_q.to_string(),
            };
        }
        return TokenAnalysis::Bypass;
    }

    // Case 3: Held-Shift (`THat's`, `THis`, `APple`, `CHagnes`):
    // First 2 chars are alphabetic uppercase, remaining `>= 1` alphabetic chars are all lowercase.
    if alpha_len >= 3
        && inner_chars.len() >= 3
        && inner_chars[0].is_alphabetic()
        && inner_chars[0].is_uppercase()
        && inner_chars[1].is_alphabetic()
        && inner_chars[1].is_uppercase()
        && alpha_chars[2..].iter().all(|c| c.is_lowercase())
    {
        let mut normalized = String::with_capacity(inner.len());
        normalized.push(inner_chars[0]);
        for c in inner_chars[1].to_lowercase() {
            normalized.push(c);
        }
        for &ch in &inner_chars[2..] {
            normalized.push(ch);
        }
        return TokenAnalysis::Evaluate {
            leading_quotes: leading_q.to_string(),
            core: normalized,
            trailing_quotes: trailing_q.to_string(),
            shift_slip_fixed: true,
            user_title_case: true,
        };
    }

    // Case 4: Early-Shift before shifted punctuation (`situatioN:`, `hellO!`, `whatS?`):
    // Boundary is shifted punctuation (`: ! ? " ) ...`), final char is uppercase, preceding chars are lowercase (or TitleCase).
    if alpha_len >= 3
        && boundary_punct.is_some_and(is_shifted_punctuation)
        && inner_chars
            .last()
            .is_some_and(|c| c.is_alphabetic() && c.is_uppercase())
    {
        let prefix_alphas = &alpha_chars[..alpha_len - 1];
        let is_lower_body = prefix_alphas.iter().all(|c| c.is_lowercase());
        let is_title_body =
            prefix_alphas[0].is_uppercase() && prefix_alphas[1..].iter().all(|c| c.is_lowercase());
        if is_lower_body || is_title_body {
            let mut normalized = String::with_capacity(inner.len());
            for &ch in &inner_chars[..inner_chars.len() - 1] {
                normalized.push(ch);
            }
            for c in inner_chars[inner_chars.len() - 1].to_lowercase() {
                normalized.push(c);
            }
            return TokenAnalysis::Evaluate {
                leading_quotes: leading_q.to_string(),
                core: normalized,
                trailing_quotes: trailing_q.to_string(),
                shift_slip_fixed: true,
                user_title_case: is_title_body,
            };
        }
    }

    // Case 5: Accidental Caps Lock Inversion (`tHIS -> This`, `hELLO -> Hello`, `iS -> Is`, `cHAGNES -> Changes`):
    // 1st alphabetic char is lowercase, all remaining alphabetic chars (`>= 1`) are uppercase.
    if alpha_len >= 2
        && inner_chars[0].is_alphabetic()
        && inner_chars[0].is_lowercase()
        && alpha_chars[1..].iter().all(|c| c.is_uppercase())
        && !(alpha_len == 2 && TWO_CHAR_CAPSLOCK_EXCLUSIONS.contains(&inner))
    {
        let lower_check = inner.to_lowercase();
        if alpha_len >= 4 || is_valid_word(&lower_check) {
            let mut title = String::with_capacity(inner.len());
            for c in inner_chars[0].to_uppercase() {
                title.push(c);
            }
            for &ch in &inner_chars[1..] {
                for lc in ch.to_lowercase() {
                    title.push(lc);
                }
            }
            return TokenAnalysis::Evaluate {
                leading_quotes: leading_q.to_string(),
                core: title,
                trailing_quotes: trailing_q.to_string(),
                shift_slip_fixed: true,
                user_title_case: true,
            };
        }
    }

    // Case 6: Sentence-Start Late-Shift (`tHis -> This`, `tHe -> The`, `wHat -> What`, `cHagnes -> Changes`):
    // Strictly gated to `at_sentence_start == true` so mid-sentence `mMap`, `iNode`, `vTable`, `oAuth` stay untouched!
    if at_sentence_start
        && alpha_len >= 3
        && inner_chars.len() >= 3
        && inner_chars[0].is_alphabetic()
        && inner_chars[0].is_lowercase()
        && inner_chars[1].is_alphabetic()
        && inner_chars[1].is_uppercase()
        && alpha_chars[2..].iter().all(|c| c.is_lowercase())
    {
        let lower_check = inner.to_lowercase();
        if alpha_len >= 4 || is_valid_word(&lower_check) {
            let mut title = String::with_capacity(inner.len());
            for c in inner_chars[0].to_uppercase() {
                title.push(c);
            }
            for c in inner_chars[1].to_lowercase() {
                title.push(c);
            }
            for &ch in &inner_chars[2..] {
                title.push(ch);
            }
            return TokenAnalysis::Evaluate {
                leading_quotes: leading_q.to_string(),
                core: title,
                trailing_quotes: trailing_q.to_string(),
                shift_slip_fixed: true,
                user_title_case: true,
            };
        }
    }

    // Any other mixed-case token (`useState`, `smartKey`, `OpenClaw`) is kept untouched as a MixedCaseWord
    // if `alpha_len >= 4` so repeated use (`3x`) can graduate it into `personal_dict`.
    if semicolon_count == 0 && alpha_len >= 4 {
        return TokenAnalysis::MixedCaseWord {
            leading_quotes: leading_q.to_string(),
            core: inner.to_string(),
            trailing_quotes: trailing_q.to_string(),
        };
    }
    TokenAnalysis::Bypass
}

/// Analyzes a token using default empty `CasingRules` (or call `analyze_token_with_rules`).
pub fn analyze_token(
    raw: &str,
    boundary_punct: Option<char>,
    at_sentence_start: bool,
    fix_shift_slips: bool,
    is_valid_word: impl Fn(&str) -> bool,
) -> TokenAnalysis {
    analyze_token_with_rules(
        raw,
        boundary_punct,
        at_sentence_start,
        fix_shift_slips,
        &CasingRules::default(),
        is_valid_word,
    )
}

/// Applies user casing (`TitleCase` or `auto_capitalize_sentence`) onto a lowercase replacement,
/// while preserving explicit contraction capitalization (`I'm`, `I've`, `I`).
pub fn project_case(target: &str, capitalize_initial: bool) -> String {
    if !capitalize_initial || target.is_empty() {
        return target.to_string();
    }
    let mut chars = target.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if first.is_uppercase() {
        return target.to_string();
    }
    let mut out = String::with_capacity(target.len() + 2);
    for up in first.to_uppercase() {
        out.push(up);
    }
    out.push_str(chars.as_str());
    out
}

/// Projects user/sentence capitalization onto a canonical shorthand expansion (`Ko -> Không`, `Pls -> Please`,
/// `idk -> I don't know`, `vn -> Việt Nam`) without lowercasing proper nouns inside the expansion.
pub fn project_shorthand_case(
    raw_typed: &str,
    canonical_expansion: &str,
    force_cap_initial: bool,
) -> String {
    let mut typed_chars = raw_typed.chars().filter(|c| c.is_alphabetic());
    let first_alpha = typed_chars.next();
    let cap_first = force_cap_initial || first_alpha.is_some_and(|c| c.is_uppercase());
    if !cap_first {
        return canonical_expansion.to_string();
    }
    let mut exp_chars = canonical_expansion.chars();
    let Some(first) = exp_chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(canonical_expansion.len() + 4);
    for uc in first.to_uppercase() {
        out.push(uc);
    }
    out.extend(exp_chars);
    out
}
