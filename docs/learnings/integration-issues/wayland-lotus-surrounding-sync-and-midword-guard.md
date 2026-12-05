---
title: "Wayland Lotus Surrounding Sync Preservation and Mid-Word Suffix Guard"
category: integration-issues
module: adapters/fcitx5-smartkey/src/smartkey-addon.cpp
tags: [fcitx5, vi-lotus, wayland, surrounding-text, utf8, burst-window]
problem_type: integration-issue
date: 2026-11-26
---

# Wayland Lotus Surrounding Sync Preservation and Mid-Word Suffix Guard

## Problem

Three coupled state-tracking flaws in the Fcitx5 `fcitx5-lotus` bridge broke Wayland atomic `deleteSurroundingText` and allowed stale-session mid-word suffix corruptions:

1. **Premature `markClientMutated()` on `lotus_defer_boundary`:** `onKeyEvent` (`PreInputMethod`) called `state->markClientMutated()` unconditionally when deferring a boundary key (`Space`, punctuation), clearing `surroundingSynced = false` microseconds before `onPostKeyEvent` ran on forwarded boundaries. Meanwhile `lotus_pause` and `lotus_echo_bs` lacked explicit `markClientMutated()` calls (only covered indirectly via `markLotusActivity()`).
2. **Speculative `armLotusBurst` blocking `SurroundingTextUpdated` on untouched letters:** `PreInputMethod` speculatively arms the 350 ms `armLotusBurst(nowMs)` window on every `isTelexBurstTriggerChar` (`a e o d w s f r x j z`). When `LotusState::keyEvent` forwarded those letters untouched (e.g. `EnglishMode` or non-composing tokens like `hocj`, `100ms`, `insert`), Wayland's `SurroundingTextUpdated` arrived a few ms later while `isInLotusBurst(nowMs)` was still true, hitting `skipped_guard` and keeping `surroundingSynced = false` at normal typing speeds.
3. **Missing mid-word preceding-character guard & orphaned boundary queue:** `applyReplaceAction` did not check whether the Unicode scalar immediately preceding `[cursor - delete_chars .. cursor]` in synced `SurroundingText` was a word character, allowing desynced sessions to replace suffixes (`"cj"` of `"hocj"` -> `"hochị"`, `"ms"` of `"100ms"` -> `"100mới"`). Additionally, `boundaryAbortedNav` called `clearPendingBoundary()`, discarding `pendingPostBoundaryChars` queued during the 350 ms window and dropping leading characters of the next word.

## Symptoms

- Wayland `vi-lotus` replacements fell back from atomic `deleteSurroundingText` to `forwardKey(BackSpace)` + 15 ms delayed commit, disabling `PendingDeleteCheck` and mid-word `SurroundingText` checks.
- Desynced shadow buffers replaced word suffixes mid-word or lost the prefix of words typed immediately after a timed-out pending boundary.

## What Didn't Work

- **Moving `markClientMutated()` out of `lotus_defer_boundary` alone:** Without clearing the speculative 350 ms `armLotusBurst` on untouched forwarded letters in `onPostKeyEvent`, `onSurroundingTextUpdated` still saw `isInLotusBurst() == true` and skipped syncing before the boundary key arrived.

## Solution

1. **Header-only UTF-8 preceding-word-char guard in [smartkey-addon.h](file:///home/domixi/Projects/smartkey/adapters/fcitx5-smartkey/src/smartkey-addon.h#L269-L354):** Added FFI-free `decodeUtf8Codepoint`, `isUnicodeWordCodepoint`, and `hasPrecedingWordChar` (bounded by `cursorChars <= 16384`, failing open on `0xFFFD` or missing `SurroundingText`).
2. **`aborted_midword_prefix` guard in `applyReplaceAction` ([smartkey-addon.cpp](file:///home/domixi/Projects/smartkey/adapters/fcitx5-smartkey/src/smartkey-addon.cpp#L916-L963)):** Check `surroundUsable && hasPrecedingWordChar(...)` *before* `keyEvent.filterAndAccept()`, flushing any delayed commit, marking client mutated, and disarming `JustAutocorrected`.
3. **Preserve `surroundingSynced` across `lotus_defer_boundary` & clear speculative bursts on untouched keys ([smartkey-addon.cpp](file:///home/domixi/Projects/smartkey/adapters/fcitx5-smartkey/src/smartkey-addon.cpp#L1255-L1275), [L1415-L1429](file:///home/domixi/Projects/smartkey/adapters/fcitx5-smartkey/src/smartkey-addon.cpp#L1415-L1429)):** Move `state->markClientMutated()` into `lotus_defer_other` (and explicitly into `lotus_pause` / `lotus_echo_bs`), and in `onPostKeyEvent` for non-boundary `SMARTKEY_KEY_CHAR`, call `state->clearLotusBurst()` when `!state->hasLotusActivityInWord() && !state->hasPendingBoundary()`.
4. **Replay orphaned `pendingPostBoundaryChars` on `boundaryAbortedNav` ([smartkey-addon.cpp](file:///home/domixi/Projects/smartkey/adapters/fcitx5-smartkey/src/smartkey-addon.cpp#L1162-L1194)):** Snapshot `takePostBoundaryChars()` before `clearPendingBoundary()` and call `replayPostBoundaryChars` after `SMARTKEY_KEY_NAV_OR_CLICK` when `keyKind == SMARTKEY_KEY_CHAR`.

## Why This Works

- Fcitx5 only dispatches `PostInputMethod` (`onPostKeyEvent`) when `LotusState::keyEvent` did not filter the key. Therefore, reaching `onPostKeyEvent` on a non-boundary character while `!hasLotusActivityInWord()` guarantees no uinput burst was launched, safely letting Wayland `SurroundingTextUpdated` re-sync before the word boundary.
- Verified at unit/smoke level via `verifyMidwordPrefixReplaceGuard()` in [addon_load_smoke.cpp](file:///home/domixi/Projects/smartkey/adapters/fcitx5-smartkey/tests/addon_load_smoke.cpp#L653-L692) (`ctest` `1/1 passed`); live Wayland compositor behavior awaits trace confirmation on target hosts.

## Prevention

- Keep `verifyMidwordPrefixReplaceGuard()` in `addon_load_smoke.cpp` (remember `"\xFF" "cj"` string concatenation so GCC does not parse `\xFFc` as a single hex escape).
- Never place `applyReplaceAction` abort guards after `keyEvent.filterAndAccept()`, and keep `smartkey-addon.h` helpers FFI-free so `addon_load_smoke` links without `libsmartkey_ffi.a`.
- Related: [SurroundingText Unicode-Scalar Cursor Indexing vs UTF-8 Slicing](./surrounding-text-utf8-scalar-cursor-slicing.md), [Surrounding-Text Undo Guard and Async Lotus Echo Windows](./surrounding-text-undo-guard-async-echo-windows.md), and [Lotus Echo-BackSpace Classification Needs a Narrow Window](./lotus-echo-backspace-narrow-window.md).

## References

0
