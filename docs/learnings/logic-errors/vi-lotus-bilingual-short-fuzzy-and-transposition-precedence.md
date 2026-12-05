---
title: "vi-lotus Short Fuzzy Suppression and English Transposition Precedence"
category: logic-errors
module: crates/smartkey-core/src/session.rs
tags: [vi-lotus, scorer, fuzzy-lexicon, vi-telex, false-positive, english]
problem_type: logic-error
date: 2026-11-26
---

# `vi-lotus` Short Fuzzy Suppression and English Transposition Precedence

## Problem

In `vi` mode (`evaluate_vi_lotus_token` in [session.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/session.rs)), two bilingual scoring collisions corrupted valid typing:

1. **Short `<= 3`-char `FuzzyLexicon` hijacks (Step 5):** Tokens not shielded in `vietnamese.cm.dict` or `dicts/vi/slang.txt` fell through to `EnglishScorer`, where statistical 1-edit `FuzzyLexicon` guesses rewrote Vietnamese acronyms, shorthands, and transpositions into unrelated English words (`cno -> con`, `ceo -> eco`, `prm -> rpm`).
2. **Pure-ASCII English `-s` transpositions hijacked by `VietnameseTelexRescue` (Step 4):** Because Step 4 runs `rescue_vi_telex` ahead of `EnglishScorer`, pure-ASCII English transpositions containing zero mid-word Vietnamese runes (`dcos`, `lsit`, `msut`, `csat`, `tset`, `psat`) matched markless acute-tone Vietnamese syllables (`dóc`, `lít`, `mút`, `cát`, `tét`, `pát`) before `EnglishScorer` could fix them (`docs`, `list`, `must`, `cast`, `test`, `past`).

## Symptoms

- `smartkey explain --lang vi` (before fix) produced:
  - `cno -> "con"` (`fuzzy_lexicon`, `score=0.25`), `ceo -> "eco"` (`0.22`), `prm -> "rpm"` (`0.58`).
  - `dcos -> "dóc"`, `csat -> "cát"`, `tset -> "tét"` (`vietnamese_telex_rescue`, `score=9.20`), even though `dcos -> docs` (`0.62`), `csat -> cast` (`0.47`), and `tset -> test` (`0.44`) are clear English transpositions.

## What Didn't Work

- **Using an English score threshold of `>= 0.50`:** Runtime checks (`smartkey explain --lang en`) showed `csat -> cast` (`0.47`), `psat -> past` (`0.49`), `rset -> rest` (`0.49`), `tset -> test` (`0.44`), `fsat -> fast` (`0.43`), and `dsut -> dust` (`0.35`) all score below `0.50` and would still be hijacked into markless Vietnamese syllables. Meanwhile, genuine markless Vietnamese rescues score at or below `0.21` against the English lexicon (`mcos -> móc` has English `#1 macos = 0.21`, `tcos -> tóc = 0.05`, `scos -> sóc = 0.01`, `nhaff -> nhà = -0.30`).
- **Suppressing all English fallbacks `<= 3` chars:** Dropping Step 5 entirely for short tokens would break curated `KnownTypoDict` fixes (`teh -> the`) and contractions (`dont -> don't`).

## Solution

1. **Add missing Vietnamese chat tokens (`cno`, `elo`) to [slang.txt](file:///home/domixi/Projects/smartkey/dicts/vi/slang.txt)** and rebuild `crates/smartkey-core/assets/vi_lexicon.skdict` offline via `smartkey-dev build-pack vi` (`slang=260, syllables=7886`).
2. **Suppress `<= 3`-char `MatchKind::FuzzyLexicon` guesses in Step 5 of `evaluate_vi_lotus_token`:** Keep `KnownTypoDict`, contractions, shorthands, shift-slips, and `PersonalDict` active while returning `EvalOutcome::Unchanged { reason: MatchKind::Bypass, do_not_learn: false }` when `token.chars().count() <= 3 && kind == MatchKind::FuzzyLexicon`.
3. **Defer markless, zero-midword-rune Step 4 rescues to strong English matches (`score >= 0.34`):** Export `pub(crate) fn has_vietnamese_mark` in [vi_telex.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/vi_telex.rs#L1644). When `!has_midword_vi_rune && !has_vietnamese_mark(&rescue.replacement)`, evaluate `EnglishScorer` first and return the English autocorrection whenever `score >= 0.34` (excluding `<= 3`-char `FuzzyLexicon`).

## Why This Works

- Genuine Vietnamese words missing a circumflex/horn/breve mark (`anfy -> này`, `hoagnf -> hoàng`, `ddeenes -> đến`) either composed mid-word Lotus runes or contain a Vietnamese vowel/consonant mark (`has_vietnamese_mark`), so they always stay in Step 4.
- Markless Vietnamese tone swaps without mid-word runes (`scos -> sóc`, `mcos -> móc`) have weak or negative English scores (`<= 0.21`), while common English transpositions (`dcos`, `csat`, `tset`, `psat`, `lsit`, `msut`) score `>= 0.35`, creating a clean gap around `0.34`.

## Prevention

- Keep `test_vi_lotus_shields_short_fuzzy_english_and_ascii_english_transpositions` in [vi_lotus_eval.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/tests/vi_lotus_eval.rs#L896-L931) covering `cno/cso/nso/ceo/prm/elo/teh/dont`, `vi` slang `do_not_learn`, English swaps (`dcos`, `lsit`, `msut`, `csat`, `tset`, `psat`), and markless Vietnamese rescues (`scos`, `mcos`, `anfy`, `hoagnf`, `ddeenes`).
- Related: [Vietnamese Telex Rescue Strategy Ordering and Simulation Gates](./vi-telex-rescue-strategy-ordering-and-gates.md) and [3-Tier `vi-lotus` Telex Passthrough Collision Prevention and Learner Guards](./vi-lotus-telex-passthrough-collision-tiers.md).

## References

0
