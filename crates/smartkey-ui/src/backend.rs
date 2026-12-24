use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use smartkey_core::event_log::current_epoch_ms;
use smartkey_core::{
    normalize_program_id, ConfidenceTier, DiagnosticEvent, EvalContext, EvalOutcome, EventLog,
    LangId, LoggedDiagnosticRecord, MatchKind, Preset, RuleStore, SmartKeyEngine,
};

use super::labels::{build_mode_summary, build_undo_summary, kind_label, language_name};
use super::ops::{
    collect_rules, collect_seen_apps, describe_event, describe_staged_rich, staged_already_active,
};
use super::platform::{
    collect_staged_entries_with_config, detect_fcitx5_module_so, detect_fcitx5_running,
    detect_ibus_running, format_age_ago, inspect_im_environment_with_running, load_rule_store_mut,
    load_rule_store_readonly,
};
use super::types::{
    ActivityRow, DictRow, DictSection, ReviewItem, ReviewSection, RuleEntry, RuleKind, SettingsRow,
    StoreOp, ACTIVITY_MAX_ROWS, ACTIVITY_WINDOW_MS, CORRECTION_SPECS, DIAGNOSTIC_SPECS,
    LEARNING_SPECS, MAX_ALMOST, MAX_SEEN_APPS, UNDO_SPECS, UNLISTED_SPEC, VIETNAMESE_SPECS,
};

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub parse_locked: bool,
    pub parse_error: Option<String>,
    pub env_warnings: Vec<String>,
    pub enabled: bool,
    pub vi_lotus: bool,
    pub lotus_installed: bool,
    pub fcitx5_running: bool,
    pub ibus_running: bool,
    pub last_refresh_ms: u64,
    pub mode_summary: String,
    pub undo_summary: String,
    pub last_app: Option<String>,
    pub brain_words: usize,
    pub brain_fixes: usize,
    pub brain_blocks: usize,
    pub day_fixes: usize,
    pub day_undone: usize,
    pub day_by_hand: usize,
    pub activity: Vec<ActivityRow>,
    pub review: Vec<ReviewItem>,
    pub review_hidden: usize,
    pub dict: Vec<DictRow>,
    pub dict_counts: [usize; 5],
    pub settings_rows: Vec<SettingsRow>,
    pub settings_values: BTreeMap<String, String>,
}

pub fn load_snapshot(config_dir: &Path, log_dir: &Path) -> Result<UiSnapshot, String> {
    let (store, _) = load_rule_store_readonly(config_dir, Preset::Balanced)
        .map_err(|err| format!("Could not read settings: {err}"))?;
    let parse_locked = store.is_parse_locked();
    let parse_error = store.parse_error().map(str::to_string);

    let c = store.compiled();
    let enabled = c.enabled;
    let vi_lotus = c.vi_lotus_enabled;
    let lotus_installed = detect_fcitx5_module_so("liblotus.so").is_some();
    let fcitx5_running = detect_fcitx5_running();
    let ibus_running = detect_ibus_running();
    let (_, mut env_warnings) = inspect_im_environment_with_running(fcitx5_running, ibus_running);

    let now = current_epoch_ms();
    let records = match EventLog::read_records_in_range(
        log_dir,
        Some(now.saturating_sub(ACTIVITY_WINDOW_MS)),
        None,
    ) {
        Ok(r) => r,
        Err(err) => {
            env_warnings.push(format!("Could not read activity log: {err}"));
            Vec::new()
        }
    };

    let (day_fixes, day_undone, day_by_hand, activity) = build_activity(&records, &store, now);
    let rules = collect_rules(&store);
    let (review, review_hidden) = build_review(&rules, &store, &records);
    let (dict, dict_counts) = build_dictionary(&rules, now);
    let (settings_rows, settings_values) = build_settings(&store, &records);

    let brain_words = dict_counts[DictSection::Words.index()];
    let brain_fixes = dict_counts[DictSection::Fixes.index()];
    let brain_blocks = dict_counts[DictSection::NeverFix.index()];
    let mode_summary = build_mode_summary(&settings_values);
    let undo_summary = build_undo_summary(&settings_values);
    let last_app = activity
        .iter()
        .find_map(|r| match (&r.app, &r.event) {
            (_, DiagnosticEvent::AppBypass { app, .. }) => Some(normalize_program_id(app)),
            (Some(a), _) => Some(normalize_program_id(a)),
            _ => None,
        })
        .filter(|s| !s.is_empty());

    Ok(UiSnapshot {
        parse_locked,
        parse_error,
        env_warnings,
        enabled,
        vi_lotus,
        lotus_installed,
        fcitx5_running,
        ibus_running,
        last_refresh_ms: now,
        mode_summary,
        undo_summary,
        last_app,
        brain_words,
        brain_fixes,
        brain_blocks,
        day_fixes,
        day_undone,
        day_by_hand,
        activity,
        review,
        review_hidden,
        dict,
        dict_counts,
        settings_rows,
        settings_values,
    })
}

pub fn build_activity(
    records: &[LoggedDiagnosticRecord],
    store: &RuleStore,
    now: u64,
) -> (usize, usize, usize, Vec<ActivityRow>) {
    let day_start = now.saturating_sub(86_400_000);
    let mut day_fixes = 0usize;
    let mut day_undone = 0usize;
    let mut day_by_hand = 0usize;
    for r in records.iter().filter(|r| r.ts_ms >= day_start) {
        match r.event {
            DiagnosticEvent::AutocorrectApplied { .. } => day_fixes += 1,
            DiagnosticEvent::BackspaceUndo { .. } => day_undone += 1,
            DiagnosticEvent::ManualBackspaceFix { .. } => day_by_hand += 1,
            _ => {}
        }
    }

    fn push(
        rows: &mut Vec<ActivityRow>,
        ts_ms: u64,
        app: Option<String>,
        lang: String,
        ev: &DiagnosticEvent,
    ) {
        if let (Some(last), DiagnosticEvent::AppBypass { app: a, .. }) = (rows.last_mut(), ev) {
            if let DiagnosticEvent::AppBypass { app: b, .. } = &last.event {
                if a == b {
                    last.repeat += 1;
                    return;
                }
            }
        }
        let (change, why, note, tone) = describe_event(ev);
        rows.push(ActivityRow {
            ts_ms,
            app,
            lang,
            change,
            why,
            note,
            tone,
            repeat: 1,
            event: ev.clone(),
        });
    }

    let mut rows = Vec::new();
    if records.is_empty() {
        for ev in store.state().recent_events.iter().rev() {
            push(&mut rows, 0, None, "en".to_string(), ev);
        }
    } else {
        for r in records.iter().rev() {
            push(&mut rows, r.ts_ms, r.app.clone(), r.lang.clone(), &r.event);
            if rows.len() >= ACTIVITY_MAX_ROWS {
                break;
            }
        }
    }
    (day_fixes, day_undone, day_by_hand, rows)
}

pub fn build_review(
    rules: &[RuleEntry],
    store: &RuleStore,
    records: &[LoggedDiagnosticRecord],
) -> (Vec<ReviewItem>, usize) {
    let mut items = Vec::new();
    let mut learned: Vec<&RuleEntry> = rules
        .iter()
        .filter(|r| matches!(r.tier, ConfidenceTier::Suspect | ConfidenceTier::Provisional))
        .collect();
    learned.sort_by_key(|r| {
        (
            r.tier != ConfidenceTier::Suspect,
            std::cmp::Reverse(r.strikes),
        )
    });
    for r in learned {
        let section = if r.kind == RuleKind::Block {
            ReviewSection::Blocked
        } else {
            ReviewSection::Learned
        };
        items.push(ReviewItem {
            id: format!(
                "rule:{:?}:{}:{}:{}:{}",
                r.kind,
                r.lang.as_str(),
                r.prev,
                r.a,
                r.b
            ),
            section,
            type_badge: r.type_badge(),
            kind_noun: r.kind_noun(),
            title: r.title(),
            item_label: r.item_label(),
            lang_label: language_name(r.lang.as_str()),
            problem: r.problem_diagnosis(),
            source: r.source_text().to_string(),
            detail: r.learned_detail(),
            warning: r.warning_tag(),
            added_ms: r.created_ms,
            last_hit_ms: r.last_hit_ms,
            hits: r.hits,
            strikes: r.strikes,
            seen_apps: collect_seen_apps(records, &r.tokens()),
            keep_effect: r.keep_effect(),
            remove_effect: r.remove_effect(),
            keep_op: r.keep_op(),
            remove_op: r.delete_op(),
        });
    }

    let active: BTreeSet<String> = rules
        .iter()
        .map(|r| match r.kind {
            RuleKind::Fix => format!("fix:{}:{}", r.lang.as_str(), r.a),
            RuleKind::Context => format!("ctx:{}|{}", r.prev, r.a),
            RuleKind::Word => format!("word:{}:{}", r.lang.as_str(), r.a),
            RuleKind::Passthrough => format!("pt:{}", r.a),
            _ => String::new(),
        })
        .collect();
    let staged = collect_staged_entries_with_config(
        store.state(),
        store.learning_config(),
        current_epoch_ms(),
    );
    let mut almost: Vec<(u32, ReviewItem)> = Vec::new();
    let mut already = 0usize;
    for s in &staged {
        if staged_already_active(s.queue, &s.key, &active) {
            already += 1;
            continue;
        }
        if s.count < 2 {
            continue;
        }
        let Some(meta) = describe_staged_rich(
            s.queue,
            &s.key,
            s.canonical.as_deref(),
            s.count,
            s.threshold,
        ) else {
            continue;
        };
        let token_refs: Vec<&str> = meta.tokens.iter().map(String::as_str).collect();
        let seen_apps = collect_seen_apps(records, &token_refs);
        almost.push((
            s.count,
            ReviewItem {
                id: format!("staged:{}:{}", s.queue, s.key),
                section: ReviewSection::Almost,
                type_badge: meta.type_badge,
                kind_noun: meta.kind_noun,
                title: meta.title,
                item_label: meta.item_label,
                lang_label: language_name(&meta.lang),
                problem: meta.problem,
                source: meta.source,
                detail: meta.detail,
                warning: None,
                added_ms: 0,
                last_hit_ms: None,
                hits: s.count,
                strikes: 0,
                seen_apps,
                keep_effect: meta.keep_effect,
                remove_effect: meta.remove_effect,
                keep_op: StoreOp::PromoteStaged {
                    queue: s.queue.to_string(),
                    key: s.key.clone(),
                    canonical: s.canonical.clone(),
                },
                remove_op: StoreOp::DismissStaged {
                    queue: s.queue.to_string(),
                    key: s.key.clone(),
                },
            },
        ));
    }
    almost.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
    almost.truncate(MAX_ALMOST);
    let shown = almost.len();
    items.extend(almost.into_iter().map(|(_, item)| item));
    let review_hidden = staged.len().saturating_sub(shown + already);
    items.sort_by_key(|i| match i.section {
        ReviewSection::Learned => 0,
        ReviewSection::Blocked => 1,
        ReviewSection::Almost => 2,
    });
    (items, review_hidden)
}

pub fn build_dictionary(rules: &[RuleEntry], now: u64) -> (Vec<DictRow>, [usize; 5]) {
    let mut rows = Vec::new();
    for r in rules {
        let last = r
            .last_hit_ms
            .map(|t| format!("{} ago", format_age_ago(now, t)))
            .unwrap_or_else(|| "never".to_string());
        let (section, cols, label) = match r.kind {
            RuleKind::Word => (
                DictSection::Words,
                vec![
                    r.b.clone(),
                    r.lang.as_str().to_string(),
                    r.added_by().to_string(),
                    r.hits.to_string(),
                    last,
                ],
                format!("word \"{}\"", r.b),
            ),
            RuleKind::Fix => (
                DictSection::Fixes,
                vec![
                    r.a.clone(),
                    r.b.clone(),
                    String::new(),
                    r.lang.as_str().to_string(),
                    r.added_by().to_string(),
                    r.hits.to_string(),
                ],
                format!("fix {} → {}", r.a, r.b),
            ),
            RuleKind::Context => (
                DictSection::Fixes,
                vec![
                    r.a.clone(),
                    r.b.clone(),
                    r.prev.clone(),
                    "en".to_string(),
                    r.added_by().to_string(),
                    r.hits.to_string(),
                ],
                format!("fix {} {} → {}", r.prev, r.a, r.b),
            ),
            RuleKind::Snippet => (
                DictSection::Snippets,
                vec![r.a.clone(), r.b.clone()],
                format!("snippet {}", r.a),
            ),
            RuleKind::Block => (
                DictSection::NeverFix,
                vec![r.a.clone(), r.b.clone(), r.added_by().to_string()],
                format!("block {} → {}", r.a, r.b),
            ),
            RuleKind::Passthrough => (
                DictSection::TelexKeep,
                vec![r.a.clone(), r.added_by().to_string()],
                format!("Telex exception \"{}\"", r.a),
            ),
        };
        let haystack = cols.join(" ").to_lowercase();
        rows.push(DictRow {
            section,
            cols,
            haystack,
            label,
            delete_op: r.delete_op(),
        });
    }
    rows.sort_by(|a, b| a.cols[0].to_lowercase().cmp(&b.cols[0].to_lowercase()));
    let mut counts = [0usize; 5];
    for r in &rows {
        counts[r.section.index()] += 1;
    }
    (rows, counts)
}

pub fn build_settings(
    store: &RuleStore,
    records: &[LoggedDiagnosticRecord],
) -> (Vec<SettingsRow>, BTreeMap<String, String>) {
    let values: BTreeMap<String, String> = store
        .list_settings()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();

    let ap = &store.compiled().app_profiles;
    let mut seen: Vec<(String, u64)> = Vec::new();
    for r in records.iter().rev() {
        let mut names: Vec<&str> = Vec::new();
        if let Some(a) = r.app.as_deref() {
            names.push(a);
        }
        if let DiagnosticEvent::AppBypass { app, .. } = &r.event {
            names.push(app.as_str());
        }
        for n in names {
            let norm = normalize_program_id(n);
            if !norm.is_empty() && !seen.iter().any(|(s, _)| *s == norm) {
                seen.push((norm, r.ts_ms));
            }
        }
    }
    seen.truncate(MAX_SEEN_APPS);
    for set in [&ap.bypass, &ap.browser, &ap.chat, &ap.prose] {
        for a in set {
            if !seen.iter().any(|(s, _)| s == a) {
                seen.push((a.clone(), 0));
            }
        }
    }

    let mut rows = vec![SettingsRow::Header("Correction")];
    rows.extend(CORRECTION_SPECS.iter().copied().map(SettingsRow::Setting));
    rows.push(SettingsRow::Header("Undo"));
    rows.extend(UNDO_SPECS.iter().copied().map(SettingsRow::Setting));
    rows.push(SettingsRow::Header("Learning"));
    rows.extend(LEARNING_SPECS.iter().copied().map(SettingsRow::Setting));
    rows.push(SettingsRow::Header("Vietnamese"));
    rows.extend(VIETNAMESE_SPECS.iter().copied().map(SettingsRow::Setting));
    rows.push(SettingsRow::Header("Apps you typed in recently"));
    for (app, _) in seen {
        let (profile, reason) = ap.classify_app(&app);
        rows.push(SettingsRow::App {
            chosen: ap.classify_explicit_override(&app),
            app,
            profile,
            reason,
        });
    }
    rows.push(SettingsRow::Setting(UNLISTED_SPEC));
    rows.push(SettingsRow::Header("Logs and diagnostics"));
    rows.extend(DIAGNOSTIC_SPECS.iter().copied().map(SettingsRow::Setting));
    (rows, values)
}

pub fn apply_store_ops(
    config_dir: &Path,
    parse_locked: bool,
    ops: &[StoreOp],
) -> Result<Vec<StoreOp>, (String, Vec<StoreOp>)> {
    if parse_locked {
        return Err((
            "rules.toml has a syntax error, so changes are blocked until it is fixed".to_string(),
            Vec::new(),
        ));
    }
    let mut store = match load_rule_store_mut(config_dir, Preset::Balanced) {
        Ok(s) => s,
        Err(err) => return Err((err, Vec::new())),
    };
    if store.is_parse_locked() {
        return Err((
            "rules.toml has a syntax error, so changes are blocked until it is fixed".to_string(),
            Vec::new(),
        ));
    }
    let mut inverses = Vec::new();
    let lock_res = store.try_with_file_lock(|store| {
        store.reload_if_modified();
        if store.is_parse_locked() {
            return Err(std::io::Error::other(
                "rules.toml has a syntax error, so changes are blocked until it is fixed",
            ));
        }
        for op in ops {
            match op.apply(store) {
                Ok(Some(inv)) => inverses.push(inv),
                Ok(None) => {}
                Err(e) => return Err(std::io::Error::other(e)),
            }
        }
        Ok(())
    });
    inverses.reverse();
    match lock_res {
        Ok(()) => Ok(inverses),
        Err(err) => Err((err.to_string(), inverses)),
    }
}

pub fn explain_token_lines(
    config_dir: &Path,
    lang: &LangId,
    prev: Option<&str>,
    token: &str,
) -> Vec<String> {
    let (mut store, _) = match load_rule_store_readonly(config_dir, Preset::Balanced) {
        Ok(pair) => pair,
        Err(err) => return vec![format!("Could not load settings: {err}")],
    };
    store.set_active_lang(lang.clone());
    let engine = SmartKeyEngine::new_auto(store);
    let ctx = EvalContext {
        prev_word: prev,
        ..EvalContext::default()
    };
    let exp = engine.explain_token(token, &ctx);
    let aggr = engine.store().scorer_config().aggressiveness;
    let (min_score, min_margin) = aggr.thresholds();
    let vi_lotus_enabled = engine.store().compiled().vi_lotus_enabled;

    let mut lines = Vec::new();
    match &exp.outcome {
        EvalOutcome::Autocorrect {
            replacement,
            kind: MatchKind::VietnameseTelexRescue,
            ..
        } => {
            lines.push(format!("SmartKey changes “{token}” → “{replacement}”."));
            lines.push("Reason: Telex fix (Vietnamese Telex rescue)".to_string());
        }
        EvalOutcome::Autocorrect {
            replacement,
            kind,
            score,
            margin,
        } => {
            lines.push(format!("SmartKey changes “{token}” → “{replacement}”."));
            lines.push(format!(
                "Reason: {} · score {score:.2} (needs {min_score:.2}) · lead {margin:.2} (needs {min_margin:.2})",
                kind_label(*kind)
            ));
        }
        EvalOutcome::Unchanged {
            reason: MatchKind::ValidWord,
            ..
        } if lang.as_str() == "vi" && vi_lotus_enabled => {
            lines.push(format!("SmartKey leaves “{token}” as typed."));
            lines.push("Reason: real word (valid Vietnamese/English syllable)".to_string());
        }
        EvalOutcome::Unchanged { reason, .. } => {
            lines.push(format!("SmartKey leaves “{token}” as typed."));
            lines.push(format!(
                "Reason: {} · a fix needs score {min_score:.2} and lead {min_margin:.2}",
                kind_label(*reason)
            ));
        }
    }
    if lang.as_str() == "vi" && !vi_lotus_enabled {
        lines.push("Note: Vietnamese (fcitx5-lotus) support is currently off in Settings.".to_string());
    }
    if !exp.top_candidates.is_empty() {
        lines.push(String::new());
        lines.push("Best guesses:".to_string());
        for c in exp.top_candidates.iter().take(5) {
            lines.push(format!(
                "  {:<18} score {:.2}  edits {:.1}  {}",
                c.replacement,
                c.score,
                c.edit_cost,
                kind_label(c.kind)
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "smartkey_ui_test_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_snapshot_fresh_empty_dir() {
        let dir = temp_dir("empty");
        let log_dir = dir.join("logs");
        let snap = load_snapshot(&dir, &log_dir).unwrap();
        assert!(!snap.parse_locked);
        assert!(snap.activity.is_empty());
        assert!(snap.review.is_empty());
        assert!(snap.dict.is_empty());
        assert_eq!(snap.brain_words, 0);
        assert!(!snap.settings_rows.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_store_ops_round_trip_and_preserves_comments() {
        let dir = temp_dir("roundtrip");
        let log_dir = dir.join("logs");
        let rules_path = dir.join("rules.toml");
        fs::write(
            &rules_path,
            "# keep my header comment\n[settings]\nenabled = true\n",
        )
        .unwrap();

        let inv = apply_store_ops(
            &dir,
            false,
            &[StoreOp::AddWord {
                lang: LangId::en(),
                word: "Hyprland".to_string(),
            }],
        )
        .unwrap();
        assert_eq!(inv.len(), 1);
        let text = fs::read_to_string(&rules_path).unwrap();
        assert!(text.contains("# keep my header comment"));
        assert!(text.contains("Hyprland"));

        let snap = load_snapshot(&dir, &log_dir).unwrap();
        assert_eq!(snap.brain_words, 1);

        let redo = apply_store_ops(&dir, false, &inv).unwrap();
        assert_eq!(redo.len(), 1);
        let snap2 = load_snapshot(&dir, &log_dir).unwrap();
        assert_eq!(snap2.brain_words, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_store_ops_refuses_when_parse_locked() {
        let dir = temp_dir("locked");
        let log_dir = dir.join("logs");
        let rules_path = dir.join("rules.toml");
        fs::write(&rules_path, "[settings\nenabled = true\n").unwrap();

        let snap = load_snapshot(&dir, &log_dir).unwrap();
        assert!(snap.parse_locked);

        let err = apply_store_ops(
            &dir,
            false,
            &[StoreOp::AddWord {
                lang: LangId::en(),
                word: "testword".to_string(),
            }],
        )
        .unwrap_err();
        assert!(err.0.contains("syntax error"));
        let raw = fs::read_to_string(&rules_path).unwrap();
        assert!(!raw.contains("testword"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_store_ops_keep_and_delete_rule_atomic_under_file_lock() {
        let dir = temp_dir("lock-atomic");
        let rules_path = dir.join("rules.toml");
        fs::write(&rules_path, "[settings]\nenabled = true\n").unwrap();

        let keep = StoreOp::KeepRule {
            stat_key: Some("fix:en:teh".to_string()),
            inner: Box::new(StoreOp::SetFix {
                lang: LangId::en(),
                typed: "teh".to_string(),
                fixed: "the".to_string(),
            }),
        };
        let inv = apply_store_ops(&dir, false, &[keep]).unwrap();
        assert_eq!(inv.len(), 1);
        let redo = apply_store_ops(&dir, false, &inv).unwrap();
        assert_eq!(redo.len(), 1);

        let del = StoreOp::DeleteRule {
            stat_key: Some("fix:en:teh".to_string()),
            inner: Box::new(StoreOp::RemoveFix {
                lang: LangId::en(),
                typed: "teh".to_string(),
                fixed: "the".to_string(),
            }),
        };
        let _ = apply_store_ops(&dir, false, &[del]).unwrap();

        #[cfg(unix)]
        {
            let lock_path = dir.join(".smartkey.lock");
            let decoy = dir.join("decoy");
            fs::write(&decoy, "").unwrap();
            let _ = fs::remove_file(&lock_path);
            std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
            let err = apply_store_ops(
                &dir,
                false,
                &[StoreOp::AddWord {
                    lang: LangId::en(),
                    word: "shouldfail".to_string(),
                }],
            )
            .unwrap_err();
            assert!(!err.0.is_empty());
            let raw = fs::read_to_string(&rules_path).unwrap();
            assert!(!raw.contains("shouldfail"));
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
