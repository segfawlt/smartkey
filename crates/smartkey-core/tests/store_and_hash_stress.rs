use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use smartkey_core::dict_fetch::{sha256_hex, sha256_reader_hex};
use smartkey_core::store::merge_ring_buffer_three_way;
use smartkey_core::{
    merge_learner_state_three_way, DiagnosticEvent, FlushPolicy, LearnerState, MatchKind, Preset,
    RuleStore, UserRuleView, MAX_TRACKED_SESSIONS,
};

static NONCE: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = NONCE.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("sk_w4_int1_{tag}_{}_{n}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

struct ChunkReader<'a> {
    data: &'a [u8],
    pos: usize,
    chunk: usize,
}

impl Read for ChunkReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rem = self.data.len().saturating_sub(self.pos);
        if rem == 0 {
            return Ok(0);
        }
        let n = rem.min(self.chunk).min(buf.len());
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[test]
fn stress_streaming_sha256_weird_chunk_sizes_and_lengths() {
    let chunk_sizes = [1usize, 7, 55, 56, 63, 64, 65, 128, 65537];
    let lengths = [0usize, 1, 55, 56, 63, 64, 65, 127, 128, 129, 65535, 65536, 65537, 131073];
    for &len in &lengths {
        let data: Vec<u8> = (0..len).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect();
        let expected = sha256_hex(&data);
        for &chunk in &chunk_sizes {
            let got = sha256_reader_hex(ChunkReader {
                data: &data,
                pos: 0,
                chunk,
            })
            .unwrap();
            assert_eq!(got, expected, "mismatch len={len} chunk={chunk}");
        }
    }
}

#[test]
fn stress_merge_f32_map_delete_vs_concurrent_update() {
    let mut base = LearnerState::default();
    base.motor_matrix.insert("a->b".to_string(), 1.0);
    base.motor_matrix.insert("c->d".to_string(), 2.0);
    base.motor_matrix.insert("e->f".to_string(), 3.0);

    let local = LearnerState::default();

    let mut disk = LearnerState::default();
    disk.motor_matrix.insert("a->b".to_string(), 1.0 + 1e-7);
    disk.motor_matrix.insert("c->d".to_string(), 2.5);
    disk.motor_matrix.insert("e->f".to_string(), 3.0 + 1e-4);

    let merged = merge_learner_state_three_way(&base, &local, &disk);
    assert!(
        !merged.motor_matrix.contains_key("a->b"),
        "unchanged key deleted locally should be removed"
    );
    assert_eq!(
        merged.motor_matrix.get("c->d").copied(),
        Some(2.5),
        "concurrently updated key on disk must survive local delete"
    );
    assert_eq!(
        merged.motor_matrix.get("e->f").copied(),
        Some(3.0 + 1e-4),
        "key modified beyond 1e-6 on disk must survive local delete"
    );
}

#[test]
fn stress_lang_rule_view_borrow_ordering_500_edges() {
    let mut store = RuleStore::in_memory(Preset::Balanced);

    let mut tokens: Vec<String> = vec![
        String::new(),
        "a".into(),
        "ab".into(),
        "abc".into(),
        "a\0b".into(),
        "a\0c".into(),
        "teh".into(),
        "the".into(),
        "tiếng".into(),
        "tie\u{0302}\u{0301}ng".into(),
        "đường".into(),
        "duong".into(),
        "\u{007f}".into(),
        "\u{0080}".into(),
        "\u{ffff}".into(),
    ];
    for i in 0..500u32 {
        tokens.push(format!("p{i:03}_{}", if i % 2 == 0 { "α" } else { "é" }));
    }

    let is_clean_tok = |s: &str| {
        !s.is_empty()
            && !s.contains('\0')
            && !s.contains('\u{007f}')
            && !s.contains('\u{0080}')
            && !s.contains('\u{ffff}')
    };

    let mut seeded_ctx = std::collections::BTreeMap::new();
    let mut seeded_blk = std::collections::BTreeSet::new();
    for (idx, t) in tokens.iter().enumerate() {
        if idx % 17 == 0 && is_clean_tok(t) {
            let next = &tokens[(idx + 1) % tokens.len()];
            if is_clean_tok(next) {
                store.add_context_correction(&t.to_lowercase(), &next.to_lowercase(), "fixed");
                seeded_ctx.insert((t.to_lowercase(), next.to_lowercase()), "fixed".to_string());
                store.add_permanent_block(&t.to_lowercase(), &next.to_lowercase());
                seeded_blk.insert((t.to_lowercase(), next.to_lowercase()));
            }
        }
    }

    let view_en = store.view_for("en");
    let view_vi = store.view_for("vi");
    for (prev, typed) in seeded_ctx.keys() {
        assert_eq!(view_en.lookup_context_rule(prev, typed), Some("fixed"));
    }
    for (a, b) in &seeded_blk {
        assert!(view_en.is_pair_blocked(a, b));
    }
    for t in &tokens {
        let lower = t.to_lowercase();
        let probe = format!("{lower}__miss");
        assert_eq!(view_en.lookup_context_rule(&lower, &probe), None);
        assert!(!view_vi.is_pair_blocked(&lower, &probe));
        assert!(!view_en.is_undo_shielded(&probe));
    }
}

#[test]
fn stress_concurrent_deferred_and_immediate_flushes() {
    let dir = temp_dir("conc_flush");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut handles = Vec::new();
    for t in 0..4u32 {
        let rp = rules_path.clone();
        let sp = state_path.clone();
        handles.push(thread::spawn(move || {
            let mut store = RuleStore::load_or_init(rp, sp, Preset::Balanced).unwrap();
            if t % 2 == 0 {
                store.set_flush_policy(FlushPolicy::Deferred);
            }
            for i in 0..15u32 {
                let k = format!("t{t}_k{i}");
                store
                    .try_with_file_lock(|s| {
                        s.add_permanent_block(&k, "target");
                        s.flush_rules()
                    })
                    .unwrap();
                if i % 5 == 0 {
                    let _ = store.flush_now();
                }
            }
            store.flush_now().unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let final_store =
        RuleStore::load_or_init(rules_path, state_path.clone(), Preset::Balanced).unwrap();
    let view = final_store.view_for("en");
    for t in 0..4u32 {
        for i in 0..15u32 {
            let k = format!("t{t}_k{i}");
            assert!(
                view.is_pair_blocked(&k, "target"),
                "missing concurrent block {k}"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn stress_transient_chmod_000_preserves_state_and_recovers() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("chmod000");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");

    let mut store =
        RuleStore::load_or_init(rules_path, state_path.clone(), Preset::Balanced).unwrap();
    store.set_flush_policy(FlushPolicy::Deferred);
    store
        .state_mut()
        .staged_undo_keep
        .insert("en:preciousword->x".to_string(), 1);
    store.flush_state().unwrap();
    store.flush_now().unwrap();

    let saved_bytes = fs::read(&state_path).unwrap();
    assert!(String::from_utf8_lossy(&saved_bytes).contains("preciousword"));

    fs::set_permissions(&state_path, fs::Permissions::from_mode(0o000)).unwrap();
    store
        .state_mut()
        .staged_undo_keep
        .insert("en:during_eacces->y".to_string(), 1);
    let _ = store.flush_state();
    let _ = store.flush_now();

    fs::set_permissions(&state_path, fs::Permissions::from_mode(0o600)).unwrap();
    let after_bytes = fs::read(&state_path).unwrap();
    assert!(
        String::from_utf8_lossy(&after_bytes).contains("preciousword"),
        "transient EACCES must not wipe learner_state.json"
    );

    let _ = fs::remove_dir_all(&dir);
}

fn make_applied(idx: u32) -> DiagnosticEvent {
    DiagnosticEvent::AutocorrectApplied {
        typed: format!("t{idx}"),
        applied: format!("a{idx}"),
        kind: MatchKind::UserCorrectionRule,
        total_count: idx,
    }
}

#[test]
fn rf1_ring_buffer_three_way_merge_capped_and_idempotent() {
    let base: Vec<DiagnosticEvent> = (0..256).map(make_applied).collect();
    let mut local = base.clone();
    local.drain(..3);
    local.push(make_applied(256));
    local.push(make_applied(257));
    local.push(make_applied(258));

    let mut disk = base.clone();
    disk.drain(..2);
    disk.push(make_applied(900));
    disk.push(make_applied(901));

    let merged = merge_ring_buffer_three_way(&base, &local, &disk, 256);
    assert_eq!(merged.len(), 256);
    assert!(merged.contains(&make_applied(900)));
    assert!(merged.contains(&make_applied(901)));
    assert!(merged.contains(&make_applied(256)));
    assert!(merged.contains(&make_applied(257)));
    assert!(merged.contains(&make_applied(258)));

    let idem = merge_ring_buffer_three_way(&base, &local, &local, 256);
    assert_eq!(idem, local);

    let p_base = vec![make_applied(0), make_applied(1)];
    let p_local = vec![
        make_applied(0),
        make_applied(1),
        make_applied(10),
        make_applied(12),
    ];
    let p_disk = vec![
        make_applied(0),
        make_applied(1),
        make_applied(10),
        make_applied(11),
    ];
    let p_merged = merge_ring_buffer_three_way(&p_base, &p_local, &p_disk, 256);
    assert_eq!(
        p_merged,
        vec![
            make_applied(0),
            make_applied(1),
            make_applied(10),
            make_applied(11),
            make_applied(12),
        ]
    );
    let p_sub_local = vec![make_applied(0), make_applied(1), make_applied(10)];
    assert_eq!(
        merge_ring_buffer_three_way(&p_base, &p_sub_local, &p_disk, 256),
        p_disk
    );

    let roll_base: Vec<DiagnosticEvent> = (0..256).map(make_applied).collect();
    let roll_local: Vec<DiagnosticEvent> = (256..512).map(make_applied).collect();
    let roll_disk: Vec<DiagnosticEvent> = (512..768).map(make_applied).collect();
    let roll_merged = merge_ring_buffer_three_way(&roll_base, &roll_local, &roll_disk, 256);
    assert_eq!(roll_merged, roll_local);
    assert_eq!(
        merge_ring_buffer_three_way(&roll_base, &roll_local, &roll_local, 256),
        roll_local
    );

    let rep_base = vec![make_applied(7), make_applied(7)];
    let rep_local = vec![make_applied(7), make_applied(7), make_applied(7)];
    let rep_merged = merge_ring_buffer_three_way(&rep_base, &rep_local, &rep_base, 256);
    assert_eq!(rep_merged.len(), 3);

    let empty_base: Vec<DiagnosticEvent> = Vec::new();
    let empty_merged = merge_ring_buffer_three_way(
        &empty_base,
        &[make_applied(1)],
        &[make_applied(1)],
        256,
    );
    assert_eq!(empty_merged.len(), 1);
}

#[test]
fn rf2_parse_locked_session_isolation_and_read_lru_survival() {
    let dir = temp_dir("rf2_parse_locked");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    fs::write(&rules_path, "[settings\nbroken = true").unwrap();

    let mut store =
        RuleStore::load_or_init(rules_path, state_path, Preset::Balanced).unwrap();
    assert!(store.is_parse_locked());

    store.add_permanent_block_for_session(10, "en", "teh", "the");
    assert!(store.view_for_session("en", 10).is_pair_blocked("teh", "the"));
    assert!(!store.view_for_session("en", 20).is_pair_blocked("teh", "the"));
    assert!(!store.view_for_session("en", 0).is_pair_blocked("teh", "the"));

    store.add_session_word_shield_for_session(1, "en", "hotwin");
    assert!(store.view_for_session("en", 1).is_undo_shielded("hotwin"));

    for sid in 2..=(MAX_TRACKED_SESSIONS as u64 + 2) {
        let _ = store.view_for_session("en", 1);
        store.add_session_word_shield_for_session(sid, "en", &format!("w{sid}"));
    }
    assert!(store.active_session_slot_count() <= MAX_TRACKED_SESSIONS);
    assert!(
        store.view_for_session("en", 1).is_undo_shielded("hotwin"),
        "read-only view_for_session must refresh LRU recency"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn rf3_deferred_passive_log_non_blocking_under_flock_and_external_delete_reset() {
    use std::fs::OpenOptions;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    let dir = temp_dir("rf3_deferred");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    let lock_path = dir.join(".smartkey.lock");

    let mut store =
        RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced).unwrap();
    store.set_flush_policy(FlushPolicy::Deferred);

    store.add_permanent_block("teh", "the");
    store
        .state_mut()
        .staged_undo_keep
        .insert("en:teh->the".to_string(), 1);
    store.flush_state().unwrap();
    store.flush_now().unwrap();
    assert!(store.view_for("en").is_undo_shielded("teh"));

    let locked_ready = Arc::new(Barrier::new(2));
    let locked_ready_t = Arc::clone(&locked_ready);
    let lp = lock_path.clone();
    let holder = thread::spawn(move || {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lp)
            .unwrap();
        file.lock().unwrap();
        locked_ready_t.wait();
        thread::sleep(Duration::from_millis(250));
    });

    locked_ready.wait();
    let t0 = Instant::now();
    store.log_autocorrect_applied_with_context(
        None,
        "recieve",
        "receive",
        MatchKind::UserCorrectionRule,
    );
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(80),
        "Deferred passive log blocked for {elapsed:?}"
    );

    holder.join().unwrap();
    store.flush_now().unwrap();

    let saved = fs::read_to_string(&state_path).unwrap();
    assert!(saved.contains("recieve->receive"));

    fs::remove_file(&state_path).unwrap();
    store.reload_if_modified();
    assert!(store.state().applied_counts.is_empty());
    assert!(store.state().staged_undo_keep.is_empty());
    assert!(!store.view_for("en").is_undo_shielded("teh"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rf2b_unified_slot_zero_isolation_and_lang_scoping() {
    let mut store = RuleStore::in_memory(Preset::Balanced);

    store.add_session_word_shield_for_session(0, "en", "customzero");
    store.add_session_pair_block_for_session(0, "en", "teh", "the");
    store.add_session_word_shield_for_session(42, "en", "otherword");

    assert!(store.view_for_session("en", 0).is_undo_shielded("customzero"));
    assert!(!store.view_for_session("en", 42).is_undo_shielded("customzero"));
    assert!(store.view_for_session("en", 42).is_undo_shielded("otherword"));
    assert!(!store.view_for_session("en", 0).is_undo_shielded("otherword"));

    assert!(store.view_for_session("en", 0).is_pair_blocked("teh", "the"));
    assert!(
        !store.view_for_session("vi", 0).is_pair_blocked("teh", "the"),
        "slot 0 pair block must be language-scoped"
    );
    assert!(
        !store.view_for_session("en", 42).is_pair_blocked("teh", "the"),
        "slot 0 pair block must not leak into session 42"
    );
}

#[cfg(all(unix, feature = "threaded-flush"))]
#[test]
fn deferred_apply_learn_ops_and_untouched_unknown_do_not_block_on_flock() {
    use smartkey_core::learner::{record_untouched_unknown, LearnEvent, LearnOp};
    use smartkey_core::store::UndoResolution;
    use smartkey_core::types::LangId;
    use std::fs::OpenOptions;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    let dir = temp_dir("deferred_learn_ops_lockfree");
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    let lock_path = dir.join(".smartkey.lock");

    let mut store = RuleStore::load_or_init(rules_path, state_path.clone(), Preset::Balanced)
        .expect("load store");
    store.set_flush_policy(FlushPolicy::Deferred);

    let locked_ready = Arc::new(Barrier::new(2));
    let locked_ready_t = Arc::clone(&locked_ready);
    let lp = lock_path.clone();
    let holder = thread::spawn(move || {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lp)
            .unwrap();
        file.lock().unwrap();
        locked_ready_t.wait();
        thread::sleep(Duration::from_millis(300));
    });

    locked_ready.wait();
    let t0 = Instant::now();
    store.apply_learn_ops(
        0,
        "en",
        None,
        vec![
            LearnOp::LogBackspaceUndo {
                typed: "teh".to_string(),
                rejected: "the".to_string(),
                resolution: UndoResolution::Triggered,
            },
            LearnOp::ResolvePendingUndoLog {
                typed: "teh".to_string(),
                rejected: "the".to_string(),
                resolution: UndoResolution::KeptVerbatim,
            },
            LearnOp::RecordPairCooldown {
                lang: "en".to_string(),
                typed: "teh".to_string(),
                rejected: "the".to_string(),
            },
        ],
        1_000,
    );
    let ev = record_untouched_unknown(&mut store, None, &LangId::en(), "zqxjv");
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(200),
        "Deferred apply_learn_ops / 1x record_untouched_unknown blocked for {elapsed:?}"
    );
    assert!(matches!(ev, LearnEvent::StagedUntouchedUnknown { count: 1, .. }));

    holder.join().unwrap();
    store.flush_now().unwrap();

    let saved = fs::read_to_string(&state_path).unwrap();
    assert!(saved.contains("en:zqxjv"), "expected en:zqxjv in {saved}");
    assert!(saved.contains("teh->the"), "expected teh->the in {saved}");

    let _ = fs::remove_dir_all(&dir);
}
