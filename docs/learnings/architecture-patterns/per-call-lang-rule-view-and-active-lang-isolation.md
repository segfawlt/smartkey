---
title: Per-Call LangRuleView and Active-Language Learner Isolation
category: architecture-patterns
module: crates/smartkey-core/src/store.rs
tags: [store, learner, session, multi-lang, guard2, architecture]
problem_type: design-decision
date: 2026-12-06
---

# Per-Call `LangRuleView` and Active-Language Learner Isolation

## Context

`SmartKeyEngine` shares one `RuleStore` across all open windows and sessions, while read-only candidate APIs (`suggest_composing_candidates`, `filter_and_rerank_candidates`) take `&SmartKeyEngine`. Meanwhile, `record_manual_edit` previously redirected any English manual edit containing a non-ASCII letter into `[lang.vi.corrections]` with `active_lex = None`.

## Guidance

1. **Read rules through `RuleStore::view_for(lang)` (`LangRuleView<'a>`):** Never rely on `RuleStore.active_lang` for `&SmartKeyEngine` lookups, and scope `session_shielded_words` by `(lang, lower_word)`. Keep `impl UserRuleView for RuleStore` delegating to `self.view_for(self.active_lang.as_str())` for existing callers.
2. **Keep manual edits in the active keyboard language:** Do not reroute non-ASCII targets from `"en"` to `"vi"` in `record_manual_edit`, and always keep `active_lex = lexicon` so `TargetNotValidWord` and Guard 2 (`is_lexicon_known_word`) remain active.
3. **Never check `has_any_vietnamese_rune` as a language proxy:** Characters like `'é'` (`"café"`, `"résumé"`) belong to both Vietnamese and Latin-1 European loanwords.

## Why This Matters

- Mutating `active_lang` on `&mut SmartKeyEngine` leaves multi-window sessions and `&SmartKeyEngine` candidate lookups reading stale rules from whichever window processed the last keystroke.
- Routing `"en"` non-ASCII fixes to `"vi"` saved `"cafee" -> "café"` under `[lang.vi.corrections]` (never queried in English) and set `active_lex = None`, letting `"resume" -> "résumé"` bypass Guard 2 valid-word protection.

## When to Apply

Apply `store.view_for(session.lang.as_str())` whenever a session evaluates, explains, or reranks tokens against a shared engine, and keep learner language scoping aligned with the session's active `LangId`.

## Examples

- `crates/smartkey-core/src/store.rs`: `LangRuleView<'a>` implements `UserRuleView` using explicit `self.lang` and `(self.lang, word)` session shields.
- `crates/smartkey-core/src/session.rs`: `evaluate_token_for_lang_with_config`, `explain_token_for_lang_with_config`, `suggest_composing_candidates`, and `filter_and_rerank_candidates` pass `self.lang.as_str()`.
- `crates/smartkey-core/tests/learning_eval.rs`: verifies `"cafee" -> "café"` graduates in `"en"` while `"resume" -> "résumé"` stays blocked by Guard 2.

## References

0
