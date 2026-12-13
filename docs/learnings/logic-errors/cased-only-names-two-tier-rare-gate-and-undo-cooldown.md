---
title: Cased-Only AOSP Names, Two-Tier Rare-Word Gating, and Ambiguous Undo Cooldown
category: logic-errors
module: crates/smartkey-core/src/scorer.rs
tags: [scorer, pack-builder, learner, rare-words, proper-nouns, recency, undo]
problem_type: logic-error
date: 2026-12-13
---

# Cased-Only AOSP Names, Two-Tier Rare-Word Gating, and Ambiguous Undo Cooldown

## Problem

Three interacting scoring and learning flaws caused obscure dictionary words, capitalized names, and permanent blocklist entries to hijack normal lowercase English typing:

1. `parse_aosp_combined` lowercased 7,812 TitleCase-dominant AOSP proper names (`Denis=98`, `Rio=111`, `Noel=95`, `Abner=75`) into `WORDS_FST` with high frequencies and no cased-only marker.
2. Step 5d `FuzzyLexicon` lacked a rare-word gate, while an unscaled `anagram_bonus = 0.20` lifted rare 1-swap matches (`nitration=57`, `pining=66`) above `Balanced`/`Aggressive` commit thresholds.
3. Editing an autocorrected word into a third valid word (`receny -> recent -> BackSpace -> recency`) wrote a permanent `[blocklist]` entry on the first occurrence.

## Symptoms

- `intration` (shortly after `interation -> interaction`) autocorrected to `nitration` (`score=0.19`, `freq=57`).
- `pinnig` autocorrected to `pining` (`freq=66`) instead of staying protected or yielding to common matches.
- `deisn`, `baner`, `onel`, and `ior` hijacked to `denis`, `abner`, `noel`, and `rio`.
- `receny -> recent -> BackSpace -> recency` permanently blocked `receny -> recent` in `rules.toml` and staged `en:receny->recency`.

## What Didn't Work

- **Filtering `freq < 72` inside Step 5d pooling:** This missed `Denis=98` and starved context-rescuable words (`recency=62`, `autocorrect=60`, `pinging=53`) before the contextual reranker could see them.
- **Discounting only `proper_nouns.tsv`:** The curated TSV holds only 135 entries and contains zero matches for `denis`, `abner`, `noel`, or `rio`.
- **Staging ambiguous 3rd-word edits into `[context_corrections]` or permanent session blocks:** Function-word contexts like `"the receny"` fire unconditionally at Step 1 (`score = 9.0`), locking `"recent"` out permanently.

## Solution

1. **Tag cased-only AOSP names (`FLAG_CASED_ONLY = 0x08`):** Track `lower_freq` vs. `upper_freq` in `pack_builder.rs`, setting `FLAG_CASED_ONLY` when `upper_freq > 0 && lower_freq < 30 && !is_tech && !in_proper_nouns_tsv && !is_offensive`. Keep Step 4b valid-word shielding intact, block `FLAG_CASED_ONLY` targets from lowercase Step 5 unless `user_title_case` or `is_recent_word`, and cap curated proper nouns to `freq.min(110)` on lowercase fuzzy matches.
2. **Split rare-word gating into pool admission and commit unlock:** Admit `freq >= 48` (`d <= 1`) and `freq >= 58` (`d >= 2`) into Step 5 candidate pooling, scale `anagram_bonus = 0.20 * ((freq - 50.0) / 50.0).clamp(0.0, 1.0)`, and require `freq >= 72 || is_tech || is_recent_word || is_personal_word || trouble_word_boost > 0.0 || strong_context` at commit time.
3. **Add a confirmed 512-word RAM `RecentWordCache`:** Stage `pending_recent_word` in `SmartKeySession` and flush only when advancing to the next word without backspacing back (cancelled on `BackSpace`, undo, `reset`, or `reconcile_surrounding` mismatch; skipped in `Bypass` and `in_markdown_code`). Grant `is_recent_word` across all 512 entries and `recency_boost` only across the top 64 (`+0.14` for `0..16`, `+0.08` for `16..64`).
4. **Replace ambiguous 3rd-word blocks with a decaying cooldown:** When `rejected` is a common competitor (`rej_freq >= 72` and `rej_freq >= fin_freq || weighted_cost(raw, rej) <= weighted_cost(raw, fin) + 0.15`), skip `[blocklist]` and `[corrections]`, applying an in-memory 32-word cooldown (`-0.25 * 0.90^words_since_undo`).

## Why This Works

Two-tier gating lets contextual scorers rescue legitimate mid-frequency words (`recency`, `autocorrect`) when surrounding prose supports them while keeping cold rare typos (`intration`) untouched. Deferring `RecentWordCache` confirmation until the next word stops edited-away rare typos from unlocking themselves, and the decaying cooldown resolves transient topic interference without creating permanent rule lockouts.

## Prevention

- Keep `smartkey-dev replay-eval` assertions pinning `intration -> Unchanged`, `deisn -> Unchanged`, `baner -> banner`, `the recenyc bias -> the recency bias`, and `in receny years -> in recent years`.
- Keep `learning_eval.rs` tests verifying that repeated `receny -> recent -> BackSpace -> recency` edits never populate `[blocklist]` or `[corrections]` while `fomr -> foam -> BackSpace -> form` still blocks `foam`.

## References

0
