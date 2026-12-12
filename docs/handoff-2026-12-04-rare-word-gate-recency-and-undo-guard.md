# SmartKey Phase 0 & Phase 1 Architecture: Rare-Word Gate, Recency, Context Trigrams, Vietnamese Rescue & Monotonic Reranker

**Status:** IMPLEMENTED — Phase 0 and Phase 1 landed on `main` (reconciled with `LearningConfig` from `6a05302`)  
**Scope:** `crates/smartkey-core`, `crates/smartkey-cli`, `dicts/{en,vi}`, live user rules cleanup  
**License Contract:** `GPL-3.0-or-later` (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `CC0-1.0`, `Unlicense`, `CC-BY-4.0`, `GPL-2.0-or-later`, `GPL-3.0-or-later` only; source-available and NC/ND corpora strictly rejected)

---

## Motivation & Baseline Findings

Live event logs (`~/.local/state/smartkey/logs/events-2026-12-03.jsonl` and 14-day traces) exposed recurring failure classes across English autocorrection, passive learning, and Vietnamese Telex rescue:

1. **Rare-word hijack (`intration -> nitration`):** `FuzzyLexicon` lacked a minimum frequency floor (`nitration` `freq=57`, `d=2`, `anagram=+0.20`), allowing obscure words to hijack novel 2-edit inputs while `FLAG_CASED_ONLY` proper/cased tokens leaked into lowercase fuzzy search.
2. **Rigid blocking on ambiguous 3rd-word edits (`receny -> recent -> BS -> recency`):** Undoing a common competitor (`recent`, `freq=144`) and editing to a rarer competitor (`recency`, `freq=62`) permanently wrote `{ typed = "receny", rejected = "recent" }` into `[blocklist]` and staged `en:receny->recency` on a single occurrence.
3. **Cross-language Telex & OOV leaks:** Double-mark deletion in Strategy 1 turned `ddwojt` into `dượt` instead of allowing Strategy 4 (`w <-> o`) to rescue `đợt`; unswitched Telex tokens (`ddwwa`) graduated into English `personal_dict`, and global English `personal_dict` leaked into Vietnamese raw-ASCII restoration.
4. **Unweighted Vietnamese rescue & missing higher-order context:** Strategy 6 returned `None` whenever multiple valid tone/mark candidates existed (`nguoif`, `cuaj`, `nuocs`), and English scoring lacked 3-gram context, per-user motor priors, and a calibrated monotonic reranker.

---

## LearningConfig Reconciliation (`6a05302`)

Phase 0 and Phase 1 integrate with `LearningConfig` (`mode: LearningMode`, `unknown_words_scope: PassiveLearningScope`, `fix_threshold`, `unknown_threshold`, `block_threshold`, `staged_ttl_days`):

- **`RecentWordCache` & `ContextRingBuffer` (RAM-only):** Active in non-`Bypass` and `!in_markdown_code` across `Full`, `FixesOnly`, and `Off` with zero disk writes; ignores `PassiveLearningScope`.
- **`EditedToThird` — Ambiguous common competitor (`receny -> recent -> BS -> recency`):** Never writes `[blocklist]` or `[corrections]` regardless of `block_threshold` or `LearningMode`; applies only an in-memory decaying pair cooldown.
- **`EditedToThird` — Clearly worse static guess (`fomr -> foam -> BS -> form`):** Adds immediate `1x` `session_blocked_pairs`; requires `cfg.block_threshold.max(2)` (with acceptance decay) for permanent `[blocklist]` persistence; writes nothing on disk in `LearningMode::Off`. Machine-learned rule origins (`RuleOrigin::is_machine_learned()`) purge immediately at `1x`.
- **`KeepVerbatim` (`record_undo_keep_verbatim`):** Preserves `6a05302` thresholds (`cfg.block_threshold.max(2)` for curated targets, `cfg.block_threshold.max(1)` otherwise) and `1x` session-only behavior in `LearningMode::Off`.
- **Multinomial Motor Matrix:** Updates on explicit inflection-filtered manual edits and `backspace_undo` penalties in `Full` and `FixesOnly`; frozen (read-only) in `LearningMode::Off`; zero clean-prose disk writes.

---

## Phase 0 — Deterministic Guards, Recency & Hygiene

### 1. `FLAG_CASED_ONLY` & Lowercase Proper-Noun Discount (`lexicon.rs`, `pack_builder.rs`, `scorer.rs`)
- Tracks `lower_freq` vs `upper_freq` in `parse_aosp_combined` and `parse_wordlist`, setting `FLAG_CASED_ONLY = 0x08` when `upper_freq > 0 && lower_freq < 30 && !is_tech && !in_proper_nouns_tsv && !is_offensive`.
- Blocks `FLAG_CASED_ONLY` targets from lowercase Step 5 fuzzy stages (`5b`, `5d`, `5e`) unless `user_title_case` or `rules.is_recent_word(mapped)`, while keeping Step 4b valid-word shielding intact.
- Discounts `lookup_proper_noun` `proper_noun_freq` (`160 -> freq.min(110)`) in lowercase Step 5 fuzzy matches while leaving exact Step 4b `ProperNoun` casing untouched.

### 2. Two-Tier Rare-Word Gate & Frequency-Scaled Anagram Bonus (`scorer.rs`)
- Candidate pool admission requires `freq >= 48` (`d <= 1`) / `freq >= 58` (`d >= 2`, pruning `nitration = 57`), or `is_tech`, `is_recent_word`, `is_personal_word`, or `trouble_word_boost > 0.0`.
- Commit gate for `FuzzyLexicon | SwitchChatter | SmashRescue` requires `freq >= 72`, `is_tech`, `is_recent_word`, `is_personal_word`, `trouble_word_boost > 0.0`, or context support (`bigram_boost >= 0.35 || trigram_boost >= 0.35`) with `margin >= 0.22`.
- Scales `anagram_bonus = 0.20 * ((freq as f32 - 50.0) / 50.0).clamp(0.0, 1.0)`.

### 3. Confirmed 512-Word RAM `RecentWordCache` (`store.rs`, `scorer.rs`, `session.rs`)
- Maintains a per-language deduplicated 512-word LRU in RAM (preserved across `reload_if_modified()`, never written to disk).
- Deferred `pending_recent_word` in `SmartKeySession` flushes only when advancing without backspacing back, cancels immediately on `BackSpace`, undo, `reset`, or `reconcile_surrounding` mismatch, and skips `AppProfile::Bypass` and `in_markdown_code`.
- `is_recent_word` covers all 512 entries; `recency_boost` grants `+0.14` (ranks `0..16`), `+0.08` (`16..64`), and `0.0` beyond `64`, damped by the Motor-Excess and Stem-Dominance guards.

### 4. Ambiguous 3rd-Word Undo Cooldown & `unfixed_unknown_counts` Split (`learner.rs`, `store.rs`)
- Checks `RuleOrigin::is_machine_learned()` first for immediate `1x` purge, then evaluates the ambiguous common competitor predicate (`rej_freq >= 72` and `rej_freq >= fin_freq || weighted_keyboard_cost(raw, rej) <= weighted_keyboard_cost(raw, fin) + 0.15`).
- Ambiguous competitors skip `[blocklist]`, `[corrections]`, `trouble_words`, and `motor_matrix`, applying an in-memory decaying pair cooldown (`-0.25 * 0.90^words_since_undo` over 32 words).
- Separates unprefixed `unfixed_unknown_counts` from `"{lang}:{lower}"`-keyed `state.untouched_unknowns` with automatic migration on load.

### 5. Vietnamese Telex & Cross-Language Guards (`vi_telex.rs`, `session.rs`, `learner.rs`)
- Strategy 1 guards `2x -> 1x` deletion of double-mark keys (`a, e, o, d`) unless run length `>= 3`, allowing Strategy 4 (`w <-> o`) to rescue `ddwojt -> ddowjt -> đợt`.
- Blocks English OOV staging/promotion (`ddwwa`, `ddwwqa -> ddwwa`) when Vietnamese simulation composes runes, needs uinput restore, or rescues as Telex; isolates Vietnamese raw-ASCII restoration from global English `personal_dict` while preserving `[lang.vi].personal_dict`.

### 6. Phonology, Smash Promotion, `dev_terms.txt`, & Non-Function Splits (`session.rs`, `scorer.rs`, `dicts/en/dev_terms.txt`)
- Adds conservative `$t+1$` `a <-> an` phonology repair on `last_contiguous` (`a apple -> an apple`, `an banana -> a banana`, `a hour -> an hour`, `an user -> a user`, `a unique -> a unique`).
- Promotes `trouble_words >= 3` lexicon targets (`len >= 7`, `d <= 3`) in Step 5f (`antigravtiy -> antigravity`).
- Adds `apk`, `gguf`, `lora`, `rag`, `reranker`, `subword` to `dicts/en/dev_terms.txt`, and relaxes `collect_space_splits` for non-function and contraction pairs under the common guard `w1.chars().count() >= 3 && w2.chars().count() >= 3 && !m1.is_tech() && !m2.is_tech()`:
  - Contraction splits (`w1_contraction.is_some()`, e.g., `dontthink -> don't think`): `f1 >= 145 && f2 >= 130 && bg >= 0.65`.
  - General non-function splits (`w1_contraction.is_none()`, e.g., `rightaway -> right away`, `allgood -> all good`): `f1 >= 145 && f2 >= 145 && bg >= 0.45` (rejects closed compounds such as `fastfood`, `smartkey`, `notebook`, `github`, `website`, `timeline`).

---

## Phase 1 — `.skdict` v3 Context, Weighted Vietnamese Rescue, Motor Matrix & GBDT Reranker

### 1. `.skdict` v3 Extensions & `CC-BY-4.0` Corpora (`lexicon.rs`, `pack_builder.rs`, `dicts/{en,vi}/pack.toml`)
- Adds TLV tags:
  - `TAG_SYLLABLE_FREQS = 0x000C` (1:1 `u8` priors aligned with sorted `syllable_dict`)
  - `TAG_SYLLABLE_BIGRAMS = 0x000D` (sorted 5-byte `(u16, u16) -> u8` compound scores, top 88k)
  - `TAG_TRIGRAMS = 0x000E` (sorted 6-byte packed `(w0:14b, w1:14b, w2:14b, pmi_q:6b)` for `1 <= word_id <= 16_383`, top 95k)
  - `TAG_GBDT_MODEL = 0x000F` (optional serialized GBDT override)
- Enforces `strict_gpl_licenses = true` in `smartkey-dev build-lexicon` and `en`/`vi` `build-pack`, adds pure-Rust POSIX ustar `tar_gz:<suffix>` extraction, and pins `CC-BY-4.0` Wortschatz Leipzig corpora (`eng_news_2020_100K.tar.gz`, `vie_wikipedia_2021_100K.tar.gz`) in `TAG_SOURCE_MANIFEST`.
- Normalizes Vietnamese open `oa`/`oe`/`uy` syllables across modern (`hoà`, `thuý`, `quỳ`) and traditional (`hòa`, `thúy`, `qùy`) tone styles via `resolve_canonical_vi_index`.

### 2. Stateless 10-Word `ContextRingBuffer` & Trigram Scoring (`session.rs`, `scorer.rs`)
- Tracks up to 10 confirmed lowercase prose tokens per clause, clearing on sentence/clause boundaries and `Bypass`, popping on `BackSpace` undo, and slicing cleanly across `reconcile_surrounding` cursor jumps.
- Feeds `prev2_word` into `EvalContext` for zero-allocation binary-search trigram scoring (`< 0.2 µs`).

### 3. Weighted Vietnamese Rescue & Clause Momentum (`vi_telex.rs`, `session.rs`)
- Refactors `rescue_telex_typo_ranked_with_dict` to score Strategies 1..7 (including Strategy 5 final tone/mark substitution at cost `0.19`) via `0.55 * (syllable_freq / 255.0) + 0.45 * prev_vi_bigram - strategy_cost` with minimum score and margin thresholds (`nguoif -> người`, `cuaj -> của`, `nuocs -> nước`, `ddwojt -> đợt`), preserving unweighted Strategy 6 fallback when `TAG_SYLLABLE_FREQS` is absent.
- Maintains a rolling 10-word EN/VI clause log-odds momentum signal (`lang_momentum`) feeding `should_passthrough_telex`.

### 4. Inflection-Filtered Multinomial Motor Matrix (`learner.rs`, `store.rs`, `scorer.rs`)
- Maintains a 256-entry decayed edit-span table (`gamma = 0.995`) in `learner_state.json` (zero clean-prose disk writes), strictly skipping lexicon original words, English inflections, and grammar suffixes (`-s/-d/-r/-ly`), and decaying on `backspace_undo`.
- Computes bounded log-odds `Delta_motor` in `[-0.30, +0.25]` via `UserRuleView::motor_edit_boost`.

### 5. Offline Monotonic GBDT Reranker & Post-Reranker Guards (`reranker.rs`, `scorer.rs`, `dev.rs`)
- Trains a 32-tree depth-4 monotonically-constrained logistic GBDT model (`crates/smartkey-core/assets/en_reranker.bin`, `bundled-en` gated) over 22 static features with asymmetric false-positive penalty (`w_fp = 4.0`).
- Combines additively as a calibrated residual (`heuristic_base + 0.25 * gbdt_logit.clamp(-2.0, 2.0)`) with online priors (`damped_recency`, `delta_motor`, `trouble_boost`, `pair_cooldown`), followed by the post-reranker Motor-Excess and English Relational Stem-Dominance Guards (`"is dsaible" -> "disable"` across all three aggressiveness levels).

---

## Live Config Cleanup

- Removed `{ typed = "receny", rejected = "recent" }` from `~/.config/smartkey/rules.toml`.
- Removed `"en:receny->recency"` from `~/.config/smartkey/learner_state.json`.

---

## Phase 2 — Lazy `d = 96` Causal-Conv Dual-Encoder, `SKGB` v2 & Path B Allowlist

### 1. `SKNC` v1 Binary Format & `.skdict` v3 `TAG_NEURAL_MODEL` (`neural_ctx.rs`, `lexicon.rs`, `pack_builder.rs`)
- Adds TLV section `TAG_NEURAL_MODEL = 0x0010` in `.skdict` v3 alongside `TAG_GBDT_MODEL = 0x000F`, packing both quantized models into `crates/smartkey-core/assets/en_lexicon.skdict` so `--no-default-features` and disk-pack builds execute full Phase 2 scoring.
- Defines little-endian `SKNC` v1 (`32`-byte header + `fst::Map` vocabulary up to `12,288` words + symmetric `i8` word embeddings with per-channel `f32` scales + unigram biases + `4,096`-bucket deterministic affix/word-shape/subword-ngram embeddings + `<OOV_ABSTAIN>` vector + `10`-position relative embeddings + 2 depthwise-separable causal-conv blocks with dilations `[1, 3]` and RMSNorm).
- Runtime inference (`encode_context`, `score_candidates`) executes with zero heap allocations, `$O(K \cdot d)$` complexity over top-$K \le 8$ candidates (including 2-word space-split shifts), AVX2 `_mm256_madd_epi16` and ARMv8.0-safe NEON `vmull_s8` / `vpadalq_s16` dispatch, and `0.0 µs` overhead on Steps 0–4b and `skip_heavy_dfa` fast paths.

### 2. Pure-Rust `train-neural` Pipeline (`neural_ctx::train`, `smartkey-dev train-neural`)
- Trains from `CC-BY-4.0` Leipzig sentences (`data/sources/en/eng_news_2020_100K-sentences.txt`, `100,000` sentences, `218,121` train / `11,605` validation clauses, `900,853` examples) using listwise softmax / InfoNCE with curated confusable clusters, syntactic anchors, frequency-sampled negatives, and `<OOV_ABSTAIN>` abstention trials.
- Quantizes weights to `dicts/en/neural_ctx.bin` (`1,707,830` bytes, `1.63 MiB <= 1,750,000` bytes), achieving `84.93%` held-out confusable accuracy vs `77.09%` unigram baseline (`6,531` examples) and `6/6` syntactic disambiguation probes (`the ___` `recency > recent` margin `+0.758`, `in ___` `recent > recency` `+2.601`, `email ___` `from > form` `+2.414`, `fill out the ___` `form > from` `+2.386`, `i think ___` `they're > their/there` `+0.824`, `at ___` `their > they're/there` `+1.071`).

### 3. `SKGB` v2 25-Feature Monotonic Reranker & Step 5 Integration (`reranker.rs`, `scorer.rs`, `session.rs`, `dev.rs`)
- Extends `MonotonicGbdt` to `SKGB` v2 (`NUM_FEATURES = 25`, backwards-compatible with v1 `22` features), adding `+1` monotonic features `[22] damped_neural_margin`, `[23] damped_neural_prob`, and `[24] damped_neural_vs_oov`.
- `ContextRingBuffer::fill_slice` supplies up to `10` preceding clause tokens (`recent_context`) across all `EvalContext` call sites with zero heap allocation.
- Step 5 pre-ranks up to `8` candidates by `heuristic_base`, computes pre-softmax motor-excess/stem-dominance damped advantage over `<OOV_ABSTAIN>`, feeds `[22..=24]` into GBDT v2 (`crates/smartkey-core/assets/en_reranker.bin`, `8,630` bytes, `32` trees, `40,408` samples, weighted log-loss `0.4769 -> 0.1126`), and preserves post-reranker Stem-Dominance (`"is dsaible" -> "disable"` across all 3 `Aggressiveness` presets).

### 4. Path B Closed Function-Word Confusion Allowlist (`scorer.rs`)
- Replaces open `d <= 1` Path B diagnostic search with `CONFUSABLE_FUNCTION_PAIRS` (closed-set grammatical/function-word pairs plus `form <-> from`, including `DL >= 2` apostrophe contractions `there/their <-> they're`, `your <-> you're`, `were <-> we're`, `whose <-> who's`), rejecting open-class content words (`rag`, `bot`, `git`, `seen`, `meant`) and gating `or <-> of` behind high-confidence thresholds.

### 5. Measured Phase 2 Benchmarks & Artifact Sizes
- **Artifact sizes:**
  - `dicts/en/neural_ctx.bin`: `1,707,830` bytes (`1.63 MiB`, budget `<= 1,750,000` bytes)
  - `crates/smartkey-core/assets/en_reranker.bin`: `8,630` bytes (`<= 16,384` bytes)
  - `crates/smartkey-core/assets/en_lexicon.skdict`: `7,696,268` bytes (`7.34 MiB`, embeds both `TAG_NEURAL_MODEL` and `TAG_GBDT_MODEL`)
  - `crates/smartkey-core/assets/vi_lexicon.skdict`: `522,121` bytes (`0.50 MiB`)
- **Workspace & lint gates:** `cargo check -p smartkey-core -p smartkey-ffi -p smartkey-cli --no-default-features` clean, `cargo test --workspace` `235/235` passed (`15` suites), `cargo clippy --workspace --all-targets -- -D warnings` clean, `./scripts/check-versions.sh` passed (`0.4.2`).
- **`smartkey-dev eval`:** `95/95` (`100.0%`) must-fix recall, `141/141` (`100.0%` unchanged, `0` false positives), token latency `p50 = 0.8 µs | p95 = 76.0 µs | p99 = 498.5 µs`.
- **`smartkey-dev replay-eval`:**
  - 14-day log replay: `5,012` records, `real_word_declined = 220/220` unchanged (`0` FP), `undo_pairs = 38/113` avoided, `manual_fixes = 128/653` recalled.
  - Phase 0/1/2 & VI suite: `33/33` passed (`0` failures), including `"the recenyc bias" -> "the recency bias"`, `"in receny years" -> "in recent years"`, `"is dsaible" -> "disable"` across all 3 presets, cold `"intration" -> Unchanged`, and zero-FP developer-Markdown phrases (`"plugins or"`, `"has there"`, `"instead if"`, `"type it"`, `"recency or"`, `"recency then"`).
  - Latency: general replay `p50 = 58.8 µs | p95 = 595.1 µs | p99 = 690.4 µs`; gated Step 5 neural latency `p50 = 89.7 µs | p95 = 635.2 µs | p99 = 740.9 µs` (`n = 41`).

---

## Verification & Deployment Checklist

```bash
cargo test --workspace
cargo check -p smartkey-core -p smartkey-ffi -p smartkey-cli --no-default-features
cargo clippy --workspace --all-targets -- -D warnings
cargo run --release -p smartkey-cli --bin smartkey-dev -- train-neural
cargo run --release -p smartkey-cli --bin smartkey-dev -- build-lexicon
cargo run --release -p smartkey-cli --bin smartkey-dev -- train-reranker
cargo run --release -p smartkey-cli --bin smartkey-dev -- build-lexicon
cargo run --release -p smartkey-cli --bin smartkey-dev -- eval
cargo run --release -p smartkey-cli --bin smartkey-dev -- replay-eval
./scripts/check-versions.sh
./adapters/fcitx5-smartkey/scripts/install-local.sh && ~/.local/bin/smartkey status
```
