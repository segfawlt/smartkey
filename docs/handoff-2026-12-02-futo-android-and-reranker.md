# Handoff: FUTO Comparison, Desktop Contextual Reranker, & Android Strategy

> **Source:** Imported from `precision@dell` sessions *Futo Keyboard Vs Smartkey* and *Desktop AI Autocorrect Comparison* (`2026-12-01`).  
> **Baseline:** `futo-org/android-keyboard` (`master`, inspected `2026-12-01`) vs. SmartKey `v0.4.1`.  
> **Companion docs:** [competitor-analysis.md](./competitor-analysis.md), [architecture-and-plan.md](./architecture-and-plan.md), [scouting-android-fcitx5.md](./scouting-android-fcitx5.md), [future-work.md](./future-work.md).

## 1. Purpose & Key Takeaways

This handoff consolidates three investigation threads so development can resume cleanly on this machine without the separate `dell` docs commit:

1. **Desktop contextual reranker:** Keep SmartKey's `< 1 ms` Layer 1 FST as candidate generator and safety gate, and adopt FUTO's sentence-context ideas through an optional `ContextScorer` reranker (n-gram baseline first, tiny out-of-process GGUF sidecar later).
2. **Desktop positioning vs. SymSpell/NeuSpell:** SmartKey does not duplicate SymSpell (`~15%` lookup overlap); `~85%` of SmartKey is silent-commit safety, physical keyboard slip modeling, stateful Backspace learning, OS IME integration, and Vietnamese Telex.
3. **Android strategy & code traps:** None of FUTO, HeliBoard, FlorisBoard, or `fcitx5-android` implement deterministic `rules.toml` learning. Choose between a `GPL-3.0` thin HeliBoard fork (`heliboard-smartkey`), a non-commercial personal FUTO fork, or the zero-fork `fcitx5-android` plugin (note: local WIP already exists in [adapters/android-fcitx5/](../adapters/android-fcitx5/)).

---

## 2. FUTO Keyboard vs. SmartKey Comparison

| Dimension | FUTO Keyboard (`futo-org/android-keyboard`) | SmartKey (`v0.4.1`) |
| --- | --- | --- |
| **Core Engine** | Dual pipeline: AOSP C++ `BinaryDictionary` + local **Llama GGUF Transformer** (~36M params, Q4_K_M/Q6_K/Q8_0) | Pure Rust zero-copy `.skdict` v3 FST + ~96k `crate-ci/typos` pairs + Damerau–Levenshtein (`d <= 2`) + `POPCNT` multiset rescue |
| **Input Physics** | **Touchscreen `(x, y)` taps**: `TokenMix` (`ProximityInfo::decomposeTapPosition`) blends up to 4 neighbor embeddings + swipe trajectories | **Physical 10-finger switches**: transpositions (`chagnes`), chatter (`thhe`, `nnext`), Shift slips (`THat's`, `tHIS`), pinky `;` (`don;t`), spacebar clips (`inbthe`) |
| **Context Window** | **Sentence-level** (~70 chars / up to 16 words, trimmed at `.?!,`) with KV-cache prefix reuse (`transformer_context_fastforward`) | **1-word `prev_word` bigram** + user `[context_corrections]` |
| **Real-Word Context Fixes** | Strong: Transformer overrides aggressive AOSP shortcuts (`bot -> not`, `hid -> his`) when sentence context favors typed word | Conservative: triggers only on steep bigram asymmetry (`typed_bg < 0.25`, `cand_bg >= 0.50`, `delta >= 0.35`, cost `<= 1.25`) or learned context rules |
| **Next-Word Prediction** | Yes (`PredictNextWord`, 3-beam search, `NUM_RESULTS = 3`) | No (boundary-triggered autocorrect only; no candidate bar) |
| **Learning & Undo** | `BackSpace` reverts (`InputLogic.revertCommit`); `UserHistoryDictionary`; word-level `SuggestionBlacklist`; optional **LoRA finetuning** (`AdapterTrainer.kt`) | **Deterministic state machine** writing `rules.toml`: pair `blocklist`, triangle repair (`fomr -> foam -> BS -> form`), `2x` manual fix, `3x` OOV, Delta-Span guards |
| **Code / Terminal Safety** | Android field flags + URL/digit/mostly-caps guards in `Suggest.java`; no IDE profile or Markdown `` `code` `` guard | First-class `AppProfile::Bypass` (terminals, IDEs, passwords), `` `inline_code` ``, URLs, `ALL_CAPS`, `camelCase`/`iOS`, stretches (`soooo`) |
| **Vietnamese Support** | `VietTelexCombiner.kt` & `VNICombiner.kt` only; **no `vi_wordlist.combined.gz`**; **no official VI LM**; unvalidated `Telex.kt` (`#2421`); BS/Space/caps bugs (`#2018`, `#2019`, `#2013`, `#2015`) | `vi_lexicon.skdict` + runtime `fcitx5-lotus` `vietnamese.cm.dict`, `vi_telex.rs` Strategies 1–5 rescue, EN-sentence momentum shield, `1x BS` `telex_passthrough` |
| **Latency & Footprint** | Tens of ms per word (async coroutine with timeout fallback); ~24–40 MB model + KV cache; **QWERTY-gated** by default | ~1 us median (`< 1 ms` p99), synchronous, zero ML runtime |
| **Platform & License** | Android only · **FUTO Source First License 1.1-kb** (source-available, non-commercial modification only) | Linux (`fcitx5`) + Windows (TSF) · **GPL-3.0-or-later** |

---

## 3. Desktop Contextual Reranker Plan (`ContextScorer`)

### Why Invert FUTO's Pattern on Desktop

- **Discrete hardware switches:** Physical keyboards emit exact characters without `(x, y)` tap smear (`TokenMix`), and SmartKey Layer 1 already solves physical slips in ~1 us.
- **Silent commit without a 3-chip bar:** FUTO's generative beam search relies on 3 tappable chips to catch strange predictions. Desktop SmartKey commits silently on `Space`, so generative decoding would cause intolerable hallucinations.
- **Latency & license isolation:** Running `llama_decode` synchronously inside `fcitx5` causes Wayland/`uinput` key-ordering races, and FUTO's non-OSS license cannot enter `GPL-3.0` `smartkey-core`.

### Six Transferable Ideas to Adopt

1. **Sentence-level context ring buffer & prefix KV caching (`LanguageModel.kt`, `LanguageModel.cpp`):** Expand `SmartKeySession` from 1 `prev_word` to a ~16–20 committed-word ring buffer (trimmed at `.?!,`, falling back to last 5 words, reset on navigation/click/focus loss — zero `surroundingText` dependency). Unlocks `email form John -> from`, `going too -> to`, `out off -> of`, and `ther -> there | their`.
2. **Dual-engine consensus boost, shortcut veto, & lowercase tie-breaker (`LanguageModelFacilitator.kt`):** Boost candidates when FST and contextual scorer agree (`bothAlgorithmsCameToSameConclusion`), **veto** borderline Layer 1 or EN/VI rewrites (`is`/`í`, `has`/`há`) when sentence context favors the typed word (`scoreAtMost`), and prefer lowercase on casing ties (`bothAlgorithmsCameToSameConclusionButLowerCased`).
3. **Rolling multi-language clause confidence (`DictionaryFacilitatorImpl.java`):** Track consecutive committed words per language (`en`, `vi`, future `es`/`fr`) akin to `DictionaryGroup.mConfidence` (`1.0` vs `0.8`, scaling `binary_dict_result_weight` from `3.4` to `1.0` when bilingual) to generalize SmartKey's English-momentum shield.
4. **Personal-dictionary glossary conditioning (`LanguageModel.kt`):** Condition neural scoring on active `personal_dict` entries (via `(Glossary: ...)` prompt prefix or log-prob floor) so learned user jargon never gets overwritten.
5. **General space-split vs. single-word arbitration (`LanguageModelFacilitator.kt`):** Complement SmartKey's curated splitter (`ofthe`, `inbthe`) with length-ratio (`typed.len > ceil(cand.len * 1.5)`) and score-ratio arbitration for missed spaces (`thankyou`, `goodmorning`, `dontknow`), gated by code/identifier shields.
6. **Hard timeout circuit breaker (`LanguageModelFacilitator.kt`):** Track consecutive timeouts (`numConsecutiveTimeouts`) on any optional LM sidecar and trip a session circuit breaker back to ~1 us Layer 1 when exceeding a strict `10–15 ms` budget.

### Four FUTO Patterns Explicitly Rejected

- **On-device LoRA finetuning (`AdapterTrainer.kt`):** Heavy, opaque weight drift; `rules.toml` deterministic learning is inspectable and strictly better on desktop.
- **Unconstrained generative beam search (`PredictCorrection`, `NUM_RESULTS = 3`):** Restrict any desktop LM strictly to scoring SmartKey-vetted candidates.
- **Word-only `SuggestionBlacklist`:** SmartKey's pair-level `(typed, wrong_target)` blocklist is more precise (`fomr != foam` while keeping `fomr = form`).
- **Touchscreen `(x, y)` `TokenMix`:** Applies only to mobile soft-keyboard adapters, not physical switches.

### Three-Step Implementation Ladder

1. **Step A — `ContextScorer` seam & session context (`smartkey-core`, pure Rust):** Add the ~16–20 committed-word ring buffer and rolling per-language confidence tracker to `SmartKeySession`, plus `trait ContextScorer` (`score_candidates(recent_words, candidates) -> Vec<f32>`).
2. **Step B — Pruned n-gram baseline (pure Rust, mmap):** Benchmark a compact ~5–15 MB 3-gram/4-gram Kneser-Ney scorer (`< 50 us` synchronous) on English real-word confusions and EN/VI collisions before adding a neural runtime.
3. **Step C — Optional out-of-process GGUF sidecar (~15–36M params):** Run over a local Unix socket/pipe (keeping `-sys` C++ deps out of `smartkey-core`) only on the ~5–10% ambiguous/real-word tokens (~1–4 ms on AVX2 with prefix KV sharing, glossary conditioning, and a 10–15 ms circuit breaker).

---

## 4. Desktop AI & SymSpell / Spello / NeuSpell Positioning

- **Current desktop landscape:** macOS Sonoma runs a proprietary ~34M on-device Transformer system-wide (mangles code/CLI terms); Windows 11 TSF uses legacy statistical autocorrect with weak Win32/Electron coverage; Linux has no native silent neural autocorrect IME (`Espanso`, `fcitx5` spell, `quan-autocorrect`, `ibus-typing-booster`); Grammarly/LanguageTool are post-hoc popup/underline checkers.
- **Why SymSpell / Spello / NeuSpell are not substitutes:**
  - **SymSpell:** Precomputed delete-variant hash table solving only ~15% of SmartKey (the FST + Damerau–Levenshtein lookup layer); lacks code/terminal guards, physical keyboard physics, Backspace state machine, IME integration, and Vietnamese Telex.
  - **Spello:** Batch Python NLP library for chatbot/search queries, not keystroke-level OS IMEs.
  - **NeuSpell:** 2020 academic PyTorch toolkit (hundreds of MBs, 10–100+ ms/sentence, no KV cache, hallucination risk on silent commit).

---

## 5. Android Strategy & Five Hidden Code Traps

### Option Comparison

| Path | Pros | Cons / Blockers | Verdict |
| --- | --- | --- | --- |
| **Upstream PRs to `futo-org/android-keyboard`** | Reaches FUTO users if merged | `FUTO Source First 1.1-kb` vs `GPL-3.0`; `cla.futo.org` required; closed internal GitLab (`0/30` recent GitHub PRs merged); anti-AI PR rule; PR `#2038` precedent (closed external Undo PR). Only isolated manual Kotlin fixes in `combiners/vietnamese/` (`#2421`, `#2236`, `#2018`) have PR odds. | **Skip** for SmartKey learning; optional small Kotlin PR for `#2421` (`Telex.kt`). |
| **Thin separate FUTO fork (`futo-smartkey`)** | Immediate Transformer LM, `TokenMix`, swipe, and Whisper; 3 hooks add `rules.toml` learning + fix `#2421` | **Personal / free non-commercial only**; ineligible for F-Droid; one-way license wall; heavier C++ `ggml`/`llama.cpp` NDK build. Permitted only because `smartkey-core`/`smartkey-ffi` (`--no-default-features`) uses author-owned Rust with MIT/Apache-2.0 deps. | **Best personal daily-driver shortcut** if non-commercial is acceptable. |
| **Thin separate HeliBoard fork (`heliboard-smartkey`)** | Same **`GPL-3.0`** license (F-Droid eligible); mature AOSP `(x, y)` `liblatinime`; merges community PRs (`12/15` recent, including `BnKhiproCombiner`); faster Gradle + NDK build | Needs a ~200-LOC Vietnamese Telex `Combiner` (which upstream HeliBoard would likely merge) and lacks built-in LM/Whisper. | **Recommended open-source Android product**. |
| **`fcitx5-android` out-of-tree plugin APK** | Zero-fork addon loading self-signed native C++ plugins; reuses `adapters/fcitx5-smartkey` (WIP in [adapters/android-fcitx5/](../adapters/android-fcitx5/)) | No `(x, y)` touch hitbox (`ProximityInfo`), no glide/swipe, no voice input, swipe-delete bypasses `KeyEvent`, no built-in auto-cap/double-space period. | **Best for zero-fork validation / hardware keyboards**, weaker for thumb touch typing. |

### Thin "Bridge-Only" Fork Pattern (FUTO or HeliBoard)

Keep 99% of logic in `libsmartkey_ffi.so` (`cargo-ndk --no-default-features`) plus a standalone `SmartKeyBridge.kt`, adding 1–3 line hooks in 3–4 upstream files and a `.smartkey` `applicationId` suffix for side-by-side installs:

1. **Candidate filter/boost** (`LanguageModelFacilitator.kt` or `Suggest.kt`): drop pairs matching `smartkey_engine_is_pair_blocked(...)` and inject `[corrections]` from `rules.toml`.
2. **Commit & Backspace hooks** (`InputLogic.java`): wire commit, undo, manual-fix, and untouched-commit transitions.
3. **Vietnamese Telex combiner** (`VietTelexCombiner.kt`): delegate composition/passthrough to validated `vi_telex` logic instead of FUTO's broken `Telex.kt`.

### Five Non-Obvious Traps Found in Upstream Android Code

1. **`Combiner` Backspace bug, empty-buffer freeze, & `InputPointers` desync (FUTO & HeliBoard):**
   - FUTO `VietTelexCombiner.kt` (`#2018`) stores raw ASCII (`"hasf"` for `"hà"`) and runs `buffer.setLength(buffer.length - 1)` on delete, erasing tone keystrokes instead of composed characters.
   - Deleting the last character in AOSP `CombinerChain` sticks composing state (`#2017` / Firefox URL bar) unless the combiner emits a synthetic Space+Delete chain (used by HeliBoard's `HangulCombiner` and `BnKhiproCombiner`).
   - `WordComposer.java:202-228` appends `(x, y)` at `newIndex = size()` (composed codepoint length) for every consumed modifier key (`s`, `f`, `e`, `w`), desynchronizing spatial tap pointers.
2. **FUTO's C++ Transformer strips all Vietnamese diacritics (FUTO-only):**
   - `org_futo_inputmethod_latin_xlm_LanguageModel.cpp:1044` skips any codepoint outside `[a-zA-Z0-9]` when building `TokenMix`, turning `"có"` into `"c"` and `"í"` into `""`.
   - `LanguageModelFacilitator.kt:480` also disables the Transformer on layouts with extra letter keys unless `AllowTransformerOnNonQWERTYLayouts` is enabled.
3. **Missing `main_vi.dict` causes English autocorrect to hijack Vietnamese (FUTO & HeliBoard):**
   - Without a compiled `main_vi.dict` (built via AOSP `dicttool`/`makedict` from SmartKey's syllable list), `DictionaryGroup.mConfidence` stays `0` for Vietnamese and autocorrects valid Vietnamese syllables into English (`em -> me`, `anh -> and`, `co -> so`, `an -> and`).
4. **`InputLogic.revertCommit()` + `mIsResumed` breaks stateless `smartkey_mobile_on_*` hooks (FUTO & HeliBoard):**
   - The existing stateless hooks in [smartkey.h](../crates/smartkey-ffi/include/smartkey.h) break on AOSP's `revertCommit()`: calling `smartkey_mobile_on_undo_keep` on revert shields `"fomr"` before knowing if the user will keep `"fomr"` or edit it to `"form"` (triangle repair).
   - Backspacing into a committed typo sets `mIsResumed = true` and discards the original committed word before `BS -> fix -> Space` runs.
   - **Required `smartkey-ffi` fix:** Add stateful `on_revert_started(raw, rejected)` and `on_word_resumed(orig_committed)` transitions on `SmartKeySession` so Rust resolves Keep vs. Triangle-Fix vs. Manual-Fix at the next commit boundary.
5. **Android 13+ Scoped Storage blocks `rules.toml` sync (FUTO & HeliBoard):**
   - Neither keyboard has storage/network permissions, trapping `rules.toml` in private `filesDir` inaccessible to Syncthing. Expose a small `DocumentsProvider` (~80 LOC Kotlin, matching `fcitx5-android`) or SAF mirror.

---

## 6. Next Steps to Continue

Pick the active workstream and proceed in order:

- **If continuing Desktop Reranker:** Start with **Step A** in `crates/smartkey-core` (`SmartKeySession` 16–20 word ring buffer + rolling `en`/`vi` confidence + `ContextScorer` trait), then benchmark **Step B** (mmap Kneser-Ney 3/4-gram) against `corpus_eval` and a real-word English confusion set.
- **If continuing Android:**
  1. Decide between **HeliBoard fork (`GPL-3.0`)**, **private FUTO fork (non-commercial)**, or finishing the existing **`fcitx5-android` plugin** in [adapters/android-fcitx5/](../adapters/android-fcitx5/).
  2. Add `on_revert_started` / `on_word_resumed` stateful transitions to `SmartKeySession` and `smartkey.h`.
  3. Build `main_vi.dict` + a clean `VietTelexCombiner` (or `vi_telex` FFI bridge) and add the `DocumentsProvider` for `rules.toml`.
- **If filing an optional upstream FUTO PR:** Fix `#2421` (initial/rhyme validation in `Telex.kt`), `#2018` (composed-char delete), and `#2017` (Space+Delete empty exit) manually in Kotlin inside `combiners/vietnamese/` with a signed `cla.futo.org`.
