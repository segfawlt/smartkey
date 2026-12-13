---
title: Decomposed Monotonic GBDT and Lazy Causal-Conv Rescorer
category: architecture-patterns
module: crates/smartkey-core/src/neural_ctx.rs
tags: [scorer, reranker, neural-ctx, gbdt, simd, neon, latency, inflection]
problem_type: design-decision
date: 2026-12-13
---

# Decomposed Monotonic GBDT and Lazy Causal-Conv Rescorer

## Context

SmartKey needed multi-word syntactic disambiguation (`"the recenyc bias" -> "recency"` vs. `"in receny years" -> "recent"`, `"email form" -> "from"`, `"there/their/they're"`) without trading away its `0.8 µs` valid-word fast path, zero-daemon pure-Rust architecture, `minSdk = 21` ARMv8.0 safety, or relational stem-dominance invariants.

## Guidance

1. **Use a lazy dual-encoder with an $O(K \cdot d)$ candidate head instead of a causal BPE subword RNN:**
   - Reject autoregressive subword RNNs (`V = 4k–8k`): comparing 1-subword `"recent"` against 2-subword `"rec" + "ency"` forces full-vocabulary partition normalization $\log Z(h, w_1)$ at every diverging prefix (`1.5–12 ms`), and stepping an RNN on every commit destroys the `0.8 µs` fast path.
   - Instead, embed a stateless 10-word `ContextRingBuffer` lazily inside Step 5 (only when `!skip_heavy_dfa && !pool.is_empty()`) using a quantized `SKNC` v1 dual-encoder (`d = 96`, top-`12,288` vocab FST, `4,096`-bucket deterministic affix/word-shape table, 2-block depthwise-separable causal convolution with dilations `[1, 3]`, and an `<OOV_ABSTAIN>` anchor) packaged in `.skdict` v3 `TAG_NEURAL_MODEL = 0x0010`.
   - Score up to `K <= 8` pre-ranked candidates via $h_{\text{ctx}}^\top e(c_k) + b(c_k)$ (so $\log Z(h_{\text{ctx}})$ cancels identically in pairwise margins), evaluating 2-word space splits via a 1-token context shift.
   - Gate x86_64 SIMD via runtime `is_x86_feature_detected!("avx2")` and keep `aarch64` NEON baseline ARMv8.0-safe (`vmull_s8` + `vpaddlq_s16` + `vpadalq_s32`; never emit unguarded ARMv8.2 `dotprod` instructions).

2. **Decompose offline monotonic GBDT scoring from online user priors and enforce post-reranker guards:**
   - Train the 32-tree depth-4 Monotonic GBDT (`SKGB` v2, 25 features with `+1` monotonicity on `damped_neural_margin`, `damped_neural_prob`, and `damped_neural_vs_oov`) exclusively on offline-observable static and motor-excess-damped context features.
   - Add online user signals (`RecentWordCache`, trouble-word priors, decaying pair cooldown, and an inflection-filtered Multinomial Motor Matrix that excludes lexicon originals and `-s/-d/-r/-ly` grammar edits) additively in calibrated log-odds space.
   - Run Pre-feature and Post-reranker Motor-Excess Damping and English Relational Stem-Dominance Guards (`scorer.rs`) around the GBDT so contextual probability never flips `"is dsaible"` to `"disabled"`.

## Why This Matters

- Keeping neural evaluation strictly lazy in Step 5 preserves `0.8 µs` p50 latency on ~90% of prose tokens while bounding gated Step 5 evaluation under `100 µs` on desktop and avoiding `SIGILL` crashes on older `aarch64` devices.
- Separating static monotonic trees from additive online log-odds prevents train/test distribution skew and guarantees deterministic stem-dominance safety (`"is dsaible" -> "disable"`).
- Related: [Scorer Relational Stem-Dominance and Motor-Excess Bigram Guard](../logic-errors/scorer-anti-inflection-and-motor-excess-guard.md).

## When to Apply

Apply this pattern whenever adding new `.skdict` v3 contextual tables, extending `MonotonicGbdt` features, writing `aarch64`/`x86_64` quantized kernels, or updating online learner priors (`motor_matrix`, `trouble_words`). Verify every change against `smartkey-dev eval` (`p50 <= 1.0 µs`, `0 FP`) and `smartkey-dev replay-eval` (`33/33` gates, `220/220` `real_word_declined` `0 FP`).

## Examples

- `"the recenyc bias"` unlocks `recency` (`freq=62`) via neural context margin (`score=0.48`), while `"in receny years"` selects `recent` (`score=1.23`), and cold `"intration"` remains `UNCHANGED`.
- `"is dsaible"` evaluates `"disable"` at `score=0.38` while capping `"disabled"` (`edit=1.38`) at `score=-0.65` across all three `Aggressiveness` presets.

## References

0
