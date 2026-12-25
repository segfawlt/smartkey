use fst::MapBuilder;

use super::*;
use std::collections::BTreeMap;
use crate::lexicon::{
    serialize_skdict_v3, CliticRules, LanguageRules, PackHeader, PackTier, SkdictV3Payload,
    WordMeta, FLAG_AMBIGUOUS_PROPER,
};

fn synthetic_lexicon(
    lang: &str,
    words: &[(&str, WordMeta)],
    proper_nouns: &[(&str, &str)],
    shorthand: &[(&str, &str)],
    rules: LanguageRules,
) -> PackLexicon {
    let mut sorted_words = words.to_vec();
    sorted_words.sort_by(|a, b| a.0.cmp(b.0));
    let mut wb = MapBuilder::memory();
    for (w, meta) in sorted_words {
        wb.insert(w.as_bytes(), meta.pack()).unwrap();
    }
    let mut sorted_proper: Vec<(String, String)> = proper_nouns
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    sorted_proper.sort_by(|a, b| a.0.cmp(&b.0));

    let mut sorted_short: Vec<(String, String)> = shorthand
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    sorted_short.sort_by(|a, b| a.0.cmp(&b.0));

    let header = PackHeader {
        lang: lang.to_string(),
        pack_version: [0, 3, 0],
        tier: PackTier::Data,
        variants: vec![format!("{lang}_{}", lang.to_uppercase())],
        freq_slots: vec![0x01],
        default_variant_idx: 0,
        feature_flags: 0,
    };

    let bytes = serialize_skdict_v3(&SkdictV3Payload {
        header: &header,
        words_fst: &wb.into_inner().unwrap(),
        proper_nouns: &sorted_proper,
        shorthand: &sorted_short,
        rules: Some(&rules),
        ..Default::default()
    });
    PackLexicon::from_owned_bytes(bytes).expect("valid synthetic v3 pack")
}

#[test]
fn custom_shorthand_section_works_without_binary_consts() {
    let lex = synthetic_lexicon(
        "es",
        &[(
            "porque",
            WordMeta {
                freq0: 210,
                freq1: 0,
                variant_mask: 0x01,
                flags: 0,
                word_id: 1,
            },
        )],
        &[],
        &[("xq", "porque")],
        LanguageRules::default(),
    );
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    let out = scorer.evaluate("xq", &ctx, &cfg, &EmptyUserRules);
    assert_eq!(
        out,
        EvalOutcome::Autocorrect {
            replacement: "porque".to_string(),
            kind: MatchKind::ShorthandExpansion,
            score: 4.4,
            margin: 4.4,
        }
    );

    // English binary shorthand ("pls") does NOT trigger on a synthetic Spanish pack.
    let out_pls = scorer.evaluate("pls", &ctx, &cfg, &EmptyUserRules);
    assert!(matches!(out_pls, EvalOutcome::Unchanged { .. }));
}

#[test]
fn ambiguous_proper_flag_suppresses_step_4b_capitalization() {
    let lex = synthetic_lexicon(
        "en",
        &[
            (
                "latin",
                WordMeta {
                    freq0: 190,
                    freq1: 190,
                    variant_mask: 0x01,
                    flags: FLAG_AMBIGUOUS_PROPER,
                    word_id: 1,
                },
            ),
            (
                "monday",
                WordMeta {
                    freq0: 210,
                    freq1: 210,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 2,
                },
            ),
        ],
        &[("latin", "Latin"), ("monday", "Monday")],
        &[],
        LanguageRules::default(),
    );
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    assert_eq!(
        scorer.evaluate("latin", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged {
            reason: MatchKind::ValidWord,
            do_not_learn: true,
        }
    );
    assert_eq!(
        scorer.evaluate("monday", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Autocorrect {
            replacement: "Monday".to_string(),
            kind: MatchKind::ProperNoun,
            score: 4.5,
            margin: 4.5,
        }
    );
}

#[test]
fn clitic_prefixes_elision_shields_valid_stems_and_rejects_one_char_stems() {
    let lex = synthetic_lexicon(
        "fr",
        &[
            (
                "a",
                WordMeta {
                    freq0: 240,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 1,
                },
            ),
            (
                "accord",
                WordMeta {
                    freq0: 210,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 2,
                },
            ),
            (
                "homme",
                WordMeta {
                    freq0: 220,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 3,
                },
            ),
            (
                "il",
                WordMeta {
                    freq0: 245,
                    freq1: 0,
                    variant_mask: 0x01,
                    flags: 0,
                    word_id: 4,
                },
            ),
        ],
        &[],
        &[],
        LanguageRules {
            clitics: CliticRules {
                suffixes: Vec::new(),
                prefixes: vec!["l".to_string(), "d".to_string(), "qu".to_string()],
            },
            ..LanguageRules::default()
        },
    );
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    for valid_elided in ["l'homme", "qu'il", "d’accord", "L'homme"] {
        assert_eq!(
            scorer.evaluate(valid_elided, &ctx, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: true,
            },
            "expected ValidWord shield for {valid_elided}"
        );
    }

    // 1-char stem "a" must NOT pass the elision ValidWord shield (min 2 chars).
    assert_ne!(
        scorer.evaluate("l'a", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged {
            reason: MatchKind::ValidWord,
            do_not_learn: true,
        }
    );
}

#[test]
fn capitalize_standalone_i_false_leaves_lowercase_i_untouched() {
    let lex = synthetic_lexicon(
        "es",
        &[(
            "y",
            WordMeta {
                freq0: 250,
                freq1: 0,
                variant_mask: 0x01,
                flags: 0,
                word_id: 1,
            },
        )],
        &[],
        &[],
        LanguageRules {
            capitalize_standalone_i: false,
            ..LanguageRules::default()
        },
    );
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig {
        auto_capitalize_i: true,
        ..ScorerConfig::default()
    };
    let ctx = EvalContext::default();

    assert!(matches!(
        scorer.evaluate("i", &ctx, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));
}

#[test]
fn english_inflection_helper_recognizes_regular_forms_and_rejects_unrelated_words() {
    for (stem, cand) in [
        ("disable", "disabled"),
        ("disable", "disables"),
        ("disable", "disabling"),
        ("observe", "observed"),
        ("compile", "compiled"),
        ("compile", "compiling"),
        ("require", "required"),
        ("require", "requires"),
        ("plan", "planned"),
        ("plan", "planning"),
        ("stop", "stopped"),
        ("apply", "applied"),
        ("apply", "applies"),
        ("process", "processes"),
        ("process", "processed"),
        ("process", "processing"),
        ("implementation", "implementations"),
    ] {
        assert!(
            is_english_inflection_of(stem, cand),
            "expected {cand:?} to be recognized as inflection of {stem:?}"
        );
    }

    for (stem, cand) in [
        ("go", "goes"),
        ("plan", "planner"),
        ("plane", "planned"),
        ("tree", "trings"),
        ("speed", "spede"),
        ("disable", "disable"),
    ] {
        assert!(
            !is_english_inflection_of(stem, cand),
            "did not expect {cand:?} to be recognized as inflection of {stem:?}"
        );
    }
}

#[test]
fn space_shift_shields_spanish_one_char_function_words() {
    let meta = |freq: u8, id: u16| WordMeta {
        freq0: freq,
        freq1: 0,
        variant_mask: 0x01,
        flags: 0,
        word_id: id,
    };
    let lex = synthetic_lexicon(
        "es",
        &[
            ("y", meta(250, 1)),
            ("o", meta(240, 2)),
            ("ahora", meta(220, 3)),
            ("ya", meta(230, 4)),
            ("hora", meta(220, 5)),
            ("di", meta(210, 6)),
            ("dio", meta(220, 7)),
        ],
        &[],
        &[],
        LanguageRules {
            capitalize_standalone_i: false,
            function_words: vec!["a".into(), "e".into(), "o".into(), "u".into(), "y".into()],
            ..LanguageRules::default()
        },
    );
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig::default();

    assert!(
        scorer
            .evaluate_space_shift("y", None, "ahora", None, false, &cfg, &EmptyUserRules)
            .is_none(),
        "Spanish `y ahora` must not be merged/shifted into `ya hora`"
    );
    assert!(
        scorer
            .evaluate_space_shift("di", None, "o", None, false, &cfg, &EmptyUserRules)
            .is_none(),
        "Spanish `di o` must not be merged into `dio`"
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn space_shift_preserves_english_addi_n_and_th_e() {
    let lex = PackLexicon::from_bundled().unwrap();
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig::default();

    let shift1 = scorer
        .evaluate_space_shift("addi", None, "n", None, false, &cfg, &EmptyUserRules)
        .expect("addi n should shift to add in");
    assert_eq!(shift1.replacement, "add in");

    let shift2 = scorer
        .evaluate_space_shift("th", None, "e", None, false, &cfg, &EmptyUserRules)
        .expect("th e should merge to the");
    assert_eq!(shift2.replacement, "the");
}

#[cfg(feature = "bundled-en")]
#[test]
fn non_function_high_bigram_splits_and_closed_compounds() {
    let lex = PackLexicon::from_bundled().unwrap();
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig::default();
    let ctx = EvalContext::default();

    for (typed, expected) in [
        ("rightaway", "right away"),
        ("dontthink", "don't think"),
        ("allgood", "all good"),
    ] {
        match scorer.evaluate(typed, &ctx, &cfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect {
                replacement,
                kind: MatchKind::MissedSpaceSplit,
                ..
            } => assert_eq!(replacement, expected),
            other => panic!("expected MissedSpaceSplit({expected:?}) for {typed:?}, got {other:?}"),
        }
    }

    for closed in [
        "something",
        "everyone",
        "keyboard",
        "someone",
        "afternoon",
        "inside",
    ] {
        assert!(
            matches!(
                scorer.evaluate(closed, &ctx, &cfg, &EmptyUserRules),
                EvalOutcome::Unchanged {
                    reason: MatchKind::ValidWord,
                    ..
                }
            ),
            "closed compound {closed:?} must stay unchanged"
        );
    }

    for oov_compound in ["fastfood", "smartkey", "notebook", "github", "website"] {
        let out = scorer.evaluate(oov_compound, &ctx, &cfg, &EmptyUserRules);
        assert!(
            matches!(out, EvalOutcome::Unchanged { .. }),
            "OOV/tech compound {oov_compound:?} must stay Unchanged, got {out:?}"
        );
    }
}

fn build_controlled_neural_model(
    word_scores: &[(&str, f32)],
    oov_score: f32,
) -> NeuralContextModel {
    use crate::neural_ctx::{
        AFFIX_BUCKETS, CONV_KERNEL, EMBED_DIM, MAX_CONTEXT_LEN, NEURAL_MAGIC, NEURAL_VERSION,
        NUM_CONV_BLOCKS,
    };

    let mut sorted: Vec<(&str, f32)> = word_scores.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    sorted.dedup_by(|a, b| a.0 == b.0);
    let vocab_size = sorted.len();

    let mut mb = MapBuilder::memory();
    for (idx, (w, _)) in sorted.iter().enumerate() {
        mb.insert(w.as_bytes(), idx as u64).unwrap();
    }
    let fst_bytes = mb.into_inner().unwrap();

    let mut bytes = Vec::new();
    bytes.extend_from_slice(&NEURAL_MAGIC);
    bytes.push(NEURAL_VERSION);
    bytes.push(EMBED_DIM as u8);
    bytes.push(MAX_CONTEXT_LEN as u8);
    bytes.push(NUM_CONV_BLOCKS as u8);
    bytes.extend_from_slice(&(vocab_size as u32).to_le_bytes());
    bytes.extend_from_slice(&(AFFIX_BUCKETS as u32).to_le_bytes());
    bytes.extend_from_slice(&(fst_bytes.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&0.01f32.to_le_bytes()); // pos_scale
    bytes.extend_from_slice(&0.05f32.to_le_bytes()); // oov_scale
    bytes.extend_from_slice(&oov_score.to_le_bytes()); // oov_bias
    bytes.extend_from_slice(&fst_bytes);

    // word_emb: put channel 0 = 100 (`+5.0` before L2 norm -> `h_ctx = [1.0, 0, ...]`),
    // and put exact target scores in `word_biases` while keeping channel 0 = 100 for context words
    // and channel 0 = 0 for target words (or channel 0 = 0 + word_biases = exact target score!).
    // Wait: if `h_ctx` comes from ctx word having ch0 = 100, and target words have ch0 = 0,
    // then `dot(h_ctx, target_emb) == 0.0` and `score(target) == word_biases[target]`!
    // If a word is used as BOTH context and candidate, set ch0 = 20 (`dot = 1.0`) and subtract 1.0 from bias,
    // OR simply put ch0 = 100 only on `"the"`, `"i"`, `"think"`, `"is"`, `"cup"`, `"sent"`, `"fill"`, `"out"`.
    for (w, _) in &sorted {
        let mut row = [0i8; EMBED_DIM];
        if matches!(
            *w,
            "the" | "i" | "think" | "is" | "cup" | "sent" | "fill" | "out"
        ) {
            row[0] = 100;
        }
        bytes.extend(row.iter().map(|&v| v as u8));
    }
    for _ in 0..EMBED_DIM {
        bytes.extend_from_slice(&0.05f32.to_le_bytes());
    }
    for (_, score) in &sorted {
        bytes.extend_from_slice(&score.to_le_bytes());
    }
    // affix_emb (zeros) + affix_channel_scales
    bytes.resize(bytes.len() + AFFIX_BUCKETS * EMBED_DIM, 0u8);
    for _ in 0..EMBED_DIM {
        bytes.extend_from_slice(&0.01f32.to_le_bytes());
    }
    // oov_vec (zeros -> oov_score == oov_bias) + pos_emb (zeros)
    bytes.resize(bytes.len() + EMBED_DIM + MAX_CONTEXT_LEN * EMBED_DIM, 0u8);

    // 2 residual RMSNorm-identity blocks (`dw_scale = 0`, `pw_row_scales = 0`, `norm_gamma = 1`)
    for _ in 0..NUM_CONV_BLOCKS {
        bytes.resize(bytes.len() + CONV_KERNEL * EMBED_DIM, 0u8); // dw_weights
        bytes.extend_from_slice(&0.0f32.to_le_bytes()); // dw_scale
        for _ in 0..EMBED_DIM {
            bytes.extend_from_slice(&0.0f32.to_le_bytes()); // dw_bias
        }
        bytes.resize(bytes.len() + EMBED_DIM * EMBED_DIM, 0u8); // pw_weights
        for _ in 0..EMBED_DIM {
            bytes.extend_from_slice(&0.0f32.to_le_bytes()); // pw_row_scales
        }
        for _ in 0..EMBED_DIM {
            bytes.extend_from_slice(&0.0f32.to_le_bytes()); // pw_bias
        }
        for _ in 0..EMBED_DIM {
            bytes.extend_from_slice(&1.0f32.to_le_bytes()); // norm_gamma
        }
    }

    NeuralContextModel::from_bytes(&bytes).expect("controlled SKNC model valid")
}

fn build_synthetic_pack_with_extras(
    words: &[(&str, WordMeta)],
    known_typos: &[(&str, &str)],
    bigrams: &[(&str, &str, u8)],
) -> PackLexicon {
    let mut sorted_words = words.to_vec();
    sorted_words.sort_by(|a, b| a.0.cmp(b.0));
    let mut wb = MapBuilder::memory();
    let mut word_ids = HashMap::new();
    for (w, meta) in &sorted_words {
        wb.insert(w.as_bytes(), meta.pack()).unwrap();
        word_ids.insert(*w, meta.word_id);
    }

    let mut sorted_typos = known_typos.to_vec();
    sorted_typos.sort_by(|a, b| a.0.cmp(b.0));
    let mut tb = MapBuilder::memory();
    let mut typo_pool = Vec::new();
    for (typo, target) in sorted_typos {
        let offset = typo_pool.len() as u64;
        typo_pool.extend_from_slice(target.as_bytes());
        let len = target.len() as u64;
        tb.insert(typo.as_bytes(), (len << 32) | offset).unwrap();
    }

    let mut bg_map = BTreeMap::new();
    for (prev, cand, score) in bigrams {
        let id1 = word_ids[prev];
        let id2 = word_ids[cand];
        bg_map.insert(((id1 as u32) << 16) | (id2 as u32), *score);
    }

    let header = PackHeader {
        lang: "en".to_string(),
        pack_version: [0, 4, 2],
        tier: PackTier::Data,
        variants: vec!["en_US".to_string(), "en_GB".to_string()],
        freq_slots: vec![0x01, 0x02],
        default_variant_idx: 0,
        feature_flags: 0,
    };
    let bytes = serialize_skdict_v3(&SkdictV3Payload {
        header: &header,
        words_fst: &wb.into_inner().unwrap(),
        typos_fst: &tb.into_inner().unwrap(),
        typo_pool: &typo_pool,
        bigrams: &bg_map,
        rules: Some(&LanguageRules::default()),
        ..Default::default()
    });
    PackLexicon::from_owned_bytes(bytes).expect("valid synthetic pack")
}

fn meta_en(freq: u8, id: u16) -> WordMeta {
    WordMeta {
        freq0: freq,
        freq1: freq,
        variant_mask: 0x03,
        flags: 0,
        word_id: id,
    }
}

fn synthetic_v2_neural_gbdt() -> MonotonicGbdt {
    use crate::reranker::{FlatNode, MonotonicTree, RERANKER_VERSION};
    // Splits on feat[23] (`damped_neural_prob > 0.55` -> +2.5 leaf, else -0.5 leaf).
    MonotonicGbdt {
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
    }
}

#[cfg(feature = "dev-tools")]
#[test]
fn step5_lazy_neural_gate_skips_fast_paths_skip_heavy_dfa_and_empty_context() {
    let lex = build_synthetic_pack_with_extras(
        &[
            ("hello", meta_en(210, 1)),
            ("recency", meta_en(62, 2)),
            ("recent", meta_en(144, 3)),
            ("the", meta_en(250, 4)),
        ],
        &[("teh", "the")],
        &[],
    );
    let neural = build_controlled_neural_model(
        &[("the", 0.0), ("recency", 3.0), ("recent", 0.5)],
        0.0,
    );
    let scorer = LatinScorer::new(lex).with_neural_model(neural);
    let cfg = ScorerConfig::default();

    // 1. Step 4b ValidWord & Step 5a `skip_heavy_dfa` (`teh -> the`) must leave neural features 0.0.
    let valid_feats = scorer.collect_reranker_training_candidates(
        "hello",
        &EvalContext {
            recent_context: &["the"],
            ..EvalContext::default()
        },
        &cfg,
        &EmptyUserRules,
    );
    assert!(valid_feats.is_empty());

    let teh_feats = scorer.collect_reranker_training_candidates(
        "teh",
        &EvalContext {
            recent_context: &["the"],
            ..EvalContext::default()
        },
        &cfg,
        &EmptyUserRules,
    );
    assert_eq!(teh_feats.len(), 1);
    assert_eq!(teh_feats[0].1[22], 0.0);
    assert_eq!(teh_feats[0].1[23], 0.0);
    assert_eq!(teh_feats[0].1[24], 0.0);

    // 2. Empty context (`recent_context = &[]`, `prev_word = None`) leaves neural features 0.0.
    let cold_feats = scorer.collect_reranker_training_candidates(
        "recenyc",
        &EvalContext::default(),
        &cfg,
        &EmptyUserRules,
    );
    for (_, f) in &cold_feats {
        assert_eq!(f[22], 0.0);
        assert_eq!(f[23], 0.0);
        assert_eq!(f[24], 0.0);
    }

    // 3. `recent_context: &["the"]` vs fallback `prev_word: Some("the")` produce identical feat[22..=24].
    let ctx_ring_feats = scorer.collect_reranker_training_candidates(
        "recenyc",
        &EvalContext {
            prev_word: Some("the"),
            recent_context: &["the"],
            ..EvalContext::default()
        },
        &cfg,
        &EmptyUserRules,
    );
    let ctx_prev_feats = scorer.collect_reranker_training_candidates(
        "recenyc",
        &EvalContext {
            prev_word: Some("the"),
            ..EvalContext::default()
        },
        &cfg,
        &EmptyUserRules,
    );
    let rec_ring = ctx_ring_feats
        .iter()
        .find(|(c, _)| c == "recency")
        .expect("recency candidate")
        .1;
    let rec_prev = ctx_prev_feats
        .iter()
        .find(|(c, _)| c == "recency")
        .expect("recency candidate")
        .1;
    let recent_excess = ctx_ring_feats
        .iter()
        .find(|(c, _)| c == "recent")
        .map(|(_, f)| f[20])
        .unwrap_or(0.0);
    let expected_recent_keep = if recent_excess > 0.45 {
        (1.0 - (recent_excess - 0.45) * 1.5).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let expected_margin = 3.0 - 0.5 * expected_recent_keep;
    assert!(
        (rec_ring[22] - expected_margin).abs() < 1e-4,
        "margin={} expected={}",
        rec_ring[22],
        expected_margin
    );
    assert!(rec_ring[23] > 0.99, "prob={}", rec_ring[23]);
    assert!((rec_ring[24] - 3.0).abs() < 1e-4, "vs_oov={}", rec_ring[24]);
    assert!((rec_ring[22] - rec_prev[22]).abs() < 1e-6);
    assert!((rec_ring[23] - rec_prev[23]).abs() < 1e-6);
    assert!((rec_ring[24] - rec_prev[24]).abs() < 1e-6);
}

#[cfg(feature = "dev-tools")]
#[test]
fn step5_pre_softmax_damped_advantage_monotonicity_and_stem_zeroing() {
    // Test motor-excess damping `keep` across increasing `excess` and `stem_dominated = true`.
    // `"the"` + `"traim"`:
    // - `"train"` (`dl=1` adjacent `m->n`, `raw_edit = 0.68 -> excess = 0.0, keep = 1.0`, `score ~ 0.193 < 0.25` so Stage 2 runs)
    // - `"trail"` (`dl=1` non-adjacent `m->l`, `raw_edit = 1.45 -> excess = 0.77, keep = 0.52`)
    // - `"trains"` (`dl=2` inflection of `"train"` with `excess >= 0.45 -> stem_dominated = true, keep = 0.0`).
    let lex = build_synthetic_pack_with_extras(
        &[
            ("the", meta_en(250, 1)),
            ("train", meta_en(155, 2)),
            ("trail", meta_en(155, 3)),
            ("trains", meta_en(180, 4)),
        ],
        &[],
        &[],
    );
    let neural = build_controlled_neural_model(
        &[
            ("the", 0.0),
            ("train", 2.0),
            ("trail", 2.0),
            ("trains", 4.0),
        ],
        0.0,
    );
    let scorer = LatinScorer::new(lex).with_neural_model(neural);
    let cfg = ScorerConfig::default();
    let ctx = EvalContext {
        prev_word: Some("the"),
        recent_context: &["the"],
        ..EvalContext::default()
    };

    let feats =
        scorer.collect_reranker_training_candidates("traim", &ctx, &cfg, &EmptyUserRules);
    let f_train = feats.iter().find(|(c, _)| c == "train").unwrap().1;
    let f_trail = feats.iter().find(|(c, _)| c == "trail").unwrap().1;
    let f_trains = feats.iter().find(|(c, _)| c == "trains").unwrap().1;

    assert!(f_train[20] <= 0.45, "train should have no excess damping");
    assert!(
        f_trail[20] > 0.45,
        "trail should have excess > 0.45: {}",
        f_trail[20]
    );
    assert!(
        (f_train[24] - 2.0).abs() < 1e-4,
        "undamped vs_oov expected 2.0, got {}",
        f_train[24]
    );
    assert!(
        f_trail[24] < f_train[24] && f_trail[24] > 0.0,
        "excess damping must strictly decay damped_neural_vs_oov: 0 < trail={} < train={}",
        f_trail[24],
        f_train[24]
    );
    assert!(
        f_trail[23] < f_train[23],
        "excess damping must strictly reduce damped_neural_prob: trail={} < train={}",
        f_trail[23],
        f_train[23]
    );
    // `trains` is stem-dominated by `train` (`keep = 0.0`, so positive advantage is zeroed).
    assert_eq!(f_trains[24], 0.0);

    let excess = f_trail[20];
    let expected_keep = (1.0 - (excess - 0.45) * 1.5).clamp(0.0, 1.0);
    assert!(
        (f_trail[24] - 2.0 * expected_keep).abs() < 1e-4,
        "expected damped_vs_oov={}, got {}",
        2.0 * expected_keep,
        f_trail[24]
    );
}

#[test]
fn step5_synthetic_neural_rare_word_unlock_cold_unchanged_and_stem_guard() {
    let lex = build_synthetic_pack_with_extras(
        &[
            ("the", meta_en(250, 1)),
            ("recency", meta_en(62, 2)),
            ("recent", meta_en(144, 3)),
            ("nitration", meta_en(57, 4)),
            ("is", meta_en(250, 5)),
            ("disable", meta_en(150, 6)),
            ("disabled", meta_en(170, 7)),
        ],
        &[],
        &[],
    );
    let neural = build_controlled_neural_model(
        &[
            ("the", 0.0),
            ("recency", 3.0),
            ("recent", 0.4),
            ("nitration", 0.2),
            ("is", 0.0),
            ("disable", 0.0),
            ("disabled", 4.0),
        ],
        0.0,
    );
    let scorer = LatinScorer::new(lex)
        .with_neural_model(neural)
        .with_reranker(synthetic_v2_neural_gbdt());
    let cfg = ScorerConfig::default();

    // 1. Cold `recenyc` and `intration` stay Unchanged (no context unlock).
    assert!(matches!(
        scorer.evaluate("recenyc", &EvalContext::default(), &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));
    assert!(matches!(
        scorer.evaluate("intration", &EvalContext::default(), &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged { .. }
    ));

    // 2. Context `"the"` unlocks rare word `recency` (`freq=62 < 72`) via neural gate + v2 GBDT.
    let ctx_the = EvalContext {
        prev_word: Some("the"),
        recent_context: &["the"],
        ..EvalContext::default()
    };
    match scorer.evaluate("recenyc", &ctx_the, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "recency"),
        other => panic!("expected `the recenyc -> recency`, got {other:?}"),
    }

    // 3. `is dsaible -> disable` across all 3 Aggressiveness presets even when neural prefers `disabled`.
    let ctx_is = EvalContext {
        prev_word: Some("is"),
        recent_context: &["is"],
        ..EvalContext::default()
    };
    for aggr in [
        Aggressiveness::Conservative,
        Aggressiveness::Balanced,
        Aggressiveness::Aggressive,
    ] {
        let acfg = ScorerConfig {
            aggressiveness: aggr,
            ..ScorerConfig::default()
        };
        match scorer.evaluate("dsaible", &ctx_is, &acfg, &EmptyUserRules) {
            EvalOutcome::Autocorrect { replacement, .. } => {
                assert_eq!(replacement, "disable", "aggr={aggr:?}");
            }
            other => panic!("expected `is dsaible -> disable` for {aggr:?}, got {other:?}"),
        }
    }
}

#[test]
fn path_b_closed_allowlist_dl2_open_class_rejected_and_or_of_gated() {
    let lex = build_synthetic_pack_with_extras(
        &[
            ("sent", meta_en(200, 1)),
            ("form", meta_en(210, 2)),
            ("from", meta_en(240, 3)),
            ("i", meta_en(250, 4)),
            ("think", meta_en(210, 5)),
            ("there", meta_en(230, 6)),
            ("their", meta_en(230, 7)),
            ("they're", meta_en(210, 8)),
            ("your", meta_en(230, 9)),
            ("you're", meta_en(210, 10)),
            ("cup", meta_en(180, 11)),
            ("or", meta_en(240, 12)),
            ("of", meta_en(250, 13)),
            ("rag", meta_en(150, 14)),
            ("tag", meta_en(160, 15)),
            ("bot", meta_en(150, 16)),
            ("not", meta_en(240, 17)),
            ("git", meta_en(150, 18)),
            ("get", meta_en(240, 19)),
            ("seen", meta_en(210, 20)),
            ("been", meta_en(230, 21)),
            ("meant", meta_en(190, 22)),
            ("mean", meta_en(210, 23)),
        ],
        &[("rag", "tag"), ("bot", "not")],
        &[
            ("sent", "from", 200),
            ("cup", "of", 230),
            ("sent", "tag", 240),
            ("sent", "not", 240),
            ("sent", "get", 240),
            ("sent", "been", 240),
            ("sent", "mean", 240),
        ],
    );
    let cfg = ScorerConfig::default();

    // 1. Without neural model: `sent form -> from` passes Guard 3; `or <-> of` is blocked;
    //    open-class words (`rag`, `bot`, `git`, `seen`, `meant`) are ALWAYS rejected.
    let scorer_no_neural = LatinScorer::new(lex);
    let (cand, cand_s, typed_s) = scorer_no_neural
        .find_real_word_context_alternative("form", "sent", &cfg, &EmptyUserRules)
        .expect("sent form -> from should trigger Guard 3");
    assert_eq!(cand, "from");
    assert!(cand_s > typed_s);

    assert!(
        scorer_no_neural
            .find_real_word_context_alternative("or", "cup", &cfg, &EmptyUserRules)
            .is_none(),
        "or <-> of must not trigger without neural_margin >= 2.0"
    );
    for open_word in ["rag", "bot", "git", "seen", "meant"] {
        assert!(
            scorer_no_neural
                .find_real_word_context_alternative(open_word, "sent", &cfg, &EmptyUserRules)
                .is_none(),
            "open-class word {open_word:?} must never trigger Path B"
        );
    }

    // 2. With neural model where `neural_margin("of" - "or") = 1.5 < 2.0`: `cup or` stays None;
    //    `i think there` (DL >= 2, weighted_keyboard_cost > 1.25) resolves to `they're`.
    let neural_mid = build_controlled_neural_model(
        &[
            ("think", 0.0),
            ("cup", 0.0),
            ("there", 0.0),
            ("their", -0.2),
            ("they're", 2.0),
            ("your", 0.0),
            ("you're", 2.0),
            ("or", 0.0),
            ("of", 1.5),
        ],
        0.0,
    );
    let scorer_mid = scorer_no_neural.with_neural_model(neural_mid);
    let (cand_dl2, c_s, t_s) = scorer_mid
        .find_real_word_context_alternative_with_ctx(
            "there",
            "think",
            &["i", "think"],
            &cfg,
            &EmptyUserRules,
        )
        .expect("DL >= 2 function pair there -> they're should fire via neural context");
    assert_eq!(cand_dl2, "they're");
    assert!(c_s > t_s);

    let (cand_your, _, _) = scorer_mid
        .find_real_word_context_alternative_with_ctx(
            "your",
            "think",
            &["i", "think"],
            &cfg,
            &EmptyUserRules,
        )
        .expect("DL >= 2 function pair your -> you're should fire");
    assert_eq!(cand_your, "you're");

    assert!(
        scorer_mid
            .find_real_word_context_alternative_with_ctx(
                "or",
                "cup",
                &["cup"],
                &cfg,
                &EmptyUserRules,
            )
            .is_none(),
        "or <-> of with neural_margin=1.5 (< 2.0) must remain gated"
    );

    // 3. With `neural_margin("of" - "or") = 2.5 >= 2.0` and `bg >= 0.85 && typed_bg < 0.05`: `cup or -> of` fires.
    let neural_strong = build_controlled_neural_model(
        &[("cup", 0.0), ("or", 0.0), ("of", 2.5)],
        0.0,
    );
    let scorer_strong = scorer_mid.with_neural_model(neural_strong);
    let (cand_of, bg_of, bg_or) = scorer_strong
        .find_real_word_context_alternative_with_ctx(
            "or",
            "cup",
            &["cup"],
            &cfg,
            &EmptyUserRules,
        )
        .expect("cup or -> of must fire when bg >= 0.85, typed_bg < 0.05, neural_margin >= 2.0");
    assert_eq!(cand_of, "of");
    assert!(bg_of >= 0.85 && bg_or < 0.05);
}

#[cfg(feature = "dev-tools")]
#[test]
fn step5_sub_threshold_min_raw_edit_fallback_and_softmax_temp_quarter() {
    // When ALL candidates score `< t_auto (0.14)`, `min_raw_edit` must fall back to the
    // cleanest motor candidate (`recency`), damping high-edit `regency`/`recent`, and
    // `NEURAL_SOFTMAX_TEMP = 0.25` must lift a `+0.70` winner above `prob >= 0.55`.
    let lex = build_synthetic_pack_with_extras(
        &[
            ("the", meta_en(250, 1)),
            ("recency", meta_en(63, 2)),
            ("recent", meta_en(144, 3)),
            ("regency", meta_en(80, 4)),
            ("decency", meta_en(90, 5)),
        ],
        &[],
        &[],
    );
    // Set `recency = +0.70`, competitors `= +0.0` (before damping), `oov = 0.0`.
    // At `T = 1.0`, `exp(0.70) / (exp(0.70) + 4) = 0.334 < 0.55`.
    // At `T = 0.25`, `exp(2.80) / (exp(2.80) + 4) = 0.804 >= 0.55`.
    let neural = build_controlled_neural_model(
        &[
            ("the", 0.0),
            ("recency", 0.70),
            ("recent", 0.40),
            ("regency", 0.80),
            ("decency", 0.60),
        ],
        0.0,
    );
    let scorer = LatinScorer::new(lex)
        .with_neural_model(neural)
        .with_reranker(synthetic_v2_neural_gbdt());
    let cfg = ScorerConfig::default();
    let ctx = EvalContext {
        prev_word: Some("the"),
        recent_context: &["the"],
        ..EvalContext::default()
    };

    let feats =
        scorer.collect_reranker_training_candidates("recenyc", &ctx, &cfg, &EmptyUserRules);
    let f_recency = feats.iter().find(|(c, _)| c == "recency").unwrap().1;
    let f_regency = feats.iter().find(|(c, _)| c == "regency").unwrap().1;
    let f_decency = feats.iter().find(|(c, _)| c == "decency").unwrap().1;

    assert_eq!(f_recency[20], 0.0, "recency is the motor anchor");
    assert!(f_regency[20] > 0.45, "regency excess={}", f_regency[20]);
    assert!(f_decency[20] > 0.45, "decency excess={}", f_decency[20]);
    assert!(
        f_regency[24] < 0.80,
        "regency must be damped below 0.80 even when all heuristic scores < t_auto: {}",
        f_regency[24]
    );
    assert!(
        f_decency[24] < 0.60,
        "decency must be damped below 0.60: {}",
        f_decency[24]
    );
    assert!(
        f_recency[23] >= 0.55 && f_recency[24] >= 0.60 && f_recency[22] >= 0.25,
        "expected T=0.25 softmax unlock thresholds met: prob={}, vs_oov={}, margin={}",
        f_recency[23],
        f_recency[24],
        f_recency[22]
    );

    match scorer.evaluate("recenyc", &ctx, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "recency"),
        other => panic!("expected `the recenyc -> recency`, got {other:?}"),
    }
}

#[test]
fn sentence_start_title_case_does_not_unmask_cased_only_or_proper_noun_cap() {
    use crate::lexicon::{FLAG_CASED_ONLY, FLAG_SHIELD};

    let meta_cased = WordMeta {
        freq0: 210,
        freq1: 210,
        variant_mask: 0x03,
        flags: FLAG_CASED_ONLY,
        word_id: 1,
    };
    let meta_tech = WordMeta {
        freq0: 190,
        freq1: 190,
        variant_mask: 0x03,
        flags: FLAG_SHIELD,
        word_id: 2,
    };
    let lex = synthetic_lexicon(
        "en",
        &[
            ("rio", meta_cased),
            ("the", meta_en(250, 3)),
            ("marton", meta_en(160, 4)),
            ("margon", meta_en(140, 5)),
            ("hyprland", meta_tech),
        ],
        &[("marton", "Marton")],
        &[],
        LanguageRules::default(),
    );
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig {
        auto_capitalize_sentence: false,
        ..ScorerConfig::default()
    };
    let sent_start = EvalContext {
        at_sentence_start: true,
        ..EvalContext::default()
    };
    let mid_sentence = EvalContext {
        at_sentence_start: false,
        ..EvalContext::default()
    };

    // 1. `"Teh "` at sentence start with `auto_capitalize_sentence == false` still projects `"The"`.
    match scorer.evaluate("Teh", &sent_start, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "The"),
        other => panic!("expected sentence-start Teh -> The, got {other:?}"),
    }

    // 2. `"Roi"` / `"Densi"` at sentence start must NOT unmask FLAG_CASED_ONLY `"Rio"` / `"Denis"`,
    //    while mid-sentence TitleCase DOES unmask them.
    assert!(
        matches!(
            scorer.evaluate("Roi", &sent_start, &cfg, &EmptyUserRules),
            EvalOutcome::Unchanged { .. }
        ),
        "sentence-start Roi must not unmask FLAG_CASED_ONLY Rio"
    );
    match scorer.evaluate("Roi", &mid_sentence, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "Rio"),
        other => panic!("expected mid-sentence Roi -> Rio, got {other:?}"),
    }

    // 3. Proper-noun freq.min(110) cap stays active at sentence start (`Maryon -> Margon`),
    //    while mid-sentence `Maryon` unlocks full freq `160` -> `Marton`.
    match scorer.evaluate("Maryon", &sent_start, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "Margon"),
        other => panic!("expected sentence-start Maryon -> Margon, got {other:?}"),
    }
    match scorer.evaluate("Maryon", &mid_sentence, &cfg, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } => assert_eq!(replacement, "Marton"),
        other => panic!("expected mid-sentence Maryon -> Marton, got {other:?}"),
    }

    // 4. `allow_title_case_learn`: FLAG_TECH word at sentence start must have `do_not_learn: true`,
    //    whereas mid-sentence TitleCase allows learning (`do_not_learn: false`).
    assert_eq!(
        scorer.evaluate("Hyprland", &sent_start, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged {
            reason: MatchKind::ValidWord,
            do_not_learn: true,
        }
    );
    assert_eq!(
        scorer.evaluate("Hyprland", &mid_sentence, &cfg, &EmptyUserRules),
        EvalOutcome::Unchanged {
            reason: MatchKind::ValidWord,
            do_not_learn: false,
        }
    );
}

#[test]
fn scorer_guards_against_nan_gbdt_and_extreme_neural_scores() {
    use crate::reranker::{FlatNode, MonotonicTree, RERANKER_VERSION};

    let lex = build_synthetic_pack_with_extras(
        &[
            ("the", meta_en(250, 1)),
            ("recent", meta_en(180, 2)),
            ("recency", meta_en(120, 3)),
        ],
        &[],
        &[],
    );
    let nan_gbdt = MonotonicGbdt {
        version: RERANKER_VERSION,
        max_depth: 1,
        num_features: NUM_FEATURES as u8,
        base_score: f32::NAN,
        learning_rate: 1.0,
        trees: vec![MonotonicTree {
            nodes: vec![FlatNode {
                feature_idx: -1,
                threshold_or_leaf: f32::INFINITY,
                left_child: 0,
                right_child: 0,
            }],
        }],
    };
    let mut extreme_neural = build_controlled_neural_model(
        &[("the", 0.0), ("recent", 1.0), ("recency", 2.0)],
        0.0,
    );
    // Inject a huge bias via override is not possible directly, so use a high-magnitude bias
    // via build_controlled_neural_model (`9999.0` -> triggers softmax exp overflow without clamping).
    let _ = &mut extreme_neural;
    let overflow_neural = build_controlled_neural_model(
        &[("the", 0.0), ("recent", 100.0), ("recency", 9999.0)],
        -9999.0,
    );

    let scorer = LatinScorer::new(lex)
        .with_reranker(nan_gbdt)
        .with_neural_model(overflow_neural);
    let cfg = ScorerConfig::default();
    let ctx = EvalContext {
        prev_word: Some("the"),
        recent_context: &["the"],
        ..EvalContext::default()
    };
    let exp = scorer.explain("recenyc", &ctx, &cfg, &EmptyUserRules);
    assert!(!exp.top_candidates.is_empty());
    for cand in &exp.top_candidates {
        assert!(cand.score.is_finite(), "non-finite cand score: {:?}", cand);
    }
    if let EvalOutcome::Autocorrect { score, margin, .. } = exp.outcome {
        assert!(score.is_finite() && margin.is_finite());
    }
}

#[test]
fn f07_unmerged_compound_blocklist_case_insensitive() {
    let rules = LanguageRules {
        replacements: vec![crate::lexicon::ReplacementRule {
            typed: "iam".to_string(),
            fix: "I am".to_string(),
            kind: crate::lexicon::ReplacementKind::UnmergedCompound,
        }],
        ..LanguageRules::default()
    };
    let lex = synthetic_lexicon(
        "en",
        &[(
            "hello",
            WordMeta {
                freq0: 200,
                freq1: 200,
                variant_mask: 0x03,
                flags: 0,
                word_id: 1,
            },
        )],
        &[],
        &[],
        rules,
    );
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig {
        enable_missed_space_split: true,
        ..ScorerConfig::default()
    };
    let mut store = crate::store::RuleStore::in_memory(crate::store::Preset::Balanced);
    store.add_session_pair_block("iam", "i am");
    let outcome = scorer.evaluate("iam", &EvalContext::default(), &cfg, &store);
    assert!(
        !matches!(outcome, EvalOutcome::Autocorrect { .. }),
        "expected blocklist match on lowercased fix, got {outcome:?}"
    );
}

#[test]
fn f06_dialect_mapped_offensive_filtered() {
    use crate::lexicon::FLAG_OFFENSIVE;
    let mut wb = MapBuilder::memory();
    wb.insert(
        b"color",
        WordMeta {
            freq0: 180,
            freq1: 0,
            variant_mask: 0x01,
            flags: 0,
            word_id: 1,
        }
        .pack(),
    )
    .unwrap();
    wb.insert(
        b"colour",
        WordMeta {
            freq0: 0,
            freq1: 180,
            variant_mask: 0x02,
            flags: FLAG_OFFENSIVE,
            word_id: 2,
        }
        .pack(),
    )
    .unwrap();
    let hdr = PackHeader {
        lang: "en".to_string(),
        pack_version: [0, 4, 2],
        tier: PackTier::Data,
        variants: vec!["en-US".to_string(), "en-GB".to_string()],
        freq_slots: vec![0x01, 0x02],
        default_variant_idx: 0,
        feature_flags: 0,
    };
    let img = serialize_skdict_v3(&SkdictV3Payload {
        header: &hdr,
        words_fst: &wb.into_inner().unwrap(),
        variant_rewrites: &[(1, vec![("color".to_string(), "colour".to_string())])],
        ..Default::default()
    });
    let lex = PackLexicon::from_owned_bytes(img).unwrap();
    let scorer = LatinScorer::new(lex);
    let cfg = ScorerConfig {
        dialect: crate::Dialect::EnGb,
        ..ScorerConfig::default()
    };
    let exp = scorer.explain("colr", &EvalContext::default(), &cfg, &EmptyUserRules);
    assert!(
        exp.top_candidates.iter().all(|c| c.replacement != "colour"),
        "offensive dialect-mapped candidate leaked: {:?}",
        exp.top_candidates
    );
}

#[cfg(feature = "bundled-en")]
#[test]
fn test_rf2_evaluate_and_explain_candidate_pool_parity() {
    let scorer = LatinScorer::new_bundled().expect("bundled scorer loads");
    let cfg = ScorerConfig::default();
    let rules = EmptyUserRules;
    for (word, prev) in [
        ("chagnes", None),
        ("soemtimes", None),
        ("recieve", Some("did")),
        ("definately", Some("will")),
        ("implementintion", Some("the")),
    ] {
        let ctx = EvalContext {
            prev_word: prev,
            ..EvalContext::default()
        };
        let ev = scorer.evaluate(word, &ctx, &cfg, &rules);
        let ex = scorer.explain(word, &ctx, &cfg, &rules);
        assert_eq!(
            ev, ex.outcome,
            "evaluate() vs explain() outcome diverged for {word:?} (prev={prev:?})"
        );
    }
}
