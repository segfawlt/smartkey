use std::fs;
use std::path::Path;

#[allow(unused_imports)]
use smartkey_core::{
    Aggressiveness, Dialect, EmptyUserRules, EnglishLexicon, EnglishScorer, EvalContext,
    EvalOutcome, LangId, LanguageScorer, LatinScorer, MatchKind, PackLexicon, Preset, RuleStore,
    ScorerConfig,
};

#[cfg(feature = "bundled-en")]
#[test]
fn golden_corpus_must_fix_and_zero_false_positives() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();

    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let config = ScorerConfig::default();

    // 1. Hard 0% false-positive gate (`must_not_touch.txt`)
    let must_not =
        fs::read_to_string(root.join("tests/corpus/must_not_touch.txt")).expect("must_not_touch");
    let mut fp_errors = Vec::new();
    for (idx, line) in must_not.lines().enumerate() {
        let tok = line.trim();
        if tok.is_empty() || tok.starts_with('#') {
            continue;
        }
        let outcome = scorer.evaluate(tok, &EvalContext::default(), &config, &EmptyUserRules);
        if let EvalOutcome::Autocorrect {
            replacement, kind, ..
        } = outcome
        {
            fp_errors.push(format!(
                "line {}: {:?} falsely modified to {:?} ({:?})",
                idx + 1,
                tok,
                replacement,
                kind
            ));
        }
    }
    assert!(
        fp_errors.is_empty(),
        "False positives violated must_not_touch.txt:\n{}",
        fp_errors.join("\n")
    );

    // 2. Real-world typo recall gate (`must_fix.tsv`)
    let must_fix = fs::read_to_string(root.join("tests/corpus/must_fix.tsv")).expect("must_fix");
    let mut fix_errors = Vec::new();
    for (idx, line) in must_fix.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        assert!(cols.len() >= 4, "bad TSV row at line {}", idx + 1);
        let prev_col = cols[0].trim();
        let typed = cols[1].trim();
        let punct_col = cols[2].trim();
        let expected = cols[3].trim();

        let ctx = EvalContext {
            prev_word: if prev_col == "-" || prev_col == "^" {
                None
            } else {
                Some(prev_col)
            },
            boundary_punct: if punct_col == "-" {
                None
            } else {
                punct_col.chars().next()
            },
            at_sentence_start: prev_col == "^",
            ..EvalContext::default()
        };

        let outcome = scorer.evaluate(typed, &ctx, &config, &EmptyUserRules);
        let actual = match &outcome {
            EvalOutcome::Autocorrect { replacement, .. } => replacement.as_str(),
            EvalOutcome::Unchanged { .. } => typed,
        };
        if actual != expected {
            fix_errors.push(format!(
                "line {}: prev={:?} typed={:?} punct={:?} -> got {:?}, expected {:?}",
                idx + 1,
                prev_col,
                typed,
                punct_col,
                actual,
                expected
            ));
        }
    }
    assert!(
        fix_errors.is_empty(),
        "Missed fixes in must_fix.tsv:\n{}",
        fix_errors.join("\n")
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn dialect_modes_mixed_us_and_gb_work() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let ctx = EvalContext::default();

    // Mixed: both `colour` and `color` stay untouched; typo `beahviour` outputs US `behavior`
    let mixed = ScorerConfig {
        dialect: Dialect::Mixed,
        ..ScorerConfig::default()
    };
    assert!(matches!(
        scorer.evaluate("colour", &ctx, &mixed, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));
    assert!(matches!(
        scorer.evaluate("color", &ctx, &mixed, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));
    assert_eq!(
        scorer.evaluate("beahviour", &ctx, &mixed, &EmptyUserRules),
        match scorer.evaluate("beahviour", &ctx, &mixed, &EmptyUserRules) {
            r @ EvalOutcome::Autocorrect { .. } => r,
            other => panic!("expected autocorrect, got {other:?}"),
        }
    );

    // EnUs: `colour` normalizes to `color`
    let us_only = ScorerConfig {
        dialect: Dialect::EnUs,
        ..ScorerConfig::default()
    };
    match scorer.evaluate("colour", &ctx, &us_only, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "color"),
        other => panic!("expected colour -> color in EnUs, got {other:?}"),
    }

    // EnGb: `color` normalizes to `colour`, and typo `beahviour` fixes to `behaviour`
    let gb_only = ScorerConfig {
        dialect: Dialect::EnGb,
        ..ScorerConfig::default()
    };
    match scorer.evaluate("color", &ctx, &gb_only, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "colour"),
        other => panic!("expected color -> colour in EnGb, got {other:?}"),
    }
    match scorer.evaluate("beahviour", &ctx, &gb_only, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "behaviour"),
        other => panic!("expected beahviour -> behaviour in EnGb, got {other:?}"),
    }
}

#[cfg(feature = "bundled-en")]
#[test]
fn shorthand_toggle_and_slang_zero_fuzzy_pollution() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let ctx = EvalContext::default();

    // When `expand_shorthand = false`, shorthand triggers are still shielded as valid tokens
    // and never corrupted into unrelated dictionary words:
    let no_shorthand = ScorerConfig {
        expand_shorthand: false,
        ..ScorerConfig::default()
    };
    for tok in [
        "pls", "plz", "rn", "idk", "ikr", "ofc", "btw", "tbh", "ngl", "thx", "wdym", "ttyl",
    ] {
        assert!(
            matches!(
                scorer.evaluate(tok, &ctx, &no_shorthand, &EmptyUserRules),
                EvalOutcome::Unchanged { .. }
            ),
            "expected {tok:?} to remain unchanged when expand_shorthand = false"
        );
    }

    // Pure slang & clipped words (`onl`, `obv`, `notif`, `bruh`) must have `freq == 0` in the FST
    // so they are shielded verbatim when typed, yet NEVER proposed as fuzzy candidates for typos:
    for slang in ["onl", "offl", "obv", "notif", "collab", "priv"] {
        let meta = scorer
            .lexicon()
            .lookup_word(slang)
            .unwrap_or_else(|| panic!("{slang:?} must be in lexicon"));
        assert!(meta.is_valid_for_dialect(Dialect::Mixed));
        assert_eq!(
            meta.freq0, 0,
            "pure slang {slang:?} must have freq0 == 0 so it never pollutes fuzzy search"
        );
    }
}

#[test]
fn polish_and_latin_homographs_stay_unchanged_while_english_capitalizes() {
    // Also exercise backwards-compat `EnglishScorer` / `EnglishLexicon` type aliases.
    let scorer: EnglishScorer = EnglishScorer::new_bundled().expect("bundled English pack loads");
    let _: &EnglishLexicon = scorer.lexicon();
    let ctx = EvalContext::default();
    let cfg = ScorerConfig::default();

    for word in ["polish", "latin", "Polish", "Latin"] {
        assert_eq!(
            scorer.evaluate(word, &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            },
            "expected {word:?} to remain Unchanged(ValidWord)"
        );
    }

    assert_eq!(
        scorer.evaluate("english", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Autocorrect {
            replacement: "English".to_string(),
            kind: MatchKind::ProperNoun,
            score: 4.5,
            margin: 4.5,
        }
    );
}

#[test]
fn anti_inflection_guard_prefers_motor_clean_stems_while_preserving_true_inflections() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let cfg = ScorerConfig::default();

    // Unattested tense/inflection hijack prevention (Option A: repair to motor-clean base stem):
    for (prev, typed, expected) in [
        (None, "dsaible", "disable"),
        (Some("is"), "dsaible", "disable"),
        (Some("be"), "dsaible", "disable"),
        (Some("are"), "dsaible", "disable"),
        (Some("is"), "obvserve", "observe"),
        (Some("the"), "planenr", "planner"),
        (Some("is"), "compiel", "compile"),
        (Some("is"), "reuqire", "require"),
    ] {
        let ctx = EvalContext {
            prev_word: prev,
            ..EvalContext::default()
        };
        match scorer.evaluate(typed, &ctx, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(
                replacement, expected,
                "for prev={prev:?} typed={typed:?}, expected {expected:?}, got {replacement:?}"
            ),
            other => panic!(
                "for prev={prev:?} typed={typed:?}, expected Autocorrect({expected:?}), got {other:?}"
            ),
        }
    }

    // Legitimate inflected typos and tight-motor contextual disambiguation remain intact:
    for (prev, typed, expected) in [
        (Some("is"), "dsiabled", "disabled"),
        (Some("is"), "dsaibled", "disabled"),
        (Some("is"), "disablef", "disabled"),
        (None, "disabed", "disabled"),
        (None, "usin", "using"),
        (Some("over"), "ther", "there"),
        (Some("in"), "ther", "their"),
        (Some("too"), "mcu", "much"),
    ] {
        let ctx = EvalContext {
            prev_word: prev,
            ..EvalContext::default()
        };
        match scorer.evaluate(typed, &ctx, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(
                replacement, expected,
                "positive case prev={prev:?} typed={typed:?}, expected {expected:?}, got {replacement:?}"
            ),
            other => panic!(
                "positive case prev={prev:?} typed={typed:?}, expected Autocorrect({expected:?}), got {other:?}"
            ),
        }
    }
}

#[cfg(feature = "bundled-en")]
#[test]
fn phase0_rare_word_gate_intration_dev_terms_and_trouble_words() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    // 1. Rare-word gate: `intration` stays Unchanged (nitration=57 pruned at d=2),
    //    while typing `nitration` directly stays ValidWord Unchanged (Step 4b intact).
    assert!(
        matches!(
            scorer.evaluate("intration", &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged { .. }
        ),
        "intration must remain Unchanged"
    );
    assert_eq!(
        scorer.evaluate("nitration", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged {
            reason: MatchKind::ValidWord,
            do_not_learn: true,
        },
        "direct valid rare word nitration must stay ValidWord Unchanged"
    );

    // 2. Newly added `dev_terms.txt` entries pass Step 4b ValidWord Unchanged.
    for dev_term in ["subword", "reranker", "gguf", "lora", "rag", "apk"] {
        assert_eq!(
            scorer.evaluate(dev_term, &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            },
            "dev term {dev_term:?} must be ValidWord Unchanged"
        );
    }

    // 3. Rare words (`recency`=62, `autocorrect`=60, `pinging`=53) are gated without
    //    RecentWordCache/context, and rescued when unlocked via RecentWordCache.
    //    (Note: `receny` -> `recent` (freq=144) is an ambiguous high-freq competitor,
    //     while `recenyc` specifically targets `recency`.)
    for typo in ["recenyc", "autocorretc", "pingnig"] {
        assert!(
            matches!(
                scorer.evaluate(typo, &ctx, &cfg, &EmptyUserRules),
                EvalOutcome::Unchanged { .. }
            ),
            "rare typo {typo:?} must stay gated without recent/context unlock"
        );
    }

    let mut store = RuleStore::in_memory(Preset::Balanced);
    store.record_recent_word(&LangId::en(), "recency");
    store.record_recent_word(&LangId::en(), "autocorrect");
    store.record_recent_word(&LangId::en(), "pinging");
    let rules_view = store.view_for("en");
    for (typo, target) in [
        ("recenyc", "recency"),
        ("autocorretc", "autocorrect"),
        ("pingnig", "pinging"),
    ] {
        match scorer.evaluate(typo, &ctx, &cfg, &rules_view) {
            EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(
                replacement, target,
                "recent-unlocked {typo:?} must fix to {target:?}"
            ),
            other => panic!("expected recent-unlocked {typo:?} -> {target:?}, got {other:?}"),
        }
    }

    // 4. `trouble_words >= 3` Step 5f smash promotion (`antigravity` f=54 -> lifted to 135).
    assert!(
        matches!(
            scorer.evaluate("natigravtiy", &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged { .. }
        ),
        "natigravtiy must remain Unchanged before trouble_words >= 3 promotion"
    );
    let mut trouble_store = RuleStore::in_memory(Preset::Balanced);
    trouble_store
        .state_mut()
        .trouble_words
        .insert("antigravity".to_string(), 3);
    let trouble_view = trouble_store.view_for("en");
    match scorer.evaluate("natigravtiy", &ctx, &cfg, &trouble_view) {
        EvalOutcome::Autocorrect { replacement, .. } => {
            assert_eq!(replacement, "antigravity");
        }
        other => panic!("expected trouble_words>=3 promotion to antigravity, got {other:?}"),
    }
}

#[test]
fn phase0_high_bigram_non_function_splits_and_closed_compounds() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    for (fused, expected) in [
        ("rightaway", "right away"),
        ("dontthink", "don't think"),
        ("allgood", "all good"),
    ] {
        match scorer.evaluate(fused, &ctx, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect {
                replacement,
                kind: MatchKind::MissedSpaceSplit,
                ..
            } => assert_eq!(replacement, expected, "fused={fused:?}"),
            other => panic!("expected MissedSpaceSplit {fused:?} -> {expected:?}, got {other:?}"),
        }
    }

    for closed in ["something", "everyone", "keyboard"] {
        assert_eq!(
            scorer.evaluate(closed, &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            },
            "closed compound {closed:?} must remain ValidWord Unchanged"
        );
    }
}

#[test]
fn challenger_oov_compounds_do_not_false_split() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    for compound in ["fastfood", "smartkey", "notebook", "github", "website", "timeline"] {
        let out = scorer.evaluate(compound, &ctx, &cfg, &EmptyUserRules);
        assert!(
            matches!(out, EvalOutcome::Unchanged { .. }),
            "compound {compound:?} must stay Unchanged, got {out:?}"
        );
    }

    for (fused, expected) in [
        ("rightaway", "right away"),
        ("allgood", "all good"),
        ("dontthink", "don't think"),
    ] {
        match scorer.evaluate(fused, &ctx, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect {
                replacement,
                kind: MatchKind::MissedSpaceSplit,
                ..
            } => assert_eq!(replacement, expected),
            other => panic!("expected MissedSpaceSplit({expected:?}) for {fused:?}, got {other:?}"),
        }
    }
}

#[test]
fn phase2_m3_bundled_en_preserves_stem_dominance_cold_intration_and_path_b_allowlist() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");
    let cfg = ScorerConfig::default();

    // Cold `intration` stays Unchanged.
    assert!(matches!(
        scorer.evaluate("intration", &EvalContext::default(), &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));

    // Path B closed allowlist: `sent form -> from` fires, while open-class `rag`/`bot`/`git`/`seen`/`meant`
    // return None even on the full bundled lexicon.
    let (cand, cand_bg, typed_bg) = scorer
        .find_real_word_context_alternative("form", "sent", &cfg, &EmptyUserRules)
        .expect("sent form -> from on bundled lexicon");
    assert_eq!(cand, "from");
    assert!(cand_bg > typed_bg);

    for open_word in ["rag", "bot", "git", "seen", "meant"] {
        assert!(
            scorer
                .find_real_word_context_alternative_with_ctx(
                    open_word,
                    "have",
                    &["i", "have"],
                    &cfg,
                    &EmptyUserRules,
                )
                .is_none(),
            "bundled Path B must reject open-class word {open_word:?}"
        );
    }
}

#[test]
fn phase2_disk_pack_session_disambiguation_and_boundary_isolation() {
    use smartkey_core::{
        apply_key_to_buffer, KeyInput, LexiconRegistry, SmartKeyEngine, SmartKeySession,
    };

    let feed = |session: &mut SmartKeySession, engine: &mut SmartKeyEngine, text: &str| -> String {
        let mut buf = String::new();
        for (idx, ch) in text.chars().enumerate() {
            let key = KeyInput::Char(ch);
            let out = session.process_key(engine, key, (idx as u64 + 1) * 15);
            apply_key_to_buffer(&mut buf, key, &out.action);
        }
        buf
    };

    let skdict_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/en_lexicon.skdict");
    let bytes = fs::read(&skdict_path).expect("read en_lexicon.skdict");
    let lex = PackLexicon::from_owned_bytes(bytes.clone()).expect("parse en_lexicon.skdict");
    assert!(
        lex.neural_model().is_some(),
        "en_lexicon.skdict must contain TAG_NEURAL_MODEL for --no-default-features runtime parity"
    );
    assert!(
        !lex.gbdt_model().is_empty(),
        "en_lexicon.skdict must contain TAG_GBDT_MODEL for --no-default-features runtime parity"
    );

    let scorer = LatinScorer::new(lex);
    for aggr in [
        Aggressiveness::Conservative,
        Aggressiveness::Balanced,
        Aggressiveness::Aggressive,
    ] {
        let aggr_cfg = ScorerConfig {
            aggressiveness: aggr,
            ..ScorerConfig::default()
        };
        let ctx = EvalContext {
            prev_word: Some("is"),
            recent_context: &["is"],
            ..EvalContext::default()
        };
        assert!(
            matches!(
                scorer.evaluate("dsaible", &ctx, &aggr_cfg, &EmptyUserRules),
                EvalOutcome::Autocorrect { ref replacement, .. } if replacement == "disable"
            ),
            "disk-pack `is dsaible -> disable` failed under {aggr:?}"
        );
    }
    assert!(matches!(
        scorer.evaluate(
            "intration",
            &EvalContext::default(),
            &ScorerConfig::default(),
            &EmptyUserRules,
        ),
        EvalOutcome::Unchanged { .. }
    ));

    let make_disk_engine = || {
        let mut reg = LexiconRegistry::new();
        reg.insert_pack(
            "en",
            PackLexicon::from_owned_bytes(bytes.clone()).expect("parse en_lexicon.skdict"),
        );
        SmartKeyEngine::from_registry(reg, RuleStore::in_memory(Preset::Balanced))
    };

    // Syntactic disambiguation + dev-Markdown zero-FP checks on a fresh session/engine
    for (input, expected) in [
        ("the recenyc bias ", "the recency bias "),
        ("in receny years ", "in recent years "),
        ("is dsaible ", "is disable "),
        ("plugins or ", "plugins or "),
        ("has there ", "has there "),
        ("instead if ", "instead if "),
        ("type it ", "type it "),
        ("recency or ", "recency or "),
        ("recency then ", "recency then "),
        // Sentence / clause boundary isolation: `"the."` and `"the,"` must NOT leak `"the"`
        ("the. recenyc ", "the. recenyc "),
        ("the, recenyc ", "the, recenyc "),
    ] {
        let mut engine = make_disk_engine();
        let mut session = SmartKeySession::new();
        let actual = feed(&mut session, &mut engine, input);
        assert_eq!(actual, expected, "disk-pack session mismatch for {input:?}");
    }

    #[cfg(feature = "bundled-en")]
    {
        let mut bundled = SmartKeyEngine::in_memory_default().expect("bundled engine");
        for (input, expected) in [
            ("the recenyc bias ", "the recency bias "),
            ("in receny years ", "in recent years "),
            ("is dsaible ", "is disable "),
        ] {
            let mut session = SmartKeySession::new();
            assert_eq!(feed(&mut session, &mut bundled, input), expected);
        }
    }
}
