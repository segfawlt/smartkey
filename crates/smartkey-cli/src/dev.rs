use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use smartkey_core::neural_ctx::train::{train_neural_context_model, NeuralTrainConfig};
use smartkey_core::neural_ctx::NeuralContextModel;
use smartkey_core::reranker::train::{train_monotonic_gbdt, TrainConfig};
use smartkey_core::reranker::FeatureVec;
use smartkey_core::vi_telex::{
    load_lotus_dict_from_path, rescue_telex_typo_ranked_with_dict, resolve_lotus_dict_path,
    LotusOptions,
};
use smartkey_core::{
    apply_key_to_buffer, build_pack_from_dir, default_state_log_dir, Aggressiveness,
    DiagnosticEvent, Dialect, EmptyUserRules, EvalContext, EvalOutcome, EventLog, KeyInput,
    LanguageScorer, LatinScorer, LearningConfig, LearningMode, LexiconRegistry, PackBuildOptions,
    PackLexicon, PackTier, Preset, RuleStore, ScorerConfig, SmartKeyEngine, SmartKeySession,
    UserRuleView,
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

fn load_en_pack_from_disk(root: &Path) -> Result<PackLexicon, String> {
    let skdict_path = root.join("crates/smartkey-core/assets/en_lexicon.skdict");
    let bytes = fs::read(&skdict_path).map_err(|e| {
        format!(
            "failed to read {}: {e} (run `smartkey-dev build-lexicon` first)",
            skdict_path.display()
        )
    })?;
    PackLexicon::from_owned_bytes(bytes).map_err(|e| e.to_string())
}

fn load_en_scorer_from_disk(root: &Path) -> Result<LatinScorer, String> {
    Ok(LatinScorer::new(load_en_pack_from_disk(root)?))
}

fn load_en_scorer() -> Result<LatinScorer, String> {
    let root = workspace_root();
    let skdict_path = root.join("crates/smartkey-core/assets/en_lexicon.skdict");
    if skdict_path.is_file() {
        return load_en_scorer_from_disk(&root);
    }
    #[cfg(feature = "bundled-en")]
    {
        if let Ok(s) = LatinScorer::new_bundled() {
            return Ok(s);
        }
    }
    load_en_scorer_from_disk(&root)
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
    smartkey_core::store::atomic_write_public_bytes(out_path, &built.bytes)
        .map_err(|e| e.to_string())?;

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

fn validate_dev_lang(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower.len() > 64
        || !lower.as_bytes()[0].is_ascii_alphanumeric()
        || !lower
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("invalid language pack id {raw:?}"));
    }
    Ok(lower)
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

    let Some(raw_lang) = target_lang else {
        return Err("usage: smartkey-dev build-pack <lang|all> [--dicts-dir <path>] [--out <path>] [--fetch] [--verify] [--without-count2w] [--allow-ambiguous]".to_string());
    };
    let lang = if raw_lang.eq_ignore_ascii_case("all") {
        "all".to_string()
    } else {
        validate_dev_lang(&raw_lang)?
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
    // 6. Long-word (n >= 8) d=2 insertion+slip and double-insertion motor slips
    //    so `abs_len_diff = 1..=2` on long words is not starved of positive examples.
    if n >= 8 {
        // Adjacent-key insertion + nearby substitution (`len = n + 1`, `d = 2`)
        let ins_pos = 2 + ((next_u64() as usize) % (n - 3));
        let mut b = Vec::with_capacity(n + 1);
        b.extend_from_slice(&bytes[..ins_pos]);
        let extra = ADJ
            .iter()
            .find(|(k, _)| *k == bytes[ins_pos - 1])
            .map(|(_, sub)| *sub)
            .unwrap_or(bytes[ins_pos - 1]);
        b.push(extra);
        b.extend_from_slice(&bytes[ins_pos..]);
        let sub_pos = (ins_pos + 2).min(b.len() - 1);
        if let Some((_, sub)) = ADJ.iter().find(|(k, _)| *k == b[sub_pos]) {
            b[sub_pos] = *sub;
        }
        if let Ok(s) = String::from_utf8(b) {
            out.push(s);
        }

        // Double insertion / chatter+slip (`len = n + 2`, `d = 2`)
        let p1 = 2 + ((next_u64() as usize) % (n - 4));
        let mut b2 = Vec::with_capacity(n + 2);
        b2.extend_from_slice(&bytes[..=p1]);
        b2.push(bytes[p1]);
        b2.extend_from_slice(&bytes[p1 + 1..]);
        let p2 = (p1 + 3).min(b2.len() - 1);
        let ins2 = ADJ
            .iter()
            .find(|(k, _)| *k == b2[p2])
            .map(|(_, sub)| *sub)
            .unwrap_or(b2[p2]);
        b2.insert(p2, ins2);
        if let Ok(s) = String::from_utf8(b2) {
            out.push(s);
        }
    }
    // 7. Long-word (n >= 10) d=3 high-overlap scramble (`SmashRescue` regime: >=85% bag overlap)
    if n >= 10 {
        let mut b = bytes.to_vec();
        let s1 = 1 + ((next_u64() as usize) % (n - 4));
        if b[s1] != b[s1 + 1] {
            b.swap(s1, s1 + 1);
        }
        let s2 = (s1 + 3).min(n - 2);
        if b[s2] != b[s2 + 1] {
            b.swap(s2, s2 + 1);
        }
        let ins_pos = (s1 + 2).min(b.len() - 1);
        let ins_ch = b[ins_pos];
        b.insert(ins_pos, ins_ch);
        if let Ok(s) = String::from_utf8(b) {
            out.push(s);
        }
    }

    out
}

fn cmd_train_neural(args: &[String]) -> Result<(), String> {
    let root = workspace_root();
    let mut corpora: Vec<PathBuf> = Vec::new();
    let mut out_path = root.join("dicts/en/neural_ctx.bin");
    let mut epochs: Option<usize> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--corpus" => {
                i += 1;
                let val = args.get(i).ok_or("--corpus requires a path")?;
                corpora.push(PathBuf::from(val));
            }
            "--out" => {
                i += 1;
                let val = args.get(i).ok_or("--out requires a path")?;
                out_path = PathBuf::from(val);
            }
            "--epochs" => {
                i += 1;
                let val = args.get(i).ok_or("--epochs requires a positive integer")?;
                let parsed = val
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --epochs {val:?}: {e}"))?;
                if parsed == 0 {
                    return Err("--epochs must be >= 1".to_string());
                }
                epochs = Some(parsed);
            }
            "--help" | "-h" => {
                print_dev_help();
                return Ok(());
            }
            other => {
                return Err(format!(
                    "unexpected argument {other:?} (usage: smartkey-dev train-neural [--corpus <path>]... [--out <path>] [--epochs <n>])"
                ));
            }
        }
        i += 1;
    }

    if corpora.is_empty() {
        let default_dir = root.join("data/sources/en");
        let primary = default_dir.join("eng_news_2020_100K-sentences.txt");
        if !primary.is_file() {
            return Err(format!(
                "missing default English corpus at {} (run smartkey-dev build-pack en --fetch)",
                primary.display()
            ));
        }
        corpora.push(primary.clone());
        if let Ok(rd) = fs::read_dir(&default_dir) {
            let mut extras: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p != &primary
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.contains("eng") && n.ends_with("sentences.txt"))
                })
                .collect();
            extras.sort();
            corpora.extend(extras);
        }
    } else {
        for p in &corpora {
            if !p.is_file() {
                return Err(format!(
                    "missing corpus file {} (run smartkey-dev build-pack en --fetch)",
                    p.display()
                ));
            }
        }
    }

    let t0 = Instant::now();
    let mut texts = Vec::with_capacity(corpora.len());
    for p in &corpora {
        let raw = fs::read_to_string(p).map_err(|e| format!("failed to read {}: {e}", p.display()))?;
        texts.push(raw);
    }
    let text_refs: Vec<&str> = texts.iter().map(String::as_str).collect();

    let lexicon = if root
        .join("crates/smartkey-core/assets/en_lexicon.skdict")
        .is_file()
    {
        Some(load_en_pack_from_disk(&root)?)
    } else {
        #[cfg(feature = "bundled-en")]
        {
            PackLexicon::from_bundled().ok()
        }
        #[cfg(not(feature = "bundled-en"))]
        {
            None
        }
    };

    let mut cfg = NeuralTrainConfig::default();
    if let Some(ep) = epochs {
        cfg.epochs = ep;
    }

    println!(
        "Training SKNC v1 neural context model from {} corpus file(s) (epochs={}, vocab_size={})...",
        corpora.len(),
        cfg.epochs,
        cfg.vocab_size
    );
    let (model, metrics) = train_neural_context_model(&text_refs, lexicon.as_ref(), &cfg)?;
    let bytes = model.to_bytes()?;
    if bytes.len() > 1_750_000 {
        return Err(format!(
            "SKNC v1 artifact size {} bytes exceeds 1,750,000 byte budget",
            bytes.len()
        ));
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    smartkey_core::store::atomic_write_public_bytes(&out_path, &bytes)
        .map_err(|e| e.to_string())?;

    let reloaded = NeuralContextModel::from_bytes(&bytes)
        .map_err(|e| format!("failed to reload {}: {e}", out_path.display()))?;

    println!(
        "Trained {} ({} B / {:.2} MiB, vocab={}, sentences={} [train={}, val={}], examples={}, loss: {:.4} -> {:.4}) in {:.2}s",
        out_path.display(),
        bytes.len(),
        bytes.len() as f64 / (1024.0 * 1024.0),
        reloaded.vocab_size(),
        metrics.total_sentences,
        metrics.train_sentences,
        metrics.val_sentences,
        metrics.train_examples,
        metrics.initial_loss,
        metrics.final_loss,
        t0.elapsed().as_secs_f64(),
    );
    println!(
        "Held-out Validation: confusable_acc={:.2}% vs unigram_baseline={:.2}% ({} examples) | probes={}/{}",
        100.0 * metrics.val_confusable_acc,
        100.0 * metrics.val_unigram_acc,
        metrics.val_examples,
        metrics.probes_passed,
        metrics.probes_total,
    );

    let probe_cases: &[(&[&str], &[&str], &str)] = &[
        (&["the"], &["recency", "recent"], "the ___ (recency vs recent)"),
        (&["in"], &["recent", "recency"], "in ___ (recent vs recency)"),
        (&["email"], &["from", "form"], "email ___ (from vs form)"),
        (
            &["fill", "out", "the"],
            &["form", "from"],
            "fill out the ___ (form vs from)",
        ),
        (
            &["i", "think"],
            &["they're", "their", "there"],
            "i think ___ (they're vs their/there)",
        ),
        (
            &["at"],
            &["their", "they're", "there"],
            "at ___ (their vs they're/there)",
        ),
    ];
    for &(ctx, cands, label) in probe_cases {
        let s = reloaded.score_candidates(ctx, cands);
        let winner = s.scores[0];
        let runner_up = s.scores[1..s.len]
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        println!(
            "  Probe {:<38}: winner={:.3} runner_up={:.3} margin={:+.3} oov={:.3}",
            label,
            winner,
            runner_up,
            winner - runner_up,
            s.oov_score
        );
    }
    Ok(())
}

fn is_clause_end_punct(ch: char) -> bool {
    matches!(
        ch,
        '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '…' | '—' | '–'
    )
}

fn clean_leipzig_clause_token(raw: &str) -> (Option<String>, bool) {
    let trimmed_start = raw.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
    let stripped_end = trimmed_start.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
    let trailing = &trimmed_start[stripped_end.len()..];
    let clause_break = trailing.chars().any(is_clause_end_punct);

    if stripped_end.len() < 2 || stripped_end.len() > 32 {
        return (None, true);
    }
    let mut norm = String::with_capacity(stripped_end.len());
    for ch in stripped_end.chars() {
        let mapped = if ch == '’' { '\'' } else { ch.to_ascii_lowercase() };
        if mapped.is_ascii_lowercase() || mapped == '\'' {
            norm.push(mapped);
        } else {
            return (None, true);
        }
    }
    if norm.starts_with('\'') || norm.ends_with('\'') {
        return (None, true);
    }
    (Some(norm), clause_break)
}

fn resolve_train_reranker_logs_dir(
    explicit_logs_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    match explicit_logs_dir {
        Some(dir) => {
            if !dir.exists() {
                return Err(format!("--logs-dir path does not exist: {}", dir.display()));
            }
            Ok(Some(dir.to_path_buf()))
        }
        None => Ok(None),
    }
}

struct HoldoutFilter {
    pairs: HashSet<(String, String)>,
    typed_tokens: HashSet<String>,
}

impl HoldoutFilter {
    fn from_corpus_files(must_fix_path: &Path, must_not_path: &Path) -> Result<Self, String> {
        let must_fix_raw = fs::read_to_string(must_fix_path)
            .map_err(|e| format!("failed to read {}: {e}", must_fix_path.display()))?;
        let must_not_raw = fs::read_to_string(must_not_path)
            .map_err(|e| format!("failed to read {}: {e}", must_not_path.display()))?;
        Ok(Self::from_corpus_str(&must_fix_raw, &must_not_raw))
    }

    fn from_corpus_str(must_fix_raw: &str, must_not_raw: &str) -> Self {
        let mut pairs: HashSet<(String, String)> = HashSet::new();
        let mut typed_tokens: HashSet<String> = HashSet::new();

        for line in must_fix_raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = trimmed.split('\t').collect();
            if cols.len() < 4 {
                continue;
            }
            let typed_lower = cols[1].trim().to_ascii_lowercase();
            let expected_lower = cols[3].trim().to_ascii_lowercase();
            pairs.insert((typed_lower.clone(), expected_lower.clone()));
            let unquoted_typed = typed_lower.trim_matches('\'').to_string();
            let unquoted_expected = expected_lower.trim_matches('\'').to_string();
            if !unquoted_typed.is_empty() && !unquoted_expected.is_empty() {
                pairs.insert((unquoted_typed, unquoted_expected));
            }
        }

        for line in must_not_raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            typed_tokens.insert(lower.clone());
            let unquoted = lower.trim_matches('\'').to_string();
            if !unquoted.is_empty() {
                typed_tokens.insert(unquoted);
            }
        }

        // `replay-eval` regression tokens & pairs (strictly held out from training).
        const REPLAY_HOLDOUT_PAIRS: &[(&str, &str)] = &[
            ("receny", "recent"),
            ("receny", "recency"),
            ("recenyc", "recency"),
            ("pinnig", "pining"),
            ("antigravtiy", "antigravity"),
            ("antigraviy", "antigravity"),
            ("antigravti", "antigravity"),
            ("antigravty", "antigravity"),
            ("rightaway", "right away"),
            ("dontthink", "don't think"),
            ("allgood", "all good"),
            ("dsaible", "disable"),
            ("obvserve", "observe"),
            ("compiel", "compile"),
            ("reuqire", "require"),
            ("fomr", "form"),
            ("improvment", "improvement"),
            ("houes", "house"),
            ("theyre", "they're"),
            ("yeasr", "years"),
            ("baner", "banner"),
        ];
        for &(typed, target) in REPLAY_HOLDOUT_PAIRS {
            pairs.insert((typed.to_string(), target.to_string()));
            typed_tokens.insert(typed.to_string());
        }
        for &tok in &["intration", "pinnig", "deisn"] {
            typed_tokens.insert(tok.to_string());
        }

        Self {
            pairs,
            typed_tokens,
        }
    }

    fn is_excluded_typed(&self, typed: &str) -> bool {
        let lower = typed.to_ascii_lowercase();
        self.typed_tokens.contains(&lower)
    }

    fn is_excluded(&self, typed: &str, target: &str) -> bool {
        let typed_lower = typed.to_ascii_lowercase();
        let target_lower = target.to_ascii_lowercase();
        self.typed_tokens.contains(&typed_lower)
            || self.pairs.contains(&(typed_lower, target_lower))
    }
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
    // Load directly from disk so stale `bundled-en` bytes can never hide updated TAG_NEURAL_MODEL.
    let scorer = load_en_scorer_from_disk(&root)?;
    if scorer.lexicon().neural_model().is_none() {
        return Err(
            "crates/smartkey-core/assets/en_lexicon.skdict does not contain TAG_NEURAL_MODEL (run `smartkey-dev train-neural` then `smartkey-dev build-lexicon` first)".to_string()
        );
    }
    let config = ScorerConfig::default();
    let must_fix_path = corpus_dir.join("must_fix.tsv");
    let must_not_path = corpus_dir.join("must_not_touch.txt");
    // Loaded strictly as a holdout exclusion filter (and post-training verification), NEVER into `samples`.
    let holdout = HoldoutFilter::from_corpus_files(&must_fix_path, &must_not_path)?;

    let mut samples: Vec<(FeatureVec, bool)> = Vec::with_capacity(24_576);

    // 1. Optional event log examples (ONLY when --logs-dir is explicitly provided):
    let logs_dir = resolve_train_reranker_logs_dir(explicit_logs_dir.as_deref())?;
    if logs_dir.is_none() {
        println!("train-reranker: --logs-dir omitted; training without local logs");
    }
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
                if holdout.is_excluded(&t_l, &r_l) {
                    continue;
                }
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
                    if undone_pairs.contains(&(t_l.clone(), a_l.clone()))
                        || holdout.is_excluded(&t_l, &a_l)
                    {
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
                    if holdout.is_excluded(orig, &f_l) {
                        continue;
                    }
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
                    if holdout.is_excluded(word, candidate) {
                        continue;
                    }
                    let prev_slice = (!prev.is_empty()).then_some([prev.as_str()]);
                    let ctx = EvalContext {
                        prev_word: (!prev.is_empty()).then_some(prev.as_str()),
                        recent_context: prev_slice.as_ref().map_or(&[][..], |s| &s[..]),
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

    // 2. Clean Leipzig clause contexts + `smash_entries` (strictly separated from held-out eval corpora):
    let mut contexts: Vec<(String, Vec<String>, u8)> = Vec::new();
    let mut valid_word_anchors: Vec<(String, Vec<String>)> = Vec::new();
    let mut split_pairs: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut seen_splits: HashSet<String> = HashSet::new();
    let mut per_word_counts: HashMap<String, usize> = HashMap::new();
    let mut valid_anchor_counts: HashMap<String, usize> = HashMap::new();
    let mut general_count = 0usize;
    let mut rare_count = 0usize;
    let mut focus_count = 0usize;
    let confusable_focus: HashSet<&str> = [
        "recency",
        "recent",
        "recently",
        "disable",
        "disabled",
        "observe",
        "observed",
        "compile",
        "compiled",
        "require",
        "requires",
        "form",
        "from",
        "their",
        "there",
        "they're",
        "its",
        "it's",
        "than",
        "then",
        "your",
        "you're",
        "were",
        "where",
        "we're",
        "effect",
        "affect",
        "frequency",
        "frequent",
        "latency",
        "consistency",
        "accuracy",
    ]
    .into_iter()
    .collect();

    let leipzig_path = root.join("data/sources/en/eng_news_2020_100K-sentences.txt");
    if leipzig_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&leipzig_path) {
            for line in raw.lines() {
                let text = line.split_once('\t').map(|(_, rhs)| rhs).unwrap_or(line);
                let mut clause: Vec<String> = Vec::new();
                for raw_tok in text.split_whitespace() {
                    let (maybe_tok, clause_break) = clean_leipzig_clause_token(raw_tok);
                    if let Some(tok) = maybe_tok {
                        if !clause.is_empty() && (3..=16).contains(&tok.len()) {
                            if let Some(m) = scorer.lexicon().lookup_word(&tok) {
                                if !m.is_offensive()
                                    && !m.is_cased_only()
                                    && scorer.lexicon().is_valid_meta(m, Dialect::EnUs)
                                {
                                    let eff_freq =
                                        scorer.lexicon().effective_freq_meta(m, Dialect::EnUs);
                                    let is_focus = confusable_focus.contains(tok.as_str());
                                    let is_rare_anchor = (58..75).contains(&eff_freq);
                                    if eff_freq >= 58 {
                                        if !holdout.is_excluded_typed(&tok)
                                            && valid_word_anchors.len() < 1_500
                                        {
                                            let vseen = valid_anchor_counts
                                                .entry(tok.clone())
                                                .or_insert(0);
                                            if *vseen < 2 {
                                                *vseen += 1;
                                                let start = clause.len().saturating_sub(9);
                                                valid_word_anchors.push((
                                                    tok.clone(),
                                                    clause[start..].to_vec(),
                                                ));
                                            }
                                        }
                                        if split_pairs.len() < 300
                                            && eff_freq >= 145
                                            && !m.is_tech()
                                            && tok.len() >= 3
                                        {
                                            if let Some(prev_tok) = clause.last() {
                                                if prev_tok.len() >= 3 && !holdout.is_excluded_typed(prev_tok) {
                                                    if let Some(pm) = scorer.lexicon().lookup_word(prev_tok) {
                                                        let pf = scorer.lexicon().effective_freq_meta(pm, Dialect::EnUs);
                                                        if pf >= 145 && !pm.is_tech() && scorer.lexicon().bigram_score(prev_tok, &tok) >= 0.45 {
                                                            let merged = format!("{prev_tok}{tok}");
                                                            let target_pair = format!("{prev_tok} {tok}");
                                                            if !scorer.lexicon().contains_valid(&merged, Dialect::EnUs)
                                                                && !holdout.is_excluded(&merged, &target_pair)
                                                                && seen_splits.insert(merged.clone())
                                                            {
                                                                let start = clause.len().saturating_sub(10).min(clause.len().saturating_sub(1));
                                                                split_pairs.push((
                                                                    merged,
                                                                    target_pair,
                                                                    clause[start..clause.len() - 1].to_vec(),
                                                                ));
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        let seen = per_word_counts.entry(tok.clone()).or_insert(0);
                                        let take_focus =
                                            is_focus && focus_count < 400 && *seen < 6;
                                        let take_rare = !is_focus
                                            && is_rare_anchor
                                            && rare_count < 600
                                            && *seen < 3;
                                        let take_general = !is_focus
                                            && eff_freq >= 75
                                            && general_count < 2_500
                                            && *seen < 2;
                                        if take_focus || take_rare || take_general {
                                            *seen += 1;
                                            if take_focus {
                                                focus_count += 1;
                                            } else if take_rare {
                                                rare_count += 1;
                                            } else {
                                                general_count += 1;
                                            }
                                            let start = clause.len().saturating_sub(9);
                                            contexts.push((
                                                tok.clone(),
                                                clause[start..].to_vec(),
                                                eff_freq,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        clause.push(tok);
                        if clause_break {
                            clause.clear();
                        }
                    } else {
                        clause.clear();
                    }
                    if general_count >= 2_500 && rare_count >= 600 && focus_count >= 400 {
                        break;
                    }
                }
                if general_count >= 2_500 && rare_count >= 600 && focus_count >= 400 {
                    break;
                }
            }
        }
    }
    // Supplement with high-frequency smash_entries for longer words (`len >= 7`) even offline:
    for entry in scorer.lexicon().smash_entries().iter().step_by(3) {
        if contexts.len() >= 3_800 {
            break;
        }
        if entry.freq < 95 || entry.word.len() > 16 {
            continue;
        }
        let w = entry.word.as_ref();
        let seen = per_word_counts.entry(w.to_string()).or_insert(0);
        if *seen == 0 {
            *seen = 1;
            contexts.push((w.to_string(), Vec::new(), entry.freq));
        }
    }

    let mut seed: u64 = 0x51A7_C0DE_2026_0004;
    let mut synth_rows = 0usize;
    let mut valid_neg_rows = 0usize;

    // 2a. Valid-word & expressive-stretch negative anchors (excluding holdout tokens):
    for (word, recent) in &valid_word_anchors {
        let recent_refs: Vec<&str> = recent.iter().map(String::as_str).collect();
        let prev1 = recent_refs.last().copied();
        let prev2 = (recent_refs.len() >= 2).then(|| recent_refs[recent_refs.len() - 2]);
        let ctx = EvalContext {
            prev_word: prev1,
            prev2_word: prev2,
            recent_context: &recent_refs,
            ..EvalContext::default()
        };
        let cands =
            scorer.collect_reranker_training_candidates(word, &ctx, &config, &EmptyUserRules);
        for (_, feat) in &cands {
            samples.push((*feat, false));
            valid_neg_rows += 1;
        }
        // Synthetic expressive trailing stretches (`so -> soooo`, `yes -> yessss`) for `w_fp = 4.0` calibration
        // without touching `must_not_touch.txt`:
        if valid_neg_rows < 400 && (2..=5).contains(&word.len()) {
            if let Some(last_ch) = word.chars().last() {
                if last_ch.is_ascii_lowercase() {
                    let mut stretched = word.clone();
                    for _ in 0..3 {
                        stretched.push(last_ch);
                    }
                    if !scorer.lexicon().contains_valid(&stretched, Dialect::EnUs)
                        && !holdout.is_excluded_typed(&stretched)
                    {
                        let scands = scorer.collect_reranker_training_candidates(
                            &stretched,
                            &EvalContext::default(),
                            &config,
                            &EmptyUserRules,
                        );
                        for (_, feat) in &scands {
                            samples.push((*feat, false));
                            valid_neg_rows += 1;
                        }
                    }
                }
            }
        }
    }

    // 2b. Synthetic missed-space splits from clean Leipzig bigrams:
    for (merged, target_pair, recent) in &split_pairs {
        let recent_refs: Vec<&str> = recent.iter().map(String::as_str).collect();
        let prev1 = recent_refs.last().copied();
        let prev2 = (recent_refs.len() >= 2).then(|| recent_refs[recent_refs.len() - 2]);
        let ctx = EvalContext {
            prev_word: prev1,
            prev2_word: prev2,
            recent_context: &recent_refs,
            ..EvalContext::default()
        };
        let cands =
            scorer.collect_reranker_training_candidates(merged, &ctx, &config, &EmptyUserRules);
        if cands.iter().any(|(c, _)| c == target_pair) {
            for (cand, feat) in &cands {
                samples.push((*feat, cand == target_pair));
            }
            synth_rows += 1;
        }
    }

    // 2c. Positive & hard-negative QWERTY perturbations + cold rare-word abstention negatives:
    for (target, recent, eff_freq) in &contexts {
        let recent_refs: Vec<&str> = recent.iter().map(String::as_str).collect();
        let prev1 = recent_refs.last().copied();
        let prev2 = (recent_refs.len() >= 2).then(|| recent_refs[recent_refs.len() - 2]);
        let ctx = EvalContext {
            prev_word: prev1,
            prev2_word: prev2,
            recent_context: &recent_refs,
            ..EvalContext::default()
        };
        for typo in generate_qwerty_perturbations(target, &mut seed) {
            if scorer.lexicon().contains_valid(&typo, Dialect::EnUs)
                || holdout.is_excluded(&typo, target)
            {
                continue;
            }
            let mut cands =
                scorer.collect_reranker_training_candidates(&typo, &ctx, &config, &EmptyUserRules);
            if cands.iter().any(|(c, _)| c == target) {
                cands.sort_by(|a, b| b.1[21].total_cmp(&a.1[21]));
                let mut neg_kept = 0usize;
                for (cand, feat) in &cands {
                    if cand == target {
                        let no_competitor = feat[19] >= 0.99;
                        let clear_gap = no_competitor || feat[21] >= 0.25;
                        let has_ctx_unlock = (feat[23] >= 0.55 && feat[24] >= 0.60 && feat[22] >= 0.25)
                            || feat[11] >= 0.35
                            || feat[12] >= 0.35;
                        if *eff_freq < 72 {
                            if has_ctx_unlock {
                                for _ in 0..8 {
                                    samples.push((*feat, true));
                                }
                            } else if feat[1] <= 0.65 && clear_gap {
                                // Motor-close d=1 candidate: keep logit >= 0 so RecentWordCache
                                // (`+0.14`) can unlock it; cold un-unlocked commits remain gated by
                                // `scorer.rs` (`RARE_FUZZY_MIN_FREQ`).
                                samples.push((*feat, true));
                            } else if feat[1] > 0.65 || !clear_gap {
                                samples.push((*feat, false));
                            }
                        } else {
                            let has_tie_breaker = feat[11] >= 0.15
                                || feat[12] >= 0.15
                                || (feat[23] >= 0.55 && feat[24] >= 0.60 && feat[22] >= 0.25);
                            let unctx_tie = !no_competitor && feat[21] < 0.05 && !has_tie_breaker;
                            if unctx_tie {
                                let reps = if feat[14] >= 0.5 { 2 } else { 1 };
                                for _ in 0..reps {
                                    samples.push((*feat, false));
                                }
                            } else if (target.len() <= 4 && feat[1] >= 0.85 && !has_tie_breaker)
                                || (*eff_freq < 100 && feat[1] > 0.75 && !has_tie_breaker)
                            {
                                samples.push((*feat, false));
                            } else {
                                samples.push((*feat, true));
                            }
                        }
                    } else if neg_kept < 1 {
                        samples.push((*feat, false));
                        neg_kept += 1;
                    }
                }
                synth_rows += 1;
            }

            // Cold (zero-context) evaluation:
            // - Rare words (`eff_freq < 72`) with high edit cost or ambiguous competitor teach cold
            //   abstention, while clean d=1 motor typos stay positive so `RecentWordCache` can unlock them.
            // - Non-rare words (`eff_freq >= 72`): clean motor typos (`raw_edit <= 0.65`) teach
            //   context-free rescue, while high-edit (`raw_edit > 0.75`) mid/low-freq (`freq < 100`)
            //   guesses or short (`len <= 4`, `raw_edit >= 0.85`) guesses without context and
            //   uncontextualized ties teach abstention.
            if !recent_refs.is_empty() {
                if *eff_freq < 72 {
                    let cold_cands = scorer.collect_reranker_training_candidates(
                        &typo,
                        &EvalContext::default(),
                        &config,
                        &EmptyUserRules,
                    );
                    for (cand, feat) in &cold_cands {
                        if cand == target {
                            let clear_gap = feat[19] >= 0.99 || feat[21] >= 0.25;
                            if feat[1] <= 0.65 && clear_gap {
                                samples.push((*feat, true));
                            } else if feat[1] > 0.65 || !clear_gap {
                                samples.push((*feat, false));
                            }
                        }
                    }
                } else {
                    let cold_cands = scorer.collect_reranker_training_candidates(
                        &typo,
                        &EvalContext::default(),
                        &config,
                        &EmptyUserRules,
                    );
                    for (cand, feat) in &cold_cands {
                        let no_competitor = feat[19] >= 0.99;
                        let clear_gap = no_competitor || feat[21] >= 0.15;
                        if cand == target {
                            if clear_gap && feat[1] <= 0.65 {
                                samples.push((*feat, true));
                            } else if !no_competitor && feat[21] < 0.05 {
                                let reps = if feat[14] >= 0.5 { 2 } else { 1 };
                                for _ in 0..reps {
                                    samples.push((*feat, false));
                                }
                            } else if (feat[1] > 0.75 && *eff_freq < 100)
                                || (target.len() <= 4 && feat[1] >= 0.85)
                            {
                                for _ in 0..2 {
                                    samples.push((*feat, false));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2d. Multi-target curated `KnownTypoDict` ties in non-supporting Leipzig contexts:
    // teaches the reranker not to amplify weak/negative-OOV neural fluctuations into false tie-breaks.
    if !contexts.is_empty() {
        let mut tie_sampled = 0usize;
        for (idx, (typo, targets)) in scorer.lexicon().dump_typos().into_iter().enumerate() {
            if tie_sampled >= 500 {
                break;
            }
            if !targets.contains('\n')
                || scorer.lexicon().contains_valid(&typo, Dialect::EnUs)
                || holdout.is_excluded_typed(&typo)
                || targets
                    .split('\n')
                    .any(|t| !t.is_empty() && holdout.is_excluded(&typo, t))
            {
                continue;
            }
            // Pick an unrelated Leipzig clause context to exercise realistic background neural noise.
            let ctx_entry = &contexts[(idx * 37) % contexts.len()];
            let recent_refs: Vec<&str> = ctx_entry.1.iter().map(String::as_str).collect();
            let prev1 = recent_refs.last().copied();
            let prev2 = (recent_refs.len() >= 2).then(|| recent_refs[recent_refs.len() - 2]);
            let ctx = EvalContext {
                prev_word: prev1,
                prev2_word: prev2,
                recent_context: &recent_refs,
                ..EvalContext::default()
            };
            let cands =
                scorer.collect_reranker_training_candidates(&typo, &ctx, &config, &EmptyUserRules);
            if cands.len() >= 2 {
                let mut pushed = false;
                for (_, feat) in &cands {
                    let has_tie_breaker = feat[11] >= 0.15
                        || feat[12] >= 0.15
                        || (feat[23] >= 0.55 && feat[24] >= 0.60 && feat[22] >= 0.25);
                    if feat[21].abs() < 0.05 && !has_tie_breaker {
                        for _ in 0..2 {
                            samples.push((*feat, false));
                        }
                        pushed = true;
                    }
                }
                if pushed {
                    tie_sampled += 1;
                }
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

    let bytes = model.to_bytes()?;
    let model_version = model.version;
    let model_num_features = model.num_features;
    let model_trees_len = model.trees.len();

    // Verify trained model against the golden corpus gate + Phase 2 syntactic/stem-dominance checks
    // before overwriting `out_path` on disk.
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
            recent_context: &["is"],
            ..EvalContext::default()
        };
        let out = verified_scorer.evaluate("dsaible", &ctx, &aggr_cfg, &EmptyUserRules);
        match out {
            EvalOutcome::Autocorrect { replacement, .. } if replacement == "disable" => {}
            other => {
                let expl = verified_scorer.explain("dsaible", &ctx, &aggr_cfg, &EmptyUserRules);
                let cands = verified_scorer.collect_reranker_training_candidates(
                    "dsaible",
                    &ctx,
                    &aggr_cfg,
                    &EmptyUserRules,
                );
                let feat_str = cands
                    .iter()
                    .find(|(c, _)| c == "disable")
                    .map(|(_, f)| {
                        let logit = verified_scorer
                            .lexicon()
                            .gbdt_model()
                            .first()
                            .map(|_| 0.0f32);
                        let _ = logit;
                        format!(
                            "freq={:.3} raw_edit={:.3} dl={:.1} gap={:.3} n_margin={:.3} n_prob={:.3} n_oov={:.3}",
                            f[0], f[1], f[10], f[21], f[22], f[23], f[24]
                        )
                    })
                    .unwrap_or_default();
                return Err(format!(
                    "post-reranker stem-dominance failed under {aggr:?}: got {other:?}, expected Autocorrect(\"disable\") | {feat_str} | top={:?}",
                    expl.top_candidates
                ));
            }
        }
    }

    let recency_ctx = EvalContext {
        prev_word: Some("the"),
        recent_context: &["the"],
        ..EvalContext::default()
    };
    match verified_scorer.evaluate("recenyc", &recency_ctx, &config, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } if replacement == "recency" => {}
        other => {
            let expl = verified_scorer.explain("recenyc", &recency_ctx, &config, &EmptyUserRules);
            let cands = verified_scorer.collect_reranker_training_candidates(
                "recenyc",
                &recency_ctx,
                &config,
                &EmptyUserRules,
            );
            let rec_feat = cands
                .iter()
                .find(|(c, _)| c == "recency")
                .map(|(_, f)| format!("n_margin={:.3} n_prob={:.3} n_vs_oov={:.3}", f[22], f[23], f[24]))
                .unwrap_or_default();
            return Err(format!(
                "post-reranker `the recenyc -> recency` failed: got {other:?}, {rec_feat}, top={:?}",
                expl.top_candidates
            ));
        }
    }
    let recent_ctx = EvalContext {
        prev_word: Some("in"),
        recent_context: &["in"],
        ..EvalContext::default()
    };
    match verified_scorer.evaluate("receny", &recent_ctx, &config, &EmptyUserRules) {
        EvalOutcome::Autocorrect { replacement, .. } if replacement == "recent" => {}
        other => {
            return Err(format!(
                "post-reranker `in receny -> recent` failed: got {other:?}"
            ));
        }
    }
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    smartkey_core::store::atomic_write_public_bytes(&out_path, &bytes)
        .map_err(|e| e.to_string())?;
    println!(
        "Trained {} (v{}, feats={}, {} B, trees={}, samples={} [pos={}, neg={}], logs={}, synth={}, valid_neg={}, rare_ctx={}, loss: {:.4} -> {:.4}) in {:.2}s",
        out_path.display(),
        model_version,
        model_num_features,
        metrics.model_bytes,
        model_trees_len,
        metrics.samples,
        metrics.positives,
        metrics.negatives,
        log_rows,
        synth_rows,
        valid_neg_rows,
        rare_count + focus_count,
        metrics.initial_loss,
        metrics.final_loss,
        t0.elapsed().as_secs_f64(),
    );
    match verified_scorer.evaluate("intration", &EvalContext::default(), &config, &EmptyUserRules) {
        EvalOutcome::Unchanged { .. } => {}
        other => {
            return Err(format!(
                "post-reranker cold `intration -> Unchanged` failed: got {other:?}"
            ));
        }
    }
    println!("Verified post-reranker Stem-Dominance (`is dsaible -> disable`), `the recenyc -> recency`, `in receny -> recent`, and cold `intration -> Unchanged`.");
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
                let raw = args.get(i).ok_or("--lang requires a language code")?;
                lang = validate_dev_lang(raw)?;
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
                strict_gpl_licenses: lang == "en" || lang == "vi",
                ..PackBuildOptions::default()
            },
        )?;
        if built.header.tier == smartkey_core::PackTier::ImeBridge {
            return Err(format!(
                "eval targets PackTier::Data packs (e.g. en, es, fr); {lang:?} is ime_bridge (use vi_lotus_eval)"
            ));
        }
        let lex = PackLexicon::from_owned_bytes(built.bytes).map_err(|e| e.to_string())?;
        LatinScorer::new(lex)
    };

    let (must_fix_path, must_not_path) = corpus_paths(&root, &lang);
    eval_with_scorer(&scorer, &lang, without_count2w, &must_fix_path, &must_not_path)
}

fn load_vi_pack_from_disk(root: &Path) -> Result<PackLexicon, String> {
    let skdict_path = root.join("crates/smartkey-core/assets/vi_lexicon.skdict");
    let bytes = fs::read(&skdict_path).map_err(|e| {
        format!(
            "failed to read {}: {e} (run `smartkey-dev build-lexicon` first)",
            skdict_path.display()
        )
    })?;
    PackLexicon::from_owned_bytes(bytes).map_err(|e| e.to_string())
}

fn load_vi_pack(root: &Path) -> Result<PackLexicon, String> {
    let skdict_path = root.join("crates/smartkey-core/assets/vi_lexicon.skdict");
    if skdict_path.is_file() {
        return load_vi_pack_from_disk(root);
    }
    #[cfg(feature = "bundled-vi")]
    {
        if let Ok(lex) = PackLexicon::from_bundled_vi() {
            return Ok(lex);
        }
    }
    load_vi_pack_from_disk(root)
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

fn build_replay_engine(root: &Path) -> Result<SmartKeyEngine, String> {
    let mut reg = LexiconRegistry::new();
    let en_pack = load_en_pack_from_disk(root)?;
    let vi_pack = load_vi_pack(root)?;
    reg.insert_pack("en", en_pack);
    reg.insert_pack("vi", vi_pack);
    Ok(SmartKeyEngine::from_registry(
        reg,
        RuleStore::in_memory(Preset::Balanced),
    ))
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
    let mut neural_latencies_ns: Vec<u64> = Vec::new();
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

    check_reg(
        "en_pack_neural_and_gbdt_present",
        scorer.lexicon().neural_model().is_some() && !scorer.lexicon().gbdt_model().is_empty(),
        format!(
            "neural_present={} gbdt_bytes={}",
            scorer.lexicon().neural_model().is_some(),
            scorer.lexicon().gbdt_model().len()
        ),
    );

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
                        let prev_slice = (!prev.is_empty()).then_some([prev.as_str()]);
                        let ctx = EvalContext {
                            prev_word: (!prev.is_empty()).then_some(prev.as_str()),
                            recent_context: prev_slice.as_ref().map_or(&[][..], |s| &s[..]),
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

    // 2. Phase 0 / Phase 1 / Phase 2 EN Regression Suite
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

        let mut engine = build_replay_engine(&root)?;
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

    // Phase 2 multi-word syntactic disambiguation & zero-FP developer-Markdown checks
    {
        let ctx_the = EvalContext {
            prev_word: Some("the"),
            recent_context: &["the"],
            ..EvalContext::default()
        };
        let t0 = Instant::now();
        let out_recency = scorer.evaluate("recenyc", &ctx_the, &config, &EmptyUserRules);
        neural_latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            "the_recenyc->recency",
            matches!(&out_recency, EvalOutcome::Autocorrect { replacement, .. } if replacement == "recency"),
            format!("expected recency, got {out_recency:?}"),
        );

        let ctx_in = EvalContext {
            prev_word: Some("in"),
            recent_context: &["in"],
            ..EvalContext::default()
        };
        let t1 = Instant::now();
        let out_recent = scorer.evaluate("receny", &ctx_in, &config, &EmptyUserRules);
        neural_latencies_ns.push(t1.elapsed().as_nanos() as u64);
        check_reg(
            "in_receny->recent",
            matches!(&out_recent, EvalOutcome::Autocorrect { replacement, .. } if replacement == "recent"),
            format!("expected recent, got {out_recent:?}"),
        );

        let mut engine = build_replay_engine(&root)?;
        let mut session = SmartKeySession::new();
        let buf_recency = feed_session_text(&mut session, &mut engine, "the recenyc bias ");
        check_reg(
            "session_the_recenyc_bias",
            buf_recency == "the recency bias ",
            format!("expected \"the recency bias \", got {buf_recency:?}"),
        );

        let mut engine2 = build_replay_engine(&root)?;
        let mut session2 = SmartKeySession::new();
        let buf_recent = feed_session_text(&mut session2, &mut engine2, "in receny years ");
        check_reg(
            "session_in_receny_years",
            buf_recent == "in recent years ",
            format!("expected \"in recent years \", got {buf_recent:?}"),
        );

        for phrase in [
            "plugins or ",
            "has there ",
            "instead if ",
            "type it ",
            "recency or ",
            "recency then ",
        ] {
            let mut eng = build_replay_engine(&root)?;
            let mut sess = SmartKeySession::new();
            let actual = feed_session_text(&mut sess, &mut eng, phrase);
            check_reg(
                "dev_markdown_zero_fp",
                actual == phrase,
                format!("expected {phrase:?} unchanged, got {actual:?}"),
            );
        }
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
        let mut engine = build_replay_engine(&root)?;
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
            recent_context: &["is"],
            ..EvalContext::default()
        };
        let t0 = Instant::now();
        let out = scorer.evaluate("dsaible", &ctx, &aggr_cfg, &EmptyUserRules);
        neural_latencies_ns.push(t0.elapsed().as_nanos() as u64);
        check_reg(
            "is_dsaible->disable",
            matches!(&out, EvalOutcome::Autocorrect { replacement, .. } if replacement == "disable"),
            format!("aggr={aggr:?} expected disable, got {out:?}"),
        );
    }

    // Additional Step 5 gated neural latency samples over context-enabled non-word tokens
    let neural_bench_cases: &[(&[&str], &str)] = &[
        (&["due", "to", "the"], "recenyc"),
        (&["in", "the"], "receny"),
        (&["it", "is"], "obvserve"),
        (&["we", "should"], "compiel"),
        (&["the", "system", "will"], "reuqire"),
        (&["email", "sent"], "fomr"),
        (&["fill", "out", "the"], "fomr"),
        (&["we", "need", "to"], "improvment"),
        (&["at", "their"], "houes"),
        (&["i", "think"], "theyre"),
        (&["in", "recent"], "yeasr"),
        (&["measuring", "the"], "recenyc"),
    ];
    for &(ctx_toks, typed) in neural_bench_cases {
        let ctx = EvalContext {
            prev_word: ctx_toks.last().copied(),
            prev2_word: (ctx_toks.len() >= 2).then(|| ctx_toks[ctx_toks.len() - 2]),
            recent_context: ctx_toks,
            ..EvalContext::default()
        };
        for _ in 0..3 {
            let t0 = Instant::now();
            let _ = scorer.evaluate(typed, &ctx, &config, &EmptyUserRules);
            neural_latencies_ns.push(t0.elapsed().as_nanos() as u64);
        }
    }

    for (input, expected) in [
        ("a apple ", "an apple "),
        ("an banana ", "a banana "),
        ("a hour ", "an hour "),
        ("an user ", "a user "),
        ("a unique ", "a unique "),
    ] {
        let mut engine = build_replay_engine(&root)?;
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
        let mut engine = build_replay_engine(&root)?;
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
    neural_latencies_ns.sort_unstable();
    let pct = |samples: &[u64], p: f64| -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        let idx = (((samples.len() - 1) as f64) * p).round() as usize;
        samples[idx] as f64 / 1000.0
    };
    println!(
        "Phase 0/1/2 & VI   : {reg_passed}/{reg_total} passed ({} failures)",
        reg_failures.len()
    );
    println!(
        "Replay Latency     : p50 = {:.1} µs | p95 = {:.1} µs | p99 = {:.1} µs",
        pct(&latencies_ns, 0.50),
        pct(&latencies_ns, 0.95),
        pct(&latencies_ns, 0.99)
    );
    println!(
        "Gated Neural Step5 : p50 = {:.1} µs | p95 = {:.1} µs | p99 = {:.1} µs (n={})",
        pct(&neural_latencies_ns, 0.50),
        pct(&neural_latencies_ns, 0.95),
        pct(&neural_latencies_ns, 0.99),
        neural_latencies_ns.len()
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
                  Benchmark golden corpus, 14-day event logs, Phase 0/1/2 & VI Telex regressions
  train-neural [--corpus <path>]... [--out <path>] [--epochs <n>]
                  Train pure-Rust SKNC v1 neural context encoder (dicts/en/neural_ctx.bin)
  train-reranker [--logs-dir <path>] [--corpus-dir <path>] [--out <path>]
                  Train compact monotonic GBDT v2 reranker (crates/smartkey-core/assets/en_reranker.bin)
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
        Some("train-neural") => cmd_train_neural(&args[1..]),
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
                "error: unexpected argument {other:?} (usage: smartkey-dev <eval | replay-eval | train-neural | train-reranker | build-pack | build-lexicon>)"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn train_reranker_logs_dir_defaults_to_none() {
        assert_eq!(resolve_train_reranker_logs_dir(None), Ok(None));

        let missing = Path::new("/tmp/smartkey-nonexistent-logs-dir-check-12345");
        assert!(resolve_train_reranker_logs_dir(Some(missing)).is_err());

        let existing = env::temp_dir();
        assert_eq!(
            resolve_train_reranker_logs_dir(Some(&existing)),
            Ok(Some(existing))
        );
    }

    #[test]
    fn holdout_filter_excludes_eval_and_replay_pairs() {
        let must_fix = "-\tchagnes\t-\tchanges\nover\tther\t-\tthere\n-\t'chagnes'\t-\t'changes'\n";
        let must_not = "sudo\ngit\nAPIs\n";
        let filter = HoldoutFilter::from_corpus_str(must_fix, must_not);

        assert!(filter.is_excluded("chagnes", "changes"));
        assert!(filter.is_excluded("CHAGNES", "CHANGES"));
        assert!(filter.is_excluded("ther", "there"));
        assert!(filter.is_excluded("'chagnes'", "'changes'"));
        assert!(filter.is_excluded_typed("sudo"));
        assert!(filter.is_excluded_typed("apis"));
        assert!(filter.is_excluded("apis", "apps"));
        assert!(filter.is_excluded("recenyc", "recency"));
        assert!(filter.is_excluded("dsaible", "disable"));
        assert!(filter.is_excluded_typed("intration"));
        assert!(filter.is_excluded_typed("pinnig"));

        // Non-holdout pairs remain trainable.
        assert!(!filter.is_excluded("changs", "changes"));
        assert!(!filter.is_excluded("disabel", "disable"));
        assert!(!filter.is_excluded_typed("example"));
    }

    #[test]
    fn load_vi_pack_prefers_disk_over_bundled() {
        let temp_root = env::temp_dir().join(format!(
            "smartkey-dev-vi-pack-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_root);
        let pack_dir = temp_root.join("pack_src");
        let assets_dir = temp_root.join("crates/smartkey-core/assets");
        fs::create_dir_all(&pack_dir).expect("create temp pack dir");
        fs::create_dir_all(&assets_dir).expect("create temp assets dir");

        fs::write(
            pack_dir.join("pack.toml"),
            r#"[pack]
code = "vi"
name = "Vietnamese"
version = "0.2.0"
format_version = 3
tier = "ime_bridge"
maintainer = "test"
description = "test"
license = "GPL-3.0-or-later"

[variants.vi]
freq_slot = 0
default = true

[overlays]
shorthand = []
slang = ["slang.txt"]
proper_nouns = []
dev_terms = []
rules = []
"#,
        )
        .expect("write pack.toml");
        fs::write(pack_dir.join("slang.txt"), "uniquediskmarkerword\n").expect("write slang.txt");

        let built = build_pack_from_dir(
            &pack_dir,
            &PackBuildOptions {
                strict_gpl_licenses: true,
                ..PackBuildOptions::default()
            },
        )
        .expect("build synthetic vi pack");
        fs::write(assets_dir.join("vi_lexicon.skdict"), &built.bytes)
            .expect("write temp vi_lexicon.skdict");

        let loaded = load_vi_pack(&temp_root).expect("load_vi_pack should load disk pack");
        assert!(
            loaded.is_slang_word("uniquediskmarkerword"),
            "expected disk vi_lexicon.skdict to take precedence over bundled vi pack"
        );

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn validate_dev_lang_normalizes_and_rejects_traversal() {
        assert_eq!(validate_dev_lang("EN").unwrap(), "en");
        assert_eq!(validate_dev_lang("es").unwrap(), "es");
        assert!(validate_dev_lang("").is_err());
        assert!(validate_dev_lang("../en").is_err());
        assert!(validate_dev_lang("en/us").is_err());
    }
}
