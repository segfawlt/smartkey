use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use smartkey_core::{
    sha256_hex, Aggressiveness, Dialect, EmptyUserRules, EvalContext, EvalOutcome, LangId,
    LanguageScorer, LatinScorer, LearnEvent, MatchKind, PackLexicon, Preset, RuleStore,
    ScorerConfig, SkipReason,
};
use smartkey_packgen::{build_pack_from_dir, PackBuildOptions};

static REG_NONCE: AtomicU64 = AtomicU64::new(1);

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


#[test]
fn phase2_m3_synthetic_neural_rare_word_unlock_and_path_b_smoke() {
    use smartkey_packgen::neural_train::{train_neural_context_model, NeuralTrainConfig};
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


#[test]
fn offensive_words_never_graduate_or_autocorrect_via_fuzzy_or_space_split() {
    use smartkey_core::learner::{record_manual_edit, record_manual_space_split, record_untouched_unknown};

    let tmp_dir = std::env::temp_dir().join(format!(
        "smartkey_offensive_guard_{}_{}",
        std::process::id(),
        REG_NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();
    let en_us = " word=the,f=240\n word=badword,f=230,possibly_offensive=true\n";
    fs::write(tmp_dir.join("us.combined"), en_us).unwrap();
    fs::write(tmp_dir.join("bigrams.txt"), "the badword 99999999\n").unwrap();
    let pack_toml = format!(
        "[pack]\ncode = \"en\"\nversion = \"0.3.0\"\nformat_version = 3\ntier = \"data\"\nlicense = \"GPL-3.0-or-later\"\n\n\
         [variants.en_US]\nfreq_slot = 0\ndefault = true\n\n\
         [sources.en_us]\nformat = \"aosp_combined\"\npath = \"us.combined\"\nsha256 = \"{}\"\nlicense = \"Apache-2.0\"\nvariants = [\"en_US\"]\n\n\
         [sources.bigrams]\nformat = \"bigram_counts\"\npath = \"bigrams.txt\"\nsha256 = \"{}\"\nlicense = \"MIT\"\n\n\
         [rules]\nfunction_words = [\"the\"]\n",
        sha256_hex(en_us.as_bytes()),
        sha256_hex("the badword 99999999\n".as_bytes()),
    );
    fs::write(tmp_dir.join("pack.toml"), pack_toml).unwrap();
    let built = build_pack_from_dir(&tmp_dir, &PackBuildOptions::default()).unwrap();
    let _ = fs::remove_dir_all(&tmp_dir);

    let lex = PackLexicon::from_owned_bytes(built.bytes).unwrap();
    let scorer = LatinScorer::new(lex);
    let mut store = RuleStore::in_memory(Preset::Balanced);

    // 1. Fuzzy lexicon and high-bigram missed-space splits never suggest `badword`.
    let cfg = ScorerConfig::default();
    let empty_view = store.view_for("en");
    assert!(matches!(
        scorer.evaluate("badwrod", &EvalContext::default(), &cfg, &empty_view),
        EvalOutcome::Unchanged { .. }
    ));
    assert!(matches!(
        scorer.evaluate("thebadword", &EvalContext::default(), &cfg, &empty_view),
        EvalOutcome::Unchanged { .. }
    ));

    // 2. Learner blocks graduating `badword` via manual edit, untouched_3x, and space split.
    let en = LangId::en();
    let ev_edit = record_manual_edit(&mut store, Some(scorer.lexicon()), &en, None, "badwrod", "badword");
    assert_eq!(ev_edit, LearnEvent::Ignored(SkipReason::TargetNotValidWord));
    for _ in 0..3 {
        assert_eq!(
            record_untouched_unknown(&mut store, Some(scorer.lexicon()), &en, "badword"),
            LearnEvent::None
        );
    }
    for _ in 0..2 {
        let evs = record_manual_space_split(
            &mut store,
            Some(scorer.lexicon()),
            &en,
            "thebadword",
            "the",
            "badword",
            None,
            true,
        );
        assert!(evs.is_empty());
    }
    assert!(!store.compiled().corrections.contains_key("badwrod"));
    assert!(!store.compiled().corrections.contains_key("thebadword"));
    assert!(!store.compiled().personal_dict.contains("badword"));
}

#[test]
fn streaming_extract_rejects_oversized_member_and_symlink_dest() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    use smartkey_packgen::pack_builder::{
        extract_gzip_with_limit, extract_tar_gz_member_with_limit,
    };

    let nonce = REG_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!(
        "smartkey_extract_bounds_{}_{nonce}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();

    let payload = vec![b'A'; 2048];
    let gz_path = tmp_dir.join("payload.gz");
    let mut gz_child = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(fs::File::create(&gz_path).unwrap())
        .spawn()
        .expect("spawn gzip");
    gz_child.stdin.as_mut().unwrap().write_all(&payload).unwrap();
    assert!(gz_child.wait().unwrap().success());

    let mut tar_bytes = Vec::new();
    let mut hdr = [0u8; 512];
    let name = b"sub/data.txt";
    hdr[..name.len()].copy_from_slice(name);
    hdr[100..108].copy_from_slice(b"0000644\0");
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    let size_oct = format!("{:011o}\0", payload.len());
    hdr[124..136].copy_from_slice(size_oct.as_bytes());
    hdr[136..148].copy_from_slice(b"00000000000\0");
    hdr[148..156].copy_from_slice(b"        ");
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    let chksum: u32 = hdr.iter().map(|&b| b as u32).sum();
    let chksum_str = format!("{chksum:06o}\0 ");
    hdr[148..156].copy_from_slice(chksum_str.as_bytes());
    tar_bytes.extend_from_slice(&hdr);
    tar_bytes.extend_from_slice(&payload);
    let rem = payload.len() % 512;
    if rem != 0 {
        tar_bytes.resize(tar_bytes.len() + (512 - rem), 0);
    }
    tar_bytes.resize(tar_bytes.len() + 1024, 0);

    let tar_gz_path = tmp_dir.join("archive.tar.gz");
    let mut tgz_child = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(fs::File::create(&tar_gz_path).unwrap())
        .spawn()
        .expect("spawn gzip for tar");
    tgz_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&tar_bytes)
        .unwrap();
    assert!(tgz_child.wait().unwrap().success());

    let out_dir = tmp_dir.join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let gz_dest = out_dir.join("gz_over.txt");
    let err = extract_gzip_with_limit(&gz_path, &gz_dest, "gz_over", 1024)
        .expect_err("oversized .gz must be rejected");
    assert!(err.contains("exceeds max extracted bytes"), "got: {err}");
    assert!(!gz_dest.exists());

    let tar_dest = out_dir.join("tar_over.txt");
    let err = extract_tar_gz_member_with_limit(&tar_gz_path, "data.txt", &tar_dest, "tar_over", 1024)
        .expect_err("oversized tar.gz member must be rejected");
    assert!(err.contains("exceeds max extracted bytes"), "got: {err}");
    assert!(!tar_dest.exists());

    #[cfg(unix)]
    {
        let sentinel = tmp_dir.join("sentinel.txt");
        fs::write(&sentinel, b"DO_NOT_OVERWRITE").unwrap();

        let gz_link = out_dir.join("gz_link.txt");
        std::os::unix::fs::symlink(&sentinel, &gz_link).unwrap();
        let err = extract_gzip_with_limit(&gz_path, &gz_link, "gz_link", 4096)
            .expect_err("symlink dest for .gz must be rejected");
        assert!(err.contains("symlink"), "got: {err}");
        assert_eq!(fs::read(&sentinel).unwrap(), b"DO_NOT_OVERWRITE");

        let tar_link = out_dir.join("tar_link.txt");
        std::os::unix::fs::symlink(&sentinel, &tar_link).unwrap();
        let err =
            extract_tar_gz_member_with_limit(&tar_gz_path, "data.txt", &tar_link, "tar_link", 4096)
                .expect_err("symlink dest for tar.gz must be rejected");
        assert!(err.contains("symlink"), "got: {err}");
        assert_eq!(fs::read(&sentinel).unwrap(), b"DO_NOT_OVERWRITE");

        let missing_target = tmp_dir.join("never_created.txt");
        let gz_dangling = out_dir.join("gz_dangling.txt");
        std::os::unix::fs::symlink(&missing_target, &gz_dangling).unwrap();
        let err = extract_gzip_with_limit(&gz_path, &gz_dangling, "gz_dangling", 4096)
            .expect_err("dangling symlink dest for .gz must be rejected");
        assert!(err.contains("symlink"), "got: {err}");
        assert!(!missing_target.exists());

        let tar_dangling = out_dir.join("tar_dangling.txt");
        std::os::unix::fs::symlink(&missing_target, &tar_dangling).unwrap();
        let err = extract_tar_gz_member_with_limit(
            &tar_gz_path,
            "data.txt",
            &tar_dangling,
            "tar_dangling",
            4096,
        )
        .expect_err("dangling symlink dest for tar.gz must be rejected");
        assert!(err.contains("symlink"), "got: {err}");
        assert!(!missing_target.exists());

        let _ = fs::remove_file(&gz_link);
        let _ = fs::remove_file(&tar_link);
        let _ = fs::remove_file(&gz_dangling);
        let _ = fs::remove_file(&tar_dangling);
    }

    let leftovers: Vec<_> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(leftovers.is_empty(), "leaked staging files: {leftovers:?}");

    let gz_ok = out_dir.join("gz_ok.txt");
    extract_gzip_with_limit(&gz_path, &gz_ok, "gz_ok", 4096).unwrap();
    assert_eq!(fs::read(&gz_ok).unwrap(), payload);

    let tar_ok = out_dir.join("tar_ok.txt");
    extract_tar_gz_member_with_limit(&tar_gz_path, "data.txt", &tar_ok, "tar_ok", 4096).unwrap();
    assert_eq!(fs::read(&tar_ok).unwrap(), payload);

    let _ = fs::remove_dir_all(&tmp_dir);
}
