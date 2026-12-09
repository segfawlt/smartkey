---
title: Pending Punctuation Cursor Reconciliation and Lotus State Snapshots
category: logic-errors
module: crates/smartkey-core/src/session.rs
tags: [session, pending-dot, surrounding-text, vi-lotus, state-machine]
problem_type: logic-error
date: 2026-12-06
---

# Pending Punctuation Cursor Reconciliation and Lotus State Snapshots

## Problem

`Mode::PendingTrailingDot` and `Mode::PendingSemicolon` bridge a word and a trailing `.`, `:`, or `;` for one lookahead keystroke. Two gaps broke cursor jumps and Fcitx5 Vietnamese composition across that one-key pause.

## Symptoms

- Typing `"chagnes."` or `"don;"` and clicking elsewhere left `PendingTrailingDot` or `PendingSemicolon` armed because `reconcile_surrounding` fell into `_ => false`, so pressing Space at the new cursor emitted `Replace` and deleted unrelated text.
- On Fcitx5, typing `.` after a Lotus-composed word consumed `takeLotusActivityInWord()`, setting `lotus_composing = false` before Space arrived and disabling Telex rescue or doubled-key English restores (`"issue. "` stayed `"isue. "`).

## What Didn't Work

1. Leaving `reconcile_surrounding` to match only `Composing`, `AfterWord`, and `JustAutocorrected` assumed lookahead punctuation could not survive a mouse click.
2. Reading `self.lotus_composing` when resolving `PendingTrailingDot` / `PendingSemicolon` read the flag from the trailing Space keystroke instead of the word that preceded `.`.

## Solution

1. Store `lotus_composing: bool` directly on `Mode::PendingTrailingDot` and `Mode::PendingSemicolon` when transitioning from `Mode::Composing` or `on_lotus_boundary_commit`.
2. Pass that snapshotted boolean into `finish_token_at_boundary_inner` (`lotus_active`) and restore `self.lotus_composing` if `BackSpace` deletes the provisional punctuation.
3. Match `Mode::PendingTrailingDot` and `Mode::PendingSemicolon` inside `reconcile_surrounding`, resetting unless surrounding text ends with `{committed_word}{punct}`.

## Why This Works

Cursor clicks are validated against the exact expected `{word}{punct}` suffix on screen, and pending punctuation carries the word's composition state across Fcitx5's per-key `takeLotusActivityInWord()` consumption. Related: [Stepwise BackSpace Undo Across `fcitx5-lotus` `PreInputMethod` and `PostAutocorrectOrigin`](../integration-issues/stepwise-undo-lotus-preinput-and-pending-punct.md).

## Prevention

- Regression tests in `crates/smartkey-core/src/session.rs`: `reconcile_surrounding_disarms_pending_dot_and_semicolon_on_cursor_jump` and `pending_dot_snapshots_lotus_composing_across_fcitx5_dot_reset`.
- Any new lookahead `Mode` variant must be handled explicitly in `reconcile_surrounding` and snapshot per-word flags at entry.

## References

0
