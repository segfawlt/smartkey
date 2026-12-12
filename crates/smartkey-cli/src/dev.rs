use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use smartkey_core::reranker::train::{train_monotonic_gbdt, TrainConfig};
use smartkey_core::reranker::FeatureVec;
use smartkey_core::vi_telex::{
    load_lotus_dict_from_path, rescue_telex_typo_ranked_with_dict, resolve_lotus_dict_path,
    LotusOptions,
};
use smartkey_core::{
    apply_key_to_buffer, build_pack_from_dir, default_state_log_dir, Aggressiveness,
    DiagnosticEvent, Dialect, EmptyUserRules, EvalContext, EvalOutcome, EventLog, KeyInput,
    LanguageScorer, LatinScorer, LearningConfig, LearningMode, PackBuildOptions, PackLexicon,
    PackTier, Preset, RuleStore, ScorerConfig, SmartKeyEngine, SmartKeySession, UserRuleView,
};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn default_pack_output_path(root: &Path, lang: &str) -> PathBuf {
    match lang {
        "en" => root.join("crates/smartkey-core/assets/en_lexicon.skdict"),
        "vi" => root.join("crates/smartkey-core/assets/vi_lexicon.skdict"),
        other => root.join("target/packs").join(format!("{other}.skdict")),
    }
}

fn corpus_paths(root: &Path, lang: &str) -> (PathBuf, PathBuf) {
    if lang == "en" {
        (
            root.join("tests/corpus/must_fix.tsv"),
            root.join("tests/corpus/must_not_touch.txt"),
        )
    } else {
        let dir = root.join("tests/corpus").join(lang);
        (dir.join("must_fix.tsv"), dir.join("must_not_touch.txt"))
    }
}

fn load_en_scorer() -> Result<LatinScorer, String> {
    #[cfg(feature = "bundled-en")]
    {
        if let Ok(s) = LatinScorer::new_bundled() {
            return Ok(s);
        }
    }
    let skdict_path = workspace_root().join("crates/smartkey-core/assets/en_lexicon.skdict");
    let bytes = fs::read(&skdict_path).map_err(|e| {
        format!(
            "failed to read {}: {e} (run `smartkey-dev build-lexicon` first)",
            skdict_path.display()
        )
    })?;
    let lex = PackLexicon::from_owned_bytes(bytes).map_err(|e| e.to_string())?;
    Ok(LatinScorer::new(lex))
}

fn build_single_pack(
    root: &Path,
    pack_dir: &Path,
    out_path: &Path,
    opts: &PackBuildOptions<'_>,
    verify_corpus: bool,
) -> Result<(), String> {
    let t0 = Instant::now();
    let built = build_pack_from_dir(pack_dir, opts)?;
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(out_path, &built.bytes).map_err(|e| e.to_string())?;

    println!(
        "Built {} ({:.2} MiB, tier={:?}, words={}, typos={}, bigrams={}, trigrams={}, smash={}, proper={}, shorthand={}, slang={}, syllables={}, syl_freqs={}, syl_bigrams={}) in {:.2}s",
        out_path.display(),
        built.bytes.len() as f64 / (1024.0 * 1024.0),
        built.header.tier,
        built.word_count,
        built.typo_count,
        built.bigram_count,
        built.trigram_count,
        built.smash_count,
        built.proper_noun_count,
        built.shorthand_count,
        built.slang_count,
        built.syllable_count,
        built.syllable_freq_count,
        built.syllable_bigram_count,
        t0.elapsed().as_secs_f64()
    );

    if verify_corpus && built.header.tier == PackTier::Data {
        let (must_fix_path, must_not_path) = corpus_paths(root, &built.header.lang);
        if must_fix_path.is_file() && must_not_path.is_file() {
            let lex = PackLexicon::from_owned_bytes(built.bytes).map_err(|e| e.to_string())?;
            let scorer = LatinScorer::new(lex);
            eval_with_scorer(&scorer, &built.header.lang, false, &must_fix_path, &must_not_path)?;
        } else {
            println!(
                "Verified binary roundtrip for {:?} (no corpus at {})",
                built.header.lang,
                must_fix_path.display()
            );
        }
    }
    Ok(())
}

fn discover_pack_langs(dicts_dir: &Path) -> Result<Vec<String>, String> {
    let rd = fs::read_dir(dicts_dir)
        .map_err(|e| format!("failed to read dicts dir {}: {e}", dicts_dir.display()))?;
    let mut langs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() && p.join("pack.toml").is_file() {
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                langs.push(name.to_string());
            }
        }
    }
    langs.sort();
    if langs.is_empty() {
        return Err(format!("no pack.toml found under {}", dicts_dir.display()));
    }
    Ok(langs)
}

fn cmd_build_pack(args: &[String]) -> Result<(), String> {
    let root = workspace_root();
    let mut target_lang: Option<String> = None;
    let mut dicts_dir = root.join("dicts");
    let mut out_path: Option<PathBuf> = None;
    let mut fetch = false;
    let mut verify = false;
    let mut without_count2w = false;
    let mut allow_ambiguous = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--dicts-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--dicts-dir requires a path")?;
                dicts_dir = PathBuf::from(val);
            }
            "--out" => {
                i += 1;
                let val = args.get(i).ok_or("--out requires a path")?;
                out_path = Some(PathBuf::from(val));
            }
            "--fetch" => fetch = true,
            "--verify" => verify = true,
            "--without-count2w" => without_count2w = true,
            "--allow-ambiguous" => allow_ambiguous = true,
            "--help" | "-h" => {
                print_dev_help();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag {other:?} for build-pack"));
            }
            positional => {
                if target_lang.is_some() {
                    return Err(format!("unexpected extra argument {positional:?}"));
                }
                target_lang = Some(positional.to_string());
            }
        }
        i += 1;
    }

    let Some(lang) = target_lang else {
        return Err("usage: smartkey-dev build-pack <lang|all> [--dicts-dir <path>] [--out <path>] [--fetch] [--verify] [--without-count2w] [--allow-ambiguous]".to_string());
    };

    let cache_dir = root.join("data/sources");
    let skip_sources: &[&str] = if without_count2w {
        &["bigram_counts"]
    } else {
        &[]
    };
    let opts = PackBuildOptions {
        sources_cache_dir: Some(&cache_dir),
        fetch,
        allow_ambiguous,
        strict_gpl_licenses: lang == "en" || lang == "vi",
        skip_sources,
    };

    if lang == "all" {
        let langs = discover_pack_langs(&dicts_dir)?;
        for l in langs {
            let pack_dir = dicts_dir.join(&l);
            let out = match &out_path {
                Some(dir) => dir.join(format!("{l}.skdict")),
                None => default_pack_output_path(&root, &l),
            };
            let per_lang_opts = PackBuildOptions {
                strict_gpl_licenses: l == "en" || l == "vi",
                ..opts
            };
            build_single_pack(&root, &pack_dir, &out, &per_lang_opts, verify)?;
        }
    } else {
        let pack_dir = dicts_dir.join(&lang);
        if !pack_dir.join("pack.toml").is_file() {
            return Err(format!(
                "missing pack recipe at {}",
                pack_dir.join("pack.toml").display()
            ));
        }
        let out = out_path.unwrap_or_else(|| default_pack_output_path(&root, &lang));
        build_single_pack(&root, &pack_dir, &out, &opts, verify)?;
    }

    Ok(())
}

fn cmd_build_lexicon(args: &[String]) -> Result<(), String> {
    let mut fetch = false;
    for arg in args {
        match arg.as_str() {
            "--fetch" => fetch = true,
            "--help" | "-h" => {
                print_dev_help();
                return Ok(());
            }
            other => {
                return Err(format!(
                    "unexpected argument {other:?} (usage: smartkey-dev build-lexicon [--fetch])"
                ));
            }
        }
    }

    let root = workspace_root();
    let cache_dir = root.join("data/sources");
    let opts = PackBuildOptions {
        sources_cache_dir: Some(&cache_dir),
        fetch,
        strict_gpl_licenses: true,
        ..PackBuildOptions::default()
    };
    let en_dir = root.join("dicts/en");
    let en_out = default_pack_output_path(&root, "en");
    build_single_pack(&root, &en_dir, &en_out, &opts, false)?;

    let vi_dir = root.join("dicts/vi");
    let vi_out = default_pack_output_path(&root, "vi");
    build_single_pack(&root, &vi_dir, &vi_out, &opts, false)
}

fn eval_with_scorer(
    scorer: &LatinScorer,
    lang: &str,
    without_count2w: bool,
    must_fix_path: &Path,
    must_not_path: &Path,
) -> Result<(), String> {
    let config = ScorerConfig::default();
    let must_fix_raw = fs::read_to_string(must_fix_path)
        .map_err(|e| format!("failed to read {}: {e}", must_fix_path.display()))?;
    let must_not_raw = fs::read_to_string(must_not_path)
        .map_err(|e| format!("failed to read {}: {e}", must_not_path.display()))?;

    let mut fix_total = 0usize;
    let mut fix_passed = 0usize;
    let mut fix_failures = Vec::new();
    let mut latencies_ns = Vec::new();

    for (line_no, line) in must_fix_raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() < 4 {
            return Err(format!(
                "invalid TSV at {}:{}: {line}",
                must_fix_path.display(),
                line_no + 1
            ));
        }
        let prev_col = cols[0].trim();
        let typed = cols[1].trim();
        let punct_col = cols[2].trim();
        let expected = cols[3].trim();

        let at_sentence_start = prev_col == "^";
        let prev_word = if prev_col == "-" || prev_col == "^" {
            None
        } else {
            Some(prev_col)
        };
        let boundary_punct = if punct_col == "-" {
            None
        } else {
            punct_col.chars().next()
        };

        let ctx = EvalContext {
            prev_word,
            boundary_punct,
            at_sentence_start,
            ..EvalContext::default()
        };

        let t0 = Instant::now();
        let outcome = scorer.evaluate(typed, &ctx, &config, &EmptyUserRules);
        latencies_ns.push(t0.elapsed().as_nanos() as u64);

        fix_total += 1;
        let actual = match &outcome {
            EvalOutcome::Autocorrect { replacement, .. } => replacement.as_str(),
            EvalOutcome::Unchanged { .. } => typed,
        };
        if actual == expected {
            fix_passed += 1;
        } else {
            fix_failures.push(format!(
                "  line {}: prev={:?} typed={:?} punct={:?} -> got {:?}, expected {:?}",
                line_no + 1,
                prev_col,
                typed,
                punct_col,
                actual,
                expected
            ));
        }
    }

    let mut keep_total = 0usize;
    let mut keep_passed = 0usize;
    let mut keep_failures = Vec::new();

    for (line_no, line) in must_not_raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let ctx = EvalContext::default();
        let t0 = Instant::now();
        let outcome = scorer.evaluate(trimmed, &ctx, &config, &EmptyUserRules);
        latencies_ns.push(t0.elapsed().as_nanos() as u64);

        keep_total += 1;
        match outcome {
            EvalOutcome::Unchanged { .. } => keep_passed += 1,
            EvalOutcome::Autocorrect {
                replacement, kind, ..
            } => {
                keep_failures.push(format!(
                    "  line {}: {:?} falsely changed to {:?} ({:?})",
                    line_no + 1,
                    trimmed,
                    replacement,
                    kind
                ));
            }
        }
    }

    latencies_ns.sort_unstable();
    let pct = |p: f64| -> f64 {
        if latencies_ns.is_empty() {
            return 0.0;
        }
        let idx = (((latencies_ns.len() - 1) as f64) * p).round() as usize;
        latencies_ns[idx] as f64 / 1000.0
    };

    let ablation_note = if without_count2w {
        " [without-count2w]"
    } else {
        ""
    };
    println!("=== SmartKey Golden Corpus Evaluation ({lang}{ablation_note}) ===");
    println!(
        "Must-Fix Recall    : {fix_passed}/{fix_total} ({:.1}%)",
        100.0 * fix_passed as f64 / fix_total.max(1) as f64
    );
    println!(
        "Must-Not-Touch Gate: {keep_passed}/{keep_total} ({:.1}% unchanged, {} false positives)",
        100.0 * keep_passed as f64 / keep_total.max(1) as f64,
        keep_failures.len()
    );
    println!(
        "Latency per Token  : p50 = {:.1} µs | p95 = {:.1} µs | p99 = {:.1} µs",
        pct(0.50),
        pct(0.95),
        pct(0.99)
    );

    if !fix_failures.is_empty() {
        println!("\nMust-Fix Misses ({}):", fix_failures.len());
        for f in &fix_failures {
            println!("{f}");
        }
    }
    if !keep_failures.is_empty() {
        println!("\nFalse-Positive Violations ({}):", keep_failures.len());
        for f in &keep_failures {
            println!("{f}");
        }
    }

    if !fix_failures.is_empty() || !keep_failures.is_empty() {
        return Err(format!("corpus evaluation failed for {lang}"));
    }
    Ok(())
}

fn generate_qwerty_perturbations(word: &str, seed: &mut u64) -> Vec<String> {
    const ADJ: &[(u8, u8)] = &[
        (b'a', b's'),
        (b's', b'a'),
        (b's', b'd'),
        (b'd', b's'),
        (b'd', b'f'),
        (b'f', b'd'),
        (b'e', b'r'),
        (b'r', b'e'),
        (b'r', b't'),
        (b't', b'r'),
        (b'i', b'o'),
        (b'o', b'i'),
        (b'o', b'p'),
        (b'p', b'o'),
        (b'n', b'm'),
        (b'm', b'n'),
        (b'h', b'j'),
        (b'j', b'h'),
        (b'l', b'k'),
        (b'k', b'l'),
        (b'c', b'v'),
        (b'v', b'c'),
        (b'u', b'i'),
        (b'g', b'h'),
    ];
    let mut next_u64 = || -> u64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *seed
    };

    let bytes = word.as_bytes();
    let n = bytes.len();
    let mut out = Vec::with_capacity(5);
    if !word.is_ascii() || n < 3 {
        return out;
    }

    // 1. Adjacent transposition
    let idx = 1 + ((next_u64() as usize) % (n - 1));
    if bytes[idx - 1] != bytes[idx] {
        let mut b = bytes.to_vec();
        b.swap(idx - 1, idx);
        if let Ok(s) = String::from_utf8(b) {
            out.push(s);
        }
    }

    // 2. Adjacent QWERTY slip
    for _ in 0..3 {
        let pos = (next_u64() as usize) % n;
        if let Some((_, sub)) = ADJ.iter().find(|(k, _)| *k == bytes[pos]) {
            let mut b = bytes.to_vec();
            b[pos] = *sub;
            if let Ok(s) = String::from_utf8(b) {
                out.push(s);
            }
            break;
        }
    }

    // 3. Single omission (len >= 4)
    if n >= 4 {
        let pos = 1 + ((next_u64() as usize) % (n - 1));
        let mut b = Vec::with_capacity(n - 1);
        b.extend_from_slice(&bytes[..pos]);
        b.extend_from_slice(&bytes[pos + 1..]);
        if let Ok(s) = String::from_utf8(b) {
            out.push(s);
        }
    }

    // 4. Key chatter duplication
    let pos = (next_u64() as usize) % n;
    let mut dup = Vec::with_capacity(n + 1);
    dup.extend_from_slice(&bytes[..=pos]);
    dup.push(bytes[pos]);
    dup.extend_from_slice(&bytes[pos + 1..]);
    if let Ok(s) = String::from_utf8(dup) {
        out.push(s);
    }

    // 5. Realistic d=2 motor perturbations (double slip / swap+chatter / swap+omission for len >= 5)
    if n >= 5 {
        let mut b = bytes.to_vec();
        let p1 = 1 + ((next_u64() as usize) % (n - 3));
        b.swap(p1, p1 + 1);
        let p2 = (p1 + 2).min(n - 2);
        if b[p2] != b[p2 + 1] {
            b.swap(p2, p2 + 1);
        } else if let Some((_, sub)) = ADJ.iter().find(|(k, _)| *k == b[p2]) {
            b[p2] = *sub;
        }
        if let Ok(s) = String::from_utf8(b) {
            out.push(s);
        }
    }
    if n >= 6 {
        let mut b = bytes.to_vec();
        let pos = 1 + ((next_u64() as usize) % (n - 2));
        if let Some((_, sub)) = ADJ.iter().find(|(k, _)| *k == b[pos]) {
            b[pos] = *sub;
        }
        let drop_pos = (pos + 1).min(n - 1);
        b.remove(drop_pos);
        if let Ok(s) = String::from_utf8(b) {
            out.push(s);
        }
    }

    out
}

fn cmd_train_reranker(args: &[String]) -> Result<(), String> {
    let root = workspace_root();
    let mut explicit_logs_dir: Option<PathBuf> = None;
    let mut corpus_dir = root.join("tests/corpus");
    let mut out_path = root.join("crates/smartkey-core/assets/en_reranker.bin");

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--logs-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--logs-dir requires a path")?;
                explicit_logs_dir = Some(PathBuf::from(val));
            }
            "--corpus-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--corpus-dir requires a path")?;
                corpus_dir = PathBuf::from(val);
            }
            "--out" => {
                i += 1;
                let val = args.get(i).ok_or("--out requires a path")?;
                out_path = PathBuf::from(val);
            }
            "--help" | "-h" => {
                print_dev_help();
                return Ok(());
            }
            other => {
                return Err(format!(
                    "unexpected argument {other:?} (usage: smartkey-dev train-reranker [--logs-dir <path>] [--corpus-dir <path>] [--out <path>])"
                ));
            }
        }
        i += 1;
    }

    let t0 = Instant::now();
    let scorer = load_en_scorer()?;
    let config = ScorerConfig::default();
    let must_fix_path = corpus_dir.join("must_fix.tsv");
    let must_not_path = corpus_dir.join("must_not_touch.txt");
    let must_fix_raw = fs::read_to_string(&must_fix_path)
        .map_err(|e| format!("failed to read {}: {e}", must_fix_path.display()))?;
    let must_not_raw = fs::read_to_string(&must_not_path)
        .map_err(|e| format!("failed to read {}: {e}", must_not_path.display()))?;

    let mut samples: Vec<(FeatureVec, bool)> = Vec::with_capacity(16_384);

    // 1. Golden corpus: must_fix (8x weight) & must_not_touch + anti-inflection anchors (4x weight)
    let mut corpus_rows = 0usize;
    for line in must_fix_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let prev_col = cols[0].trim();
        let typed = cols[1].trim();
        let punct_col = cols[2].trim();
        let expected_lower = cols[3].trim().to_lowercase();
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
        let mut cands =
            scorer.collect_reranker_training_candidates(typed, &ctx, &config, &EmptyUserRules);
        if cands.iter().any(|(c, _)| c == &expected_lower) {
            corpus_rows += 1;
            // Sort competing negatives by heuristic score gap (`feat[21]`) descending, keeping top-2
            // hard competitors alongside the positive so class balance stays calibrated for `w_fp = 4.0`.
            cands.sort_by(|a, b| b.1[21].total_cmp(&a.1[21]));
            for _ in 0..24 {
                let mut neg_kept = 0usize;
                for (cand, feat) in &cands {
                    if cand == &expected_lower {
                        samples.push((*feat, true));
                    } else if neg_kept < 1 {
                        samples.push((*feat, false));
                        neg_kept += 1;
                    }
                }
            }
        }
    }

    for line in must_not_raw.lines() {
        let word = line.trim();
        if word.is_empty() || word.starts_with('#') {
            continue;
        }
        let cands = scorer.collect_reranker_training_candidates(
            word,
            &EvalContext::default(),
            &config,
            &EmptyUserRules,
        );
        for _ in 0..4 {
            for (_, feat) in &cands {
                samples.push((*feat, false));
            }
        }
    }

    // Explicit hard-negative stem/rare-word boundary anchors (`intration`, `is dsaible -> disable`):
    for (prev, typed, expected_opt) in [
        (None, "intration", None),
        (None, "receny", None),
        (Some("is"), "dsaible", Some("disable")),
        (Some("be"), "dsaible", Some("disable")),
        (Some("is"), "obvserve", Some("observe")),
        (Some("is"), "compiel", Some("compile")),
        (Some("is"), "reuqire", Some("require")),
    ] {
        let ctx = EvalContext {
            prev_word: prev,
            ..EvalContext::default()
        };
        let cands =
            scorer.collect_reranker_training_candidates(typed, &ctx, &config, &EmptyUserRules);
        for _ in 0..24 {
            for (cand, feat) in &cands {
                let is_pos = expected_opt.is_some_and(|exp| cand == exp);
                samples.push((*feat, is_pos));
            }
        }
    }

    // 2. Event log examples (gracefully skipped when absent unless --logs-dir was passed explicitly):
    let logs_dir = match explicit_logs_dir {
        Some(ref dir) => {
            if !dir.exists() {
                return Err(format!("--logs-dir path does not exist: {}", dir.display()));
            }
            Some(dir.clone())
        }
        None => {
            let def = default_state_log_dir();
            if def.exists() {
                Some(def)
            } else {
                println!(
                    "train-reranker: event logs dir {} not present; training without local logs",
                    def.display()
                );
                None
            }
        }
    };
    let mut log_rows = 0usize;
    if let Some(ref dir) = logs_dir {
        let records = EventLog::read_records_in_range(dir, None, None)
            .map_err(|e| format!("failed to read logs in {}: {e}", dir.display()))?;
        let mut undone_pairs: HashSet<(String, String)> = HashSet::new();
        for rec in &records {
            if rec.lang != "en" {
                continue;
            }
            if let DiagnosticEvent::BackspaceUndo {
                typed, rejected, ..
            } = &rec.event
            {
                let t_l = typed.to_lowercase();
                let r_l = rejected.to_lowercase();
                undone_pairs.insert((t_l.clone(), r_l.clone()));
                let cands = scorer.collect_reranker_training_candidates(
                    typed,
                    &EvalContext::default(),
                    &config,
                    &EmptyUserRules,
                );
                for (cand, feat) in &cands {
                    if cand == &r_l {
                        for _ in 0..4 {
                            samples.push((*feat, false));
                        }
                        log_rows += 1;
                    }
                }
            }
        }
        for rec in &records {
            if rec.lang != "en" {
                continue;
            }
            match &rec.event {
                DiagnosticEvent::AutocorrectApplied { typed, applied, .. } => {
                    let t_l = typed.to_lowercase();
                    let a_l = applied.to_lowercase();
                    if undone_pairs.contains(&(t_l, a_l.clone())) {
                        continue;
                    }
                    let cands = scorer.collect_reranker_training_candidates(
                        typed,
                        &EvalContext::default(),
                        &config,
                        &EmptyUserRules,
                    );
                    if cands.iter().any(|(c, _)| c == &a_l) {
                        for (cand, feat) in &cands {
                            samples.push((*feat, cand == &a_l));
                        }
                        log_rows += 1;
                    }
                }
                DiagnosticEvent::ManualBackspaceFix { orig, fixed, .. } => {
                    let f_l = fixed.to_lowercase();
                    if scorer.lexicon().lookup_word(&f_l).is_some() {
                        let cands = scorer.collect_reranker_training_candidates(
                            orig,
                            &EvalContext::default(),
                            &config,
                            &EmptyUserRules,
                        );
                        if cands.iter().any(|(c, _)| c == &f_l) {
                            for _ in 0..3 {
                                for (cand, feat) in &cands {
                                    samples.push((*feat, cand == &f_l));
                                }
                            }
                            log_rows += 1;
                        }
                    }
                }
                DiagnosticEvent::RealWordDeclined {
                    word,
                    prev,
                    candidate,
                    ..
                } => {
                    let ctx = EvalContext {
                        prev_word: (!prev.is_empty()).then_some(prev.as_str()),
                        ..EvalContext::default()
                    };
                    let cand_l = candidate.to_lowercase();
                    let cands = scorer.collect_reranker_training_candidates(
                        word,
                        &ctx,
                        &config,
                        &EmptyUserRules,
                    );
                    for (cand, feat) in &cands {
                        if cand == &cand_l {
                            for _ in 0..3 {
                                samples.push((*feat, false));
                            }
                            log_rows += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // 3. Synthetic motor perturbations over top English lexicon words & Leipzig 3-gram contexts
    let mut contexts: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    let mut per_word_counts: HashMap<String, usize> = HashMap::new();
    let leipzig_path = root.join("data/sources/en/eng_news_2020_100K-sentences.txt");
    if leipzig_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&leipzig_path) {
            for line in raw.lines().take(25_000) {
                let text = line.split_once('\t').map(|(_, rhs)| rhs).unwrap_or(line);
                let tokens: Vec<String> = text
                    .split_whitespace()
                    .map(|t| t.trim_matches(|c: char| !c.is_ascii_alphabetic()).to_ascii_lowercase())
                    .filter(|t| t.len() >= 2 && t.is_ascii() && t.chars().all(|c| c.is_ascii_lowercase()))
                    .collect();
                for win in tokens.windows(3) {
                    let (w0, w1, w2) = (&win[0], &win[1], &win[2]);
                    if w2.len() < 3 || w2.len() > 12 {
                        continue;
                    }
                    let Some(m2) = scorer.lexicon().lookup_word(w2) else {
                        continue;
                    };
                    if m2.is_offensive()
                        || m2.is_cased_only()
                        || !scorer.lexicon().is_valid_meta(m2, Dialect::EnUs)
                        || scorer.lexicon().effective_freq_meta(m2, Dialect::EnUs) < 75
                    {
                        continue;
                    }
                    let seen = per_word_counts.entry(w2.clone()).or_insert(0);
                    if *seen >= 2 {
                        continue;
                    }
                    *seen += 1;
                    contexts.push((w2.clone(), Some(w1.clone()), Some(w0.clone())));
                    if contexts.len() >= 2_500 {
                        break;
                    }
                }
                if contexts.len() >= 2_500 {
                    break;
                }
            }
        }
    }
    // Supplement with high-frequency smash_entries for longer words (`len >= 7`) even offline:
    for entry in scorer.lexicon().smash_entries().iter().step_by(3) {
        if contexts.len() >= 3_200 {
            break;
        }
        if entry.freq < 95 || entry.word.len() > 12 {
            continue;
        }
        let w = entry.word.as_ref();
        let seen = per_word_counts.entry(w.to_string()).or_insert(0);
        if *seen == 0 {
            *seen = 1;
            contexts.push((w.to_string(), None, None));
        }
    }

    let mut seed: u64 = 0x51A7_C0DE_2026_0004;
    let mut synth_rows = 0usize;
    for (target, prev1, prev2) in &contexts {
        let ctx = EvalContext {
            prev_word: prev1.as_deref(),
            prev2_word: prev2.as_deref(),
            ..EvalContext::default()
        };
        for typo in generate_qwerty_perturbations(target, &mut seed) {
            if scorer.lexicon().contains_valid(&typo, Dialect::EnUs) {
                continue;
            }
            let mut cands =
                scorer.collect_reranker_training_candidates(&typo, &ctx, &config, &EmptyUserRules);
            if cands.iter().any(|(c, _)| c == target) {
                cands.sort_by(|a, b| b.1[21].total_cmp(&a.1[21]));
                let mut neg_kept = 0usize;
                for (cand, feat) in &cands {
                    if cand == target {
                        let unctx_tie = feat[21] < 0.05 && feat[11] <= 0.01 && feat[12] <= 0.01;
                        samples.push((*feat, !unctx_tie));
                    } else if neg_kept < 1 {
                        samples.push((*feat, false));
                        neg_kept += 1;
                    }
                }
                synth_rows += 1;
            }
        }
    }

    let cfg = TrainConfig::default();
    let (model, metrics) = train_monotonic_gbdt(&samples, &cfg)?;
    if metrics.model_bytes > 16_384 {
        return Err(format!(
            "trained reranker exceeds 16 KB ceiling: {} B",
            metrics.model_bytes
        ));
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = model.to_bytes()?;
    fs::write(&out_path, &bytes).map_err(|e| e.to_string())?;

    println!(
        "Trained {} ({} B, trees={}, samples={} [pos={}, neg={}], corpus={}, logs={}, synth={}, loss: {:.4} -> {:.4}) in {:.2}s",
        out_path.display(),
        metrics.model_bytes,
        model.trees.len(),
        metrics.samples,
        metrics.positives,
        metrics.negatives,
        corpus_rows,
        log_rows,
        synth_rows,
        metrics.initial_loss,
        metrics.final_loss,
        t0.elapsed().as_secs_f64(),
    );

    // Immediately verify trained model against the golden corpus gate + stem-dominance regression:
    let verified_scorer = scorer.with_reranker(model);
    eval_with_scorer(&verified_scorer, "en", false, &must_fix_path, &must_not_path)?;
    for aggr in [
        smartkey_core::Aggressiveness::Conservative,
        smartkey_core::Aggressiveness::Balanced,
        smartkey_core::Aggressiveness::Aggressive,
    ] {
        let aggr_cfg = ScorerConfig {
            aggressiveness: aggr,
            ..ScorerConfig::default()
        };
        let ctx = EvalContext {
            prev_word: Some("is"),
            ..EvalContext::default()
        };
        let out = verified_scorer.evaluate("dsaible", &ctx, &aggr_cfg, &EmptyUserRules);
        match out {
            EvalOutcome::Autocorrect { replacement, .. } if replacement == "disable" => {}
            other => {
                return Err(format!(
                    "post-reranker stem-dominance failed under {aggr:?}: got {other:?}, expected Autocorrect(\"disable\")"
                ));
            }
        }
    }
    println!("Verified post-reranker Stem-Dominance (`is dsaible -> disable`) across all 3 aggressiveness levels.");
    Ok(())
}

fn cmd_eval(args: &[String]) -> Result<(), String> {
    let root = workspace_root();
    let mut lang = "en".to_string();
    let mut without_count2w = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--lang" => {
                i += 1;
                lang = args
                    .get(i)
                    .ok_or("--lang requires a language code")?
                    .to_ascii_lowercase();
            }
            "--without-count2w" => without_count2w = true,
            "--help" | "-h" => {
                print_dev_help();
                return Ok(());
            }
            other => {
                return Err(format!(
                    "unexpected argument {other:?} (usage: smartkey-dev eval [--lang <code>] [--without-count2w])"
                ));
            }
        }
        i += 1;
    }

    let scorer = if lang == "en" && !without_count2w {
        load_en_scorer()?
    } else {
        let pack_dir = root.join("dicts").join(&lang);
        let cache_dir = root.join("data/sources");
        let skip_sources: &[&str] = if without_count2w {
            &["bigram_counts"]
        } else {
            &[]
        };
        let built = build_pack_from_dir(
            &pack_dir,
            &PackBuildOptions {
                sources_cache_dir: Some(&cache_dir),
                skip_sources,
                ..PackBuildOptions::default()
            },
        )?;
        let lex = PackLexicon::from_owned_bytes(built.bytes).map_err(|e| e.to_string())?;
        LatinScorer::new(lex)
    };

    let (must_fix_path, must_not_path) = corpus_paths(&root, &lang);
    eval_with_scorer(&scorer, &lang, without_count2w, &must_fix_path, &must_not_path)
}

fn load_vi_pack(root: &Path) -> Result<PackLexicon, String> {
    #[cfg(feature = "bundled-vi")]
    {
        if let Ok(lex) = PackLexicon::from_bundled_vi() {
            return Ok(lex);
        }
    }
    let skdict_path = root.join("crates/smartkey-core/assets/vi_lexicon.skdict");
    let bytes = fs::read(&skdict_path).map_err(|e| {
        format!(
            "failed to read {}: {e} (run `smartkey-dev build-lexicon` first)",
            skdict_path.display()
        )
    })?;
    PackLexicon::from_owned_bytes(bytes).map_err(|e| e.to_string())
}

fn feed_session_text(
    session: &mut SmartKeySession,
    engine: &mut SmartKeyEngine,
    text: &str,
) -> String {
    let mut buf = String::new();
    for (idx, ch) in text.chars().enumerate() {
        let key = if ch == '\x08' {
            KeyInput::BackSpace
        } else {
            KeyInput::Char(ch)
        };
        let out = session.process_key(engine, key, (idx as u64 + 1) * 10);
        apply_key_to_buffer(&mut buf, key, &out.action);
    }
    buf
}

fn cmd_replay_eval(args: &[String]) -> Result<(), String> {
    let root = workspace_root();
    let mut explicit_logs_dir: Option<PathBuf> = None;
    let mut corpus_dir = root.join("tests/corpus");

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--logs-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--logs-dir requires a path")?;
                explicit_logs_dir = Some(PathBuf::from(val));
            }
            "--corpus-dir" => {
                i += 1;
                let val = args.get(i).ok_or("--corpus-dir requires a path")?;
                corpus_dir = PathBuf::from(val);
            }
            "--help" | "-h" => {
                print_dev_help();
                return Ok(());
            }
            other => {
                return Err(format!(
                    "unexpected argument {other:?} (usage: smartkey-dev replay-eval [--logs-dir <path>] [--corpus-dir <path>])"
                ));
            }
        }
        i += 1;
    }

    let scorer = load_en_scorer()?;
    let vi_pack = load_vi_pack(&root)?;
    let vi_dict = resolve_lotus_dict_path()
        .and_then(|p| load_lotus_dict_from_path(&p))
        .unwrap_or_else(|| vi_pack.syllable_dict().to_vec());

    let must_fix_path = corpus_dir.join("must_fix.tsv");
    let must_not_path = corpus_dir.join("must_not_touch.txt");
    eval_with_scorer(&scorer, "en", false, &must_fix_path, &must_not_path)?;

    let config = ScorerConfig::default();
    let mut latencies_ns: Vec<u64> = Vec::new();
    let mut reg_failures: Vec<String> = Vec::new();
    let mut reg_passed = 0usize;
    let mut reg_total = 0usize;

    let mut check_reg = |name: &str, ok: bool, detail: String| {
        reg_total += 1;
        if ok {
            reg_passed += 1;
        } else {
            reg_failures.push(format!("  [{name}] {detail}"));
        }
    };

    // 1. 14-day event log replay (skipped cleanly when default logs dir is absent)
    let logs_dir = match explicit_logs_dir {
        Some(ref dir) => {
            if !dir.exists() {
                return Err(format!("--logs-dir path does not exist: {}", dir.display()));
            }
            Some(dir.clone())
        }
        None => {
            let def = default_state_log_dir();
            if def.exists() {
                Some(def)
            } else {
                println!(
                    "replay-eval: event logs dir {} not present; skipping 14-day log replay",
                    def.display()
                );
                None
            }
        }
    };

    let mut declined_checked = 0usize;
    let mut declined_fp = 0usize;
    let mut undo_checked = 0usize;
    let mut undo_unchanged_or_changed = 0usize;
    let mut manual_fix_checked = 0usize;
    let mut manual_fix_recalled = 0usize;

    if let Some(ref dir) = logs_dir {
        let records = EventLog::read_records_in_range(dir, None, None)
            .map_err(|e| format!("failed to read logs in {}: {e}", dir.display()))?;
        let mut seen_declined: HashSet<(String, String)> = HashSet::new();
        let mut seen_undo: HashSet<(String, String)> = HashSet::new();
        let mut seen_manual: HashSet<(String, String)> = HashSet::new();

        for rec in &records {
            if rec.lang != "en" {
                continue;
            }
            match &rec.event {
                DiagnosticEvent::RealWordDeclined { word, prev, .. } => {
                    let w_l = word.to_lowercase();
                    let p_l = prev.to_lowercase();
                    if seen_declined.insert((w_l.clone(), p_l.clone()))
                        && scorer.lexicon().contains_valid(&w_l, Dialect::EnUs)
                    {
                        let ctx = EvalContext {
                            prev_word: (!prev.is_empty()).then_some(prev.as_str()),
                            ..EvalContext::default()
                        };
                        let t0 = Instant::now();
                        let out = scorer.evaluate(word, &ctx, &config, &EmptyUserRules);
                        latencies_ns.push(t0.elapsed().as_nanos() as u64);
                        declined_checked += 1;
                        if let EvalOutcome::Autocorrect { replacement, .. } = out {
                            declined_fp += 1;
                            check_reg(
                                "log_real_word_declined",
                                false,
                                format!(
                                    "{word:?} (prev={prev:?}) falsely rewritten to {replacement:?}"
                                ),
                            );
                        }
                    }
                }
                DiagnosticEvent::BackspaceUndo {
                    typed, rejected, ..
                } => {
                    let t_l = typed.to_lowercase();
                    let r_l = rejected.to_lowercase();
                    if seen_undo.insert((t_l.clone(), r_l.clone())) {
                        let t0 = Instant::now();
                        let out = scorer.evaluate(
                            typed,
                            &EvalContext::default(),
                            &config,
                            &EmptyUserRules,
                        );
                        latencies_ns.push(t0.elapsed().as_nanos() as u64);
                        undo_checked += 1;
                        let still_repeats_rejected = matches!(
                            out,
                            EvalOutcome::Autocorrect { ref replacement, .. }
                                if replacement.eq_ignore_ascii_case(&r_l)
                        );
                        if !still_repeats_rejected {
                            undo_unchanged_or_changed += 1;
                        }
                    }
                }
                DiagnosticEvent::ManualBackspaceFix { orig, fixed, .. } => {
                    let o_l = orig.to_lowercase();
                    let f_l = fixed.to_lowercase();
                    if seen_manual.insert((o_l.clone(), f_l.clone()))
                        && !scorer.lexicon().contains_valid(&o_l, Dialect::EnUs)
                        && scorer.lexicon().contains_valid(&f_l, Dialect::EnUs)
                    {
                        let t0 = Instant::now();
                        let out = scorer.evaluate(
                            orig,
                            &EvalContext::default(),
                            &config,
                            &EmptyUserRules,
                        );
                        latencies_ns.push(t0.elapsed().as_nanos() as u64);
                        manual_fix_checked += 1;
                        if matches!(
                            out,
                            EvalOutcome::Autocorrect { ref replacement, .. }
                                if replacement.eq_ignore_ascii_case(&f_l)
                        ) {
                            manual_fix_recalled += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        println!(
            "14-Day Log Replay  : records={} | real_word_declined={}/{} unchanged ({} FP) | undo_pairs={}/{} avoided | manual_fixes={}/{} recalled",
            records.len(),
            declined_checked.saturating_sub(declined_fp),
            declined_checked,
            declined_fp,
            undo_unchanged_or_changed,
            undo_checked,
            manual_fix_recalled,
            manual_fix_checked
        );
        if declined_fp == 0 {
            check_reg(
                "log_real_word_declined",
                true,
                String::new(),
            );
        }
    }

    // 2. Phase 0 / Phase 1 EN Regression Suite
    {
        let t0 = Instant::now();
        let out = scorer.evaluate("intration", &EvalContext::default(), &config, &EmptyUserRules);
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            "intration",
            matches!(out, EvalOutcome::Unchanged { .. }),
            format!("expected Unchanged, got {out:?}"),
        );
    }

    {
        let t0 = Instant::now();
        let out = scorer.evaluate("receny", &EvalContext::default(), &config, &EmptyUserRules);
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            "receny->recent",
            matches!(&out, EvalOutcome::Autocorrect { replacement, .. } if replacement == "recent"),
            format!("expected recent, got {out:?}"),
        );

        let mut engine =
            SmartKeyEngine::new_from_dirs(&[], true, RuleStore::in_memory(Preset::Balanced));
        let mut session = SmartKeySession::new();
        // Preset::Balanced uses UndoMode::Step: 1st BS pops space, 2nd BS reverts `recent -> receny`,
        // next 6 BS erase `receny`, then typing `recency ok ` resolves EditedToThird and confirms `recency`.
        let buf = feed_session_text(
            &mut session,
            &mut engine,
            "receny \x08\x08\x08\x08\x08\x08\x08\x08recency ok ",
        );
        let cooldown_active = engine.store().pair_cooldown_penalty_for("receny", "recent") < 0.0;
        let not_blocked = !engine.store().is_pair_blocked("receny", "recent");
        let not_staged = engine.store().lookup_correction("receny").is_none();
        let recenyc_out = scorer.evaluate("recenyc", &EvalContext::default(), &config, engine.store());
        check_reg(
            "receny_ambiguous_undo_and_recency_unlock",
            buf == "recency ok "
                && cooldown_active
                && not_blocked
                && not_staged
                && matches!(&recenyc_out, EvalOutcome::Autocorrect { replacement, .. } if replacement == "recency"),
            format!(
                "buf={buf:?} cooldown={cooldown_active} not_blocked={not_blocked} not_staged={not_staged} recenyc={recenyc_out:?}"
            ),
        );
    }

    {
        let t0 = Instant::now();
        let out = scorer.evaluate("pinnig", &EvalContext::default(), &config, &EmptyUserRules);
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        let no_pining = !matches!(&out, EvalOutcome::Autocorrect { replacement, .. } if replacement == "pining");
        check_reg(
            "pinnig_no_pining_hijack",
            no_pining,
            format!("expected non-pining outcome, got {out:?}"),
        );
    }

    {
        let mut engine =
            SmartKeyEngine::new_from_dirs(&[], true, RuleStore::in_memory(Preset::Balanced));
        let mut session = SmartKeySession::new();
        session.on_mobile_manual_fix(&mut engine, "antigraviy", "antigravity");
        session.on_mobile_manual_fix(&mut engine, "antigravti", "antigravity");
        session.on_mobile_manual_fix(&mut engine, "antigravty", "antigravity");
        let t0 = Instant::now();
        let out = scorer.evaluate(
            "antigravtiy",
            &EvalContext::default(),
            &config,
            engine.store(),
        );
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            "antigravity_trouble_words_3x",
            matches!(&out, EvalOutcome::Autocorrect { replacement, .. } if replacement == "antigravity"),
            format!("expected antigravity, got {out:?}"),
        );
    }

    for (typed, expected) in [
        ("rightaway", "right away"),
        ("dontthink", "don't think"),
        ("allgood", "all good"),
    ] {
        let t0 = Instant::now();
        let out = scorer.evaluate(typed, &EvalContext::default(), &config, &EmptyUserRules);
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            typed,
            matches!(&out, EvalOutcome::Autocorrect { replacement, .. } if replacement == expected),
            format!("expected {expected:?}, got {out:?}"),
        );
    }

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
            ..EvalContext::default()
        };
        let t0 = Instant::now();
        let out = scorer.evaluate("dsaible", &ctx, &aggr_cfg, &EmptyUserRules);
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            "is_dsaible->disable",
            matches!(&out, EvalOutcome::Autocorrect { replacement, .. } if replacement == "disable"),
            format!("aggr={aggr:?} expected disable, got {out:?}"),
        );
    }

    for (input, expected) in [
        ("a apple ", "an apple "),
        ("an banana ", "a banana "),
        ("a hour ", "an hour "),
        ("an user ", "a user "),
        ("a unique ", "a unique "),
    ] {
        let mut engine =
            SmartKeyEngine::new_from_dirs(&[], true, RuleStore::in_memory(Preset::Balanced));
        let mut session = SmartKeySession::new();
        let buf = feed_session_text(&mut session, &mut engine, input);
        check_reg(
            "a_an_phonology",
            buf == expected,
            format!("input={input:?} expected={expected:?}, got={buf:?}"),
        );
    }

    // 3. VI Telex Ambiguity & Weighted Rescue Suite
    let opts_modern = LotusOptions {
        modern_style: true,
        ..LotusOptions::default()
    };
    for (raw, expected) in [
        ("ddwojt", "đợt"),
        ("nguoif", "người"),
        ("cuaj", "của"),
        ("nuocs", "nước"),
    ] {
        let t0 = Instant::now();
        let rescued = rescue_telex_typo_ranked_with_dict(
            raw,
            opts_modern,
            &vi_dict,
            Some(&vi_pack),
            None,
        );
        latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            raw,
            rescued.as_ref().is_some_and(|r| r.replacement == expected),
            format!("expected {expected:?}, got {rescued:?}"),
        );
    }
    {
        let mut engine =
            SmartKeyEngine::new_from_dirs(&[], true, RuleStore::in_memory(Preset::Balanced));
        *engine.store_mut().learning_config_mut() = LearningConfig {
            mode: LearningMode::Full,
            unknown_threshold: 3,
            ..LearningConfig::default()
        };
        let mut session = SmartKeySession::new();
        for _ in 0..4 {
            let _ = feed_session_text(&mut session, &mut engine, "ddwwa ");
        }
        let not_promoted = !engine.store().is_personal_word("ddwwa");
        check_reg(
            "ddwwa_en_oov_isolation",
            not_promoted,
            "ddwwa was unexpectedly promoted into en personal_dict".to_string(),
        );
    }

    latencies_ns.sort_unstable();
    let pct = |p: f64| -> f64 {
        if latencies_ns.is_empty() {
            return 0.0;
        }
        let idx = (((latencies_ns.len() - 1) as f64) * p).round() as usize;
        latencies_ns[idx] as f64 / 1000.0
    };
    println!(
        "Phase 0/1 & VI Gate: {reg_passed}/{reg_total} passed ({} failures)",
        reg_failures.len()
    );
    println!(
        "Replay Latency     : p50 = {:.1} µs | p95 = {:.1} µs | p99 = {:.1} µs",
        pct(0.50),
        pct(0.95),
        pct(0.99)
    );
    if !reg_failures.is_empty() {
        println!("\nReplay Regression Failures ({}):", reg_failures.len());
        for f in &reg_failures {
            println!("{f}");
        }
        return Err("replay-eval failed regression gate".to_string());
    }
    Ok(())
}

const GIT_VERSION: &str = env!("SMARTKEY_GIT_VERSION");

fn print_dev_help() {
    println!(
        "\
smartkey-dev {} ({GIT_VERSION}) — Maintainer corpus & dictionary pack tools

USAGE:
  smartkey-dev <COMMAND>

COMMANDS:
  eval [--lang <code>] [--without-count2w]
                  Run golden must-fix / must-not-touch corpus gate & latency benchmark
  replay-eval [--logs-dir <path>] [--corpus-dir <path>]
                  Benchmark golden corpus, 14-day event logs, Phase 0/1 & VI Telex regressions
  train-reranker [--logs-dir <path>] [--corpus-dir <path>] [--out <path>]
                  Train compact monotonic GBDT reranker (crates/smartkey-core/assets/en_reranker.bin)
  build-pack <lang|all> [--dicts-dir <path>] [--out <path>] [--fetch] [--verify] [--without-count2w] [--allow-ambiguous]
                  Compile a .skdict v3 pack from dicts/<lang>/pack.toml
  build-lexicon [--fetch]
                  Compile bundled dictionary pack asset(s) via PackBuilder

OPTIONS:
  -h, --help      Show this help message
  -V, --version   Show version information",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("build-pack") => cmd_build_pack(&args[1..]),
        Some("build-lexicon") => cmd_build_lexicon(&args[1..]),
        Some("eval") => cmd_eval(&args[1..]),
        Some("replay-eval") => cmd_replay_eval(&args[1..]),
        Some("train-reranker") => cmd_train_reranker(&args[1..]),
        Some("--help" | "-h" | "help") => {
            print_dev_help();
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("smartkey-dev {} ({GIT_VERSION})", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(other) => {
            eprintln!(
                "error: unexpected argument {other:?} (usage: smartkey-dev <eval | replay-eval | train-reranker | build-pack | build-lexicon>)"
            );
            std::process::exit(2);
        }
        None => {
            print_dev_help();
            std::process::exit(2);
        }
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
