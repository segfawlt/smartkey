---
title: Vietnamese Telex qu-/gi- Onset Glides and Mark::Raw Backspace Reconstruction
category: logic-errors
module: crates/smartkey-core/src/vi_telex.rs
tags: [vi-telex, backspace, onset-glide, false-positive, rescue]
problem_type: logic-error
date: 2026-12-06
---

# Vietnamese Telex `qu-`/`gi-` Onset Glides and `Mark::Raw` Backspace Reconstruction

## Problem

Two subtle bugs in `crates/smartkey-core/src/vi_telex.rs` misclassified Vietnamese syllable onset glides and dropped `w + w -> w` raw escapes during interactive backspace reconstruction.

## Symptoms

- `has_coda_or_diphthong` counted `'u'` in `qu-` and `'i'` in `gi-` as vowels (`vowel_count == 2`), letting single-vowel open syllables bypass the tone+mark guard and undo deliberate escapes (`"quass"` → `"quá"`, `"giass"` → `"giá"`).
- `backspace_telex_keys("ddwwa")` skipped `Mark::Raw` nodes (`rule.key == '\0'`) and returned `"ddw"` (displaying `"đư"`) instead of `"ddww"` (`"đw"`).

## What Didn't Work

Changing `Mark::Raw` transformations to carry `rule.key = 'w'` at construction time risks altering `flatten(..., FlattenMode::ENGLISH)` output when raw keys are flattened.

## Solution

1. In `has_coda_or_diphthong`, slice past the onset glide (`&lower_chars[2..]`) when a syllable starts with `qu` + vowel or `gi` + vowel before counting vowels and checking the coda.
2. In `backspace_telex_keys`, keep `rule.key == '\0'` skipped in general, except when `matches!(t.rule.effect_type, EffectType::MarkTransformation(Mark::Raw))` targets a surviving root transformation whose `rule.key` is recovered directly from `eng.composition`.

## Why This Works

- Phonologically, `'u'` in `quá` and `'i'` in `giá` are consonant-onset glides rather than nuclear vowels, so skipping them aligns `has_coda_or_diphthong` with `extract_cvc_appending`.
- Resolving `Mark::Raw`'s root key only inside `backspace_telex_keys` preserves `FlattenMode::ENGLISH` while keeping `"tieee"` (`Mark::None`) returning `"tie"`.

## Prevention

- `test_qu_and_gi_onset_glides_do_not_undo_telex_escapes` and the `"ddwwa"` assertion in `test_interactive_backspace_telex_keys` (`crates/smartkey-core/src/vi_telex.rs`).

## References

0
