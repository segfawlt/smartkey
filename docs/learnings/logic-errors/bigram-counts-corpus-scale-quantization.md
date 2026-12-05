---
title: "Scale-Invariant `bigram_counts` Quantization Across Corpora (`SymSpell` vs. Norvig)"
category: logic-errors
module: crates/smartkey-core/src/pack_builder.rs
tags: [pack-builder, bigram, symspell, license, scoring, learning]
problem_type: logic-error
date: 2026-12-03
---

# Scale-Invariant `bigram_counts` Quantization Across Corpora (`SymSpell` vs. Norvig)

## Problem

Replacing Peter Norvig's unverified-license `count_2w.txt` (`ln = 11.5..21.5`) with MIT-licensed `wolfgarbe/SymSpell` `frequency_bigramdictionary_en_243_342.txt` (`min = 6,400,000`, `max = 177,045,273,024`, `ln = 15.67..25.90`) caused two regressions in `crates/smartkey-core/tests/learning_eval.rs`, while dropping `bigram_counts` altogether broke 4 `corpus_eval` / `learning_eval` tests (`is disablef -> disabled`, `addi n -> add in`).

## Symptoms

- `english_mode_skips_untouched_raw_telex_words_but_keeps_3char_brands` failed because `and due` (`42,835,264` in SymSpell) quantized to ~`204`, overpowering OOV graduation for `"and dux"`.
- `golden_learning_traces_pass` (`row1_undo_and_edit_blocks_wrong_suggestion_immediately`) failed on `"form fomr "` because `form from` (`29,470,080` in SymSpell) quantized to ~`197`, ranking `"from"` above `"form"`, hitting the `("fomr", "from")` blocklist, and leaving `"fomr"` unchanged.

## What Didn't Work

- Dropping `[sources.bigram_counts]` and adding only `of the` / `in the` / `and the` to `dicts/en/rules.toml`: passed `smartkey-dev eval` (`95/95`), but broke `"is disablef"` (`corpus_eval`) and `"addi n "` (`learning_eval`).
- Hardcoding `(ln_val - 10.5) / 10.0` in `pack_builder.rs`: assumes Norvig-scale raw counts (~`20.5` max log) and shifts SymSpell's `~67x` larger counts upward by `+74` quantized points.

## Solution

1. **Support both tab- and space-delimited bigram files ([pack_builder.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/pack_builder.rs#L1242-L1251)):** Parse `line.split_whitespace()` for 3 tokens (`w1 w2 count`) instead of requiring `\t`.
2. **Anchor log quantization to the corpus ceiling ([pack_builder.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/pack_builder.rs#L1260-L1275)):** Compute `ln_max` from `ranked_bg[0].1` and set `ln_base = (ln_max - 10.0).max(10.5)` so any corpus maps its top 10 log-units onto `80..=255` (`and due` -> `109`, `form from` -> `103`) while keeping synthetic unit tests (`ln_max < 20.5`) unchanged.
3. **Use pinned MIT SymSpell bigrams ([dicts/en/pack.toml](file:///home/domixi/Projects/smartkey/dicts/en/pack.toml#L59-L66)):** Pin commit `91fe939e9c1259813ee817e95239629c5badf8ec` with `license = "MIT"`.

## Why This Works

Quantizing relative to `ln_max - 10.0` makes bigram weights invariant to arbitrary corpus scaling multipliers while preserving the relative ordering of frequent vs. rare 2-word pairs.

## Prevention

- Never hardcode corpus-specific log offsets when quantizing external frequency tables; anchor to the observed `ln_max` (with a floor for tiny test fixtures) and verify against both `smartkey-dev eval` and `cargo test --workspace` (`171/171` passed).

## References

0
