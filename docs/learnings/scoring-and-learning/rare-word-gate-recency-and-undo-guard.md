# Rare-Word Gate, Recency Cache, and Undo Cooldown

Durable lessons from the rare-word gate, recency cache, and undo guard handoff:

- Gate cased-only tokens behind `FLAG_CASED_ONLY` and a two-tier rare-word threshold so valid proper nouns stay untouched while common slips still fix.
- Keep a 512-word in-RAM `RecentWordCache` to bias repeated session words without polluting persistent `personal_dict` state.
- Apply an ambiguous third-word cooldown after undo edits and split `unfixed_unknown_counts` away from graduation counters.
- Version optional binary payloads cleanly using `.skdict` v3 TLV tags, `SKNC` v1, and `SKGB` v2 under a closed Path B allowlist.
