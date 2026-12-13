---
title: Vietnamese ImeBridge Weighted Rescue and Telex OOV Isolation
category: logic-errors
module: crates/smartkey-core/src/vi_telex.rs
tags: [vi-telex, ime-bridge, pack-builder, learner, store, personal-dict, rescue]
problem_type: logic-error
date: 2026-12-13
---

# Vietnamese ImeBridge Weighted Rescue and Telex OOV Isolation

## Problem

Four defects in Vietnamese Telex rescue and cross-language OOV learning produced wrong syllable fixes and corrupted personal dictionary state:

1. `rescue_telex_typo_with_dict` returned the first matching strategy early, firing Strategy 5 (`f -> w`) or Strategy 4 swaps ahead of higher-frequency targets and aborting on 2-way mark ties (`nuocs`).
2. Strategy 1 deleted double-mark keys (`dd -> d`) on `ddwojt` (`dượt`) before Strategy 4 (`w <-> o` -> `ddowjt` = `đợt`) could match.
3. `record_manual_edit_inner` awarded `+2` `untouched_unknowns` credit (`ddwwqa -> ddwwa`) without checking Telex composition or rescue, and global English `personal_dict` overrode Lotus composition in `vi` mode (`session.rs:790`).
4. `RuleStore::log_unfixed_unknown` wrote unprefixed `word_l` keys directly into `state.untouched_unknowns`, mixing with `"{lang}:{lower}"` keys.

## Symptoms

- `smartkey explain --lang vi nguoif` returned `ngươi` instead of `người`.
- `cuaj` returned `cạu` instead of `của`, `ddwojt` failed to rescue `đợt`, and `nuocs` stayed untouched.
- Typing `ddwwa` in `vi` mode autocorrected back to literal `"ddwwa"` (`score = 9.5`) via English `personal_dict`.
- Live `learner_state.json` accumulated 320 orphaned unprefixed entries inside `untouched_unknowns`.

## What Didn't Work

- **Populating `WORDS_FST` inside `vi_lexicon.skdict`:** `vi_lexicon.skdict` uses `PackTier::ImeBridge`, which intentionally keeps `WORDS_FST` empty so Latin Damerau-Levenshtein matching never runs over Vietnamese syllables and system `vietnamese.cm.dict` stays authoritative.
- **Guarding Telex OOVs only in `record_untouched_unknown_token`:** The manual-edit `+2` shortcut in `learner.rs` bypassed `session.rs`'s `simulate_vi_lotus` check completely.

## Solution

1. **Add `ImeBridge`-safe frequency and compound TLV sections:** Keep `WORDS_FST` empty in `vi_lexicon.skdict` and add `TAG_SYLLABLE_FREQS = 0x000C` (`u8` priors aligned 1:1 with `TAG_SYLLABLE_DICT`) plus `TAG_SYLLABLE_BIGRAMS = 0x000D` (sorted 5-byte `(u16, u16) -> u8` compound scores), normalizing open `oa`/`oe`/`uy` syllables across modern and traditional tone styles via `resolve_canonical_vi_index`.
2. **Collect and rank all Telex rescue strategies (1..7):** Refactor `rescue_telex_typo_ranked_with_dict` to score every strategy's candidates via `0.55 * freq_norm + 0.45 * prev_bigram - strategy_cost` with a confidence margin (`nguoif -> người`, `cuaj -> của`, `nuocs -> nước`), falling back to unweighted Strategy 6 when `TAG_SYLLABLE_FREQS` is absent.
3. **Guard Strategy 1 against double-mark pair deletion:** Skip `2x -> 1x` deletion of `a, e, o, d` unless run length is `>= 3`, preserving `ddwojt -> ddowjt -> đợt`.
4. **Isolate OOV promotion and `vi` raw restoration:** Block English OOV staging and manual `+2` graduation whenever `simulate_vi_lotus` composes runes, needs uinput restore, or `rescue_vi_telex` succeeds; restrict `vi` raw-ASCII restoration in `session.rs` to `is_lexicon_english_raw || is_lang_only_personal_word("vi", &lower)`; and split `unfixed_unknown_counts` out of `untouched_unknowns` with load-time migration.

## Why This Works

Dedicated `TAG_SYLLABLE_FREQS` and `TAG_SYLLABLE_BIGRAMS` sections supply commonness and 2-syllable compound context (`người`, `nước`, `của`) without violating `PackTier::ImeBridge`'s empty-`WORDS_FST` contract. Enforcing Telex checks on both untouched commits and manual edits prevents Vietnamese keystrokes from polluting global English rules.

- Related: [Vietnamese Telex Rescue Strategy Ordering and Simulation Gates](./vi-telex-rescue-strategy-ordering-and-gates.md).

## Prevention

- Keep `vi_lotus_eval.rs`, `unfixed_unknown_counts_split_and_legacy_migration`, and `smartkey-dev replay-eval` (`nguoif -> người`, `ddwojt -> đợt`, `nuocs -> nước`, `cuaj -> của`, `ddwwa` isolation) in `cargo test` and CI checks.
- Never write unprefixed keys into `untouched_unknowns` or populate `WORDS_FST` in `PackTier::ImeBridge` packs.

## References

0
