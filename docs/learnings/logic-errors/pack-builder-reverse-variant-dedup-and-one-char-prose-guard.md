---
title: Pack Builder Reverse Variant Deduplication and One-Char Prose Guard
category: logic-errors
module: crates/smartkey-core/src/pack_builder.rs
tags: [pack-builder, scorer, keyboard, dialect, es, fr, accented]
problem_type: logic-error
date: 2026-12-06
---

# Pack Builder Reverse Variant Deduplication and One-Char Prose Guard

## Problem

Three Layer 1 assumptions corrupted British, Spanish, and French typing: reverse `variant_map_json` deduplication sorted alphabetically instead of by variant frequency, `scorer.rs` hardcoded English `"a"`/`"i"` for 1-char prose words, and `weighted_keyboard_cost` bailed out to unweighted edit distance on non-ASCII inputs.

## Symptoms

- In `en_GB`, `"edema"` rewrote to archaic `"edoema"` instead of `"oedema"`, `"yogurt"` rewrote to `"yoghourt"` instead of `"yoghurt"`, and `"tranquilly"` rewrote to noun `"tranquility"`.
- In Spanish/French, valid 1-letter words (`"y"`, `"o"`, `"e"`, `"u"`) evaluated as invalid in `evaluate_space_shift`, rewriting `"y ahora"` into `"ya hora"` and `"di o"` into `"dio"`.
- 3-char accented words (`"mas" -> "más"`, `"ete" -> "été"`) received integer costs `1.0` or `2.0`, failing the `cost <= 0.65` gate in `scorer.rs`.

## What Didn't Work

1. Capturing `words.get(&from_w)` *after* normalizing both variants with `shared_f` erased the original frequency difference between `"oedema"` (`62`) and `"edoema"` (`0`).
2. Calling `lexicon.contains_valid(w)` for 1-char words in English is unsafe because AOSP `en_US` includes single letters (`"n"`, `"e"`), which breaks `"addi n" -> "add in"` and `"th e" -> "the"`.

## Solution

1. Capture both `orig_from_f` (target slot) and `orig_from_any_f` (max across slots) **before** mutating `words`, skip `"tranquilly" -> "tranquility"`, sort reverse pairs by `(to_word, Reverse(orig_from_f), Reverse(orig_from_any_f), from_word)`, and merge into `rewrites_by_target`.
2. Gate 1-char validity in `collect_space_splits` and `evaluate_space_shift` on `lang_rules.function_words` plus `capitalize_standalone_i` (adding `"e"` and `"u"` to `dicts/es/rules.toml`).
3. Add a character-level weighted DP in `crates/smartkey-core/src/keyboard.rs` (`weighted_keyboard_cost_unicode`) using `0.28` for same-base diacritic mismatches and folding base letters for QWERTY adjacency, bounce, and transposition discounts.

## Why This Works

- Pre-normalization frequencies rank common British spellings ahead of archaic forms while still using cross-slot frequency when `en_GB` lacks `"yoghurt"` and `"yoghourt"`.
- Language `function_words` shield valid 1-letter Spanish/French words without weakening English space-shift triggers, and `0.28` per diacritic keeps up to two missing accents (`0.56`) under the `0.65` 3-char cutoff.

## Prevention

- `variant_map_reverse_dedup_prefers_higher_freq_and_skips_tranquilly` in `pack_builder.rs`, `space_shift_shields_spanish_one_char_function_words` and `space_shift_preserves_english_addi_n_and_th_e` in `scorer.rs`, and `unicode_weighted_keyboard_cost_supports_accented_fixes_and_transpositions` in `keyboard.rs`.

## References

0
