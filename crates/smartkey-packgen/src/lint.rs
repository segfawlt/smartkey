//! Build-time homograph linting for `proper_nouns.tsv`.

use std::collections::BTreeMap;

/// Minimum frequency margin (AOSP `f=` units) by which the capitalized form must beat an
/// attested lowercase form for a proper-noun entry to be accepted. Measured on the English pack:
/// real homographs (`polish` 34, `march` 26, `turkey` 20, `mars` 49) fall below it; legitimate
/// entries whose lowercase form is only noise (`dutch` 64, `august` 74, `england` 100) clear it.
pub const PROPER_NOUN_MIN_CASE_GAP: i32 = 60;

/// Result of [`lint_proper_nouns`]: `errors` must fail the build, `warnings` need human review.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProperNounLint {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Build-time homograph check for `proper_nouns.tsv`. AOSP word lists keep `Polish` and `polish`
/// as separate entries, so an entry whose lowercase form is attested with a frequency close to
/// (or above) the capitalized form is a different word sense (`polish` the verb), and capitalizing
/// it unconditionally is a false positive. The lowercase signal is language-independent: any pack
/// built from a case-sensitive AOSP/HeliBoard list can run the same check.
pub fn lint_proper_nouns(wordlists: &[&str], proper_nouns_tsv: &str) -> ProperNounLint {
    let mut freq: BTreeMap<String, i32> = BTreeMap::new();
    for content in wordlists {
        for line in content.lines() {
            let Some(rest) = line.trim().strip_prefix("word=") else {
                continue;
            };
            let mut raw = "";
            let mut f: i32 = 0;
            let mut skip = false;
            for part in rest.split(',') {
                if raw.is_empty() && !part.contains('=') {
                    raw = part;
                } else if let Some(v) = part.strip_prefix("f=") {
                    f = v.parse().unwrap_or(0);
                } else if part == "not_a_word=true" || part == "possibly_offensive=true" {
                    skip = true;
                }
            }
            if raw.is_empty() || skip || f == 0 {
                continue;
            }
            let e = freq.entry(raw.to_string()).or_insert(0);
            *e = (*e).max(f);
        }
    }

    let mut out = ProperNounLint::default();
    for line in proper_nouns_tsv.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((lower, proper)) = line.split_once('\t') else {
            continue;
        };
        let (lower, proper) = (lower.trim(), proper.trim());
        let Some(&lower_f) = freq.get(lower) else {
            continue;
        };
        let proper_f = freq.get(proper).copied().unwrap_or(0);
        let gap = proper_f - lower_f;
        let msg = format!(
            "{lower:?} -> {proper:?}: lowercase form is also a word (f={lower_f}) vs capitalized f={proper_f} (gap {gap})"
        );
        if gap < PROPER_NOUN_MIN_CASE_GAP {
            out.errors.push(format!(
                "{msg}; likely homograph, remove it (need gap >= {PROPER_NOUN_MIN_CASE_GAP})"
            ));
        } else {
            out.warnings.push(format!("{msg}; review manually"));
        }
    }
    out
}
