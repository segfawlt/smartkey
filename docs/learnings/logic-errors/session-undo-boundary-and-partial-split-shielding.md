---
title: "Session Undo Boundary, Partial-Split Shielding, and Browser Scope Invariants"
category: logic-errors
module: crates/smartkey-core/src/session.rs
tags: [session, learner, undo, blocklist, app-profiles, browser]
problem_type: logic-error
date: 2026-12-13
---

# Session Undo Boundary, Partial-Split Shielding, and Browser Scope Invariants

## Problem

Multiple subtle feedback loops allowed ambiguous UI events and unflagged toolkit fields to write permanent rules into `rules.toml` or erase intentional user configuration:

1. Focusing out (`reset()` / `FocusLost`), cursor navigation (`NavOrClick`), and unresolved partial splits (`PendingSplit` with `w2_final == None` or `!is_complete_fused`) permanently wrote `blocklist` entries identically to confirmed `Space`/`Tab`/`Enter` undo rejections.
2. `RuleStore::add_permanent_block` deleted matching `[corrections]` entries even when `RuleOrigin::Manual`, while leaving machine-learned `[context_corrections]` active; conversely, clearing `staged_contraction_rejects` on block broke existing 2x contraction-rejection invariants.
3. Moving partial-split (`!is_complete_fused`) early exits ahead of `record_space_habit` broke `space_habits.missed_space` accounting, and skipping `pending_unknown` flush inside `reset()` broke space-committed unknown tracking.
4. Protocol probes showed that Firefox/Zen deliberately marks its URL/search bar (`mozAwesomebar`) as `FREE_FORM`/`NoFlag`, X11 Chromium drops `input-purpose`, and `text-input-v3` omits `no_spellcheck`, so toolkit capability flags alone cannot isolate browser search and address bars.
5. Modified input-method trigger hotkeys (`Alt+Z`, `Ctrl+Space`, `Super+Space`) reach Fcitx5 `PreInputMethod` (`decodeKeyEvent` -> `isShortcutReset` -> `KeyInput::NavOrClick`) `0 ms` before `InputContextSwitchInputMethod` fires, and `Shift+Space` in `lotusActive` is intercepted by Wayland `shouldPaceLotusPress` (`filterAndAccept()`), turning an immediate language switch after an undo into a process-lifetime session shield (`shield_restored_session_only`).

## Symptoms

- Clicking away or switching windows immediately after backspacing an autocorrect permanently blocklisted valid pairs after a single unconfirmed focus change.
- Turning off `pending_unknown` flushing in `reset()` lost words that already received an explicit `Space` boundary before focus loss.
- Early-returning `!is_complete_fused` before `record_space_habit` caused `prefix_truncation_is_rejected_and_pending_split_learns_fused_pairs` to undercount `missed_space`.
- Clearing `staged_contraction_rejects` inside `reject_pair_permanently` broke contraction rejection assertions that expect count `2` to remain until `clear_pair_rejection` or TTL expiry.

## Solution

1. **Split confirmation vs navigation/focus boundaries in [session.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/session.rs):**
   - Route `KeyInput::NavOrClick`, `reset()` (`FocusLost`), and incomplete `flush_pending_split` (`w2_final == None`) on unedited `Mode::EditingRestored` through `shield_restored_session_only` (session shield only), while keeping `Space`, `Tab`, and `Enter` on `commit_active_without_autocorrect`.
   - Keep `reset()` flushing already space-committed `pending_unknown` tokens (tagged with typed `AppProfile`) and `flush_dirty_state()`.
   - Reset `mode`, `pending_split`, `prev_word`, and `last_contiguous` on mid-word `set_lang`/`set_profile` switches without touching `self.lotus_composing`.
2. **Preserve manual rules and counters in [learner.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/learner.rs) and [store.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/store.rs):**
   - In `record_manual_space_split`, validate tokens first, increment `MissedSpace`, then shield `!is_complete_fused` pairs at session scope without permanent prefix-truncation learning.
   - In `add_permanent_block_with_origin`, delete machine-learned `[context_corrections]` and staged entries while keeping `RuleOrigin::Manual` `[corrections]` shadowed intact; keep `staged_contraction_rejects` count intact on permanent block; ignore `TargetNotValidWord` skips in `resolve_restored_edit`.
3. **Skip browser passive learning by default and expand capability bypasses:**
   - Default `[learning].unknown_words_scope = "skip_browsers"` (`PassiveLearningScope::SkipBrowsers`) and add desktop Fcitx5 `NoSpellCheck`/`Name`/`Date`/`Time` plus Android `Terminal`/`Name`/`Date`/`Time` bypasses.
4. **Isolate explicit language switches from `NavOrClick` / `FocusLost` shielding in [session.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/src/session.rs) and [smartkey-addon.cpp](file:///home/domixi/Projects/smartkey/adapters/fcitx5-smartkey/src/smartkey-addon.cpp):**
   - Add `SmartKeySession::reset_for_lang_switch` (and FFI `smartkey_session_reset_for_lang_switch`) to resolve `Mode::EditingRestored` and `PendingSplit::RestoredEdit` with `UndoResolution::ClauseErased`, cancel `pending_unknown` via `cancel_pending_unfixed_unknown`, and reset session state without calling `shield_restored_session_only`, while leaving `reset()`, `FocusLost`, and `NavOrClick` session shielding intact.
   - Route Fcitx5 `onSwitchInputMethod`, Android `EventType::InputContextSwitchInputMethod`, and IBus `disable` to `smartkey_session_reset_for_lang_switch`.
   - In Fcitx5 `onKeyEvent`, check `!isModKey && isInputMethodSwitchKey(keyEvent.key())` (matching `GlobalConfig` trigger/activate/enumerate key lists) ahead of both `shouldPaceLotusPress` in `lotusActive` and `isShortcutReset` in `directKeyboardActive`, calling `resetContext(ic, true)` without `filterAndAccept()` so Fcitx5 still switches input methods.

## Why This Works

Separating confirmed token-boundary keeps (`Space`/`Tab`/`Enter`) from ambiguous window or cursor exits stops accidental 1x permanent blocks without dropping space-committed `pending_unknown` signals or partial-split `missed_space` counts. Pairing `[learning]` thresholds and `skip_browsers` scope with platform capability flags solves unflagged browser address/search bars cleanly without brittle UI hacks.

## Prevention

- Never clear `lotus_composing` in `set_lang`, drop `pending_unknown` flushing in `reset()`, or remove `staged_contraction_rejects` inside `reject_pair_permanently` without updating the contract tests in [learning_eval.rs](file:///home/domixi/Projects/smartkey/crates/smartkey-core/tests/learning_eval.rs).
- Never let `isShortcutReset` or Wayland `shouldPaceLotusPress` consume or `NavOrClick`-shield an Fcitx5 input-method switch hotkey before `isInputMethodSwitchKey` clears the session with `forLangSwitch = true` (and never call `keyEvent.filterAndAccept()` on that switch key).
- Related: [Unified App Profile Classification and `unknown_app_policy` Ordering](../architecture-patterns/unified-app-profile-classification-and-unknown-policy.md).

## References

0
