---
title: "Clear Stale peak_before_bs When Emptying Mode::Composing"
category: logic-errors
module: crates/smartkey-core/src/session.rs
tags: [session, learner, backspace, ctrl-backspace, peak-before-bs]
problem_type: logic-error
date: 2026-12-21
---

# Clear Stale `peak_before_bs` When Emptying `Mode::Composing`

## Problem

When a user typed a partial composing word (3+ characters) and erased it completely back to empty via `BackSpace` or `Ctrl+BackSpace` without deleting the preceding space, `SmartKeySession` kept `Mode::Composing { buf: "", peak_before_bs: Some(erased_word), .. }` so `prev_word` stayed intact. Typing a brand-new word then ran `finish_token_at_boundary_inner` with `peak_before_bs = Some(erased_word)`.

## Symptoms

- In traced Zen input (`I env<BS><BS><BS>aboslutely `), `session.rs` transitioned `Composing(env)` -> `Composing(,peak=env)` -> `Composing(aboslutely,peak=env)`.
- On `Space`, `if let Some(peak) = peak_before_bs` treated `aboslutely` as a manual edit of `env`, skipping autocorrect completely and recording bogus `skipped_edits` noise.

## What Didn't Work

Transitioning straight to `Mode::Idle` on empty `buf` would drop or complicate `prev_word` continuity when the user stays after the space in English mode.

## Solution

In `crates/smartkey-core/src/session.rs`:

- In `SmartKeySession::handle_backspace`, clear `peak_before_bs = None` whenever `buf.is_empty()` after popping `buf` inside `Mode::Composing`.
- In `SmartKeySession::handle_ctrl_backspace`, set `peak_before_bs: None` when clearing `Mode::Composing`'s `buf` to `String::new()`.

Partial mid-word edits where `buf` stays non-empty (such as `adpatr<BS><BS><BS><BS>apter `) continue retaining `peak_before_bs` and graduating at 2x.

## Why This Works

Erasing the entire composing buffer means the user abandoned that token, not edited it in place. Clearing `peak_before_bs` while preserving `Mode::Composing { buf: "" }` keeps `prev_word` intact and lets the replacement word flow through normal Layer 1 autocorrect.

## Prevention

Keep `clearing_composing_word_to_empty_resets_peak_before_bs` in `crates/smartkey-core/tests/learning_eval.rs`, covering `BackSpace` to empty, `Ctrl+BackSpace` to empty (asserting `prev_word == "I"` and empty `skipped_edits`), and partial mid-word `adpatr -> adapter` graduation.

## References

0
