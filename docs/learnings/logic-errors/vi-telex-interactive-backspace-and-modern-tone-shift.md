---
title: Interactive Telex BackSpace Node Filtering and Modern-Style Tone Shift
category: logic-errors
module: crates/smartkey-core/src/vi_telex.rs
tags: [vi-telex, backspace, android, modern-style, composition, state-machine]
problem_type: logic-error
date: 2026-11-30
---

# Interactive Telex BackSpace Node Filtering and Modern-Style Tone Shift

## Problem

On desktop Linux, `fcitx5-lotus` owns mid-word BackSpace editing, so `SmartKeySession` only tracks raw keystrokes and pops ASCII bytes until `preedit_before_break.chars().count()` shrinks. When driving interactive composition directly from `SmartKeySession` (as `Vietnamese (SmartKey)` on Android does), popping trailing raw keys destroys post-vowel tone/mark keys typed after a final consonant (`vieetj` -> `vieet` -> `viee`), dropping the tone.

## Symptoms

- Typing `"vieetj"` (`"việt"`) and pressing BackSpace once pops `'j'` and `'t'`, leaving `"viê"` without the dot tone; typing `'c'` yields `"viêc"` instead of `"việc"`.
- Typing `"offf"` (`"off"` on screen after 2nd `f` tone undo) or `"ddd"` (`"dd"` on screen after 3rd `d` undo) breaks if treated purely via rune AST removal.

## What Didn't Work

- Popping raw ASCII characters until `screen_chars` decreases cannot preserve tone or mark modifiers anchored to earlier vowels because Telex places tone keys (`s/f/r/x/j/z`) at the end of the word.
- Filtering `LotusSimEngine::composition` unconditionally breaks non-runic ASCII states where a mark/tone key was escaped (`ddd` -> `"dd"`, `tieee` -> `"tiee"`, `offf` -> `"off"`).

## Solution

Split interactive Telex BackSpace (`backspace_telex_keys` in [vi_telex.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/vi_telex.rs#L2033-L2104)) by whether the current screen preedit contains any Vietnamese rune:

1. **Pure-ASCII screen states (`!has_any_vietnamese_rune(&before_preedit)`):** Remove the last char from `before_preedit` to get `target_preedit`. Return `raw_popped` if re-simulating it matches `target_preedit`; else return `target_preedit` directly if simulating `target_preedit` reproduces itself (handling `"ddd"` -> `"d"` and `"tieee"` -> `"tie"`); else fall back to `raw_popped`.
2. **Vietnamese-rune screen states:** Replay `raw_keys` into `LotusSimEngine`, find the last `EffectType::Appending` node (`last_app_id`, `rule.key != '\0'`), drop `last_app_id` and every transformation whose `find_root_target` equals `last_app_id`, and emit the remaining nodes' `rule.key` values (preserving uppercase).

Note the `modern_style = true` asymmetry verified by unit tests: removing the coda from `"tieengs"` (`"tiếng"`) yields `"tiees"`, where `find_tone_target_id` places the acute tone on `'i'` (`"tíê"`) until another coda restores it to `'ê'`; a second BackSpace deletes `'ê'` and leaves `"tis"` (`"tí"`), whereas classic `modern_style = false` kept the tone on `'ê'` and leaves `"ti"`.

## Why This Works

Filtering the Bamboo/Lotus `Transformation` graph removes all marks and tones anchored to the deleted visible letter while keeping every modifier anchored to earlier surviving vowels, and automatically shifts tones back onto `'ê'`/`'ơ'` when the user types the replacement coda (`"vieej"` + `'c'` -> `"việc"`).

## Prevention

- Keep `test_interactive_backspace_telex_keys` in [vi_telex.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/vi_telex.rs#L2369-L2430) testing both `modern_style = true` and `modern_style = false`, plus `dd`/`ddd`, `tieee`, `issue`, `offf`, and `Vieetj`.

## References

0
