use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use smartkey_core::reranker::{
    FlatNode, MonotonicGbdt, MonotonicTree, RERANKER_MAGIC, RERANKER_VERSION, RERANKER_VERSION_V1,
};
use smartkey_core::vi_telex::{backspace_telex_keys, rescue_telex_typo_with_options, LotusOptions};
use smartkey_core::{
    AppProfile, EvalContext, FlushPolicy, KeyInput, LearnerState, MatchKind, Preset,
    RuleStore, SmartKeyEngine, SmartKeySession, ViInputMethod, MAX_TRACKED_SESSIONS,
};

static NONCE: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let n = NONCE.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("smartkey_interrogate_{tag}_{pid}_{n}"));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn feed_keys(session: &mut SmartKeySession, engine: &mut SmartKeyEngine, buf: &mut String, spec: &str) {
    let mut rest = spec;
    let mut now_ms = 1_000_000u64;
    while !rest.is_empty() {
        now_ms += 50;
        let key = if let Some(after) = rest.strip_prefix("<BS>") {
            rest = after;
            KeyInput::BackSpace
        } else if let Some(after) = rest.strip_prefix("<ENTER>") {
            rest = after;
            KeyInput::Enter
        } else if let Some(after) = rest.strip_prefix("<NAV>") {
            rest = after;
            KeyInput::NavOrClick
        } else {
            let ch = rest.chars().next().unwrap();
            rest = &rest[ch.len_utf8()..];
            KeyInput::Char(ch)
        };
        let out = session.process_key(engine, key, now_ms);
        smartkey_core::apply_key_to_buffer(buf, key, &out.action);
    }
}

#[test]
fn probe_concurrent_deferred_flush_interleaved_with_immediate_and_reload() {
    let dir = temp_dir("deferred_concurrent");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let (tx, rx) = mpsc::channel();
    let rules_p1 = rules_path.clone();
    let state_p1 = state_path.clone();
    let rules_p2 = rules_path.clone();
    let state_p2 = state_path.clone();

    // Thread 1: Deferred writer toggling policies + reload_if_modified + with_file_lock + Drop
    let h1 = thread::spawn(move || {
        let mut store =
            RuleStore::load_or_init(rules_p1, state_p1, Preset::Balanced).expect("init deferred");
        store.set_flush_policy(FlushPolicy::Deferred);
        for i in 0..40u32 {
            let key = format!("def_word_{i}");
            store.state_mut().trouble_words.insert(key, i + 1);
            let _ = store.flush_state();
            if i % 7 == 0 {
                store.reload_if_modified();
            }
            if i % 10 == 0 {
                let _ = store.with_file_lock(|s| {
                    s.state_mut()
                        .trouble_words
                        .insert(format!("lock_word_{i}"), i + 100);
                    s.flush_state()
                });
            }
            if i == 20 {
                store.set_flush_policy(FlushPolicy::Immediate);
                store.state_mut().trouble_words.insert("mid_imm".into(), 99);
                let _ = store.flush_state();
                store.set_flush_policy(FlushPolicy::Deferred);
            }
        }
        let _ = store.flush_now();
        drop(store);
    });

    // Thread 2: External Immediate writer reloading before writing disjoint keys
    let h2 = thread::spawn(move || {
        let mut ext =
            RuleStore::load_or_init(rules_p2, state_p2, Preset::Balanced).expect("init external");
        ext.set_flush_policy(FlushPolicy::Immediate);
        for i in 0..40u32 {
            ext.reload_if_modified();
            ext.state_mut()
                .trouble_words
                .insert(format!("ext_word_{i}"), i + 200);
            let _ = ext.flush_state();
            thread::sleep(Duration::from_millis(1));
        }
        let _ = ext.flush_now();
        drop(ext);
    });

    thread::spawn(move || {
        let r1 = h1.join();
        let r2 = h2.join();
        let _ = tx.send((r1.is_ok(), r2.is_ok()));
    });

    let (ok1, ok2) = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("concurrent Deferred + Immediate + reload + Drop must not deadlock");
    assert!(ok1, "deferred worker panicked");
    assert!(ok2, "external immediate worker panicked");

    let on_disk: LearnerState =
        serde_json::from_slice(&fs::read(&state_path).expect("state file")).expect("valid json");
    for i in 0..40u32 {
        assert_eq!(
            on_disk.trouble_words.get(&format!("def_word_{i}")).copied(),
            Some(i + 1),
            "lost deferred key def_word_{i}"
        );
        assert_eq!(
            on_disk.trouble_words.get(&format!("ext_word_{i}")).copied(),
            Some(i + 200),
            "lost external immediate key ext_word_{i}"
        );
    }
    assert_eq!(on_disk.trouble_words.get("mid_imm").copied(), Some(99));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn probe_session_slot_eviction_clone_and_chat_vs_prose_isolation() {
    let mut engine = SmartKeyEngine::in_memory_default().unwrap();

    // 1) Chat session 1x undo creates session shield without polluting Prose or global blocklist
    let mut chat_s = SmartKeySession::new();
    chat_s.set_profile(AppProfile::Chat);
    let mut buf = String::new();
    feed_keys(&mut chat_s, &mut engine, &mut buf, "teh <BS><BS><BS><BS><BS>teh ");
    assert_eq!(buf, "teh ");

    // Clone chat session: must get distinct session_id
    let mut cloned = chat_s.clone();
    assert_ne!(chat_s.session_id(), cloned.session_id());

    // Prose session must NOT inherit Chat's 1x session shield
    let mut prose_s = SmartKeySession::new();
    prose_s.set_profile(AppProfile::Prose);
    let mut pbuf = String::new();
    feed_keys(&mut prose_s, &mut engine, &mut pbuf, "teh ");
    assert_eq!(
        pbuf, "the ",
        "Prose session must still autocorrect 'teh' after Chat 1x undo"
    );

    // 2) Create > MAX_TRACKED_SESSIONS (64) sessions and trigger churn to evict oldest slots
    let total = MAX_TRACKED_SESSIONS + 12;
    let mut sessions: Vec<SmartKeySession> = (0..total)
        .map(|_| {
            let mut s = SmartKeySession::new();
            s.set_profile(AppProfile::Chat);
            s
        })
        .collect();
    for (i, s) in sessions.iter_mut().enumerate() {
        let mut b = String::new();
        if i == 0 {
            feed_keys(s, &mut engine, &mut b, "adn <BS><BS><BS><BS><BS>adn ");
        } else {
            feed_keys(s, &mut engine, &mut b, "hello ");
        }
    }
    // Newest session must not inherit evicted session 0's shield
    let mut newest_buf = String::new();
    feed_keys(
        sessions.last_mut().unwrap(),
        &mut engine,
        &mut newest_buf,
        "adn ",
    );
    assert_eq!(
        newest_buf, "and ",
        "newest Chat session must not inherit session 0's 'adn' shield after LRU eviction"
    );

    // Touching clone must not panic or leak into slot 0
    let mut cbuf = String::new();
    feed_keys(&mut cloned, &mut engine, &mut cbuf, "teh ");
    // Verify global pair cooldown for unrelated session is 0.0
    assert_eq!(
        engine
            .store()
            .pair_cooldown_penalty_for_session(sessions.last().unwrap().session_id(), "en", "teh", "the"),
        0.0
    );
}

fn encode_custom_model(
    version: u8,
    base_score: f32,
    learning_rate: f32,
    nodes: &[FlatNode],
) -> Vec<u8> {
    let num_features: u8 = if version == RERANKER_VERSION_V1 { 22 } else { 25 };
    let mut out = Vec::new();
    out.extend_from_slice(&RERANKER_MAGIC);
    out.push(version);
    out.push(1); // num_trees = 1
    out.push(4); // max_depth = 4
    out.push(num_features);
    out.extend_from_slice(&base_score.to_le_bytes());
    out.extend_from_slice(&learning_rate.to_le_bytes());
    out.extend_from_slice(&(nodes.len() as u16).to_le_bytes());
    for n in nodes {
        out.push(n.feature_idx as u8);
        out.extend_from_slice(&n.threshold_or_leaf.to_le_bytes());
        out.extend_from_slice(&n.left_child.to_le_bytes());
        out.extend_from_slice(&n.right_child.to_le_bytes());
    }
    out
}

#[test]
fn probe_skgb_validation_rejects_malformed_and_non_monotone_v1_v2() {
    // Baseline valid single-leaf model from to_bytes()
    let neutral = MonotonicGbdt::neutral();
    let neutral_bytes = neutral.to_bytes().expect("neutral to_bytes");
    assert!(MonotonicGbdt::from_bytes(&neutral_bytes).is_ok());

    // Valid monotone v1 and v2 trees
    let valid_mono_pos = [
        FlatNode {
            feature_idx: 0, // +1 freq_norm
            threshold_or_leaf: 0.5,
            left_child: 1,
            right_child: 2,
        },
        FlatNode {
            feature_idx: -1,
            threshold_or_leaf: -0.1,
            left_child: 0,
            right_child: 0,
        },
        FlatNode {
            feature_idx: -1,
            threshold_or_leaf: 0.5,
            left_child: 0,
            right_child: 0,
        },
    ];
    let v1_ok = encode_custom_model(RERANKER_VERSION_V1, 0.0, 0.1, &valid_mono_pos);
    let v2_ok = encode_custom_model(RERANKER_VERSION, 0.0, 0.1, &valid_mono_pos);
    assert!(MonotonicGbdt::from_bytes(&v1_ok).is_ok(), "valid v1 failed");
    assert!(MonotonicGbdt::from_bytes(&v2_ok).is_ok(), "valid v2 failed");

    // NaN / Inf base_score, learning_rate, threshold, leaf
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let b1 = encode_custom_model(RERANKER_VERSION, bad, 0.1, &valid_mono_pos);
        assert!(MonotonicGbdt::from_bytes(&b1).is_err(), "accepted bad base_score {bad}");
        let b2 = encode_custom_model(RERANKER_VERSION, 0.0, bad, &valid_mono_pos);
        assert!(MonotonicGbdt::from_bytes(&b2).is_err(), "accepted bad lr {bad}");
        let bad_thresh = [
            FlatNode { feature_idx: 0, threshold_or_leaf: bad, left_child: 1, right_child: 2 },
            FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
            FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
        ];
        assert!(
            MonotonicGbdt::from_bytes(&encode_custom_model(RERANKER_VERSION, 0.0, 0.1, &bad_thresh)).is_err(),
            "accepted bad threshold {bad}"
        );
    }

    // Non-monotone +1 feature (idx 0): left > right
    let bad_mono_pos = [
        FlatNode { feature_idx: 0, threshold_or_leaf: 0.5, left_child: 1, right_child: 2 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.5, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.1, left_child: 0, right_child: 0 },
    ];
    assert!(MonotonicGbdt::from_bytes(&encode_custom_model(RERANKER_VERSION_V1, 0.0, 0.1, &bad_mono_pos)).is_err());

    // Non-monotone -1 feature (idx 1): left < right
    let bad_mono_neg = [
        FlatNode { feature_idx: 1, threshold_or_leaf: 0.5, left_child: 1, right_child: 2 },
        FlatNode { feature_idx: -1, threshold_or_leaf: -0.2, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.3, left_child: 0, right_child: 0 },
    ];
    assert!(MonotonicGbdt::from_bytes(&encode_custom_model(RERANKER_VERSION, 0.0, 0.1, &bad_mono_neg)).is_err());

    // Non-monotone v2 +1 feature (idx 22 damped_neural_margin): left > right
    let bad_mono_v2 = [
        FlatNode { feature_idx: 22, threshold_or_leaf: 0.2, left_child: 1, right_child: 2 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.4, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
    ];
    assert!(MonotonicGbdt::from_bytes(&encode_custom_model(RERANKER_VERSION, 0.0, 0.1, &bad_mono_v2)).is_err());

    // Out-of-bounds feature idx 22 in v1
    let oob_v1 = [
        FlatNode { feature_idx: 22, threshold_or_leaf: 0.2, left_child: 1, right_child: 2 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.5, left_child: 0, right_child: 0 },
    ];
    assert!(MonotonicGbdt::from_bytes(&encode_custom_model(RERANKER_VERSION_V1, 0.0, 0.1, &oob_v1)).is_err());

    // Backward/cyclic child index
    let cycle = [
        FlatNode { feature_idx: 0, threshold_or_leaf: 0.5, left_child: 0, right_child: 1 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
    ];
    assert!(MonotonicGbdt::from_bytes(&encode_custom_model(RERANKER_VERSION, 0.0, 0.1, &cycle)).is_err());

    // Depth 5 (exceeds MAX_DEPTH=4)
    let deep = [
        FlatNode { feature_idx: 0, threshold_or_leaf: 0.0, left_child: 1, right_child: 10 },
        FlatNode { feature_idx: 0, threshold_or_leaf: 0.0, left_child: 2, right_child: 9 },
        FlatNode { feature_idx: 0, threshold_or_leaf: 0.0, left_child: 3, right_child: 8 },
        FlatNode { feature_idx: 0, threshold_or_leaf: 0.0, left_child: 4, right_child: 7 },
        FlatNode { feature_idx: 0, threshold_or_leaf: 0.0, left_child: 5, right_child: 6 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
        FlatNode { feature_idx: -1, threshold_or_leaf: 0.0, left_child: 0, right_child: 0 },
    ];
    assert!(MonotonicGbdt::from_bytes(&encode_custom_model(RERANKER_VERSION, 0.0, 0.1, &deep)).is_err());

    // Trailing garbage bytes
    let mut trailing = v2_ok.clone();
    trailing.push(0xAA);
    assert!(MonotonicGbdt::from_bytes(&trailing).is_err());

    // Confirm neutral tree doesn't panic on eval
    let t = MonotonicTree { nodes: valid_mono_pos.to_vec() };
    let _ = t.eval(&[0.0; 25]);
}

#[test]
fn probe_evaluate_explain_parity_across_edge_tokens() {
    let engine = SmartKeyEngine::in_memory_default().unwrap();
    let tokens = [
        "teh", "hte", "adn", "recieve", "definately", "seperate", "becuase", "wont", "dont",
        "cant", "im", "ive", "alot", "inthe", "ofthe", "tothe", "aswell", "thankyou", "fomr",
        "prodcut", "chagnes", "hello", "world", "Rust", "API", "HTTPS", "v2.0", "1234", "a",
        "the", "Polish", "polish", "xqzj", "helloo", "thiss", "gonna", "wanna", "btw",
        "teh,", "(teh)", "foo-bar", "foo_bar",
    ];
    let profiles = [AppProfile::Prose, AppProfile::Chat];
    let prevs = [None, Some("the"), Some("I"), Some("to")];

    for profile in profiles {
        for prev in prevs {
            let ctx = EvalContext {
                prev_word: prev,
                prev2_word: None,
                recent_context: &[],
                boundary_punct: Some(' '),
                at_sentence_start: prev.is_none(),
                suppress_sentence_cap: false,
                in_markdown_code: false,
                profile,
            };
            for tok in tokens {
                let eval_out = engine.evaluate_token(tok, &ctx);
                let expl = engine.explain_token(tok, &ctx);
                assert_eq!(
                    eval_out, expl.outcome,
                    "evaluate/explain mismatch for tok={tok:?} profile={profile:?} prev={prev:?}"
                );
                if matches!(eval_out, smartkey_core::EvalOutcome::Autocorrect { kind: MatchKind::Bypass, .. }) {
                    panic!("unexpected Bypass autocorrect for {tok:?}");
                }
            }
        }
    }
}

#[test]
fn probe_vni_digit_backspace_and_rescue_guard() {
    let opts = LotusOptions {
        input_method: ViInputMethod::Vni,
        ..LotusOptions::default()
    };

    // VNI circumflex/horn/breve/d-bar & undo
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("tieengs", opts).committed_at_break, "tieengs");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("tie6ng1", opts).committed_at_break, "tiếng");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("d9i", opts).committed_at_break, "đi");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("u7o7ng", opts).committed_at_break, "ương");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("a8n", opts).committed_at_break, "ăn");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("a66", opts).committed_at_break, "a6");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("d99", opts).committed_at_break, "d9");

    // Non-Vietnamese tokens ending in digits
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("foo1", opts).committed_at_break, "foo1");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("room7", opts).committed_at_break, "room7");
    assert_eq!(smartkey_core::simulate_lotus_word_with_options("windows9", opts).committed_at_break, "windows9");

    // VNI must disable Telex typo rescue
    for raw in ["tie6ng1", "d9i", "as", "aw", "ddi", "foo1", ""] {
        assert!(
            rescue_telex_typo_with_options(raw, opts).is_none(),
            "rescue_telex_typo_with_options must return None for VNI raw={raw:?}"
        );
    }

    // Backspace helper must not panic on empty/digit/UTF-8 inputs
    let dict: Vec<Box<str>> = Vec::new();
    for raw in ["", "a", "a6", "d9i", "tie6ng1", "foo123", "tiếng"] {
        let _ = backspace_telex_keys(raw, opts, &dict);
    }
}
