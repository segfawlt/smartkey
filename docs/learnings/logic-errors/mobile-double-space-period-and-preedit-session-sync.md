---
title: Mobile Double-Space Period and Inline Preedit Session Sync Invariants
category: logic-errors
module: crates/smartkey-core/src/session.rs
tags: [android, session, preedit, double-space, auto-capitalize, state-machine]
problem_type: logic-error
date: 2026-11-27
---

# Mobile Double-Space Period and Inline Preedit Session Sync Invariants

## Problem

Mobile `fcitx5-android` needs double-space period, sentence auto-capitalization, and atomic inline preedit holding without breaking Linux/Android `rules.toml` synchronization or swallowing Android IME submit actions.

## Symptoms

- Writing Android toggles (`auto_capitalize_sentence`, `double_space_period`) into `rules.toml` would overwrite desktop defaults when users sync one `rules.toml` between Linux and Android.
- In `Mode::JustAutocorrected`, an autocorrected word already ends with `' '` (`trailing_boundaries == " "`), so a second space fails the `!trailing_boundaries.ends_with(' ')` guard and falls through to `Idle` without inserting `. `.
- Consuming `Enter` or `Tab` inside an active composing preedit would block Android `IME_ACTION_SEND` and `IME_ACTION_SEARCH` editor actions.

## What Didn't Work

- Reading `engine.store.scorer_config()` directly in boundary evaluation prevents a per-session mobile override from enabling sentence auto-capitalization without mutating `RuleStore`.
- Handling double-space period only in `Mode::AfterWord` misses every word that was just autocorrected (`"teh  "` -> `"The. "`).

## Solution

1. **Keep mobile toggles on `SmartKeySession`:** `set_mobile_options(auto_cap_sentence, double_space_period)` stores runtime-only options on `SmartKeySession` and applies `effective_scorer_config()` during boundary evaluation and `suggest_composing_candidates`.
2. **Intercept double-space in both post-word modes:** `handle_char` consumes `last_space_ms` at entry and checks `<= 500 ms` in both `Mode::AfterWord` (`trailing_spaces == 1`) and `Mode::JustAutocorrected` (`trailing_boundaries == " "`) before `ends_with(' ')` skips it, then leaves `last_space_ms = None` so a third space never adds another period.
3. **Hold `.`/`:`/`;` in preedit and pass `Enter`/`Tab` through:** `SmartKeyAndroidEngine::keyEvent` keeps characters inside `activePreedit` while `SmartKeySession` is in `Composing`, `PendingDot`, or `PendingSemi`, commits `activePreedit` before returning unaccepted on `Enter`/`Tab`, and calls `deleteSurroundingText(-n, n)` with a negative offset when deleting before the cursor.

## Why This Works

Separating runtime session options from `RuleStore` keeps `rules.toml` portable across desktop and mobile. Checking both post-word states and keeping pending punctuation in Android client preedit lets boundary replacement commit in one `InputConnection.commitText` call while preserving `e.g  ` abbreviation guards and `teh.com` URL protection.

## Prevention

- Never read `engine.store.scorer_config()` directly inside `SmartKeySession` evaluation paths; always route through `effective_scorer_config()`.
- Keep unit tests covering `"hello  world "`, `"hello   "`, `"teh  next "`, `"e.g  foo "`, and `"teh.com "` vs `"chagnes. "` in [session.rs](../../../crates/smartkey-core/src/session.rs).

## References

0
