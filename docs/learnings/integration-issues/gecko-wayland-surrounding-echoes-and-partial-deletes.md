---
title: "Gecko Wayland Duplicate SurroundingText Echoes and Partial-Delete Fallback"
category: integration-issues
module: adapters/fcitx5-smartkey/src/smartkey-addon.h
tags: [fcitx5, wayland, gecko, zen, firefox, surrounding-text, delete-guard]
problem_type: integration-issue
date: 2026-12-21
---

# Gecko Wayland Duplicate SurroundingText Echoes and Partial-Delete Fallback

## Problem

In Zen Browser (Gecko `wayland_v2`, rich `\ufeff`-placeholder web editors), autocorrect failed in two separate ways on Wayland even when `CapabilityFlag::SurroundingText` was advertised and valid:

1. **Unchanged `SurroundingTextUpdated` echoes:** Rich editors re-emit `SurroundingTextUpdated` on key release (`81–357 ms` after keypress) carrying the unchanged pre-keystroke `(text, cursor, anchor)` payload. Because `onSurroundingTextUpdated` unconditionally marked `surroundingSynced = true` and called `smartkey_session_reconcile_surrounding`, 155 of 158 traced Zen `reconcile_reset` events falsely wiped `Mode::Composing` mid-word (`im`, `thats`, `dont`). Within `<= 80 ms`, the same duplicate packet flipped `surroundingSynced = true` early and falsely triggered `aborted_midword_prefix` (`can hvea`).
2. **Partial and dropped `deleteSurroundingText` calls:** Gecko Wayland editors clamped or dropped `deleteSurroundingText` around `\ufeff`-replaced DOM text-node boundaries, producing duplicated output (`thatthat's `, `thatthat `, `dondon't `, `iI'm `, `yeYea `, `fifiel`, `Design, shoushold`) or full drops (`preferance`, `immo`, `insted`). `SurroundingSyncTracker::verifyPendingDelete` previously only checked 0-char drops (`expectedDroppedSuffix`), returning `Inconclusive` on partial `1..N-1` char surviving prefixes.

## Symptoms

- Short or mid-word typos in Zen (`im `, `thats `, `dont `, `hvea `) passed through uncorrected because the shadow buffer reset between keystrokes.
- Replaced words duplicated partially or fully (`dondon't `, `thatthat's `, `iI'm `) without latching `surroundingUntrusted`.
- During the `15 ms` paced BackSpace fallback (`forward_bs_delay15ms`), intermediate post-BackSpace snapshots could reach `reconcile_surrounding` before the delayed commit flushed.

## What Didn't Work

- **Relying solely on the `80 ms` echo guard in `reconcile_surrounding`:** Duplicate Gecko key-release snapshots arrived `81–357 ms` after the keypress, so time-window guards alone did not block them.
- **Matching only 0-char drops (`expectedDroppedSuffix`):** Partial DOM deletions left `1..N-1` characters behind and escaped detection.
- **Matching bare substring `"zen"` for browser routing:** `"zen"` matches `"zenity"`, a GTK dialog binary.
- **Checking `droppedMatch` before `confirmedMatch` with `prefixTailChars >= 4`:** On long periodic prefixes (`delStartCp >= 16 + remChars`, such as `"dontdontdontdontdontdont"` -> `"dontdontdontdontdontdon't "`), `beforeRem` still ends with `prefixTailUtf8` on a successful atomic replace and falsely latches `surroundingUntrusted = true`.

## Solution

1. **Snapshot deduplication (`SurroundingSyncTracker` in `adapters/fcitx5-smartkey/src/smartkey-addon.h`):**
   - Cache `(text.size(), cursorChars, anchorChars, extractSurroundingSlice(text, cursorChars, anchorChars, 32, 16))`.
   - Seed the pre-mutation baseline via `markContextMutated(ic, state)` before calling `markClientMutated()` across key, commit, flush, and replace handlers.
   - Ignore unchanged snapshots in `onSurroundingUpdated(...)` without setting `surroundingSynced = true` or calling `smartkey_session_reconcile_surrounding`. Preserve the cached snapshot across `reset()` (`InputContextReset`) and clear it in `resetTrust()` (`focusOut`, `im_switch`, `reloadConfig`, `InputContextDestroyed`).
2. **Proactive Gecko Wayland fallback (`isGeckoBrowserProgram` + inspect-vs-delete split):**
   - Match Gecko browsers (`zen`, `zen-bin`, `zen-browser`, `zen_browser`, `firefox`, `firefox-developer-edition`, `librewolf`, `waterfox`, `floorp`, `mullvad-browser`, etc.) via exact/reverse-DNS segment matching without bare substring `"zen"`.
   - Split `canInspectSurrounding(...)` (used for `hasPrecedingWordChar` mid-word guards when synced) from `canUseDeleteSurrounding(..., appProgram = {})` (returns `false` on `wayland` / `wayland_v2` for Gecko browsers so replacements use `forward_bs_delay15ms`).
   - Guard `onSurroundingTextUpdated` while `state->hasPendingDelayedCommit()` is `true` so intermediate post-BackSpace snapshots do not disarm `JustAutocorrected` or `EditingRestored`.
3. **Partial-delete detection (`verifyPendingDelete`):**
   - Check `confirmedMatch` **first** and return `DeleteCheckVerdict::Confirmed` immediately before evaluating `droppedMatch`.
   - Check surviving prefixes of `1..deleteChars` Unicode codepoints from `deletedUtf8` when `before` ends with `insertedUtf8`, recording the post-drop snapshot and latching `surroundingUntrusted = true` on match.
   - Return `StalePreCommit` without clearing `pendingCheck_` on intermediate 2-step partial pre-commit snapshots (`"thats"` -> `"that"` before `"thatthat's "`), while keeping full-delete 2-step clearing intact.

## Why This Works

Filtering unchanged snapshots separates real editor cursor/text movement from delayed Wayland re-broadcasts regardless of latency. Routing Gecko Wayland browsers directly to `forward_bs_delay15ms` avoids rich-editor `deleteSurroundingText` clamping even on the first replacement after every window switch (when trust resets), while partial-delete verification protects non-Gecko apps. Checking `confirmedMatch` first eliminates false `DroppedDeletion` latches on periodic text.

Related: [DBus `KeyEventOrderFix` Capability Check and Dropped-Delete Circuit Breaker](./dbus-key-order-fix-and-dropped-delete-guard.md).

## Prevention

- Keep `addon_load_smoke.cpp` assertions covering `isGeckoBrowserProgram` (including `"zenity"` exclusion), `canInspectSurrounding` vs `canUseDeleteSurrounding`, duplicate snapshot suppression across `reset()` vs `resetTrust()`, partial `1..N-1` and 2-step drops, and periodic `"dontdontdontdontdontdont"` -> `"dontdontdontdontdontdon't "` returning `Confirmed`.
- Keep `smartkey-addon.h` inline helpers FFI-free so `addon_load_smoke` compiles without linking `libsmartkey_ffi.a`.

## References

0
