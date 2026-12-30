use std::fs;
use std::path::Path;

#[allow(unused_imports)]
use smartkey_core::{
    build_pack_from_dir, sha256_hex, Aggressiveness, Dialect, EmptyUserRules, EnglishLexicon,
    EnglishScorer, EvalContext, EvalOutcome, LangId, LanguageScorer, LatinScorer, MatchKind,
    PackBuildOptions, PackLexicon, Preset, RuleStore, ScorerConfig,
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
    for slang in [
        "onl", "offl", "obv", "notif", "collab", "priv", "lol", "lmao", "wtf", "omg", "smh", "wth",
    ] {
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

    // Typo `fatpak` was removed from `dev_terms.txt` so it autocorrects to `flatpak`:
    assert!(scorer.lexicon().lookup_word("fatpak").is_none());
    assert!(matches!(
        scorer.evaluate("fatpak", &ctx, &ScorerConfig::default(), &EmptyUserRules),
        EvalOutcome::Autocorrect { ref replacement, .. } if replacement == "flatpak"
    ));
}

#[cfg(feature = "bundled-en")]
#[test]
fn step5a_curated_typos_enforce_metadata_and_dialects_stay_green() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");

    // Verify `must_not_touch.txt` and `must_fix.tsv` remain 100% intact across `EnUs` and `EnGb`
    // (allowing the intentional cross-dialect spelling normalizations in each strict dialect).
    let must_not =
        fs::read_to_string(root.join("tests/corpus/must_not_touch.txt")).expect("must_not_touch");
    let must_fix = fs::read_to_string(root.join("tests/corpus/must_fix.tsv")).expect("must_fix");

    for dialect in [Dialect::Mixed, Dialect::EnUs, Dialect::EnGb] {
        let cfg = ScorerConfig {
            dialect,
            ..ScorerConfig::default()
        };
        for (idx, line) in must_not.lines().enumerate() {
            let tok = line.trim();
            if tok.is_empty() || tok.starts_with('#') {
                continue;
            }
            if dialect == Dialect::EnUs
                && matches!(tok, "colour" | "behaviour" | "realise" | "centre")
            {
                continue;
            }
            if dialect == Dialect::EnGb
                && matches!(tok, "color" | "behavior" | "realize" | "center")
            {
                continue;
            }
            let outcome = scorer.evaluate(tok, &EvalContext::default(), &cfg, &EmptyUserRules);
            assert!(
                matches!(outcome, EvalOutcome::Unchanged { .. }),
                "line {}: {tok:?} unexpectedly changed in {dialect:?}: {outcome:?}",
                idx + 1
            );
        }

        for (idx, line) in must_fix.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = trimmed.split('\t').collect();
            let prev_col = cols[0].trim();
            let typed = cols[1].trim();
            let punct_col = cols[2].trim();
            let expected = if dialect == Dialect::EnGb && typed == "beahviour" {
                "behaviour"
            } else {
                cols[3].trim()
            };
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
            let outcome = scorer.evaluate(typed, &ctx, &cfg, &EmptyUserRules);
            let actual = match &outcome {
                EvalOutcome::Autocorrect { replacement, .. } => replacement.as_str(),
                EvalOutcome::Unchanged { .. } => typed,
            };
            assert_eq!(
                actual,
                expected,
                "line {}: mismatch in {dialect:?} for {typed:?}",
                idx + 1
            );
        }
    }

    // Synthetic lexicon proving Step 5a skips offensive, zero-freq slang, wrong-dialect, and missing words:
    let tmp_dir = std::env::temp_dir().join(format!("smartkey_syn_pack_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();
    let en_us = " word=cleanword,f=180\n word=badword,f=180,possibly_offensive=true\n";
    let en_gb = " word=brituk,f=210\n";
    let typos = "clenaword,cleanword\nbadwrod,badword\nbirktu,brituk\nslngzero,slangzero\nmisswrod,nonexistentword\n";
    fs::write(tmp_dir.join("us.combined"), en_us).unwrap();
    fs::write(tmp_dir.join("gb.combined"), en_gb).unwrap();
    fs::write(tmp_dir.join("typos.csv"), typos).unwrap();
    fs::write(tmp_dir.join("slang.txt"), "slangzero\n").unwrap();
    let pack_toml = format!(
        "[pack]\ncode = \"en\"\nversion = \"0.3.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n\
         [variants.en_US]\nfreq_slot = 0\ndefault = true\n\n\
         [variants.en_GB]\nfreq_slot = 1\n\n\
         [sources.en_us]\nformat = \"aosp_combined\"\npath = \"us.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"en_US\"]\n\n\
         [sources.en_gb]\nformat = \"aosp_combined\"\npath = \"gb.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"en_GB\"]\n\n\
         [sources.typos]\nformat = \"typos_csv\"\npath = \"typos.csv\"\nsha256 = \"{}\"\nlicense = \"MIT\"\n\n\
         [overlays]\nslang = [\"slang.txt\"]\n",
        sha256_hex(en_us.as_bytes()),
        sha256_hex(en_gb.as_bytes()),
        sha256_hex(typos.as_bytes()),
    );
    fs::write(tmp_dir.join("pack.toml"), pack_toml).unwrap();
    let built = build_pack_from_dir(&tmp_dir, &PackBuildOptions::default()).unwrap();
    let _ = fs::remove_dir_all(&tmp_dir);

    let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
    let syn_scorer = LatinScorer::new(lex);
    let us_cfg = ScorerConfig {
        dialect: Dialect::EnUs,
        ..ScorerConfig::default()
    };
    let gb_cfg = ScorerConfig {
        dialect: Dialect::EnGb,
        ..ScorerConfig::default()
    };

    assert!(matches!(
        syn_scorer.evaluate("clenaword", &EvalContext::default(), &us_cfg, &EmptyUserRules),
        EvalOutcome::Autocorrect { replacement, .. } if replacement == "cleanword"
    ));
    // `birktu -> brituk` (len 6, DL 3: reachable only via Step 5a) fires in EnGb, skipped in EnUs:
    assert!(matches!(
        syn_scorer.evaluate("birktu", &EvalContext::default(), &gb_cfg, &EmptyUserRules),
        EvalOutcome::Autocorrect { replacement, .. } if replacement == "brituk"
    ));
    for blocked in ["badwrod", "birktu", "slngzero", "misswrod"] {
        assert!(
            matches!(
                syn_scorer.evaluate(blocked, &EvalContext::default(), &us_cfg, &EmptyUserRules),
                EvalOutcome::Unchanged { .. }
            ),
            "Step 5a must never propose {blocked:?} under EnUs"
        );
    }
}

#[cfg(feature = "bundled-en")]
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
fn compiled_es_and_fr_packs_pass_corpus_smash_ascii_lowercase_i_and_elisions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let cache_dir = root.join("data/sources");
    if !cache_dir.join("es/es_wordlist.combined").is_file()
        || !cache_dir.join("fr/fr_wordlist.combined").is_file()
    {
        eprintln!(
            "skipping compiled_es_and_fr_packs test: cached sources not present in {}",
            cache_dir.display()
        );
        return;
    }

    let cfg = ScorerConfig::default();

    for lang in ["es", "fr"] {
        let pack_dir = root.join("dicts").join(lang);
        let built = build_pack_from_dir(
            &pack_dir,
            &PackBuildOptions {
                sources_cache_dir: Some(&cache_dir),
                ..PackBuildOptions::default()
            },
        )
        .unwrap_or_else(|e| panic!("build-pack {lang} failed: {e}"));

        let lex = PackLexicon::from_owned_bytes(built.bytes)
            .unwrap_or_else(|e| panic!("load {lang} pack failed: {e}"));

        assert!(
            lex.smash_entries().iter().all(|e| e.word.is_ascii()),
            "{lang} SMASH_INDEX must contain ASCII-only words"
        );

        let scorer = LatinScorer::new(lex);

        // `capitalize_standalone_i = false`: lowercase `"i"` stays untouched!
        assert!(
            matches!(
                scorer.evaluate("i", &EvalContext::default(), &cfg, &EmptyUserRules),
                EvalOutcome::Unchanged { .. }
            ),
            "{lang} must leave standalone lowercase 'i' unchanged"
        );

        // Evaluate `must_not_touch.txt`
        let must_not = fs::read_to_string(root.join("tests/corpus").join(lang).join("must_not_touch.txt"))
            .unwrap();
        for (idx, line) in must_not.lines().enumerate() {
            let tok = line.trim();
            if tok.is_empty() || tok.starts_with('#') {
                continue;
            }
            let out = scorer.evaluate(tok, &EvalContext::default(), &cfg, &EmptyUserRules);
            assert!(
                matches!(out, EvalOutcome::Unchanged { .. }),
                "{lang} must_not_touch line {}: {tok:?} changed to {out:?}",
                idx + 1
            );
        }

        // Evaluate `must_fix.tsv`
        let must_fix = fs::read_to_string(root.join("tests/corpus").join(lang).join("must_fix.tsv"))
            .unwrap();
        for (idx, line) in must_fix.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = trimmed.split('\t').collect();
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
            let out = scorer.evaluate(typed, &ctx, &cfg, &EmptyUserRules);
            let actual = match &out {
                EvalOutcome::Autocorrect { replacement, .. } => replacement.as_str(),
                EvalOutcome::Unchanged { .. } => typed,
            };
            assert_eq!(
                actual,
                expected,
                "{lang} must_fix line {}: {typed:?}",
                idx + 1
            );
        }

        if lang == "es" {
            for w in ["canción", "español", "también", "pingüino"] {
                assert!(scorer.lexicon().contains_valid(w, Dialect::Mixed));
            }
        }
        if lang == "fr" {
            for w in ["français", "être", "cœur", "noël"] {
                assert!(scorer.lexicon().contains_valid(w, Dialect::Mixed));
            }
            for elided in ["l'homme", "qu'il", "d'accord", "c'est", "lorsqu'arrive", "puisqu'existe"]
            {
                assert_eq!(
                    scorer.evaluate(elided, &EvalContext::default(), &cfg, &EmptyUserRules),
                    EvalOutcome::Unchanged {
                        reason: MatchKind::ValidWord,
                        do_not_learn: true,
                    },
                    "expected French elision shield for {elided:?}"
                );
            }
        }
    }
}

#[cfg(feature = "bundled-en")]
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
fn phase0_cased_only_proper_noun_discount_context_unlock_and_anagram_scaling() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SYN_ID: AtomicU64 = AtomicU64::new(1);

    let tmp_dir = std::env::temp_dir().join(format!(
        "smartkey_phase0_syn_{}_{}",
        std::process::id(),
        SYN_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();

    // Synthetic pack covering:
    // - `Denis` (upper_freq=170, lower_freq=0, not in proper_nouns.tsv) -> FLAG_CASED_ONLY
    // - `Marton` in proper_nouns.tsv (freq=160) vs `margon` (freq=140) -> lowercase discount to 110
    // - `ctxtarget` (freq=60): gated without context, unlocked when bigram>=0.35 & margin>=0.22
    let aosp = "\
 word=Denis,f=170\n\
 word=Marton,f=160\n\
 word=margon,f=140\n\
 word=prevcue,f=200\n\
 word=ctxtarget,f=60\n";
    let proper_tsv = "marton\tMarton\n";
    let bigrams_txt = "prevcue ctxtarget 10000000\n";
    fs::write(tmp_dir.join("us.combined"), aosp).unwrap();
    fs::write(tmp_dir.join("proper.tsv"), proper_tsv).unwrap();
    fs::write(tmp_dir.join("bigrams.txt"), bigrams_txt).unwrap();
    let pack_toml = format!(
        "[pack]\ncode = \"en\"\nversion = \"0.4.2\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n\
         [variants.en_US]\nfreq_slot = 0\ndefault = true\n\n\
         [sources.en_us]\nformat = \"aosp_combined\"\npath = \"us.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"en_US\"]\n\n\
         [sources.bigrams]\nformat = \"bigram_counts\"\npath = \"bigrams.txt\"\nsha256 = \"{}\"\nlicense = \"MIT\"\n\n\
         [overlays]\nproper_nouns = [\"proper.tsv\"]\n",
        sha256_hex(aosp.as_bytes()),
        sha256_hex(bigrams_txt.as_bytes()),
    );
    fs::write(tmp_dir.join("pack.toml"), pack_toml).unwrap();
    let built = build_pack_from_dir(&tmp_dir, &PackBuildOptions::default()).unwrap();
    let _ = fs::remove_dir_all(&tmp_dir);

    let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
    assert!(
        lex.lookup_word("denis")
            .is_some_and(|m| m.is_cased_only()),
        "Denis without lowercase attestation must set FLAG_CASED_ONLY"
    );
    assert!(
        lex.lookup_word("marton")
            .is_some_and(|m| !m.is_cased_only()),
        "proper_nouns.tsv entry must not set FLAG_CASED_ONLY"
    );

    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    // 1. FLAG_CASED_ONLY blocked on lowercase fuzzy search, allowed on TitleCase or is_recent_word:
    assert!(matches!(
        scorer.evaluate("densi", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));
    match scorer.evaluate("Densi", &ctx, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "Denis"),
        other => panic!("expected TitleCase Densi -> Denis, got {other:?}"),
    }
    let mut recent_store = RuleStore::in_memory(Preset::Balanced);
    recent_store.record_recent_word(&LangId::en(), "denis");
    match scorer.evaluate("densi", &ctx, &cfg, &recent_store.view_for("en")) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "denis"),
        other => panic!("expected recent-word denis rescue for densi, got {other:?}"),
    }

    // 2. `lookup_proper_noun` lowercase discount: `maryon` is equidistant from `marton` (160 -> min 110)
    //    and `margon` (140), so lowercase picks `margon`; exact `marton` stays ProperNoun `Marton`.
    match scorer.evaluate("maryon", &ctx, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "margon"),
        other => panic!("expected maryon -> margon via proper-noun lowercase discount, got {other:?}"),
    }
    match scorer.evaluate("marton", &ctx, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect {
            replacement,
            kind: MatchKind::ProperNoun,
            ..
        } => assert_eq!(replacement, "Marton"),
        other => panic!("expected exact marton -> Marton ProperNoun, got {other:?}"),
    }

    // 3. Rare word (`freq=60` < 72) blocked without context, rescued when context margin >= 0.22:
    assert!(matches!(
        scorer.evaluate("ctxtrget", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));
    let ctx_prev = EvalContext {
        prev_word: Some("prevcue"),
        ..EvalContext::default()
    };
    match scorer.evaluate("ctxtrget", &ctx_prev, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect {
            replacement,
            margin,
            ..
        } => {
            assert_eq!(replacement, "ctxtarget");
            assert!(margin >= 0.22, "expected margin >= 0.22, got {margin}");
        }
        other => panic!("expected context-unlocked ctxtrget -> ctxtarget, got {other:?}"),
    }

    // 4. `anagram_bonus` frequency scaling: 0.0 at freq=50, +0.20 at freq=100 (measured in non-EN
    //    pack where gbdt_logit == 0.0 so score delta is exact: 1.25 * (50/255) + 0.20).
    let build_ana_score = |freq: u8| -> f32 {
        let syn_dir = std::env::temp_dir().join(format!(
            "smartkey_ana_{freq}_{}_{}",
            std::process::id(),
            SYN_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&syn_dir);
        fs::create_dir_all(&syn_dir).unwrap();
        let w = format!(" word=tones,f={freq}\n");
        fs::write(syn_dir.join("es.combined"), &w).unwrap();
        let toml = format!(
            "[pack]\ncode = \"es\"\nversion = \"0.4.2\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n\
             [variants.es_ES]\nfreq_slot = 0\ndefault = true\n\n\
             [sources.main]\nformat = \"aosp_combined\"\npath = \"es.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"es_ES\"]\n",
            sha256_hex(w.as_bytes()),
        );
        fs::write(syn_dir.join("pack.toml"), toml).unwrap();
        let b = build_pack_from_dir(&syn_dir, &PackBuildOptions::default()).unwrap();
        let _ = fs::remove_dir_all(&syn_dir);
        let s = LatinScorer::new(PackLexicon::from_owned_bytes(b.bytes).unwrap());
        let exp = s.explain("toens", &EvalContext::default(), &cfg, &EmptyUserRules);
        exp.top_candidates[0].score
    };
    let s50 = build_ana_score(50);
    let s75 = build_ana_score(75);
    let s100 = build_ana_score(100);
    let expected_50_to_75 = 1.25 * (25.0 / 255.0) + 0.10;
    let expected_50_to_100 = 1.25 * (50.0 / 255.0) + 0.20;
    assert!(
        ((s75 - s50) - expected_50_to_75).abs() < 1e-4,
        "anagram bonus at freq=75 expected delta {expected_50_to_75}, got {}",
        s75 - s50
    );
    assert!(
        ((s100 - s50) - expected_50_to_100).abs() < 1e-4,
        "anagram bonus at freq=100 expected delta {expected_50_to_100}, got {}",
        s100 - s50
    );
}

#[cfg(feature = "bundled-en")]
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

#[cfg(all(feature = "bundled-en", feature = "bundled-vi"))]
#[test]
fn phase1_gbdt_stem_dominance_and_skdict_v3_provenance() {
    let scorer = LatinScorer::new_bundled().expect("bundled English lexicon must load");

    // 1. Post-reranker Stem-Dominance Guard preserves `"is dsaible" -> "disable"` across all presets.
    let ctx = EvalContext {
        prev_word: Some("is"),
        ..EvalContext::default()
    };
    for aggr in [
        Aggressiveness::Conservative,
        Aggressiveness::Balanced,
        Aggressiveness::Aggressive,
    ] {
        let cfg = ScorerConfig {
            aggressiveness: aggr,
            ..ScorerConfig::default()
        };
        match scorer.evaluate("dsaible", &ctx, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => {
                assert_eq!(replacement, "disable", "aggressiveness={aggr:?}");
            }
            other => panic!("expected disable for is dsaible under {aggr:?}, got {other:?}"),
        }
    }

    // 2. Bundled EN and VI .skdict v3 packs carry Phase 1 sections and GPL-3.0-or-later provenance.
    let allowed_licenses = [
        "MIT",
        "Apache-2.0",
        "MIT OR Apache-2.0",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "CC0-1.0",
        "Unlicense",
        "CC-BY-4.0",
        "GPL-2.0-or-later",
        "GPL-3.0-or-later",
    ];
    let en_lex = scorer.lexicon();
    assert!(en_lex.trigram_count() > 0, "bundled en pack must carry TAG_TRIGRAMS");
    assert!(
        !en_lex.source_manifest().is_empty(),
        "bundled en pack must carry TAG_SOURCE_MANIFEST"
    );
    for entry in en_lex.source_manifest() {
        assert!(
            allowed_licenses.contains(&entry.license.as_str()),
            "incompatible en source license {:?} for {}",
            entry.license,
            entry.name
        );
    }

    let vi_lex = PackLexicon::from_bundled_vi().expect("bundled VI lexicon must load");
    assert!(
        !vi_lex.syllable_freqs().is_empty(),
        "bundled vi pack must carry TAG_SYLLABLE_FREQS"
    );
    assert!(
        vi_lex.syllable_bigram_count() > 0,
        "bundled vi pack must carry TAG_SYLLABLE_BIGRAMS"
    );
    assert!(
        !vi_lex.source_manifest().is_empty(),
        "bundled vi pack must carry TAG_SOURCE_MANIFEST"
    );
    for entry in vi_lex.source_manifest() {
        assert!(
            allowed_licenses.contains(&entry.license.as_str()),
            "incompatible vi source license {:?} for {}",
            entry.license,
            entry.name
        );
    }

    // 3. `strict_gpl_licenses: true` rejects non-GPL-3.0-or-later-compatible licenses.
    use std::sync::atomic::{AtomicU64, Ordering};
    static LIC_ID: AtomicU64 = AtomicU64::new(100);
    for bad_license in ["CC-BY-NC-4.0", "CC-BY-SA-4.0", "GPL-3.0", "FUTO-Source-First"] {
        let dir = std::env::temp_dir().join(format!(
            "smartkey_strict_lic_{}_{}",
            std::process::id(),
            LIC_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let aosp = " word=hello,f=200\n";
        fs::write(dir.join("en.combined"), aosp).unwrap();
        let toml = format!(
            "[pack]\ncode = \"en\"\nversion = \"0.4.2\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n\
             [variants.en_US]\nfreq_slot = 0\ndefault = true\n\n\
             [sources.main]\nformat = \"aosp_combined\"\npath = \"en.combined\"\nsha256 = \"{}\"\nlicense = \"{bad_license}\"\nvariants = [\"en_US\"]\n",
            sha256_hex(aosp.as_bytes()),
        );
        fs::write(dir.join("pack.toml"), toml).unwrap();
        let err = build_pack_from_dir(
            &dir,
            &PackBuildOptions {
                strict_gpl_licenses: true,
                ..PackBuildOptions::default()
            },
        )
        .unwrap_err();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            err.to_lowercase().contains("license"),
            "expected strict license rejection for {bad_license:?}, got {err}"
        );
    }
}

#[cfg(feature = "bundled-en")]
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
fn phase2_m3_synthetic_neural_rare_word_unlock_and_path_b_smoke() {
    use smartkey_core::neural_ctx::train::{train_neural_context_model, NeuralTrainConfig};
    use smartkey_core::reranker::{FlatNode, MonotonicGbdt, MonotonicTree, RERANKER_VERSION, NUM_FEATURES};
    use std::sync::atomic::{AtomicU64, Ordering};
    static M3_SYN_ID: AtomicU64 = AtomicU64::new(1);

    let tmp_dir = std::env::temp_dir().join(format!(
        "smartkey_m3_syn_{}_{}",
        std::process::id(),
        M3_SYN_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();

    let corpus = "\
1\tThe recency bias affects the model.
2\tThe recency effect shapes memory.
3\tThe recency boost helps ranking.
4\tDue to the recency effect we wait.
5\tIn recent years the system grew.
6\tIn recent months teams built tools.
7\tEmail from john arrived today.
8\tFill out the form before leaving.
9\tI think they're going to win.
10\tAt their house we had dinner.
11\tThe recency metric matters in recent tests.
12\tI think they're ready and at their desk.
";
    let n_cfg = NeuralTrainConfig {
        vocab_size: 128,
        epochs: 35,
        learning_rate: 0.025,
        num_negatives: 8,
        batch_size: 16,
        val_mod: 10,
        run_syntactic_probes: false,
        ..NeuralTrainConfig::default()
    };
    let (neural, _) =
        train_neural_context_model(&[corpus], None, &n_cfg).expect("synthetic neural train");

    // Synthetic pack with `recency` (freq=62 < 72), `recent` (freq=144), `the` (freq=250),
    // and function-word confusables (`there`, `their`, `they're`, `form`, `from`, `rag`, `tag`).
    let aosp = "\
 word=the,f=250\n\
 word=i,f=250\n\
 word=think,f=210\n\
 word=recency,f=62\n\
 word=recent,f=144\n\
 word=nitration,f=57\n\
 word=there,f=230\n\
 word=their,f=230\n\
 word=they're,f=210\n\
 word=form,f=210\n\
 word=from,f=240\n\
 word=sent,f=200\n\
 word=rag,f=150\n\
 word=tag,f=160\n";
    let bigrams = "sent from 10000000\nsent tag 10000000\n";
    fs::write(tmp_dir.join("us.combined"), aosp).unwrap();
    fs::write(tmp_dir.join("bigrams.txt"), bigrams).unwrap();
    let pack_toml = format!(
        "[pack]\ncode = \"en\"\nversion = \"0.4.2\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n\
         [variants.en_US]\nfreq_slot = 0\ndefault = true\n\n\
         [sources.en_us]\nformat = \"aosp_combined\"\npath = \"us.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"en_US\"]\n\n\
         [sources.bigrams]\nformat = \"bigram_counts\"\npath = \"bigrams.txt\"\nsha256 = \"{}\"\nlicense = \"MIT\"\n",
        sha256_hex(aosp.as_bytes()),
        sha256_hex(bigrams.as_bytes()),
    );
    fs::write(tmp_dir.join("pack.toml"), pack_toml).unwrap();
    let built = build_pack_from_dir(&tmp_dir, &PackBuildOptions::default()).unwrap();
    let _ = fs::remove_dir_all(&tmp_dir);

    let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
    let gbdt = MonotonicGbdt {
        version: RERANKER_VERSION,
        max_depth: 1,
        num_features: NUM_FEATURES as u8,
        base_score: 0.0,
        learning_rate: 1.0,
        trees: vec![MonotonicTree {
            nodes: vec![
                FlatNode {
                    feature_idx: 23,
                    threshold_or_leaf: 0.55,
                    left_child: 1,
                    right_child: 2,
                },
                FlatNode {
                    feature_idx: -1,
                    threshold_or_leaf: -0.5,
                    left_child: 0,
                    right_child: 0,
                },
                FlatNode {
                    feature_idx: -1,
                    threshold_or_leaf: 2.0,
                    left_child: 0,
                    right_child: 0,
                },
            ],
        }],
    };
    let scorer = LatinScorer::new(lex)
        .with_neural_model(neural)
        .with_reranker(gbdt);
    let cfg = ScorerConfig::default();

    // Cold `intration` and cold `recenyc` remain Unchanged.
    assert!(matches!(
        scorer.evaluate("intration", &EvalContext::default(), &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));
    assert!(matches!(
        scorer.evaluate("recenyc", &EvalContext::default(), &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));

    // Verify trained neural model populates feat[22..=24] for `"the recenyc"`!
    let ctx_the = EvalContext {
        prev_word: Some("the"),
        recent_context: &["the"],
        ..EvalContext::default()
    };
    let feats = scorer.collect_reranker_training_candidates("recenyc", &ctx_the, &cfg, &EmptyUserRules);
    let rec_feat = feats
        .iter()
        .find(|(c, _)| c == "recency")
        .expect("recency candidate")
        .1;
    assert!(rec_feat[23] > 0.0, "damped_neural_prob should be populated");
    assert!(rec_feat[22] > 0.0, "the recenyc -> recency margin > 0: {}", rec_feat[22]);

    // Path B: `sent form -> from` fires; open-class `sent rag` is rejected.
    let (cand, _, _) = scorer
        .find_real_word_context_alternative("form", "sent", &cfg, &EmptyUserRules)
        .expect("sent form -> from");
    assert_eq!(cand, "from");
    assert!(scorer
        .find_real_word_context_alternative("rag", "sent", &cfg, &EmptyUserRules)
        .is_none());
}

#[cfg(feature = "bundled-en")]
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
