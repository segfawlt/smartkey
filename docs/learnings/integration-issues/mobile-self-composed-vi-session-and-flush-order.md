---
title: Self-Composed Vietnamese Session Commit Paths and Pre-Reset Flush Ordering
category: integration-issues
module: crates/smartkey-core/src/session.rs
tags: [android, vi-telex, session, preedit, fcitx5-android, sentence-cap, candidates]
problem_type: integration-issue
date: 2026-11-30
---

# Self-Composed Vietnamese Session Commit Paths and Pre-Reset Flush Ordering

## Problem

When `SmartKeySession` runs in desktop `fcitx5-lotus` bridge mode, `finish_token_at_boundary_inner` returns `PassThrough` and steps aside on `needs_uinput_restore_on_break` (expecting Lotus to fire `on_lotus_boundary_commit`), skips sentence auto-capitalization on composed words, and leaves preedit ownership to Lotus. Running the same state machine as a self-composed mobile IME (`Vietnamese (SmartKey)` on `fcitx5-android`) caused swallowed rescues, un-restored preedits on `Enter`/`Tab`, dropped sentence capitalization, and wrong BackSpace undo targets.

## Symptoms

- In self-composed Vietnamese mode, restore-class typos (`tienf -> tiền`) and invalid sequences (`duonxg`) exited early waiting for a desktop `on_lotus_boundary_commit` callback that never arrives on Android.
- Calling `smartkey_session_process_key(..., ENTER/TAB)` before reading `smartkey_session_get_composing_flush` returned an empty string because `process_key` resets `session->mode = Idle`, losing pending auto-restore text.
- Sentence-start capitalization (`chaof ` -> `Chào `) reverted to raw `"chaof"` instead of accented `"chào"` on 2x BackSpace undo, and `suggest_composing_candidates` compared candidates against raw `buf` (`"of"`) rather than the composed `display_preedit` (`"ò"`), omitting the raw-ASCII escape chip.

## What Didn't Work

- Reading `activePreedit` alone on `Enter`/`Tab` instead of pre-reset `composing_flush_text`: an un-restored mid-word rune state (like `"duonxg"`'s mid-word preedit) would commit invalid accents instead of `committed_at_break` (`"duonxg"`).
- Sharing `eval` passthrough behavior in `suggest_composing_candidates` without deduping against `display_preedit` causes Chip 0 duplicates when a candidate equals the composed Vietnamese string.

## Solution

1. **Gate desktop deferrals behind `!self_vi` ([session.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/session.rs#L3621-L4160)):** Guard `if sim.needs_uinput_restore_on_break && !boundary_already_committed && !self_vi`, gate the valid-Vietnamese early return against `!needs_sentence_cap`, emit `SessionAction::Replace { delete_chars: screen_chars + extra, insert }` for self-composed boundary commits, and set `undo_raw_typed = s.committed_at_break` when `MatchKind::ShiftSlip` capitalizes a valid Vietnamese word (`Chào ` -> BS -> `chào`).
2. **Read `composing_flush_text` before resetting the session ([smartkey_android.cpp](file:///home/domixi/Projects/smartkey/adapters/android-fcitx5/app/src/main/cpp/smartkey_android.cpp#L603-L619)):** On non-`CHAR` keys (`Enter`, `Tab`, navigation, shortcuts) while `activePreedit` is non-empty, fetch `readSessionFlush(session, engine)` first, then run `smartkey_session_process_key` to reset session state cleanly, then `ic->commitString(flushText)` without accepting `Enter`/`Tab` so Android IME actions still submit.
3. **Dedupe candidate bar against `display_preedit` and expose raw-ASCII escape ([session.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/session.rs#L4182-L4450)):** Compare candidates against `composing_preedit`, place raw ASCII `buf` right after any primary autocorrect when `is_known_english_or_personal_for_passthrough` holds (or at the tail otherwise), and select Chip 0 (`selected == preedit`) into `Mode::AfterWord` without false `JustAutocorrected` undo state.

## Why This Works

Reading `composing_flush_text` before `process_key` mutates `session->mode` preserves exact auto-restore semantics across non-Space commits without duplicating Telex logic in C++. Gating desktop-only deferrals on `!self_vi` keeps `fcitx5-lotus` behavior untouched while letting Android commit atomically in one `InputConnection.commitText` call.

## Prevention

- Never call `smartkey_session_get_composing_flush` after `smartkey_session_process_key` for a terminating key.
- Keep `mobile_self_composed_vi_typing_rescue_backspace_and_chips` ([session.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/session.rs#L5256-L5455)) and `ffi_android_vietnamese_self_composing_rescue_and_chips` ([lib.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-ffi/src/lib.rs#L1633-L1782)) running in CI alongside desktop `vi_lotus_eval`.

## References

0
