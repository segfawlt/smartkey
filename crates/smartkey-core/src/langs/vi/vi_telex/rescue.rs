use super::compose::{
    add_tone_to_char, find_root_target, find_tone_from_char, has_any_vietnamese_rune, is_vowel,
    simulate_lotus_word_with_dict, EffectType, LotusOptions, LotusSimEngine, Mark, Tone,
    ViInputMethod,
};
use super::dict::resolve_default_vi_syllables;

/// Rescued Vietnamese Telex word produced by `rescue_telex_typo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelexRescue {
    /// Final accented Vietnamese word with user casing preserved (e.g. `"tiếng"`, `"Tiếng"`).
    pub replacement: String,
    /// Repaired raw ASCII Telex sequence (e.g. `"tieengs"`).
    pub repaired_keys: String,
    /// Exact number of ASCII characters on screen before the word-break key (`7` for `"tieeengs"`, `8` for `"ttieengs"`).
    pub screen_chars: usize,
}

fn apply_vietnamese_casing(raw_typed: &str, lower_vi: &str) -> String {
    let mut chars = raw_typed.chars();
    let Some(first) = chars.next() else {
        return lower_vi.to_string();
    };
    let rest: Vec<char> = chars.collect();

    // ALL CAPS (e.g. "TTIEENGS" -> "TIẾNG"):
    if first.is_uppercase() && !rest.is_empty() && rest.iter().all(|c| !c.is_lowercase()) {
        return lower_vi.to_uppercase();
    }

    // Title Case or Initial Double-Cap Shift Slip ("Ttieengs" or "TTieengs" -> "Tiếng"):
    if first.is_uppercase() {
        let mut vi_chars = lower_vi.chars();
        let Some(vi_first) = vi_chars.next() else {
            return String::new();
        };
        let mut out = String::with_capacity(lower_vi.len() + 4);
        for uc in vi_first.to_uppercase() {
            out.push(uc);
        }
        out.extend(vi_chars);
        return out;
    }

    lower_vi.to_string()
}

pub(crate) fn has_vietnamese_mark(word: &str) -> bool {
    word.chars().any(|c| {
        let lower = c.to_lowercase().next().unwrap_or(c);
        let toneless = add_tone_to_char(lower, Tone::None);
        matches!(toneless, 'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư')
    })
}

fn has_vietnamese_tone(word: &str) -> bool {
    word.chars().any(|c| {
        let lower = c.to_lowercase().next().unwrap_or(c);
        find_tone_from_char(lower) != Tone::None
    })
}

fn has_coda_or_diphthong(word: &str) -> bool {
    let lower_chars: Vec<char> = word.chars().flat_map(|c| c.to_lowercase()).collect();
    let rhyme = if lower_chars.len() >= 3
        && ((lower_chars[0] == 'q' && lower_chars[1] == 'u' && is_vowel(lower_chars[2]))
            || (lower_chars[0] == 'g' && lower_chars[1] == 'i' && is_vowel(lower_chars[2])))
    {
        &lower_chars[2..]
    } else {
        lower_chars.as_slice()
    };
    let vowel_count = rhyme.iter().filter(|&&c| is_vowel(c)).count();
    let ends_with_consonant = rhyme.last().is_some_and(|&c| !is_vowel(c));
    vowel_count >= 2 || ends_with_consonant
}

fn try_candidate_repair(
    repaired_lower: &str,
    raw_typed: &str,
    screen_chars: usize,
    opts: LotusOptions,
    dict: &[Box<str>],
) -> Option<TelexRescue> {
    if repaired_lower.len() < 2 {
        return None;
    }
    let sim = simulate_lotus_word_with_dict(repaired_lower, opts, dict);
    // Confidence guard:
    // 1. Must be a complete valid word in `vietnamese.cm.dict`.
    // 2. Must carry at least one Vietnamese diacritic or tone mark (`ă, â, đ, ê, ô, ơ, ư` or tones)
    //    so short English words (`inn -> in`, `see -> se`, `too -> to`) are NEVER converted.
    // 3. If it is a single-vowel open syllable (no coda and only 1 vowel) that does not start with `đ`,
    //    require BOTH a vowel mark (`ă, â, ê, ô, ơ, ư`) AND a tone mark so English Floss-rule words
    //    (`off`, `boss`, `loss`, `less`, `mess`, `pass`, `miss`, `kiss`) and Telex 3-key escapes
    //    (`seee -> see`, `tooo -> too`, `treee -> tree`) are never undone.
    if sim.is_valid_vietnamese && sim.is_composed_vietnamese {
        let committed = &sim.committed_at_break;
        let is_triple_d_prefix = raw_typed.len() >= 4
            && raw_typed.as_bytes()[..3].eq_ignore_ascii_case(b"ddd")
            && (committed.starts_with('đ') || committed.starts_with('Đ'));
        if !has_coda_or_diphthong(committed)
            && !is_triple_d_prefix
            && !(has_vietnamese_mark(committed) && has_vietnamese_tone(committed))
        {
            return None;
        }
        let replacement = apply_vietnamese_casing(raw_typed, committed);
        return Some(TelexRescue {
            replacement,
            repaired_keys: repaired_lower.to_string(),
            screen_chars,
        });
    }
    None
}

fn is_double_mark_key(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'o' | b'd')
}

fn is_tone_or_horn_key(b: u8) -> bool {
    matches!(b, b's' | b'f' | b'r' | b'x' | b'j' | b'w')
}

/// Telex tone (`s f r x j z`) + mark (`a e o d w`) keys — the only final key the substitution
/// rescue (strategy 5) may rewrite, and the only characters it may be rewritten to.
const TELEX_FUNCTIONAL_KEYS: &[u8] = b"sfrxjzwaeod";

fn is_telex_functional_key(b: u8) -> bool {
    TELEX_FUNCTIONAL_KEYS.contains(&b)
}

fn is_strict_tone_key(b: u8) -> bool {
    matches!(b, b's' | b'f' | b'r' | b'x' | b'j')
}

/// Strategy 5a: rescues restore-class `ie`/`ye` + coda words whose circumflex key (`e`) was
/// omitted (`tienf -> tieenf -> tiền`, `vietj -> vieetj -> việt`, `nguyenx -> nguyeenx -> nguyễn`).
fn try_ie_ye_circumflex_rescue(
    lower: &str,
    raw_keys: &str,
    screen_chars: usize,
    opts: LotusOptions,
    dict: &[Box<str>],
) -> Option<TelexRescue> {
    let bytes = lower.as_bytes();
    let n = bytes.len();
    if n < 4 || !is_strict_tone_key(bytes[n - 1]) || lower.contains("ee") {
        return None;
    }
    let stem = &lower[..n - 1];
    let tone = bytes[n - 1] as char;

    for (pos, pat) in stem.match_indices("ie").chain(stem.match_indices("ye")) {
        if pat == "ye" && pos > 0 && !matches!(stem.as_bytes()[pos - 1], b'u' | b'q') {
            continue;
        }
        let coda = &stem[pos + 2..];
        if !matches!(coda, "c" | "m" | "n" | "ng" | "p" | "t" | "u") {
            continue;
        }
        let cand = format!("{}e{coda}{tone}", &stem[..pos + 2]);
        if let Some(rescued) = try_candidate_repair(&cand, raw_keys, screen_chars, opts, dict) {
            return Some(rescued);
        }
    }
    None
}

fn collect_single_mark_rescues(
    lower: &str,
    raw_keys: &str,
    screen_chars: usize,
    opts: LotusOptions,
    dict: &[Box<str>],
    out: &mut Vec<TelexRescue>,
) {
    let bytes = lower.as_bytes();
    let n = bytes.len();
    if n < 3 || !is_strict_tone_key(bytes[n - 1]) {
        return;
    }
    let stem = &lower[..n - 1];
    let sb = stem.as_bytes();
    let tone = bytes[n - 1] as char;

    let mut cands = Vec::new();
    if sb[0] == b'd' && sb.get(1) != Some(&b'd') {
        cands.push(format!("d{stem}{tone}"));
    }
    for i in 0..sb.len() {
        if matches!(sb[i], b'a' | b'e' | b'o')
            && (i == 0 || sb[i - 1] != sb[i])
            && sb.get(i + 1) != Some(&sb[i])
        {
            cands.push(format!(
                "{}{}{}{}",
                &stem[..=i],
                sb[i] as char,
                &stem[i + 1..],
                tone
            ));
        }
        if matches!(sb[i], b'a' | b'o' | b'u') && sb.get(i + 1) != Some(&b'w') {
            cands.push(format!("{}w{}{}", &stem[..=i], &stem[i + 1..], tone));
        }
    }

    for cand in cands {
        if let Some(rescued) = try_candidate_repair(&cand, raw_keys, screen_chars, opts, dict) {
            out.push(rescued);
        }
    }
}

/// Strategy 6: rescues restore-class words missing a single Telex mark (`a/e/o/d` double or `w`)
/// only when exactly one distinct dictionary-valid candidate exists (`tuans -> tuấn`, while
/// ambiguous `nuocs -> nuốc|nước` and `nguoif -> nguồi|người` stay untouched in packless mode).
fn try_unique_single_mark_rescue(
    lower: &str,
    raw_keys: &str,
    screen_chars: usize,
    opts: LotusOptions,
    dict: &[Box<str>],
) -> Option<TelexRescue> {
    let mut matches = Vec::new();
    collect_single_mark_rescues(lower, raw_keys, screen_chars, opts, dict, &mut matches);
    let mut found: Option<TelexRescue> = None;
    for rescued in matches {
        match &found {
            Some(prev) if prev.replacement.to_lowercase() != rescued.replacement.to_lowercase() => {
                return None;
            }
            None => found = Some(rescued),
            Some(_) => {}
        }
    }
    found
}

/// Collapses all 3x mark keys (`eee -> ee`, `ddd -> dd`, `ooo -> oo`, `aaa -> aa`) and
/// 2x non-mark keys (`tt -> t`, `ss -> s`, `ww -> w`, `nn -> n`, etc.) in a single pass.
fn collapse_telex_chatter(lower: &str) -> String {
    let bytes = lower.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());

    for &b in bytes {
        let len = out.len();
        if is_double_mark_key(b) {
            // Allow up to 2 consecutive (`aa`, `ee`, `oo`, `dd`), collapse 3+ -> 2:
            if len >= 2 && out[len - 1] == b && out[len - 2] == b {
                continue;
            }
        } else {
            // For all other keys (consonants, tone keys `s,f,r,x,j`, horn `w`, vowels `i,u,y`),
            // collapse 2+ consecutive identical keys -> 1:
            if len >= 1 && out[len - 1] == b {
                continue;
            }
        }
        out.push(b);
    }

    String::from_utf8(out).unwrap_or_default()
}

pub const VI_MIN_RESCUE_SCORE: f32 = 0.05;
pub const VI_RESCUE_MARGIN: f32 = 0.06;

/// Attempts to rescue a broken Vietnamese Telex word (`ttieengs`, `tieeengs`, `tieengss`, `hnuxng`, `dddi`)
/// under default Lotus options.
pub fn rescue_telex_typo(raw_keys: &str) -> Option<TelexRescue> {
    rescue_telex_typo_with_options(raw_keys, LotusOptions::default())
}

/// Attempts to rescue a broken Vietnamese Telex word under explicit `LotusOptions`.
pub fn rescue_telex_typo_with_options(raw_keys: &str, opts: LotusOptions) -> Option<TelexRescue> {
    let dict = resolve_default_vi_syllables();
    rescue_telex_typo_ranked_with_dict(
        raw_keys,
        opts,
        &dict,
        crate::plugins::bundled_vi_lexicon(),
        None,
    )
}

/// Attempts to rescue a broken Vietnamese Telex word under explicit `LotusOptions` and syllable authority.
pub fn rescue_telex_typo_with_dict(
    raw_keys: &str,
    opts: LotusOptions,
    dict: &[Box<str>],
) -> Option<TelexRescue> {
    rescue_telex_typo_ranked_with_dict(
        raw_keys,
        opts,
        dict,
        crate::plugins::bundled_vi_lexicon(),
        None,
    )
}

/// Attempts to rescue a broken Vietnamese Telex word using weighted syllable frequency priors and
/// Vietnamese compound bigrams from `vi_pack` (`TAG_SYLLABLE_FREQS` / `TAG_SYLLABLE_BIGRAMS`),
/// falling back to legacy unambiguous Strategy 6 semantics when `vi_pack` has no syllable frequencies.
pub fn rescue_telex_typo_ranked_with_dict(
    raw_keys: &str,
    opts: LotusOptions,
    dict: &[Box<str>],
    vi_pack: Option<&crate::lexicon::PackLexicon>,
    prev_vi: Option<&str>,
) -> Option<TelexRescue> {
    if opts.input_method == ViInputMethod::Vni {
        return None;
    }
    if raw_keys.len() < 2 || raw_keys.len() > 16 || !raw_keys.is_ascii() {
        return None;
    }
    if !raw_keys.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }

    let orig_sim = simulate_lotus_word_with_dict(raw_keys, opts, dict);
    // If Lotus already composed this into a valid Vietnamese word, no rescue is needed.
    if orig_sim.is_valid_vietnamese {
        return None;
    }

    let screen_chars = orig_sim.screen_chars;
    let lower = raw_keys.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let n = bytes.len();

    let weighted_pack = vi_pack.filter(|p| !p.syllable_freqs().is_empty());
    let mut ranked_cands: std::collections::HashMap<String, (TelexRescue, f32)> =
        std::collections::HashMap::new();
    let mut push_ranked = |rescued: TelexRescue, cost: f32| {
        let key = rescued.replacement.to_lowercase();
        match ranked_cands.get_mut(&key) {
            Some(existing) => {
                if cost < existing.1 {
                    *existing = (rescued, cost);
                }
            }
            None => {
                ranked_cands.insert(key, (rescued, cost));
            }
        }
    };

    // 1. Single-character deletion of a duplicate/triple Telex key:
    for i in 1..n {
        if bytes[i] == bytes[i - 1] {
            if is_double_mark_key(bytes[i]) {
                let has_left = i >= 2 && bytes[i - 2] == bytes[i];
                let has_right = i + 1 < n && bytes[i + 1] == bytes[i];
                if !has_left && !has_right {
                    continue;
                }
            }
            let mut cand = String::with_capacity(n - 1);
            cand.push_str(&lower[..i]);
            cand.push_str(&lower[i + 1..]);
            if let Some(rescued) = try_candidate_repair(&cand, raw_keys, screen_chars, opts, dict) {
                if weighted_pack.is_some() {
                    push_ranked(rescued, 0.10);
                } else {
                    return Some(rescued);
                }
            }
        }
    }

    // 2. Non-adjacent duplicate tone/mark undo key (e.g. `tiesngs -> tiesng -> tiếng`, `tieengse -> tieengs -> tiếng`):
    for i in 1..n {
        let b = bytes[i];
        if b == bytes[i - 1] {
            continue;
        }
        if (is_tone_or_horn_key(b) || is_double_mark_key(b)) && bytes[..i].contains(&b) {
            let mut cand = String::with_capacity(n - 1);
            cand.push_str(&lower[..i]);
            cand.push_str(&lower[i + 1..]);
            if let Some(rescued) = try_candidate_repair(&cand, raw_keys, screen_chars, opts, dict) {
                if weighted_pack.is_some() {
                    push_ranked(rescued, 0.14);
                } else {
                    return Some(rescued);
                }
            }
        }
    }

    // 3. Multi-chatter collapse (`ttieeengs -> tieengs`, `ttieengss -> tieengs`):
    let collapsed = collapse_telex_chatter(&lower);
    if collapsed != lower {
        if let Some(rescued) = try_candidate_repair(&collapsed, raw_keys, screen_chars, opts, dict) {
            if weighted_pack.is_some() {
                push_ranked(rescued, 0.16);
            } else {
                return Some(rescued);
            }
        }
    }

    // 4. Adjacent transposition & 4b. Split coda transposition:
    if n >= 4 {
        for i in 0..(n - 1) {
            if bytes[i] == bytes[i + 1] {
                continue;
            }
            let mut swapped = bytes.to_vec();
            swapped.swap(i, i + 1);
            if let Ok(cand) = std::str::from_utf8(&swapped) {
                if let Some(rescued) =
                    try_candidate_repair(cand, raw_keys, screen_chars, opts, dict)
                {
                    if weighted_pack.is_some() {
                        push_ranked(rescued, 0.12);
                    } else {
                        return Some(rescued);
                    }
                }
            }
        }

        for i in 1..(n - 2) {
            let is_reversed_coda = matches!(
                (bytes[i], bytes[i + 2]),
                (b'g', b'n') | (b'h', b'n') | (b'h', b'c')
            );
            let mid = bytes[i + 1];
            let is_telex_mid = is_tone_or_horn_key(mid)
                || (is_double_mark_key(mid) && bytes[..i + 1].contains(&mid));
            if !is_reversed_coda || !is_telex_mid {
                continue;
            }
            let mut swapped = bytes.to_vec();
            swapped.swap(i, i + 2);
            if let Ok(cand) = std::str::from_utf8(&swapped) {
                if let Some(rescued) =
                    try_candidate_repair(cand, raw_keys, screen_chars, opts, dict)
                {
                    if weighted_pack.is_some() {
                        push_ranked(rescued, 0.12);
                    } else {
                        return Some(rescued);
                    }
                }
            }
        }
    }

    let has_midword_vi_rune =
        orig_sim.needs_uinput_restore_on_break || orig_sim.is_composed_vietnamese;

    // 5a. Omitted circumflex on restore-class (or `ddFreeStyle`) `ie`/`ye` + coda words:
    let mut s5a_matched = false;
    if has_midword_vi_rune {
        if let Some(rescued) =
            try_ie_ye_circumflex_rescue(&lower, raw_keys, screen_chars, opts, dict)
        {
            s5a_matched = true;
            if weighted_pack.is_some() {
                push_ranked(rescued, 0.10);
            } else {
                return Some(rescued);
            }
        }
    }

    // 5. Final tone/mark key substitution (skipped when 5a already matched `ie`/`ye` + coda
    //    so e.g. `tienf` never competes with untoned `tiene -> tiên`):
    if orig_sim.needs_uinput_restore_on_break && !s5a_matched {
        if let Some(&last) = bytes.last() {
            if is_telex_functional_key(last) {
                for &sub in TELEX_FUNCTIONAL_KEYS {
                    if sub == last {
                        continue;
                    }
                    let mut cand = bytes.to_vec();
                    cand[n - 1] = sub;
                    if let Ok(cand_str) = std::str::from_utf8(&cand) {
                        if let Some(rescued) =
                            try_candidate_repair(cand_str, raw_keys, screen_chars, opts, dict)
                        {
                            if weighted_pack.is_some() {
                                push_ranked(rescued, 0.19);
                            } else {
                                return Some(rescued);
                            }
                        }
                    }
                }
            }
        }
    }

    // 6. Missing single mark insertion on restore-class (or `ddFreeStyle`) words ending in a tone key:
    if has_midword_vi_rune {
        if weighted_pack.is_some() {
            let mut s6_matches = Vec::new();
            collect_single_mark_rescues(&lower, raw_keys, screen_chars, opts, dict, &mut s6_matches);
            for rescued in s6_matches {
                push_ranked(rescued, 0.18);
            }
        } else if let Some(rescued) =
            try_unique_single_mark_rescue(&lower, raw_keys, screen_chars, opts, dict)
        {
            return Some(rescued);
        }
    }

    // 7. Dropped `n` before trailing `g`:
    if n >= 3 && bytes[n - 1] == b'g' && bytes[n - 2] != b'n' {
        let prefix = &lower[..n - 1];
        let prefix_sim = simulate_lotus_word_with_dict(prefix, opts, dict);
        if prefix_sim.is_composed_vietnamese || prefix_sim.needs_uinput_restore_on_break {
            let cand = format!("{prefix}ng");
            if let Some(rescued) = try_candidate_repair(&cand, raw_keys, screen_chars, opts, dict) {
                if weighted_pack.is_some() {
                    push_ranked(rescued, 0.16);
                } else {
                    return Some(rescued);
                }
            }
        }
    }

    let pack = weighted_pack?;
    if ranked_cands.is_empty() {
        return None;
    }

    let prev_lower = prev_vi
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty());
    let mut scored: Vec<(f32, TelexRescue)> = ranked_cands
        .into_iter()
        .map(|(cand_lower, (rescue, cost))| {
            let freq = pack.vi_syllable_freq(&cand_lower) as f32 / 255.0;
            let bg = prev_lower
                .as_deref()
                .map(|p| pack.vi_bigram_score(p, &cand_lower))
                .unwrap_or(0.0);
            let score = 0.55 * freq + 0.45 * bg - cost;
            (score, rescue)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));

    let best_score = scored.first()?.0;
    if best_score < VI_MIN_RESCUE_SCORE {
        return None;
    }
    if let Some((second_score, _)) = scored.get(1) {
        if (best_score - *second_score) < VI_RESCUE_MARGIN {
            return None;
        }
    }
    Some(scored.into_iter().next()?.1)
}

/// Removes one visible character from `raw_keys` using interactive Vietnamese Telex composition
/// semantics, preserving mark/tone keys on remaining vowels when deleting a trailing consonant
/// (`vieetj` -> `vieej` (`việ`)).
pub fn backspace_telex_keys(raw_keys: &str, opts: LotusOptions, dict: &[Box<str>]) -> String {
    if raw_keys.is_empty() {
        return String::new();
    }
    let mut eng = LotusSimEngine::with_options(opts, dict);
    for ch in raw_keys.chars() {
        let english_mode = eng.should_fallback_to_english(false);
        eng.process_key(ch, english_mode);
    }
    let before_preedit = eng.preedit_string();
    if before_preedit.is_empty() {
        return String::new();
    }

    let mut target_preedit = before_preedit.clone();
    target_preedit.pop();
    if target_preedit.is_empty() {
        return String::new();
    }

    if !has_any_vietnamese_rune(&before_preedit) {
        let mut raw_popped = raw_keys.to_string();
        raw_popped.pop();
        if !raw_popped.is_empty()
            && simulate_lotus_word_with_dict(&raw_popped, opts, dict).preedit_before_break
                == target_preedit
        {
            return raw_popped;
        }
        if simulate_lotus_word_with_dict(&target_preedit, opts, dict).preedit_before_break
            == target_preedit
        {
            return target_preedit;
        }
        return raw_popped;
    }

    let Some(last_app_id) = eng
        .composition
        .iter()
        .rev()
        .find(|t| t.rule.effect_type == EffectType::Appending && t.target.is_none() && t.rule.key != '\0')
        .map(|t| t.id)
    else {
        let mut raw_popped = raw_keys.to_string();
        raw_popped.pop();
        return raw_popped;
    };

    let mut out = String::with_capacity(raw_keys.len());
    for t in &eng.composition {
        if t.id == last_app_id {
            continue;
        }
        if let Some(tid) = t.target {
            if find_root_target(&eng.composition, tid) == last_app_id {
                continue;
            }
        }
        if t.rule.key == '\0' {
            if matches!(t.rule.effect_type, EffectType::MarkTransformation(Mark::Raw)) {
                if let Some(tid) = t.target {
                    let root_id = find_root_target(&eng.composition, tid);
                    if let Some(root) = eng.composition.iter().find(|r| r.id == root_id) {
                        if root.rule.key != '\0' {
                            out.push(if t.is_upper_case {
                                root.rule.key.to_ascii_uppercase()
                            } else {
                                root.rule.key
                            });
                        }
                    }
                }
            }
            continue;
        }
        if t.is_upper_case {
            out.push(t.rule.key.to_ascii_uppercase());
        } else {
            out.push(t.rule.key);
        }
    }
    out
}

/// Convenience wrapper for `backspace_telex_keys` using default Lotus options and dictionary.
pub fn backspace_telex_word(raw_keys: &str) -> String {
    let dict = resolve_default_vi_syllables();
    backspace_telex_keys(raw_keys, LotusOptions::default(), &dict)
}

