use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::event_log::current_epoch_ms;
use crate::types::{AppProfile, MatchKind};

use super::rule_view::CompiledRules;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BlockPair {
    pub typed: String,
    pub rejected: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedEditEntry {
    pub lang: String,
    pub prev_word: Option<String>,
    pub orig: String,
    pub fixed: String,
    pub reason: String,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoResolution {
    /// `1x BackSpace` just snapped the word back; user has not finished re-committing yet.
    Triggered,
    /// User kept their raw word verbatim (`1x` session shield, `2x` permanent).
    KeptVerbatim,
    /// User edited the restored word into a third word (`1x` permanent block + `2x` edit stage).
    EditedToThird { final_word: String },
    /// User retyped the exact suggestion they just undid (`Self-Confirm Cancel`).
    SelfConfirmCancelled,
    /// User held `BackSpace` past index 0 to erase the clause (`Clause-Erase Cancel`).
    ClauseErased,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DiagnosticEvent {
    AutocorrectApplied {
        typed: String,
        applied: String,
        kind: MatchKind,
        total_count: u32,
    },
    BackspaceUndo {
        typed: String,
        rejected: String,
        resolution: UndoResolution,
        undo_count: u32,
    },
    ManualBackspaceFix {
        orig: String,
        fixed: String,
        outcome: String,
        attempt_count: u32,
    },
    UnfixedUnknown {
        word: String,
        best_candidate: Option<String>,
        best_score: f32,
        threshold: f32,
        total_count: u32,
    },
    RealWordDeclined {
        word: String,
        prev: String,
        candidate: String,
        candidate_score: f32,
        typed_score: f32,
    },
    AppBypass {
        app: String,
        profile: AppProfile,
        reason: String,
    },
    RuleLearned {
        rule: String,
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous: Option<String>,
    },
    WordUnchanged {
        word: String,
        reason: MatchKind,
    },
    PackNotice {
        notice: String,
        detail: String,
    },
}

/// Origin of an active rule or personal word in `rules.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    /// Explicitly added by the user via CLI (`smartkey rules add`) or by hand in `rules.toml`.
    #[default]
    Manual,
    /// Machine-graduated after 2x manual edits/repairs (`[corrections]`, `[context_corrections]`,
    /// `personal_promoted_2x`, `case_fix_2x`, `case_upgrade_2x`, or `telex_passthrough`).
    ManualFix2x,
    /// Machine-learned from user BackSpace rejection (`blocklist`, `undo_keep_2x`).
    UndoReject,
    /// Machine-graduated after 3x untouched unknown uses (`personal_dict`).
    Untouched3x,
}

impl RuleOrigin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::ManualFix2x => "fix_2x",
            Self::UndoReject => "undo_reject",
            Self::Untouched3x => "untouched_3x",
        }
    }

    pub fn is_machine_learned(&self) -> bool {
        !matches!(self, Self::Manual)
    }
}

/// Trust tier derived from `RuleOrigin`, live hit counts, and undo/demote strikes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceTier {
    /// Untouched `3x` entry with zero post-graduation hits, or any learned rule with undo/demote strikes.
    Suspect,
    /// Machine-learned via `2x` fix or undo-keep with fewer than `3` post-graduation hits and `0` strikes.
    Provisional,
    /// Machine-learned with `>= 3` post-graduation hits and `0` strikes.
    Confirmed,
    /// Explicitly added/pinned by the user (or untracked hand-edited entry).
    Manual,
}

impl ConfidenceTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Suspect => "suspect",
            Self::Provisional => "provisional",
            Self::Confirmed => "confirmed",
            Self::Manual => "manual",
        }
    }
}

/// Lifecycle metadata tracked per active rule in `learner_state.json` (never rewriting `rules.toml` on hits).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuleStat {
    pub origin: RuleOrigin,
    pub created_epoch_ms: u64,
    pub last_hit_epoch_ms: Option<u64>,
    pub hits: u32,
}

/// Rule categories selectable for `RuleStore::prune_rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneKinds {
    pub fix: bool,
    pub context: bool,
    pub word: bool,
    pub block: bool,
    pub passthrough: bool,
}

impl Default for PruneKinds {
    fn default() -> Self {
        Self {
            fix: true,
            context: true,
            word: false,
            block: false,
            passthrough: false,
        }
    }
}

impl PruneKinds {
    pub fn all() -> Self {
        Self {
            fix: true,
            context: true,
            word: true,
            block: true,
            passthrough: true,
        }
    }

    pub fn none() -> Self {
        Self {
            fix: false,
            context: false,
            word: false,
            block: false,
            passthrough: false,
        }
    }
}

/// Options controlling `RuleStore::prune_rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneOptions {
    pub older_than_ms: u64,
    pub max_hits: u32,
    pub kinds: PruneKinds,
    pub include_manual: bool,
    pub dry_run: bool,
}

/// Single rule matched for pruning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneCandidate {
    pub kind: String,
    pub key: String,
    pub display: String,
    pub tier: ConfidenceTier,
    pub origin: RuleOrigin,
    pub created_epoch_ms: u64,
    pub last_hit_epoch_ms: Option<u64>,
    pub hits: u32,
}

/// Result summary returned by `RuleStore::prune_rules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    pub matched: Vec<PruneCandidate>,
    pub removed_count: usize,
    pub skipped_untracked: usize,
    pub dry_run: bool,
}

/// Per-habit counters for space-timing slips and user undo damping (`learner_state.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SpaceHabitStats {
    pub missed_space: u32,
    pub late_space: u32,
    pub early_space: u32,
    pub extra_space: u32,
    pub space_fix_undos: u32,
}

/// High-churn staging counters and diagnostic log stored in `learner_state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LearnerState {
    pub staged_corrections: BTreeMap<String, u32>,
    pub staged_context: BTreeMap<String, u32>,
    pub staged_undo_keep: BTreeMap<String, u32>,
    /// Staged rejections of curated unconditional-contraction pairs (`dont -> don't`).
    /// The permanent blocklist write only lands on the `2x` rejection (across sessions);
    /// a single accidental BackSpace must never silence a curated rule.
    pub staged_contraction_rejects: BTreeMap<String, u32>,
    /// `applied_counts` snapshot taken at the last staged contraction rejection, so the next
    /// rejection can tell how many corrections were accepted in between (evidence decay).
    pub staged_contraction_reject_applied_at: BTreeMap<String, u32>,
    pub untouched_unknowns: BTreeMap<String, u32>,
    /// Unprefixed per-token counts for diagnostic `log_unfixed_unknown` (kept separate from `untouched_unknowns`).
    pub unfixed_unknown_counts: BTreeMap<String, u32>,
    /// Sparse top-256 decayed manual-edit span counts (`"{orig_span}->{fixed_span}"`, `gamma = 0.995`).
    pub motor_matrix: BTreeMap<String, f32>,
    /// Decayed total manual-edit observations `N` for multinomial motor-bias smoothing.
    pub motor_total_n: f32,
    /// Preserves canonical casing (`"Hyprland"`, `"PyTorch"`, `"Domixi"`) while staging before `personal_dict` graduation.
    pub staged_personal_canonical: BTreeMap<String, String>,
    pub staged_telex_passthrough: BTreeMap<String, u32>,
    /// Explicit Telex repair counts (`record_telex_passthrough_repair`), kept separate from passive TUI candidates.
    pub staged_telex_repairs: BTreeMap<String, u32>,
    /// Last-updated epoch ms per namespaced staged key (`"corr:..."`, `"ctx:..."`, `"undo:..."`, `"crej:..."`, `"unk:..."`, `"pt:..."`, `"ptrep:..."`).
    pub staged_timestamps_ms: BTreeMap<String, u64>,
    pub trouble_words: BTreeMap<String, u32>,
    pub space_habits: SpaceHabitStats,
    /// Per-rule lifecycle metadata keyed by canonical rule stat key (`"fix:..."`, `"ctx:..."`, `"word:..."`, `"block:..."`, `"pt:..."`).
    pub rule_stats: BTreeMap<String, RuleStat>,
    pub skipped_edits: Vec<SkippedEditEntry>,
    /// Cumulative `1x, 2x, 3x+` counts per `typed->applied` autocorrect pair.
    pub applied_counts: BTreeMap<String, u32>,
    /// Cumulative `1x, 2x, 3x+` counts per `typed->rejected` backspace undo.
    pub undo_counts: BTreeMap<String, u32>,
    /// Cumulative `1x, 2x, 3x+` counts per `orig->fixed` manual backspace edit.
    pub manual_fix_counts: BTreeMap<String, u32>,
    /// Bounded ring buffer (`<= 256`) of recent autocorrects, backspace undos, and manual fixes.
    pub recent_events: Vec<DiagnosticEvent>,
}

const MAX_RECENT_EVENTS: usize = 256;

impl LearnerState {
    /// Removes non-finite or negative `motor_matrix` entries and clamps `motor_total_n` to finite non-negative values.
    pub fn sanitize(&mut self) -> bool {
        let mut changed = false;
        if !self.motor_total_n.is_finite() || self.motor_total_n < 0.0 {
            self.motor_total_n = 0.0;
            changed = true;
        }
        let before = self.motor_matrix.len();
        self.motor_matrix
            .retain(|_, v| v.is_finite() && *v > 0.0);
        if self.motor_matrix.len() != before {
            changed = true;
        }
        changed
    }

    pub fn migrate_legacy_unfixed_unknowns(&mut self) -> bool {
        let legacy_keys: Vec<String> = self
            .untouched_unknowns
            .keys()
            .filter(|k| !k.contains(':'))
            .cloned()
            .collect();
        if legacy_keys.is_empty() {
            return false;
        }
        for k in legacy_keys {
            if let Some(cnt) = self.untouched_unknowns.remove(&k) {
                let entry = self.unfixed_unknown_counts.entry(k).or_insert(0);
                *entry = entry.saturating_add(cnt);
            }
        }
        true
    }

    pub fn push_event(&mut self, ev: DiagnosticEvent) {
        if self.recent_events.len() >= MAX_RECENT_EVENTS {
            self.recent_events.remove(0);
        }
        self.recent_events.push(ev);
    }

    pub fn record_skipped(
        &mut self,
        lang: &str,
        prev_word: Option<&str>,
        orig: &str,
        fixed: &str,
        reason: &str,
    ) {
        if let Some(existing) = self.skipped_edits.iter_mut().find(|e| {
            e.lang == lang
                && e.prev_word.as_deref() == prev_word
                && e.orig == orig
                && e.fixed == fixed
        }) {
            existing.count = existing.count.saturating_add(1);
            return;
        }
        if self.skipped_edits.len() >= 128 {
            self.skipped_edits.remove(0);
        }
        self.skipped_edits.push(SkippedEditEntry {
            lang: lang.to_string(),
            prev_word: prev_word.map(str::to_string),
            orig: orig.to_string(),
            fixed: fixed.to_string(),
            reason: reason.to_string(),
            count: 1,
        });
    }

    /// Returns true if `ns_key` has a recorded timestamp older than `ttl_days`.
    /// Entries without a recorded timestamp do not expire so legacy/manual fixtures stay intact.
    pub fn is_staged_expired(&self, ns_key: &str, now_ms: u64, ttl_days: u32) -> bool {
        if ttl_days == 0 {
            return false;
        }
        let ttl_ms = u64::from(ttl_days).saturating_mul(86_400_000);
        self.staged_timestamps_ms
            .get(ns_key)
            .is_some_and(|&ts| now_ms > ts && (now_ms - ts) > ttl_ms)
    }

    /// Increments a staged counter with TTL expiry; returns `(new_count, was_expired_reset)`.
    pub fn bump_staged_with_ttl(
        map: &mut BTreeMap<String, u32>,
        timestamps: &mut BTreeMap<String, u64>,
        key: &str,
        ns_prefix: &str,
        delta: u32,
        now_ms: u64,
        ttl_days: u32,
    ) -> (u32, bool) {
        let ns_key = format!("{ns_prefix}:{key}");
        let mut expired = false;
        if ttl_days > 0 {
            let ttl_ms = u64::from(ttl_days).saturating_mul(86_400_000);
            if timestamps
                .get(&ns_key)
                .is_some_and(|&ts| now_ms > ts && (now_ms - ts) > ttl_ms)
            {
                map.remove(key);
                expired = true;
            }
        }
        timestamps.insert(ns_key, now_ms);
        let entry = map.entry(key.to_string()).or_insert(0);
        *entry = entry.saturating_add(delta);
        (*entry, expired)
    }

    /// Sweeps expired staged entries older than `ttl_days`. Returns true if any map changed.
    pub fn prune_expired_staged(&mut self, now_ms: u64, ttl_days: u32) -> bool {
        if ttl_days == 0 {
            return false;
        }
        let ttl_ms = u64::from(ttl_days).saturating_mul(86_400_000);
        let is_expired = |timestamps: &BTreeMap<String, u64>, ns_key: &str| {
            timestamps
                .get(ns_key)
                .is_some_and(|&ts| now_ms > ts && (now_ms - ts) > ttl_ms)
        };
        let mut changed = false;
        let timestamps = &self.staged_timestamps_ms;
        let mut expired_ns_keys = Vec::new();

        let mut prune_map = |map: &mut BTreeMap<String, u32>, prefix: &str, only_colon: bool| {
            let dead: Vec<String> = map
                .keys()
                .filter(|k| (!only_colon || k.contains(':')) && is_expired(timestamps, &format!("{prefix}:{k}")))
                .cloned()
                .collect();
            for k in dead {
                map.remove(&k);
                expired_ns_keys.push(format!("{prefix}:{k}"));
                changed = true;
            }
        };

        prune_map(&mut self.staged_corrections, "corr", false);
        prune_map(&mut self.staged_context, "ctx", false);
        prune_map(&mut self.staged_undo_keep, "undo", false);
        prune_map(&mut self.staged_telex_passthrough, "pt", false);
        prune_map(&mut self.staged_telex_repairs, "ptrep", false);

        let dead_crej: Vec<String> = self
            .staged_contraction_rejects
            .keys()
            .filter(|k| is_expired(timestamps, &format!("crej:{k}")))
            .cloned()
            .collect();
        for k in dead_crej {
            self.staged_contraction_rejects.remove(&k);
            self.staged_contraction_reject_applied_at.remove(&k);
            expired_ns_keys.push(format!("crej:{k}"));
            changed = true;
        }

        let dead_unk: Vec<String> = self
            .untouched_unknowns
            .keys()
            .filter(|k| k.contains(':') && is_expired(timestamps, &format!("unk:{k}")))
            .cloned()
            .collect();
        for k in dead_unk {
            self.untouched_unknowns.remove(&k);
            self.staged_personal_canonical.remove(&k);
            expired_ns_keys.push(format!("unk:{k}"));
            changed = true;
        }

        for ns_key in expired_ns_keys {
            self.staged_timestamps_ms.remove(&ns_key);
        }
        changed
    }
}

pub(super) static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// High-resolution file identity stamp used to detect external writes across processes,
/// coarse-mtime filesystems, and mtime-preserving sync tools (e.g. Syncthing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    mtime: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileStamp {
    pub(super) fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                mtime: meta.modified().ok(),
                len: meta.len(),
                ino: meta.ino(),
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                mtime: meta.modified().ok(),
                len: meta.len(),
            })
        }
    }
}

/// Writes `bytes` to `path` atomically via a unique per-process/per-call dotfile temp path,
/// flushing file data (`sync_all`) before `rename` and syncing the parent directory afterwards.
pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(parent_dir)?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(parent_dir)?;

    let base = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("smartkey");
    let pid = std::process::id();

    let mut last_err = None;
    let mut opened = None;
    for _ in 0..16 {
        let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent_dir.join(format!(".{base}.tmp.{pid}.{nonce}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(f) => {
                opened = Some((candidate, f));
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }

    let Some((tmp_path, mut file)) = opened else {
        return Err(last_err.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::AlreadyExists, "failed to allocate temp file")
        }));
    };

    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(file);

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Ok(dir_file) = fs::File::open(parent_dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

/// Preserves a corrupt `rules.toml` or `learner_state.json` snapshot as `<file>.corrupt-<epoch_ms>`
/// (deduplicated by exact byte contents so repeated loads while an editor has a syntax error never
/// spam backup files). When `remove_original` is true, moves the corrupt file out of the way.
pub(super) fn quarantine_corrupt_file(
    path: &Path,
    raw_bytes: &[u8],
    remove_original: bool,
) -> Option<PathBuf> {
    let parent_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base = path.file_name()?.to_str()?;
    let prefix = format!("{base}.corrupt-");

    if let Ok(entries) = fs::read_dir(parent_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with(&prefix) {
                    if let Ok(existing) = fs::read(entry.path()) {
                        if existing == raw_bytes {
                            if remove_original {
                                let _ = fs::remove_file(path);
                            }
                            return Some(entry.path());
                        }
                    }
                }
            }
        }
    }

    let ts = current_epoch_ms();
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let mut quarantine_path = parent_dir.join(format!("{base}.corrupt-{ts}"));
    if quarantine_path.exists() {
        quarantine_path = parent_dir.join(format!("{base}.corrupt-{ts}-{nonce}"));
    }

    if remove_original {
        if fs::rename(path, &quarantine_path).is_ok() {
            return Some(quarantine_path);
        }
        if atomic_write_bytes(&quarantine_path, raw_bytes).is_ok() {
            let _ = fs::remove_file(path);
            return Some(quarantine_path);
        }
        None
    } else if atomic_write_bytes(&quarantine_path, raw_bytes).is_ok() {
        Some(quarantine_path)
    } else {
        None
    }
}

/// Best-effort line scanner for broken `rules.toml` files so an explicit `enabled = false` or
/// `vi_lotus = false` is never silently overridden back to `true` when the user makes a TOML typo.
pub(super) fn salvage_safety_flags_from_broken_toml(raw: &str, compiled: &mut CompiledRules) {
    let mut section = String::new();
    for raw_line in raw.lines() {
        let mut in_quotes = false;
        let mut comment_idx = None;
        for (idx, ch) in raw_line.char_indices() {
            if ch == '"' {
                in_quotes = !in_quotes;
            } else if ch == '#' && !in_quotes {
                comment_idx = Some(idx);
                break;
            }
        }
        let line = match comment_idx {
            Some(i) => raw_line[..i].trim(),
            None => raw_line.trim(),
        };
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && !line.starts_with("[[") {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().trim_matches('"').trim_matches('\'');
        let val = v.trim();
        if (section == "settings" || section.is_empty()) && key == "enabled" {
            if val == "false" {
                compiled.enabled = false;
            } else if val == "true" {
                compiled.enabled = true;
            }
        } else if section == "plugins" && (key == "vi_lotus" || key == "vi-lotus") {
            if val == "false" {
                compiled.vi_lotus_enabled = false;
            } else if val == "true" {
                compiled.vi_lotus_enabled = true;
            }
        }
    }
}

fn merge_u32_map_three_way(
    base: &BTreeMap<String, u32>,
    local: &BTreeMap<String, u32>,
    disk: &BTreeMap<String, u32>,
) -> BTreeMap<String, u32> {
    let mut out = disk.clone();
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(base.keys());
    keys.extend(local.keys());
    for k in keys {
        let b = base.get(k).copied();
        let l = local.get(k).copied();
        if b == l {
            continue;
        }
        match (b, l, disk.get(k).copied()) {
            (Some(_), None, Some(_)) => {
                if disk.get(k).copied() == b {
                    out.remove(k);
                }
            }
            (None, Some(lv), None) => {
                out.insert(k.clone(), lv);
            }
            (bv, Some(lv), dv) => {
                let delta = i64::from(lv) - i64::from(bv.unwrap_or(0));
                let merged = (i64::from(dv.unwrap_or(0)) + delta).clamp(0, i64::from(u32::MAX)) as u32;
                if merged == 0 {
                    out.remove(k);
                } else {
                    out.insert(k.clone(), merged);
                }
            }
            _ => {}
        }
    }
    out
}

fn merge_f32_map_three_way(
    base: &BTreeMap<String, f32>,
    local: &BTreeMap<String, f32>,
    disk: &BTreeMap<String, f32>,
) -> BTreeMap<String, f32> {
    let mut out = disk.clone();
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(base.keys());
    keys.extend(local.keys());
    for k in keys {
        let b = base.get(k).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
        let l = local.get(k).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
        if !local.contains_key(k) && base.contains_key(k) {
            if let (Some(&bv), Some(&dv)) = (base.get(k), disk.get(k)) {
                if bv.is_finite() && dv.is_finite() && (dv - bv).abs() <= 1e-6 {
                    out.remove(k);
                }
            }
            continue;
        }
        if (l - b).abs() < f32::EPSILON {
            continue;
        }
        let d = disk.get(k).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
        let merged = d + (l - b);
        if merged.is_finite() && merged > 0.0 {
            out.insert(k.clone(), merged);
        } else {
            out.remove(k);
        }
    }
    out.retain(|_, v| v.is_finite() && *v > 0.0);
    out
}

fn merge_string_map_three_way(
    base: &BTreeMap<String, String>,
    local: &BTreeMap<String, String>,
    disk: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = disk.clone();
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(base.keys());
    keys.extend(local.keys());
    for k in keys {
        let b = base.get(k);
        let l = local.get(k);
        if b == l {
            continue;
        }
        match l {
            Some(lv) => {
                out.insert(k.clone(), lv.clone());
            }
            None => {
                if disk.get(k) == b {
                    out.remove(k);
                }
            }
        }
    }
    out
}

fn merge_u64_max_three_way(
    base: &BTreeMap<String, u64>,
    local: &BTreeMap<String, u64>,
    disk: &BTreeMap<String, u64>,
) -> BTreeMap<String, u64> {
    let mut out = disk.clone();
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(base.keys());
    keys.extend(local.keys());
    for k in keys {
        let b = base.get(k).copied();
        let l = local.get(k).copied();
        if b == l {
            continue;
        }
        match l {
            Some(lv) => {
                let merged = out.get(k).copied().unwrap_or(0).max(lv);
                out.insert(k.clone(), merged);
            }
            None => {
                if disk.get(k).copied() == b {
                    out.remove(k);
                }
            }
        }
    }
    out
}

fn merge_ring_buffer_three_way_by<T: Clone>(
    base: &[T],
    local: &[T],
    disk: &[T],
    cap: usize,
    eq: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    let slice_eq = |a: &[T], b: &[T]| a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| eq(x, y));
    let largest_overlap = |old: &[T], cur: &[T]| -> usize {
        let max_k = old.len().min(cur.len());
        (1..=max_k)
            .rev()
            .find(|&k| slice_eq(&old[old.len() - k..], &cur[..k]))
            .unwrap_or(0)
    };

    let k_local = largest_overlap(base, local);
    let local_added = &local[k_local..];

    let k_disk = largest_overlap(base, disk);
    let disk_added = &disk[k_disk..];

    let mut out = disk.to_vec();
    let shared_prefix = disk_added
        .iter()
        .zip(local_added.iter())
        .take_while(|(a, b)| eq(a, b))
        .count();
    let unmerged_local = &local_added[shared_prefix..];
    if !unmerged_local.is_empty() {
        out.extend(unmerged_local.iter().cloned());
    }
    if out.len() > cap {
        let excess = out.len() - cap;
        out.drain(..excess);
    }
    out
}

pub fn merge_ring_buffer_three_way<T: PartialEq + Clone>(
    base: &[T],
    local: &[T],
    disk: &[T],
    cap: usize,
) -> Vec<T> {
    merge_ring_buffer_three_way_by(base, local, disk, cap, PartialEq::eq)
}

fn skipped_entry_eq(a: &SkippedEditEntry, b: &SkippedEditEntry) -> bool {
    a.lang == b.lang
        && a.prev_word == b.prev_word
        && a.orig == b.orig
        && a.fixed == b.fixed
        && a.reason == b.reason
        && a.count == b.count
}

/// Race-free 3-way merge of `LearnerState` (`base` -> `local` applied onto concurrent `disk`).
/// Preserves external writes to disjoint keys and sanitizes any non-finite/negative motor entries.
pub fn merge_learner_state_three_way(
    base: &LearnerState,
    local: &LearnerState,
    disk: &LearnerState,
) -> LearnerState {
    let mut out = disk.clone();
    out.staged_corrections = merge_u32_map_three_way(
        &base.staged_corrections,
        &local.staged_corrections,
        &disk.staged_corrections,
    );
    out.staged_context = merge_u32_map_three_way(
        &base.staged_context,
        &local.staged_context,
        &disk.staged_context,
    );
    out.staged_undo_keep = merge_u32_map_three_way(
        &base.staged_undo_keep,
        &local.staged_undo_keep,
        &disk.staged_undo_keep,
    );
    out.staged_contraction_rejects = merge_u32_map_three_way(
        &base.staged_contraction_rejects,
        &local.staged_contraction_rejects,
        &disk.staged_contraction_rejects,
    );
    out.staged_contraction_reject_applied_at = merge_u32_map_three_way(
        &base.staged_contraction_reject_applied_at,
        &local.staged_contraction_reject_applied_at,
        &disk.staged_contraction_reject_applied_at,
    );
    out.untouched_unknowns = merge_u32_map_three_way(
        &base.untouched_unknowns,
        &local.untouched_unknowns,
        &disk.untouched_unknowns,
    );
    out.unfixed_unknown_counts = merge_u32_map_three_way(
        &base.unfixed_unknown_counts,
        &local.unfixed_unknown_counts,
        &disk.unfixed_unknown_counts,
    );
    out.motor_matrix =
        merge_f32_map_three_way(&base.motor_matrix, &local.motor_matrix, &disk.motor_matrix);
    let base_n = if base.motor_total_n.is_finite() && base.motor_total_n >= 0.0 {
        base.motor_total_n
    } else {
        0.0
    };
    let local_n = if local.motor_total_n.is_finite() && local.motor_total_n >= 0.0 {
        local.motor_total_n
    } else {
        0.0
    };
    let disk_n = if disk.motor_total_n.is_finite() && disk.motor_total_n >= 0.0 {
        disk.motor_total_n
    } else {
        0.0
    };
    let merged_n = disk_n + (local_n - base_n);
    out.motor_total_n = if merged_n.is_finite() && merged_n > 0.0 {
        merged_n
    } else {
        0.0
    };
    out.staged_personal_canonical = merge_string_map_three_way(
        &base.staged_personal_canonical,
        &local.staged_personal_canonical,
        &disk.staged_personal_canonical,
    );
    out.staged_telex_passthrough = merge_u32_map_three_way(
        &base.staged_telex_passthrough,
        &local.staged_telex_passthrough,
        &disk.staged_telex_passthrough,
    );
    out.staged_telex_repairs = merge_u32_map_three_way(
        &base.staged_telex_repairs,
        &local.staged_telex_repairs,
        &disk.staged_telex_repairs,
    );
    out.staged_timestamps_ms = merge_u64_max_three_way(
        &base.staged_timestamps_ms,
        &local.staged_timestamps_ms,
        &disk.staged_timestamps_ms,
    );
    out.trouble_words = merge_u32_map_three_way(
        &base.trouble_words,
        &local.trouble_words,
        &disk.trouble_words,
    );
    out.applied_counts = merge_u32_map_three_way(
        &base.applied_counts,
        &local.applied_counts,
        &disk.applied_counts,
    );
    out.undo_counts = merge_u32_map_three_way(
        &base.undo_counts,
        &local.undo_counts,
        &disk.undo_counts,
    );
    out.manual_fix_counts = merge_u32_map_three_way(
        &base.manual_fix_counts,
        &local.manual_fix_counts,
        &disk.manual_fix_counts,
    );

    let merge_u32_delta = |b: u32, l: u32, d: u32| -> u32 {
        let delta = i64::from(l) - i64::from(b);
        (i64::from(d) + delta).clamp(0, i64::from(u32::MAX)) as u32
    };
    out.space_habits = SpaceHabitStats {
        missed_space: merge_u32_delta(
            base.space_habits.missed_space,
            local.space_habits.missed_space,
            disk.space_habits.missed_space,
        ),
        late_space: merge_u32_delta(
            base.space_habits.late_space,
            local.space_habits.late_space,
            disk.space_habits.late_space,
        ),
        early_space: merge_u32_delta(
            base.space_habits.early_space,
            local.space_habits.early_space,
            disk.space_habits.early_space,
        ),
        extra_space: merge_u32_delta(
            base.space_habits.extra_space,
            local.space_habits.extra_space,
            disk.space_habits.extra_space,
        ),
        space_fix_undos: merge_u32_delta(
            base.space_habits.space_fix_undos,
            local.space_habits.space_fix_undos,
            disk.space_habits.space_fix_undos,
        ),
    };

    let mut stat_keys: BTreeSet<&String> = BTreeSet::new();
    stat_keys.extend(base.rule_stats.keys());
    stat_keys.extend(local.rule_stats.keys());
    for k in stat_keys {
        let bs = base.rule_stats.get(k);
        let ls = local.rule_stats.get(k);
        if bs == ls {
            continue;
        }
        match (bs, ls, disk.rule_stats.get(k)) {
            (Some(b), None, Some(d)) if d == b => {
                out.rule_stats.remove(k);
            }
            (None, Some(l), None) => {
                out.rule_stats.insert(k.clone(), l.clone());
            }
            (Some(b), Some(l), Some(d)) => {
                let mut merged = d.clone();
                merged.hits = merge_u32_delta(b.hits, l.hits, d.hits);
                merged.last_hit_epoch_ms = d.last_hit_epoch_ms.max(l.last_hit_epoch_ms);
                merged.created_epoch_ms = if d.created_epoch_ms == 0 {
                    l.created_epoch_ms
                } else {
                    d.created_epoch_ms
                };
                if l.origin != b.origin {
                    merged.origin = l.origin;
                }
                out.rule_stats.insert(k.clone(), merged);
            }
            (_, Some(l), _) => {
                out.rule_stats.insert(k.clone(), l.clone());
            }
            _ => {}
        }
    }

    out.recent_events = merge_ring_buffer_three_way(
        &base.recent_events,
        &local.recent_events,
        &disk.recent_events,
        MAX_RECENT_EVENTS,
    );
    out.skipped_edits = merge_ring_buffer_three_way_by(
        &base.skipped_edits,
        &local.skipped_edits,
        &disk.skipped_edits,
        MAX_RECENT_EVENTS,
        skipped_entry_eq,
    );

    out.sanitize();
    out
}

