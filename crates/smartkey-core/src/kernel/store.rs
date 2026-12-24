use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value};

use crate::event_log::{current_epoch_ms, date_string, DiagnosticsConfig, EventLog, EventLogLevel};
use crate::traits::UserRuleView;
use crate::types::{
    Aggressiveness, AppProfile, Dialect, LangId, LearningConfig, LearningMode, MatchKind,
    PassiveLearningScope, ScorerConfig, SpaceHabitKind, UndoMode,
};
#[cfg(feature = "lang-vi")]
use crate::vi_telex::LotusOptions;

/// Built-in onboarding presets (`smartkey init --preset ...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Preset {
    #[default]
    Balanced,
    ChatCasual,
    DeveloperStrict,
}

impl Preset {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "balanced" | "default" => Some(Self::Balanced),
            "chat" | "chat_casual" | "casual" => Some(Self::ChatCasual),
            "dev" | "developer" | "developer_strict" | "strict" => Some(Self::DeveloperStrict),
            _ => None,
        }
    }

    pub fn initial_toml(self) -> String {
        let (aggr, auto_cap_sent, split_spaces, fix_proper) = match self {
            Self::Balanced => ("balanced", false, true, true),
            Self::ChatCasual => ("balanced", false, true, true),
            Self::DeveloperStrict => ("conservative", false, false, false),
        };
        format!(
            r#"# SmartKey Configuration & Personal Rule Brain (v1)
# Editing this file directly edits SmartKey's behavior; comments are preserved automatically.
version = 1

# Vocabulary kept immune from statistical autocorrect (graduated at 2x undo+keep or 3x untouched use).
personal_dict = []

# ASCII tokens kept immune from Vietnamese Telex composition in fcitx5-lotus (Phase 2).
telex_passthrough = []

# Pair-level rejections ({{ typed = "...", rejected = "..." }}).
blocklist = []

[settings]
enabled = true
dialect = "mixed"               # "mixed" | "en_US" | "en_GB"
aggressiveness = "{aggr}"       # "conservative" | "balanced" | "aggressive"
undo_window_ms = 5000
undo_mode = "step"              # "step" | "immediate" | "off"
auto_capitalize_i = true
auto_capitalize_sentence = {auto_cap_sent}
fix_shift_slips = true          # THat's -> That's, situatioN: -> situation:, tHIS -> This
fix_proper_nouns = {fix_proper}         # english -> English, monday -> Monday
enable_contractions = true
enable_missed_space_split = {split_spaces}
expand_shorthand = true         # pls -> please, rn -> right now, ko -> không, dc -> được

# Modular language & input-method bridge plugins (`smartkey plugin list|enable|disable|toggle`).
[plugins]
vi_lotus = true                 # Zero-fork Vietnamese Telex typo rescue & bilingual bridge for fcitx5-lotus

# Durable decision & learning provenance log (`~/.local/state/smartkey/logs/events-YYYY-MM-DD.jsonl`).
[diagnostics]
event_log = true                # Durable decision log on/off
trace_log = false               # Low-overhead keystroke & screen flight recorder (smartkey trace on|off)
log_level = "interesting"       # "interesting" | "all" ("all" = every committed word)
keep_days = 14                  # Prune logs older than N days (0 = keep forever)
near_miss_band = 0.5            # Log declined unknowns scoring >= band * threshold
annotate_rules = true           # Provenance comments on machine-learned rules.toml entries

# Adaptive learning thresholds and passive-word guardrails.
[learning]
mode = "full"                   # "full" | "fixes_only" | "off"
unknown_words_scope = "skip_browsers" # "everywhere" | "skip_browsers" | "prose_only"
fix_threshold = 2               # 1..=5 manual fixes before graduating a rule
unknown_threshold = 3           # 0..=10 untouched uses before saving a personal word (0 = off)
block_threshold = 1             # 1..=5 confirmed undos before permanently blocking a pair
staged_ttl_days = 14            # 0..=365 days before unfinished staged counts expire (0 = never)

# Learned unigram typo repairs (graduated after 2x manual fixes).
[corrections]

# Context-scoped repairs ("prev typed" = "fixed", guarded against valid-word hijacking).
[context_corrections]

# Intentional expansions (1x BackSpace reverts to trigger WITHOUT blocklisting).
[snippets]
"#
        )
    }
}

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

/// Normalizes an application / compositor program ID (`app_id`, `WM_CLASS`, or executable path)
/// by stripping any leading Unix/Windows path prefix, trimming whitespace, ASCII-lowercasing,
/// and stripping a trailing `.exe` suffix.
pub fn normalize_program_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    if lower.len() > 4 && lower.ends_with(".exe") {
        lower[..lower.len() - 4].to_string()
    } else {
        lower
    }
}

fn matches_exact_or_app_segment(prog: &str, names: &[&str]) -> bool {
    if names.contains(&prog) {
        return true;
    }
    if prog.contains('.') {
        for seg in prog.split('.').skip(1) {
            if seg.len() >= 3 && names.contains(&seg) {
                return true;
            }
        }
    }
    false
}

fn matches_set_or_app_segment(prog: &str, set: &BTreeSet<String>) -> bool {
    if set.contains(prog) {
        return true;
    }
    if prog.contains('.') {
        for seg in prog.split('.').skip(1) {
            if seg.len() >= 3 && set.contains(seg) {
                return true;
            }
        }
    }
    false
}

fn matches_any_substring(prog: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| prog.contains(needle))
}

/// Classifies a program ID using SmartKey's built-in desktop app table (shared with Fcitx5 C++).
/// Returns `(AppProfile, reason)` where `reason` is `"program-list"`, `"browser"`, `"chat"`, or `"prose"`.
pub fn classify_builtin_program(raw_program: &str) -> (AppProfile, &'static str) {
    let prog = normalize_program_id(raw_program);
    if prog.is_empty() {
        return (AppProfile::Prose, "prose");
    }

    const BYPASS_EXACT: &[&str] = &[
        "alacritty",
        "kitty",
        "foot",
        "footclient",
        "ghostty",
        "wezterm",
        "wezterm-gui",
        "konsole",
        "gnome-terminal",
        "gnome-terminal-server",
        "kgx",
        "org.gnome.console",
        "ptyxis",
        "blackbox",
        "xterm",
        "urxvt",
        "st",
        "tilix",
        "terminator",
        "xfce4-terminal",
        "yakuake",
        "warp",
        "tabby",
        "rio",
        "code",
        "code-oss",
        "codium",
        "vscodium",
        "cursor",
        "windsurf",
        "zcode",
        "zed",
        "zed-editor",
        "nvim",
        "nvim-qt",
        "neovide",
        "vim",
        "gvim",
        "emacs",
        "helix",
        "sublime_text",
        "sublimetext",
        "subl",
        "idea",
        "clion",
        "pycharm",
        "rustrover",
        "goland",
        "webstorm",
        "datagrip",
        "phpstorm",
        "rider",
        "rubymine",
        "aqua",
        "fleet",
        "mps",
        "android-studio",
        "androidstudio",
        "rstudio",
        "qtcreator",
        "geany",
        "lapce",
        "lite-xl",
        "kakoune",
        "micro",
        "cmd",
        "conhost",
        "openconsole",
        "powershell",
        "pwsh",
        "wt",
        "windowsterminal",
        "mintty",
        "devenv",
        "notepad++",
        "unikey",
        "unikeynt",
        "evkey",
        "evkey64",
        "evkey32",
        "openkey",
        "openkey64",
        "openkey32",
        "termux",
        "connectbot",
        "juicessh",
        "acode",
        "spck",
    ];
    const BYPASS_SUBSTR: &[&str] = &["terminal", "jetbrains-", "jetbrains.", "androidstudio"];

    if matches_exact_or_app_segment(&prog, BYPASS_EXACT)
        || matches_any_substring(&prog, BYPASS_SUBSTR)
    {
        return (AppProfile::Bypass, "program-list");
    }

    const BROWSER_EXACT: &[&str] = &[
        "firefox",
        "firefox-developer-edition",
        "librewolf",
        "waterfox",
        "zen",
        "zen-bin",
        "zen_browser",
        "chromium",
        "chrome",
        "google-chrome",
        "google-chrome-stable",
        "brave",
        "brave-browser",
        "vivaldi",
        "vivaldi-stable",
        "epiphany",
        "microsoft-edge",
        "msedge",
        "edge",
        "opera",
        "arc",
        "thorium",
        "floorp",
        "mullvad-browser",
        "ungoogled-chromium",
        "falkon",
        "qutebrowser",
    ];
    const BROWSER_SUBSTR: &[&str] = &["firefox", "chromium", "chrome", "msedge"];

    if matches_exact_or_app_segment(&prog, BROWSER_EXACT)
        || matches_any_substring(&prog, BROWSER_SUBSTR)
    {
        return (AppProfile::Browser, "browser");
    }

    const CHAT_EXACT: &[&str] = &[
        "discord",
        "vesktop",
        "legcord",
        "webcord",
        "telegram",
        "telegram-desktop",
        "org.telegram.desktop",
        "slack",
        "signal",
        "signal-desktop",
        "element",
        "element-desktop",
        "riot",
        "fractal",
        "caprine",
        "teams",
        "ms-teams",
        "zalo",
        "whatsapp",
        "securesms",
        "orca",
    ];
    const CHAT_SUBSTR: &[&str] = &["discord", "telegram", "slack", "signal"];

    if matches_exact_or_app_segment(&prog, CHAT_EXACT) || matches_any_substring(&prog, CHAT_SUBSTR)
    {
        return (AppProfile::Chat, "chat");
    }

    (AppProfile::Prose, "prose")
}

fn app_profile_key(profile: AppProfile) -> &'static str {
    match profile {
        AppProfile::Bypass => "bypass",
        AppProfile::Browser => "browser",
        AppProfile::Chat => "chat",
        AppProfile::Prose => "prose",
    }
}

/// Optional user overrides in `[app_profiles]` (`rules.toml`) for custom Flatpak/Wayland app IDs
/// and compositors that omit foreign-toplevel metadata (`unknown_app_policy = "prose" | "bypass"`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppProfileConfig {
    pub unknown_app_policy: Option<AppProfile>,
    pub bypass: BTreeSet<String>,
    pub browser: BTreeSet<String>,
    pub chat: BTreeSet<String>,
    pub prose: BTreeSet<String>,
}

impl AppProfileConfig {
    fn bucket(&self, profile: AppProfile) -> &BTreeSet<String> {
        match profile {
            AppProfile::Bypass => &self.bypass,
            AppProfile::Browser => &self.browser,
            AppProfile::Chat => &self.chat,
            AppProfile::Prose => &self.prose,
        }
    }

    fn bucket_mut(&mut self, profile: AppProfile) -> &mut BTreeSet<String> {
        match profile {
            AppProfile::Bypass => &mut self.bypass,
            AppProfile::Browser => &mut self.browser,
            AppProfile::Chat => &mut self.chat,
            AppProfile::Prose => &mut self.prose,
        }
    }

    /// Resolves only explicit user overrides in `[app_profiles]` (`bypass`/`browser`/`chat`/`prose`).
    pub fn classify_explicit_override(&self, raw_program: &str) -> Option<AppProfile> {
        let app = normalize_program_id(raw_program);
        if app.is_empty() {
            return None;
        }
        if matches_set_or_app_segment(&app, &self.bypass) {
            return Some(AppProfile::Bypass);
        }
        if matches_set_or_app_segment(&app, &self.browser) {
            return Some(AppProfile::Browser);
        }
        if matches_set_or_app_segment(&app, &self.chat) {
            return Some(AppProfile::Chat);
        }
        if matches_set_or_app_segment(&app, &self.prose) {
            return Some(AppProfile::Prose);
        }
        None
    }

    /// Resolves user overrides in `[app_profiles]`, applying `unknown_app_policy` both when
    /// `raw_program` is empty and when a named program is unlisted by overrides and built-ins.
    pub fn classify_override(&self, normalized_app: &str) -> Option<AppProfile> {
        let app = normalize_program_id(normalized_app);
        if app.is_empty() {
            return self.unknown_app_policy;
        }
        if let Some(prof) = self.classify_explicit_override(&app) {
            return Some(prof);
        }
        if classify_builtin_program(&app).1 == "prose" {
            return self.unknown_app_policy;
        }
        None
    }

    /// Unified desktop app classifier: checks `[app_profiles]` overrides first, then built-in
    /// lists, applying `unknown_app_policy` when `raw_program` is empty or unlisted.
    pub fn classify_app(&self, raw_program: &str) -> (AppProfile, &'static str) {
        let app = normalize_program_id(raw_program);
        if app.is_empty() {
            return self
                .unknown_app_policy
                .map_or((AppProfile::Prose, "prose"), |policy| {
                    (policy, "unknown-app-policy")
                });
        }
        if let Some(prof) = self.classify_explicit_override(&app) {
            return (prof, "user-app-override");
        }
        let builtin = classify_builtin_program(&app);
        if builtin.1 == "prose" {
            if let Some(policy) = self.unknown_app_policy {
                return (policy, "unknown-app-policy");
            }
        }
        builtin
    }
}

/// Parsed in-memory fast lookup mirrors synchronized with `toml_edit::DocumentMut`.
#[derive(Debug, Clone, Default)]
pub struct CompiledRules {
    pub enabled: bool,
    pub vi_lotus_enabled: bool,
    pub undo_window_ms: u64,
    pub undo_mode: UndoMode,
    pub scorer_config: ScorerConfig,
    pub learning: LearningConfig,
    pub diagnostics: DiagnosticsConfig,
    pub app_profiles: AppProfileConfig,
    pub personal_dict: BTreeSet<String>,
    pub personal_dict_canonical: BTreeMap<String, String>,
    pub lang_personal_dict: BTreeMap<String, BTreeSet<String>>,
    pub lang_personal_dict_canonical: BTreeMap<String, BTreeMap<String, String>>,
    pub telex_passthrough: BTreeSet<String>,
    /// Words whose curated capitalization (`english -> English`) always applies; never blocked.
    pub pinned: BTreeSet<String>,
    pub blocklist: BTreeSet<(String, String)>,
    /// Language-scoped blocklist entries `(optional_lang, typed_lower, candidate_lower)`.
    /// Legacy TOML entries without `lang` use `None` and match all languages.
    pub scoped_blocklist: BTreeSet<(Option<String>, String, String)>,
    pub corrections: BTreeMap<String, String>,
    pub lang_corrections: BTreeMap<String, BTreeMap<String, String>>,
    pub context_corrections: BTreeMap<(String, String), String>,
    pub snippets: BTreeMap<String, String>,
}

trait StrPairKey {
    fn key(&self) -> (&str, &str);
}

impl StrPairKey for (String, String) {
    #[inline]
    fn key(&self) -> (&str, &str) {
        (self.0.as_str(), self.1.as_str())
    }
}

impl StrPairKey for (&str, &str) {
    #[inline]
    fn key(&self) -> (&str, &str) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn StrPairKey + 'a> for (String, String) {
    #[inline]
    fn borrow(&self) -> &(dyn StrPairKey + 'a) {
        self
    }
}

impl PartialEq for dyn StrPairKey + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn StrPairKey + '_ {}

impl PartialOrd for dyn StrPairKey + '_ {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for dyn StrPairKey + '_ {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

trait StrTripleKey {
    fn key(&self) -> (&str, &str, &str);
}

impl StrTripleKey for (String, String, String) {
    #[inline]
    fn key(&self) -> (&str, &str, &str) {
        (self.0.as_str(), self.1.as_str(), self.2.as_str())
    }
}

impl StrTripleKey for (&str, &str, &str) {
    #[inline]
    fn key(&self) -> (&str, &str, &str) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn StrTripleKey + 'a> for (String, String, String) {
    #[inline]
    fn borrow(&self) -> &(dyn StrTripleKey + 'a) {
        self
    }
}

impl PartialEq for dyn StrTripleKey + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn StrTripleKey + '_ {}

impl PartialOrd for dyn StrTripleKey + '_ {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for dyn StrTripleKey + '_ {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

trait OptStrTripleKey {
    fn key(&self) -> (Option<&str>, &str, &str);
}

impl OptStrTripleKey for (Option<String>, String, String) {
    #[inline]
    fn key(&self) -> (Option<&str>, &str, &str) {
        (self.0.as_deref(), self.1.as_str(), self.2.as_str())
    }
}

impl OptStrTripleKey for (Option<&str>, &str, &str) {
    #[inline]
    fn key(&self) -> (Option<&str>, &str, &str) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn OptStrTripleKey + 'a> for (Option<String>, String, String) {
    #[inline]
    fn borrow(&self) -> &(dyn OptStrTripleKey + 'a) {
        self
    }
}

impl PartialEq for dyn OptStrTripleKey + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn OptStrTripleKey + '_ {}

impl PartialOrd for dyn OptStrTripleKey + '_ {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for dyn OptStrTripleKey + '_ {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

impl CompiledRules {
    /// Returns true if `(typed_lower, candidate_lower)` is permanently blocked for `lang`
    /// (matching either a language-scoped `Some(lang)` entry or a legacy global `None` entry).
    #[inline]
    pub fn is_blocklisted_for(&self, lang: &str, typed_lower: &str, candidate_lower: &str) -> bool {
        self.scoped_blocklist
            .contains(&(None, typed_lower, candidate_lower) as &dyn OptStrTripleKey)
            || self
                .scoped_blocklist
                .contains(&(Some(lang), typed_lower, candidate_lower) as &dyn OptStrTripleKey)
    }
}

static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// High-resolution file identity stamp used to detect external writes across processes,
/// coarse-mtime filesystems, and mtime-preserving sync tools (e.g. Syncthing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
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
    fn of(path: &Path) -> Option<Self> {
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
fn quarantine_corrupt_file(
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
fn salvage_safety_flags_from_broken_toml(raw: &str, compiled: &mut CompiledRules) {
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

pub const RECENT_WORD_CAP: usize = 512;

#[derive(Debug, Clone, Default)]
struct RecentWordCache {
    per_lang: HashMap<String, VecDeque<String>>,
}

fn is_prose_word_token_store(s: &str) -> bool {
    !s.is_empty()
        && s.chars().any(|c| c.is_alphabetic())
        && s.chars()
            .all(|c| c.is_alphabetic() || c == '\'' || c == '’')
}

/// Controls whether `learner_state.json` mutations flush synchronously or coalesce on a background worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlushPolicy {
    /// Flush `learner_state.json` synchronously on every state write (default for CLI/tests).
    #[default]
    Immediate,
    /// Coalesce `learner_state.json` writes off-thread using 3-way merge under `.smartkey.lock`.
    Deferred,
}

/// Maximum number of concurrently active non-zero `SessionRuntimeSlot`s before LRU eviction.
pub const MAX_TRACKED_SESSIONS: usize = 64;

/// Per-window isolated runtime state for shields, session-scoped blocks, and decaying pair cooldowns.
/// Slot `0` is reserved for direct `RuleStore` calls without an owning `SmartKeySession`.
#[derive(Debug, Clone, Default)]
pub struct SessionRuntimeSlot {
    pub session_shielded_words: BTreeSet<(String, String)>,
    pub session_blocked_pairs: BTreeSet<(String, String, String)>,
    pub pair_cooldowns: HashMap<(String, String, String), u32>,
    pub committed_word_seq: u32,
    last_touch_seq: u64,
}

/// Declarative descriptor for a canonical `rules.toml` setting key and its accepted aliases.
pub struct SettingDescriptor {
    pub canonical: &'static str,
    pub aliases: &'static [&'static str],
}

/// Single source of truth for canonical setting keys and aliases across CLI, UI, and core.
pub const SETTINGS_SCHEMA: &[SettingDescriptor] = &[
    SettingDescriptor {
        canonical: "settings.enabled",
        aliases: &["enabled"],
    },
    SettingDescriptor {
        canonical: "settings.dialect",
        aliases: &["dialect"],
    },
    SettingDescriptor {
        canonical: "settings.aggressiveness",
        aliases: &["aggressiveness"],
    },
    SettingDescriptor {
        canonical: "settings.undo_window_ms",
        aliases: &["undo_window_ms"],
    },
    SettingDescriptor {
        canonical: "settings.undo_mode",
        aliases: &["undo_mode"],
    },
    SettingDescriptor {
        canonical: "settings.auto_capitalize_i",
        aliases: &["auto_capitalize_i"],
    },
    SettingDescriptor {
        canonical: "settings.auto_capitalize_sentence",
        aliases: &["auto_capitalize_sentence"],
    },
    SettingDescriptor {
        canonical: "settings.fix_shift_slips",
        aliases: &[
            "fix_shift_slips",
            "fix_double_cap",
            "settings.fix_double_cap",
        ],
    },
    SettingDescriptor {
        canonical: "settings.fix_proper_nouns",
        aliases: &["fix_proper_nouns"],
    },
    SettingDescriptor {
        canonical: "settings.enable_contractions",
        aliases: &["enable_contractions"],
    },
    SettingDescriptor {
        canonical: "settings.enable_missed_space_split",
        aliases: &["enable_missed_space_split"],
    },
    SettingDescriptor {
        canonical: "settings.expand_shorthand",
        aliases: &["expand_shorthand"],
    },
    SettingDescriptor {
        canonical: "plugins.vi_lotus",
        aliases: &["vi_lotus", "vi-lotus", "plugins.vi-lotus"],
    },
    SettingDescriptor {
        canonical: "diagnostics.event_log",
        aliases: &["event_log"],
    },
    SettingDescriptor {
        canonical: "diagnostics.trace_log",
        aliases: &["trace_log"],
    },
    SettingDescriptor {
        canonical: "diagnostics.log_level",
        aliases: &["log_level"],
    },
    SettingDescriptor {
        canonical: "diagnostics.keep_days",
        aliases: &["keep_days"],
    },
    SettingDescriptor {
        canonical: "diagnostics.near_miss_band",
        aliases: &["near_miss_band"],
    },
    SettingDescriptor {
        canonical: "diagnostics.annotate_rules",
        aliases: &["annotate_rules"],
    },
    SettingDescriptor {
        canonical: "app_profiles.unknown_app_policy",
        aliases: &["unknown_app_policy"],
    },
    SettingDescriptor {
        canonical: "learning.mode",
        aliases: &["learning_mode"],
    },
    SettingDescriptor {
        canonical: "learning.unknown_words_scope",
        aliases: &["unknown_words_scope"],
    },
    SettingDescriptor {
        canonical: "learning.fix_threshold",
        aliases: &["fix_threshold"],
    },
    SettingDescriptor {
        canonical: "learning.unknown_threshold",
        aliases: &["unknown_threshold"],
    },
    SettingDescriptor {
        canonical: "learning.block_threshold",
        aliases: &["block_threshold"],
    },
    SettingDescriptor {
        canonical: "learning.staged_ttl_days",
        aliases: &["staged_ttl_days"],
    },
];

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

    if local.recent_events.len() > base.recent_events.len() {
        for ev in &local.recent_events[base.recent_events.len()..] {
            out.push_event(ev.clone());
        }
    }
    if local.skipped_edits.len() > base.skipped_edits.len() {
        for entry in &local.skipped_edits[base.skipped_edits.len()..] {
            out.skipped_edits.push(entry.clone());
        }
        while out.skipped_edits.len() > MAX_RECENT_EVENTS {
            out.skipped_edits.remove(0);
        }
    }

    out.sanitize();
    out
}

#[derive(Default)]
struct CoalescedFlushState {
    pending_snapshot: Option<(LearnerState, LearnerState)>,
    last_merged: Option<(LearnerState, Option<FileStamp>)>,
    dirty_gen: u64,
    in_flight_gen: Option<u64>,
    last_written_gen: u64,
    last_drained_gen: u64,
    flushed_gen: u64,
    shutdown: bool,
    last_error: Option<String>,
}

type FlushAttemptResult = std::thread::Result<io::Result<Option<(LearnerState, Option<FileStamp>)>>>;

impl CoalescedFlushState {
    fn finish_flush_generation(
        &mut self,
        target_gen: u64,
        failed_snapshot: Option<(LearnerState, LearnerState)>,
        result: FlushAttemptResult,
    ) {
        match result {
            Ok(Ok(Some(merged))) => {
                self.last_merged = Some(merged);
                if target_gen >= self.last_drained_gen {
                    self.last_error = None;
                }
                self.last_written_gen = self.last_written_gen.max(target_gen);
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                self.last_error = Some(e.to_string());
                if let Some((fb, fl)) = failed_snapshot {
                    if let Some((existing_base, _)) = self.pending_snapshot.as_mut() {
                        *existing_base = fb;
                    } else {
                        self.pending_snapshot = Some((fb, fl));
                    }
                }
            }
            Err(_) => {
                self.last_error = Some("flush worker panicked".to_string());
                if let Some((fb, fl)) = failed_snapshot {
                    if let Some((existing_base, _)) = self.pending_snapshot.as_mut() {
                        *existing_base = fb;
                    } else {
                        self.pending_snapshot = Some((fb, fl));
                    }
                }
            }
        }
        self.in_flight_gen = None;
        self.flushed_gen = self
            .flushed_gen
            .max(target_gen)
            .max(self.last_written_gen)
            .max(self.last_drained_gen);
    }
}

/// Non-blocking coalescing background writer for `learner_state.json`.
/// Guarantees deadlock-free lock ordering: `Mutex<CoalescedFlushState>` is NEVER held while
/// acquiring `.smartkey.lock` or performing disk I/O.
struct FlushWorker {
    shared: Arc<(Mutex<CoalescedFlushState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl FlushWorker {
    fn spawn(state_path: PathBuf, lock_path: Option<PathBuf>) -> io::Result<Self> {
        let shared = Arc::new((Mutex::new(CoalescedFlushState::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("smartkey-flush".to_string())
            .spawn(move || loop {
                let (base, local, target_gen) = {
                    let (lock, cvar) = &*worker_shared;
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    while guard.pending_snapshot.is_none() && !guard.shutdown {
                        guard = match cvar.wait(guard) {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                    }
                    if let Some((base, local)) = guard.pending_snapshot.take() {
                        let target_gen = guard.dirty_gen;
                        guard.in_flight_gen = Some(target_gen);
                        (base, local, target_gen)
                    } else {
                        break;
                    }
                };

                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _flock = match lock_path.as_deref() {
                        Some(lp) => Some(RuleStore::acquire_lock_file_at_result(lp)?),
                        None => None,
                    };
                    let skip_stale = {
                        let (lock, _) = &*worker_shared;
                        let guard = match lock.lock() {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        target_gen <= guard.last_written_gen || target_gen <= guard.last_drained_gen
                    };
                    if skip_stale {
                        return Ok(None);
                    }
                    Self::flush_one_unlocked(&state_path, &base, &local).map(Some)
                }));

                let failed_snapshot = if matches!(&result, Ok(Err(_)) | Err(_)) {
                    Some((base, local))
                } else {
                    None
                };
                let (lock, cvar) = &*worker_shared;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard.finish_flush_generation(target_gen, failed_snapshot, result);
                cvar.notify_all();
            })?;
        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    fn flush_one_unlocked(
        state_path: &Path,
        base: &LearnerState,
        local: &LearnerState,
    ) -> io::Result<(LearnerState, Option<FileStamp>)> {
        let disk = match fs::read(state_path) {
            Ok(raw_bytes) if !raw_bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                match serde_json::from_slice::<LearnerState>(&raw_bytes) {
                    Ok(mut parsed) => {
                        parsed.migrate_legacy_unfixed_unknowns();
                        parsed.sanitize();
                        parsed
                    }
                    Err(_) => {
                        let _ = quarantine_corrupt_file(state_path, &raw_bytes, true);
                        LearnerState::default()
                    }
                }
            }
            Ok(_) => LearnerState::default(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => LearnerState::default(),
            Err(e) => return Err(e),
        };
        let merged = merge_learner_state_three_way(base, local, &disk);
        let bytes = serde_json::to_vec(&merged).map_err(io::Error::other)?;
        atomic_write_bytes(state_path, &bytes)?;
        let stamp = FileStamp::of(state_path);
        Ok((merged, stamp))
    }

    fn enqueue(&self, base: LearnerState, local: LearnerState) -> u64 {
        let (lock, cvar) = &*self.shared;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.dirty_gen = guard.dirty_gen.saturating_add(1);
        let gen = guard.dirty_gen;
        let preserved_base = guard
            .pending_snapshot
            .take()
            .map(|(old_base, _)| old_base)
            .unwrap_or(base);
        guard.pending_snapshot = Some((preserved_base, local));
        cvar.notify_all();
        gen
    }

    fn flush_now(&self) -> io::Result<Option<(LearnerState, Option<FileStamp>)>> {
        let (lock, cvar) = &*self.shared;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let target_gen = guard.dirty_gen;
        while guard.flushed_gen < target_gen && !guard.shutdown {
            guard = match cvar.wait(guard) {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
        let merged = guard.last_merged.take();
        if let Some(err) = guard.last_error.take() {
            Err(io::Error::other(err))
        } else {
            Ok(merged)
        }
    }

    /// Drains any pending snapshot synchronously while the caller already holds `.smartkey.lock`,
    /// without blocking on `cvar.wait()` (preventing self-deadlock if the worker waits on `.smartkey.lock`).
    fn drain_pending_unlocked(
        &self,
        state_path: &Path,
    ) -> io::Result<Option<(LearnerState, Option<FileStamp>)>> {
        let taken = {
            let (lock, _) = &*self.shared;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard
                .pending_snapshot
                .take()
                .map(|(base, local)| (base, local, guard.dirty_gen))
        };
        let Some((base, local, target_gen)) = taken else {
            return Ok(None);
        };
        let res = Self::flush_one_unlocked(state_path, &base, &local);
        let (lock, cvar) = &*self.shared;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.last_drained_gen = guard.last_drained_gen.max(target_gen);
        match &res {
            Ok(merged) => {
                guard.last_merged = Some(merged.clone());
                guard.last_error = None;
                guard.last_written_gen = guard.last_written_gen.max(target_gen);
            }
            Err(e) => {
                guard.last_error = Some(e.to_string());
            }
        }
        if guard.in_flight_gen.is_none() {
            guard.flushed_gen = guard.flushed_gen.max(target_gen);
        }
        cvar.notify_all();
        res.map(Some)
    }
}

impl Drop for FlushWorker {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Comment-preserving `rules.toml` + `learner_state.json` store.
/// Never reads `$HOME` implicitly; paths are always injected by the host or kept in-memory.
pub struct RuleStore {
    rules_path: Option<PathBuf>,
    state_path: Option<PathBuf>,
    lock_path: Option<PathBuf>,
    lock_depth: usize,
    #[cfg(feature = "lang-vi")]
    lotus_conf_path: Option<PathBuf>,
    last_rules_stamp: Option<FileStamp>,
    last_state_stamp: Option<FileStamp>,
    #[cfg(feature = "lang-vi")]
    last_lotus_conf_stamp: Option<FileStamp>,
    #[cfg(feature = "lang-vi")]
    lotus_options: LotusOptions,
    parse_locked: bool,
    parse_error: Option<String>,
    doc: DocumentMut,
    compiled: CompiledRules,
    state: LearnerState,
    active_lang: LangId,
    event_log: EventLog,
    /// Session-scoped instant shields `(lang, lower_word)` for slot `0` (legacy direct `RuleStore` calls).
    session_shielded_words: BTreeSet<(String, String)>,
    session_blocked_pairs: BTreeSet<(String, String)>,
    /// Derived `O(1)` set of `(lang, lower_word)` shielded by `staged_undo_keep` intersected with `scoped_blocklist`.
    undo_shielded_words: BTreeSet<(String, String)>,
    /// Currently active session slot ID for direct `RuleStore` mutations (`0` = global/legacy slot).
    active_session_id: u64,
    /// Per-window isolated `SessionRuntimeSlot`s keyed by non-zero `session_id` (capped at `MAX_TRACKED_SESSIONS`).
    session_slots: BTreeMap<u64, SessionRuntimeSlot>,
    /// Monotonic counter used for LRU eviction when `> MAX_TRACKED_SESSIONS` non-zero slots are active.
    session_touch_counter: u64,
    /// Controls synchronous vs off-thread coalescing flushes for `learner_state.json`.
    flush_policy: FlushPolicy,
    /// Last synced baseline `LearnerState` used for 3-way merge when `FlushPolicy::Deferred` is active.
    base_state: LearnerState,
    /// Background coalescing writer spawned lazily when `FlushPolicy::Deferred` is enabled on a file-backed store.
    flush_worker: Option<FlushWorker>,
    /// In-memory personal-word hit increments (`key -> (delta_hits, last_hit_epoch_ms)`), flushed lazily on reset/Drop.
    pending_personal_hits: BTreeMap<String, (u32, u64)>,
    /// Startup pack notices collected before `set_log_dir` configures JSONL logging.
    pending_pack_notices: Vec<(String, String)>,
    /// RAM-only confirmed recent prose words (512-word LRU per language, preserved across reloads).
    recent_words: RecentWordCache,
    /// Monotonic count of committed word boundaries in the active session/runtime.
    committed_word_seq: u32,
    /// In-memory decaying pair cooldowns for ambiguous 3rd-word undos `(typed_lower, rejected_lower) -> seq`.
    pair_cooldowns: HashMap<(String, String), u32>,
}

impl Drop for RuleStore {
    fn drop(&mut self) {
        let _ = self.flush_dirty_state();
        let _ = self.flush_now();
        self.flush_worker.take();
    }
}

enum TomlPatch {
    Bool(&'static str, &'static str, bool),
    Int(&'static str, &'static str, i64),
    Float(&'static str, &'static str, f64),
    Str(&'static str, &'static str, &'static str),
    RemoveKey(&'static str, &'static str),
}

impl RuleStore {
    pub fn in_memory(preset: Preset) -> Self {
        let raw = preset.initial_toml();
        let doc: DocumentMut = raw.parse().expect("valid preset TOML");
        let compiled = Self::extract_compiled(&doc);
        Self {
            rules_path: None,
            state_path: None,
            lock_path: None,
            lock_depth: 0,
            #[cfg(feature = "lang-vi")]
            lotus_conf_path: None,
            last_rules_stamp: None,
            last_state_stamp: None,
            #[cfg(feature = "lang-vi")]
            last_lotus_conf_stamp: None,
            #[cfg(feature = "lang-vi")]
            lotus_options: LotusOptions::default(),
            parse_locked: false,
            parse_error: None,
            doc,
            compiled,
            state: LearnerState::default(),
            active_lang: LangId::en(),
            event_log: EventLog::new(),
            session_shielded_words: BTreeSet::new(),
            session_blocked_pairs: BTreeSet::new(),
            undo_shielded_words: BTreeSet::new(),
            active_session_id: 0,
            session_slots: BTreeMap::new(),
            session_touch_counter: 0,
            flush_policy: FlushPolicy::Immediate,
            base_state: LearnerState::default(),
            flush_worker: None,
            pending_personal_hits: BTreeMap::new(),
            pending_pack_notices: Vec::new(),
            recent_words: RecentWordCache::default(),
            committed_word_seq: 0,
            pair_cooldowns: HashMap::new(),
        }
    }

    pub fn from_toml_str(toml_content: &str) -> Result<Self, String> {
        let doc: DocumentMut = toml_content
            .parse()
            .map_err(|e| format!("TOML error: {e}"))?;
        let compiled = Self::extract_compiled(&doc);
        Ok(Self {
            rules_path: None,
            state_path: None,
            lock_path: None,
            lock_depth: 0,
            #[cfg(feature = "lang-vi")]
            lotus_conf_path: None,
            last_rules_stamp: None,
            last_state_stamp: None,
            #[cfg(feature = "lang-vi")]
            last_lotus_conf_stamp: None,
            #[cfg(feature = "lang-vi")]
            lotus_options: LotusOptions::default(),
            parse_locked: false,
            parse_error: None,
            doc,
            compiled,
            state: LearnerState::default(),
            active_lang: LangId::en(),
            event_log: EventLog::new(),
            session_shielded_words: BTreeSet::new(),
            session_blocked_pairs: BTreeSet::new(),
            undo_shielded_words: BTreeSet::new(),
            active_session_id: 0,
            session_slots: BTreeMap::new(),
            session_touch_counter: 0,
            flush_policy: FlushPolicy::Immediate,
            base_state: LearnerState::default(),
            flush_worker: None,
            pending_personal_hits: BTreeMap::new(),
            pending_pack_notices: Vec::new(),
            recent_words: RecentWordCache::default(),
            committed_word_seq: 0,
            pair_cooldowns: HashMap::new(),
        })
    }

    pub fn load_or_init(
        rules_path: PathBuf,
        state_path: PathBuf,
        preset: Preset,
    ) -> io::Result<Self> {
        let lock_path = rules_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| state_path.parent().filter(|p| !p.as_os_str().is_empty()))
            .map(|d| d.join(".smartkey.lock"));
        let _init_lock = lock_path
            .as_deref()
            .and_then(Self::acquire_lock_file_at);

        let raw_toml = if rules_path.exists() {
            fs::read_to_string(&rules_path)?
        } else {
            let init = preset.initial_toml();
            atomic_write_bytes(&rules_path, init.as_bytes())?;
            init
        };

        let last_rules_stamp = FileStamp::of(&rules_path);
        let (doc, parse_locked, parse_error) = match raw_toml.parse::<DocumentMut>() {
            Ok(d) => (d, false, None),
            Err(err) => {
                // Keep user's broken `rules.toml` untouched in their editor AND save a deduplicated
                // `.corrupt-<epoch>` backup snapshot for recovery.
                let _ = quarantine_corrupt_file(&rules_path, raw_toml.as_bytes(), false);
                let fallback: DocumentMut = preset.initial_toml().parse().unwrap();
                (fallback, true, Some(err.to_string()))
            }
        };

        let mut compiled = Self::extract_compiled(&doc);
        if parse_locked {
            salvage_safety_flags_from_broken_toml(&raw_toml, &mut compiled);
        }

        let mut state: LearnerState = if state_path.exists() {
            match fs::read(&state_path) {
                Ok(raw_bytes) if !raw_bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                    match serde_json::from_slice::<LearnerState>(&raw_bytes) {
                        Ok(parsed) => parsed,
                        Err(_) => {
                            let _ = quarantine_corrupt_file(&state_path, &raw_bytes, true);
                            LearnerState::default()
                        }
                    }
                }
                _ => LearnerState::default(),
            }
        } else {
            LearnerState::default()
        };
        let sanitized = state.sanitize();
        let migrated = state.migrate_legacy_unfixed_unknowns();
        let swept = state.prune_expired_staged(current_epoch_ms(), compiled.learning.staged_ttl_days);
        let last_state_stamp = FileStamp::of(&state_path);
        let base_state = state.clone();

        // Discover sibling `$XDG_CONFIG_HOME/fcitx5/conf/lotus.conf` relative to `rules_path`
        // (`$XDG_CONFIG_HOME/smartkey/rules.toml`) without reading `$HOME` implicitly.
        #[cfg(feature = "lang-vi")]
        let lotus_conf_path = rules_path
            .parent()
            .and_then(|p| p.parent())
            .map(|cfg_root| cfg_root.join("fcitx5/conf/lotus.conf"));
        #[cfg(feature = "lang-vi")]
        let (lotus_options, last_lotus_conf_stamp) = match lotus_conf_path.as_deref() {
            Some(lp) if lp.exists() => {
                let opts = fs::read_to_string(lp)
                    .map(|s| LotusOptions::from_fcitx5_conf_str(&s))
                    .unwrap_or_default();
                (opts, FileStamp::of(lp))
            }
            _ => (LotusOptions::default(), None),
        };
        #[cfg(not(feature = "lang-vi"))]
        #[cfg(feature = "lang-vi")]
        let last_lotus_conf_stamp = lotus_conf_path
            .as_deref()
            .filter(|lp| lp.exists())
            .and_then(FileStamp::of);

        let mut store = Self {
            rules_path: Some(rules_path),
            state_path: Some(state_path),
            lock_path,
            lock_depth: 0,
            #[cfg(feature = "lang-vi")]
            lotus_conf_path,
            last_rules_stamp,
            last_state_stamp,
            #[cfg(feature = "lang-vi")]
            last_lotus_conf_stamp,
            #[cfg(feature = "lang-vi")]
            lotus_options,
            parse_locked,
            parse_error,
            doc,
            compiled,
            state,
            active_lang: LangId::en(),
            event_log: EventLog::new(),
            session_shielded_words: BTreeSet::new(),
            session_blocked_pairs: BTreeSet::new(),
            undo_shielded_words: BTreeSet::new(),
            active_session_id: 0,
            session_slots: BTreeMap::new(),
            session_touch_counter: 0,
            flush_policy: FlushPolicy::Immediate,
            base_state,
            flush_worker: None,
            pending_personal_hits: BTreeMap::new(),
            pending_pack_notices: Vec::new(),
            recent_words: RecentWordCache::default(),
            committed_word_seq: 0,
            pair_cooldowns: HashMap::new(),
        };
        store.rebuild_undo_shielded_words();
        drop(_init_lock);
        if swept || migrated || sanitized {
            let _ = store.with_file_lock(|this| {
                this.sync_external_state_before_write();
                this.state.sanitize();
                this.state.migrate_legacy_unfixed_unknowns();
                this.state
                    .prune_expired_staged(current_epoch_ms(), this.compiled.learning.staged_ttl_days);
                this.rebuild_undo_shielded_words();
                this.flush_state()
            });
        }
        Ok(store)
    }

    #[cfg(feature = "lang-vi")]
    pub fn lotus_options(&self) -> LotusOptions {
        self.lotus_options
    }

    #[cfg(feature = "lang-vi")]
    pub fn set_lotus_options(&mut self, opts: LotusOptions) {
        self.lotus_options = opts;
    }

    /// Read-only loader for inspection commands (`status`, `rules`, `log`, `explain`):
    /// never creates directories, never initializes `rules.toml`, and never writes quarantine files.
    /// Returns `(store, initialized_on_disk)`.
    pub fn load_readonly_or_default(
        rules_path: PathBuf,
        state_path: PathBuf,
        preset: Preset,
    ) -> io::Result<(Self, bool)> {
        let rules_exists = rules_path.exists();
        let (doc, parse_locked, parse_error, raw_opt) = if rules_exists {
            let raw = fs::read_to_string(&rules_path)?;
            match raw.parse::<DocumentMut>() {
                Ok(d) => (d, false, None, None),
                Err(err) => {
                    let fallback: DocumentMut = preset.initial_toml().parse().unwrap();
                    (fallback, true, Some(err.to_string()), Some(raw))
                }
            }
        } else {
            let d: DocumentMut = preset.initial_toml().parse().unwrap();
            (d, false, None, None)
        };

        let mut compiled = Self::extract_compiled(&doc);
        if let Some(raw) = &raw_opt {
            salvage_safety_flags_from_broken_toml(raw, &mut compiled);
        }

        let mut state: LearnerState = if state_path.exists() {
            fs::read_to_string(&state_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            LearnerState::default()
        };
        state.migrate_legacy_unfixed_unknowns();
        state.prune_expired_staged(current_epoch_ms(), compiled.learning.staged_ttl_days);

        #[cfg(feature = "lang-vi")]
        let lotus_conf_path = rules_path
            .parent()
            .and_then(|p| p.parent())
            .map(|cfg_root| cfg_root.join("fcitx5/conf/lotus.conf"));
        #[cfg(feature = "lang-vi")]
        let (lotus_options, last_lotus_conf_stamp) = match lotus_conf_path.as_deref() {
            Some(lp) if lp.exists() => {
                let opts = fs::read_to_string(lp)
                    .map(|s| LotusOptions::from_fcitx5_conf_str(&s))
                    .unwrap_or_default();
                (opts, FileStamp::of(lp))
            }
            _ => (LotusOptions::default(), None),
        };
        #[cfg(not(feature = "lang-vi"))]
        #[cfg(feature = "lang-vi")]
        let last_lotus_conf_stamp = lotus_conf_path
            .as_deref()
            .filter(|lp| lp.exists())
            .and_then(FileStamp::of);

        let base_state = state.clone();
        let mut store = Self {
            rules_path: if rules_exists {
                Some(rules_path.clone())
            } else {
                None
            },
            state_path: if state_path.exists() {
                Some(state_path.clone())
            } else {
                None
            },
            lock_path: None,
            lock_depth: 0,
            #[cfg(feature = "lang-vi")]
            lotus_conf_path,
            last_rules_stamp: FileStamp::of(&rules_path),
            last_state_stamp: FileStamp::of(&state_path),
            #[cfg(feature = "lang-vi")]
            last_lotus_conf_stamp,
            #[cfg(feature = "lang-vi")]
            lotus_options,
            parse_locked,
            parse_error,
            doc,
            compiled,
            state,
            active_lang: LangId::en(),
            event_log: EventLog::new(),
            session_shielded_words: BTreeSet::new(),
            session_blocked_pairs: BTreeSet::new(),
            undo_shielded_words: BTreeSet::new(),
            active_session_id: 0,
            session_slots: BTreeMap::new(),
            session_touch_counter: 0,
            flush_policy: FlushPolicy::Immediate,
            base_state,
            flush_worker: None,
            pending_personal_hits: BTreeMap::new(),
            pending_pack_notices: Vec::new(),
            recent_words: RecentWordCache::default(),
            committed_word_seq: 0,
            pair_cooldowns: HashMap::new(),
        };
        store.state.sanitize();
        store.rebuild_undo_shielded_words();
        Ok((store, rules_exists))
    }

    pub fn is_parse_locked(&self) -> bool {
        self.parse_locked
    }

    pub fn parse_error(&self) -> Option<&str> {
        self.parse_error.as_deref()
    }

    pub fn set_log_dir(&mut self, dir: Option<PathBuf>) {
        if self.lock_depth == 0 {
            let _ = self.flush_now();
        }
        self.event_log.flush();
        self.event_log.set_dir(dir);
        if self.event_log.dir().is_some() && !self.pending_pack_notices.is_empty() {
            let drained = std::mem::take(&mut self.pending_pack_notices);
            for (notice, detail) in drained {
                let ev = DiagnosticEvent::PackNotice { notice, detail };
                self.record_event_only(&ev);
            }
        }
    }

    pub fn log_dir(&self) -> Option<&Path> {
        self.event_log.dir()
    }

    pub fn set_current_app(&mut self, app: Option<&str>) {
        self.event_log.set_app(app);
    }

    pub fn current_app(&self) -> Option<&str> {
        self.event_log.app()
    }

    pub fn diagnostics(&self) -> &DiagnosticsConfig {
        &self.compiled.diagnostics
    }

    pub fn record_event_only(&mut self, ev: &DiagnosticEvent) {
        if self.compiled.diagnostics.event_log {
            self.event_log
                .record(&self.compiled.diagnostics, self.active_lang.as_str(), ev);
        }
    }

    pub fn record_recent_word(&mut self, lang: &LangId, raw_or_lower: &str) {
        let trimmed = raw_or_lower.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');
        let lower = trimmed.to_lowercase();
        if lower.chars().count() < 2 || !is_prose_word_token_store(&lower) {
            return;
        }
        let queue = self
            .recent_words
            .per_lang
            .entry(lang.as_str().to_string())
            .or_default();
        if let Some(pos) = queue.iter().position(|w| w == &lower) {
            queue.remove(pos);
        }
        if queue.len() >= RECENT_WORD_CAP {
            queue.pop_back();
        }
        queue.push_front(lower);
    }

    pub fn is_recent_word_for(&self, lang: &str, lower_word: &str) -> bool {
        self.recent_words
            .per_lang
            .get(lang)
            .is_some_and(|q| q.iter().any(|w| w == lower_word))
    }

    pub fn recency_boost_for(&self, lang: &str, lower_word: &str) -> f32 {
        let Some(queue) = self.recent_words.per_lang.get(lang) else {
            return 0.0;
        };
        match queue.iter().position(|w| w == lower_word) {
            Some(rank) if rank < 16 => 0.14,
            Some(rank) if rank < 64 => 0.08,
            _ => 0.0,
        }
    }

    pub fn bump_committed_word_seq(&mut self) {
        let sid = self.active_session_id;
        if sid == 0 {
            self.committed_word_seq = self.committed_word_seq.saturating_add(1);
            if !self.pair_cooldowns.is_empty() {
                let cur = self.committed_word_seq;
                self.pair_cooldowns
                    .retain(|_, &mut seq| cur.saturating_sub(seq) < 32);
            }
        } else {
            let slot = self.slot_mut(sid);
            slot.committed_word_seq = slot.committed_word_seq.saturating_add(1);
            if !slot.pair_cooldowns.is_empty() {
                let cur = slot.committed_word_seq;
                slot.pair_cooldowns
                    .retain(|_, &mut seq| cur.saturating_sub(seq) < 32);
            }
        }
    }

    pub fn record_pair_cooldown(&mut self, typed_lower: &str, rejected_lower: &str) {
        let sid = self.active_session_id;
        if sid == 0 {
            self.pair_cooldowns.insert(
                (typed_lower.to_string(), rejected_lower.to_string()),
                self.committed_word_seq,
            );
        } else {
            let lang = self.active_lang.as_str().to_string();
            let slot = self.slot_mut(sid);
            let seq = slot.committed_word_seq;
            slot.pair_cooldowns.insert(
                (lang, typed_lower.to_string(), rejected_lower.to_string()),
                seq,
            );
        }
    }

    pub fn pair_cooldown_penalty_for(&self, typed_lower: &str, candidate_lower: &str) -> f32 {
        self.pair_cooldown_penalty_for_session(
            self.active_session_id,
            self.active_lang.as_str(),
            typed_lower,
            candidate_lower,
        )
    }

    pub fn pair_cooldown_penalty_for_session(
        &self,
        session_id: u64,
        lang: &str,
        typed_lower: &str,
        candidate_lower: &str,
    ) -> f32 {
        if session_id == 0 {
            if self.pair_cooldowns.is_empty() {
                return 0.0;
            }
            if let Some(&seq) = self
                .pair_cooldowns
                .get(&(typed_lower.to_string(), candidate_lower.to_string()))
            {
                let words_since_undo = self.committed_word_seq.saturating_sub(seq);
                if words_since_undo < 32 {
                    return -0.25 * 0.90_f32.powi(words_since_undo as i32);
                }
            }
            return 0.0;
        }
        let Some(slot) = self.session_slots.get(&session_id) else {
            return 0.0;
        };
        if slot.pair_cooldowns.is_empty() {
            return 0.0;
        }
        if let Some(&seq) = slot.pair_cooldowns.get(&(
            lang.to_string(),
            typed_lower.to_string(),
            candidate_lower.to_string(),
        )) {
            let words_since_undo = slot.committed_word_seq.saturating_sub(seq);
            if words_since_undo < 32 {
                return -0.25 * 0.90_f32.powi(words_since_undo as i32);
            }
        }
        0.0
    }

    /// Sets the active session slot ID used by direct `RuleStore` mutation methods (`0` = global slot).
    pub fn set_active_session_id(&mut self, session_id: u64) {
        self.active_session_id = session_id;
    }

    pub fn active_session_id(&self) -> u64 {
        self.active_session_id
    }

    /// Releases a non-zero `SessionRuntimeSlot` when a host window closes.
    pub fn release_session(&mut self, session_id: u64) {
        if session_id == 0 {
            return;
        }
        self.session_slots.remove(&session_id);
        if self.active_session_id == session_id {
            self.active_session_id = 0;
        }
    }

    /// Returns the number of currently tracked non-zero `SessionRuntimeSlot`s.
    pub fn active_session_slot_count(&self) -> usize {
        self.session_slots.len()
    }

    /// Clones runtime shields/blocks/cooldowns from `from_session_id` into a fresh `to_session_id`.
    pub fn clone_session_slot(&mut self, from_session_id: u64, to_session_id: u64) {
        if to_session_id == 0 || from_session_id == to_session_id {
            return;
        }
        let cloned = if from_session_id == 0 {
            return;
        } else if let Some(src) = self.session_slots.get(&from_session_id) {
            src.clone()
        } else {
            return;
        };
        let dst = self.slot_mut(to_session_id);
        let touch = dst.last_touch_seq;
        *dst = cloned;
        dst.last_touch_seq = touch;
    }

    fn slot_mut(&mut self, session_id: u64) -> &mut SessionRuntimeSlot {
        self.session_touch_counter = self.session_touch_counter.saturating_add(1);
        let touch = self.session_touch_counter;
        if !self.session_slots.contains_key(&session_id)
            && self.session_slots.len() >= MAX_TRACKED_SESSIONS
        {
            if let Some((&oldest_id, _)) = self
                .session_slots
                .iter()
                .min_by_key(|(_, s)| s.last_touch_seq)
            {
                self.session_slots.remove(&oldest_id);
            }
        }
        let slot = self.session_slots.entry(session_id).or_default();
        slot.last_touch_seq = touch;
        slot
    }

    /// Returns the active `FlushPolicy` for `learner_state.json`.
    pub fn flush_policy(&self) -> FlushPolicy {
        self.flush_policy
    }

    /// Configures `FlushPolicy` (`Immediate` flushes any pending deferred snapshot synchronously before switching).
    pub fn set_flush_policy(&mut self, policy: FlushPolicy) {
        if self.flush_policy == policy {
            return;
        }
        if policy == FlushPolicy::Immediate {
            let _ = self.flush_now();
            self.flush_worker.take();
        } else if self.flush_worker.is_none() {
            if let Some(state_path) = self.state_path.clone() {
                if let Ok(worker) = FlushWorker::spawn(state_path, self.lock_path.clone()) {
                    self.flush_worker = Some(worker);
                }
            }
        }
        self.flush_policy = policy;
    }

    /// Blocks until all enqueued deferred `learner_state.json` writes up to the current generation complete,
    /// or drains any un-taken snapshot synchronously without waiting on `cvar` when `.smartkey.lock` is held.
    pub fn flush_now(&mut self) -> io::Result<()> {
        let merged = if let Some(worker) = self.flush_worker.as_ref() {
            if self.lock_depth > 0 {
                if let Some(path) = self.state_path.as_deref() {
                    worker.drain_pending_unlocked(path)?
                } else {
                    None
                }
            } else {
                worker.flush_now()?
            }
        } else {
            return Ok(());
        };
        if let Some((mut merged_state, merged_stamp)) = merged {
            merged_state.sanitize();
            let reconciled =
                merge_learner_state_three_way(&self.base_state, &self.state, &merged_state);
            self.base_state = merged_state;
            self.state = reconciled;
            self.last_state_stamp = merged_stamp;
            self.rebuild_undo_shielded_words();
        }
        Ok(())
    }

    /// Rebuilds the derived `O(1)` `undo_shielded_words` set from `staged_undo_keep` ∩ `scoped_blocklist`.
    fn rebuild_undo_shielded_words(&mut self) {
        self.undo_shielded_words.clear();
        for k in self.state.staged_undo_keep.keys() {
            if let Some((lang, rest)) = k.split_once(':') {
                if let Some((typed, rejected)) = rest.split_once("->") {
                    if self.compiled.is_blocklisted_for(lang, typed, rejected) {
                        self.undo_shielded_words
                            .insert((lang.to_string(), typed.to_string()));
                    }
                }
            }
        }
    }

    pub fn record_motor_edit(&mut self, orig_lower: &str, fixed_lower: &str) {
        const GAMMA: f32 = 0.995;
        const MAX_ENTRIES: usize = 256;
        let Some((orig_span, fixed_span)) =
            crate::learner::extract_motor_edit_span(orig_lower, fixed_lower)
        else {
            return;
        };
        if !self.state.motor_total_n.is_finite() || self.state.motor_total_n < 0.0 {
            self.state.motor_total_n = 0.0;
        }
        self.state.motor_matrix.retain(|_, v| v.is_finite() && *v > 0.0);
        let key = format!("{orig_span}->{fixed_span}");
        self.state.motor_total_n = self.state.motor_total_n * GAMMA + 1.0;
        for val in self.state.motor_matrix.values_mut() {
            *val *= GAMMA;
        }
        *self.state.motor_matrix.entry(key).or_insert(0.0) += 1.0;
        while self.state.motor_matrix.len() > MAX_ENTRIES {
            let min_key = self
                .state
                .motor_matrix
                .iter()
                .min_by(|a, b| a.1.total_cmp(b.1).then_with(|| a.0.cmp(b.0)))
                .map(|(k, _)| k.clone());
            let Some(k) = min_key else {
                break;
            };
            self.state.motor_matrix.remove(&k);
        }
    }

    pub fn penalize_motor_edit(&mut self, orig_lower: &str, rejected_lower: &str) -> bool {
        let Some((orig_span, fixed_span)) =
            crate::learner::extract_motor_edit_span(orig_lower, rejected_lower)
        else {
            return false;
        };
        let mut buf = [0u8; 10];
        let total_len = orig_span.len() + 2 + fixed_span.len();
        buf[..orig_span.len()].copy_from_slice(orig_span.as_bytes());
        buf[orig_span.len()..orig_span.len() + 2].copy_from_slice(b"->");
        buf[orig_span.len() + 2..total_len].copy_from_slice(fixed_span.as_bytes());
        let Ok(key) = std::str::from_utf8(&buf[..total_len]) else {
            return false;
        };
        if let Some(c_e) = self.state.motor_matrix.get_mut(key) {
            if !c_e.is_finite() || *c_e <= 0.0 {
                self.state.motor_matrix.remove(key);
                return true;
            }
            let updated = (*c_e * 0.80 - 0.50).max(0.0);
            if updated <= 0.0 {
                self.state.motor_matrix.remove(key);
            } else {
                *c_e = updated;
            }
            return true;
        }
        false
    }

    pub fn motor_edit_boost_for(&self, typed_lower: &str, cand_lower: &str) -> f32 {
        const LAMBDA: f32 = 0.18;
        const KAPPA: f32 = 10.0;
        if !self.state.motor_total_n.is_finite()
            || self.state.motor_total_n < 1.0
            || self.state.motor_matrix.is_empty()
        {
            return 0.0;
        }
        let Some((orig_span, fixed_span)) =
            crate::learner::extract_motor_edit_span(typed_lower, cand_lower)
        else {
            return 0.0;
        };
        let mut buf = [0u8; 10];
        let total_len = orig_span.len() + 2 + fixed_span.len();
        buf[..orig_span.len()].copy_from_slice(orig_span.as_bytes());
        buf[orig_span.len()..orig_span.len() + 2].copy_from_slice(b"->");
        buf[orig_span.len() + 2..total_len].copy_from_slice(fixed_span.as_bytes());
        let Ok(key) = std::str::from_utf8(&buf[..total_len]) else {
            return 0.0;
        };
        let c_e = self
            .state
            .motor_matrix
            .get(key)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let ob = orig_span.as_bytes();
        let fb = fixed_span.as_bytes();
        let is_simple = (ob.len() <= 1 && fb.len() <= 1)
            || (ob.len() == 2 && fb.len() == 2 && ob[0] == fb[1] && ob[1] == fb[0]);
        let pi_0 = if is_simple { 0.02_f32 } else { 0.005_f32 };
        let num = c_e + KAPPA * pi_0;
        let den = (self.state.motor_total_n + KAPPA) * pi_0;
        let raw = LAMBDA * (num / den).ln();
        if raw.is_finite() {
            raw.clamp(-0.30, 0.25)
        } else {
            0.0
        }
    }

    pub fn set_active_lang(&mut self, lang: LangId) {
        self.active_lang = lang;
    }

    pub fn active_lang(&self) -> &LangId {
        &self.active_lang
    }

    pub fn compiled(&self) -> &CompiledRules {
        &self.compiled
    }

    pub fn scorer_config(&self) -> &ScorerConfig {
        &self.compiled.scorer_config
    }

    pub fn scorer_config_mut(&mut self) -> &mut ScorerConfig {
        &mut self.compiled.scorer_config
    }

    pub fn learning_config(&self) -> &LearningConfig {
        &self.compiled.learning
    }

    pub fn learning_config_mut(&mut self) -> &mut LearningConfig {
        &mut self.compiled.learning
    }

    pub fn record_skipped_if_logging(
        &mut self,
        lang: &str,
        prev_word: Option<&str>,
        orig: &str,
        fixed: &str,
        reason: &str,
    ) {
        if !self.compiled.diagnostics.event_log {
            return;
        }
        self.with_file_lock(|this| {
            this.sync_external_state_before_write();
            this.state.record_skipped(lang, prev_word, orig, fixed, reason);
            let _ = this.flush_state();
        });
    }

    pub fn state(&self) -> &LearnerState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut LearnerState {
        &mut self.state
    }

    pub fn to_toml_string(&self) -> String {
        self.doc.to_string()
    }

    pub fn rules_path(&self) -> Option<&Path> {
        self.rules_path.as_deref()
    }

    /// Adds an immediate session-level word shield (e.g. on `1x` Undo + Keep Verbatim).
    pub fn add_session_word_shield(&mut self, lang: &str, lower_word: &str) {
        self.add_session_word_shield_for_session(self.active_session_id, lang, lower_word);
    }

    /// Adds a session-level word shield isolated to `session_id` (`0` = global legacy slot).
    pub fn add_session_word_shield_for_session(
        &mut self,
        session_id: u64,
        lang: &str,
        lower_word: &str,
    ) {
        if session_id == 0 {
            self.session_shielded_words
                .insert((lang.to_string(), lower_word.to_string()));
        } else {
            self.slot_mut(session_id)
                .session_shielded_words
                .insert((lang.to_string(), lower_word.to_string()));
        }
    }

    /// Adds an immediate session-level pair block.
    pub fn add_session_pair_block(&mut self, typed_lower: &str, rejected_lower: &str) {
        let lang = self.active_lang.as_str().to_string();
        self.add_session_pair_block_for_session(
            self.active_session_id,
            &lang,
            typed_lower,
            rejected_lower,
        );
    }

    /// Adds a session-level pair block isolated to `(session_id, lang)`.
    pub fn add_session_pair_block_for_session(
        &mut self,
        session_id: u64,
        lang: &str,
        typed_lower: &str,
        rejected_lower: &str,
    ) {
        if session_id == 0 {
            self.session_blocked_pairs
                .insert((typed_lower.to_string(), rejected_lower.to_string()));
        } else {
            self.slot_mut(session_id).session_blocked_pairs.insert((
                lang.to_string(),
                typed_lower.to_string(),
                rejected_lower.to_string(),
            ));
        }
    }

    /// Reloads `rules.toml` and `learner_state.json` (plus sibling `lotus.conf`) from disk if modified externally.
    pub fn reload_if_modified(&mut self) {
        if self.lock_depth == 0 {
            let _ = self.flush_now();
        }
        self.reload_rules_if_modified();
        self.reload_state_if_modified();
        self.sync_external_lotus_conf();
        self.rebuild_undo_shielded_words();
    }

    fn reload_rules_if_modified(&mut self) {
        let Some(path) = self.rules_path.as_ref().cloned() else {
            return;
        };
        let current_stamp = FileStamp::of(&path);
        if current_stamp == self.last_rules_stamp {
            return;
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            match raw.parse::<DocumentMut>() {
                Ok(fresh_doc) => {
                    self.doc = fresh_doc;
                    self.compiled = Self::extract_compiled(&self.doc);
                    self.parse_locked = false;
                    self.parse_error = None;
                    self.last_rules_stamp = current_stamp;
                }
                Err(_) if self.lock_depth == 0 => {
                    self.with_file_lock(|this| {
                        this.sync_external_edits_before_write();
                    });
                }
                Err(err) => {
                    let _ = quarantine_corrupt_file(&path, raw.as_bytes(), false);
                    salvage_safety_flags_from_broken_toml(&raw, &mut self.compiled);
                    self.parse_locked = true;
                    self.parse_error = Some(err.to_string());
                    self.last_rules_stamp = current_stamp;
                }
            }
        }
    }

    fn reload_state_if_modified(&mut self) {
        let Some(path) = self.state_path.as_ref().cloned() else {
            return;
        };
        let current_stamp = FileStamp::of(&path);
        if current_stamp == self.last_state_stamp {
            return;
        }
        match fs::read(&path) {
            Ok(raw_bytes) if !raw_bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                match serde_json::from_slice::<LearnerState>(&raw_bytes) {
                    Ok(mut fresh_state) => {
                        fresh_state.migrate_legacy_unfixed_unknowns();
                        fresh_state.sanitize();
                        let merged = merge_learner_state_three_way(
                            &self.base_state,
                            &self.state,
                            &fresh_state,
                        );
                        self.base_state = fresh_state;
                        self.state = merged;
                        self.rebuild_undo_shielded_words();
                        self.last_state_stamp = current_stamp;
                    }
                    Err(_) if self.lock_depth == 0 => {
                        self.with_file_lock(|this| {
                            this.sync_external_state_before_write();
                        });
                    }
                    Err(_) => {
                        let _ = quarantine_corrupt_file(&path, &raw_bytes, true);
                        self.last_state_stamp = FileStamp::of(&path);
                    }
                }
            }
            Ok(_) => {
                self.last_state_stamp = current_stamp;
            }
            Err(_) if current_stamp.is_none() => {
                // External deletion of `learner_state.json`: reset in-memory state cleanly.
                self.state = LearnerState::default();
                self.base_state = LearnerState::default();
                self.last_state_stamp = None;
            }
            Err(_) => {}
        }
    }

    fn sync_external_lotus_conf(&mut self) {
        #[cfg(feature = "lang-vi")]
        {
            let Some(lp) = self.lotus_conf_path.as_ref() else {
                return;
            };
            let cur = FileStamp::of(lp);
            if cur != self.last_lotus_conf_stamp {
                self.lotus_options = match cur {
                    Some(_) => fs::read_to_string(lp)
                        .map(|s| LotusOptions::from_fcitx5_conf_str(&s))
                        .unwrap_or_default(),
                    None => LotusOptions::default(),
                };
                self.last_lotus_conf_stamp = cur;
            }
        }
    }

    pub fn state_path(&self) -> Option<&Path> {
        self.state_path.as_deref()
    }

    /// Reloads `rules.toml` from disk if modified externally (e.g. Syncthing or user editor) before writing.
    fn sync_external_edits_before_write(&mut self) {
        let Some(path) = self.rules_path.as_ref().cloned() else {
            return;
        };
        let current_stamp = FileStamp::of(&path);
        if current_stamp != self.last_rules_stamp {
            if let Ok(raw) = fs::read_to_string(&path) {
                match raw.parse::<DocumentMut>() {
                    Ok(fresh_doc) => {
                        self.doc = fresh_doc;
                        self.compiled = Self::extract_compiled(&self.doc);
                        self.parse_locked = false;
                        self.parse_error = None;
                        self.last_rules_stamp = current_stamp;
                    }
                    Err(err) => {
                        let _ = quarantine_corrupt_file(&path, raw.as_bytes(), false);
                        salvage_safety_flags_from_broken_toml(&raw, &mut self.compiled);
                        self.parse_locked = true;
                        self.parse_error = Some(err.to_string());
                        self.last_rules_stamp = current_stamp;
                    }
                }
            }
        }
    }

    pub(crate) fn sync_state_before_write(&mut self) {
        self.sync_external_state_before_write();
    }

    fn sync_external_state_before_write(&mut self) {
        let Some(path) = self.state_path.as_ref().cloned() else {
            return;
        };
        let current_stamp = FileStamp::of(&path);
        if current_stamp != self.last_state_stamp {
            match fs::read(&path) {
                Ok(raw_bytes) if !raw_bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                    match serde_json::from_slice::<LearnerState>(&raw_bytes) {
                        Ok(mut fresh_state) => {
                            fresh_state.migrate_legacy_unfixed_unknowns();
                            fresh_state.sanitize();
                            let merged = merge_learner_state_three_way(
                                &self.base_state,
                                &self.state,
                                &fresh_state,
                            );
                            self.base_state = fresh_state;
                            self.state = merged;
                            self.rebuild_undo_shielded_words();
                            self.last_state_stamp = current_stamp;
                        }
                        Err(_) => {
                            let _ = quarantine_corrupt_file(&path, &raw_bytes, true);
                            self.last_state_stamp = FileStamp::of(&path);
                        }
                    }
                }
                Ok(_) => {
                    self.last_state_stamp = current_stamp;
                }
                Err(_) if current_stamp.is_none() => {
                    // External deletion of `learner_state.json`: reset in-memory state cleanly.
                    self.state = LearnerState::default();
                    self.last_state_stamp = None;
                }
                Err(_) => {}
            }
        }
    }

    fn ensure_table_mut<'a>(item: &'a mut Item, section: &str) -> io::Result<&'a mut Table> {
        item.as_table_mut().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("[{section}] in rules.toml is not a table"),
            )
        })
    }

    fn validate_table_path(doc: &DocumentMut, path: &[&str]) -> io::Result<()> {
        let mut cur = doc.as_item();
        for (idx, &seg) in path.iter().enumerate() {
            let Some(tbl) = cur.as_table() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("[{}] in rules.toml is not a table", path[..idx].join(".")),
                ));
            };
            let Some(next) = tbl.get(seg) else {
                return Ok(());
            };
            if !next.is_table() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("[{}] in rules.toml is not a table", path[..=idx].join(".")),
                ));
            }
            cur = next;
        }
        Ok(())
    }

    /// Atomically overwrites `rules_path` with `preset`'s initial TOML under `.smartkey.lock`.
    pub fn overwrite_rules_preset(rules_path: &Path, preset: Preset) -> io::Result<()> {
        let parent = rules_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(parent)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(parent)?;

        let _lock = Self::acquire_lock_file_at(&parent.join(".smartkey.lock"))
            .ok_or_else(|| io::Error::other("failed to acquire .smartkey.lock"))?;
        atomic_write_bytes(rules_path, preset.initial_toml().as_bytes())
    }

    fn acquire_lock_file_at_result(lp: &Path) -> io::Result<fs::File> {
        if let Some(parent) = lp.parent().filter(|p| !p.as_os_str().is_empty()) {
            #[cfg(unix)]
            crate::event_log::ensure_private_owner_dir(parent)?;
            #[cfg(not(unix))]
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        if let Ok(meta) = fs::symlink_metadata(lp) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing non-regular or symlinked lock file: {}", lp.display()),
                ));
            }
        }
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(crate::event_log::unix_o_nofollow());
        }
        let file = opts.open(lp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.lock()?;
        Ok(file)
    }

    fn acquire_lock_file_at(lp: &Path) -> Option<fs::File> {
        Self::acquire_lock_file_at_result(lp).ok()
    }

    fn acquire_file_lock(&self) -> Option<fs::File> {
        if self.lock_depth > 0 {
            return None;
        }
        let lp = self.lock_path.as_ref()?;
        Self::acquire_lock_file_at(lp)
    }

    /// Executes `f` under an exclusive advisory file lock on `<config_dir>/.smartkey.lock`,
    /// returning an `io::Error` if the lock file cannot be safely opened or locked.
    pub fn try_with_file_lock<T>(&mut self, f: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        struct LockDepthGuard<'a> {
            store: &'a mut RuleStore,
            _file_guard: Option<fs::File>,
        }
        impl Drop for LockDepthGuard<'_> {
            fn drop(&mut self) {
                self.store.lock_depth = self.store.lock_depth.saturating_sub(1);
            }
        }
        if self.lock_depth == 0 && self.flush_policy == FlushPolicy::Deferred {
            let _ = self.flush_now();
        }
        let file_guard = if self.lock_depth == 0 {
            match self.lock_path.as_deref() {
                Some(lp) => Some(Self::acquire_lock_file_at_result(lp)?),
                None => None,
            }
        } else {
            None
        };
        self.lock_depth += 1;
        let guard = LockDepthGuard {
            store: self,
            _file_guard: file_guard,
        };
        f(guard.store)
    }

    /// Executes `f` under an exclusive advisory file lock on `<config_dir>/.smartkey.lock`.
    /// Re-entrant within the same `RuleStore` instance to avoid nested `flock` deadlocks.
    pub fn with_file_lock<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        struct LockDepthGuard<'a> {
            store: &'a mut RuleStore,
            _file_guard: Option<fs::File>,
        }
        impl Drop for LockDepthGuard<'_> {
            fn drop(&mut self) {
                self.store.lock_depth = self.store.lock_depth.saturating_sub(1);
            }
        }
        if self.lock_depth == 0 && self.flush_policy == FlushPolicy::Deferred {
            let _ = self.flush_now();
        }
        let file_guard = self.acquire_file_lock();
        self.lock_depth += 1;
        let guard = LockDepthGuard {
            store: self,
            _file_guard: file_guard,
        };
        f(guard.store)
    }

    pub fn flush_rules(&mut self) -> io::Result<()> {
        self.with_file_lock(|this| {
            if this.parse_locked {
                let detail = this.parse_error.as_deref().unwrap_or("unparseable TOML");
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "rules.toml has a syntax error and is write-locked to prevent data loss ({detail})"
                    ),
                ));
            }
            if let Some(path) = this.rules_path.as_ref().cloned() {
                let rendered = this.doc.to_string();
                atomic_write_bytes(&path, rendered.as_bytes())?;
                this.last_rules_stamp = FileStamp::of(&path);
            }
            Ok(())
        })
    }

    /// Updates `[settings].enabled` in `rules.toml` while preserving all comments.
    pub fn set_enabled(&mut self, enabled: bool) -> io::Result<()> {
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                return this.flush_rules();
            }
            let settings = Self::ensure_table_mut(
                this.doc.entry("settings").or_insert(Item::Table(Table::new())),
                "settings",
            )?;
            settings["enabled"] = toml_edit::value(enabled);
            this.compiled.enabled = enabled;
            this.flush_rules()
        })
    }

    /// Normalizes a plugin name (`"vi-lotus"`, `"vi_lotus"`, `"lotus"`, `"vi"`) to its canonical key.
    pub fn normalize_plugin_key(name: &str) -> Option<&'static str> {
        match name.trim().to_ascii_lowercase().as_str() {
            "vi-lotus" | "vi_lotus" | "lotus" | "fcitx5-lotus" | "vi" => Some("vi_lotus"),
            _ => None,
        }
    }

    pub fn is_plugin_enabled(&self, name: &str) -> Option<bool> {
        match Self::normalize_plugin_key(name)? {
            "vi_lotus" => Some(self.compiled.vi_lotus_enabled),
            _ => None,
        }
    }

    /// Updates `[plugins].<key>` in `rules.toml` while preserving all comments.
    pub fn set_plugin_enabled(&mut self, name: &str, enabled: bool) -> io::Result<bool> {
        let Some(key) = Self::normalize_plugin_key(name) else {
            return Ok(false);
        };
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let plugins = Self::ensure_table_mut(
                this.doc.entry("plugins").or_insert(Item::Table(Table::new())),
                "plugins",
            )?;
            plugins[key] = toml_edit::value(enabled);
            if key == "vi_lotus" {
                this.compiled.vi_lotus_enabled = enabled;
            }
            this.flush_rules()?;
            Ok(true)
        })
    }

    fn trim_core_lower(s: &str) -> String {
        s.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’')
            .to_lowercase()
    }

    pub fn stat_key_fix(lang: &str, typed_lower: &str) -> String {
        format!("fix:{lang}:{typed_lower}")
    }

    pub fn stat_key_ctx(prev_lower: &str, typed_lower: &str) -> String {
        format!("ctx:{prev_lower} {typed_lower}")
    }

    pub fn stat_key_word(lang: &str, word_lower: &str) -> String {
        format!("word:{lang}:{word_lower}")
    }

    pub fn stat_key_block(typed_lower: &str, rejected_lower: &str) -> String {
        format!("block:{typed_lower}->{rejected_lower}")
    }

    pub fn stat_key_pt(raw_ascii_lower: &str) -> String {
        format!("pt:{raw_ascii_lower}")
    }

    fn is_stat_word_active(&self, key: &str) -> bool {
        let Some(rest) = key.strip_prefix("word:") else {
            return true;
        };
        let Some((lang, word)) = rest.split_once(':') else {
            return false;
        };
        if lang == "en" {
            self.compiled.personal_dict.contains(word)
        } else {
            self.compiled
                .lang_personal_dict
                .get(lang)
                .is_some_and(|s| s.contains(word))
        }
    }

    fn merge_pending_personal_hits(&mut self) {
        if self.pending_personal_hits.is_empty() {
            return;
        }
        let drained: Vec<(String, (u32, u64))> = std::mem::take(&mut self.pending_personal_hits)
            .into_iter()
            .collect();
        for (key, (delta, ts)) in drained {
            if delta == 0 || !self.is_stat_word_active(&key) {
                continue;
            }
            let entry = self
                .state
                .rule_stats
                .entry(key)
                .or_insert_with(|| RuleStat {
                    origin: RuleOrigin::Manual,
                    created_epoch_ms: ts,
                    last_hit_epoch_ms: None,
                    hits: 0,
                });
            entry.hits = entry.hits.saturating_add(delta);
            entry.last_hit_epoch_ms = Some(entry.last_hit_epoch_ms.map_or(ts, |prev| prev.max(ts)));
        }
    }

    fn upsert_rule_stat_in_memory(
        &mut self,
        key: String,
        origin: RuleOrigin,
        reset_hits_if_changed: bool,
    ) {
        let now = current_epoch_ms();
        match self.state.rule_stats.get_mut(&key) {
            Some(existing) => {
                if reset_hits_if_changed {
                    existing.origin = origin;
                    existing.created_epoch_ms = now;
                    existing.last_hit_epoch_ms = None;
                    existing.hits = 0;
                } else if origin == RuleOrigin::Manual
                    || (existing.origin == RuleOrigin::Untouched3x
                        && origin == RuleOrigin::ManualFix2x)
                {
                    existing.origin = origin;
                }
            }
            None => {
                self.state.rule_stats.insert(
                    key,
                    RuleStat {
                        origin,
                        created_epoch_ms: now,
                        last_hit_epoch_ms: None,
                        hits: 0,
                    },
                );
            }
        }
    }

    fn record_rule_hit_by_key(&mut self, key: String, now: u64) {
        let entry = self
            .state
            .rule_stats
            .entry(key)
            .or_insert_with(|| RuleStat {
                origin: RuleOrigin::Manual,
                created_epoch_ms: now,
                last_hit_epoch_ms: None,
                hits: 0,
            });
        entry.hits = entry.hits.saturating_add(1);
        entry.last_hit_epoch_ms = Some(now);
    }

    fn record_rule_hit_from_autocorrect(
        &mut self,
        prev_word: Option<&str>,
        typed: &str,
        applied: &str,
        kind: MatchKind,
    ) {
        let typed_core = Self::trim_core_lower(typed);
        let now = current_epoch_ms();
        match kind {
            MatchKind::UserCorrectionRule => {
                if typed_core.is_empty() {
                    return;
                }
                let lang = self.active_lang.as_str();
                if self
                    .compiled
                    .lang_corrections
                    .get(lang)
                    .is_some_and(|m| m.contains_key(&typed_core))
                {
                    self.record_rule_hit_by_key(Self::stat_key_fix(lang, &typed_core), now);
                } else if (lang == "en" || lang.is_empty())
                    && self.compiled.corrections.contains_key(&typed_core)
                {
                    self.record_rule_hit_by_key(Self::stat_key_fix("en", &typed_core), now);
                }
            }
            MatchKind::UserContextRule => {
                let Some(prev_raw) = prev_word else {
                    return;
                };
                let prev_core = Self::trim_core_lower(prev_raw);
                if prev_core.is_empty() || typed_core.is_empty() {
                    return;
                }
                if self
                    .compiled
                    .context_corrections
                    .contains_key(&(prev_core.clone(), typed_core.clone()))
                {
                    self.record_rule_hit_by_key(Self::stat_key_ctx(&prev_core, &typed_core), now);
                }
            }
            MatchKind::PersonalDict => {
                let applied_core = Self::trim_core_lower(applied);
                if applied_core.is_empty() {
                    return;
                }
                let lang = self.active_lang.as_str();
                if lang != "en"
                    && self
                        .compiled
                        .lang_personal_dict
                        .get(lang)
                        .is_some_and(|s| s.contains(&applied_core))
                {
                    self.record_rule_hit_by_key(Self::stat_key_word(lang, &applied_core), now);
                } else if self.compiled.personal_dict.contains(&applied_core) {
                    self.record_rule_hit_by_key(Self::stat_key_word("en", &applied_core), now);
                }
            }
            _ => {}
        }
    }

    /// Buffers a personal-dict word usage increment in memory (zero disk I/O per committed word).
    /// Non-personal dictionary words are ignored immediately.
    pub fn record_personal_word_use(&mut self, lang: &LangId, lower_word: &str) {
        let key = if lang.as_str() != "en"
            && self
                .compiled
                .lang_personal_dict
                .get(lang.as_str())
                .is_some_and(|s| s.contains(lower_word))
        {
            Self::stat_key_word(lang.as_str(), lower_word)
        } else if self.compiled.personal_dict.contains(lower_word) {
            Self::stat_key_word("en", lower_word)
        } else {
            return;
        };
        let now = current_epoch_ms();
        let entry = self.pending_personal_hits.entry(key).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now;
    }

    /// Computes `(ConfidenceTier, stat, effective_hits, undo_or_demote_strikes)` for an active rule key.
    pub fn classify_rule_confidence(
        &self,
        key: &str,
    ) -> (ConfidenceTier, Option<&RuleStat>, u32, u32) {
        let stat = self.state.rule_stats.get(key);
        let pending_delta = self
            .pending_personal_hits
            .get(key)
            .map(|(d, _)| *d)
            .unwrap_or(0);
        let effective_hits = stat
            .map(|s| s.hits)
            .unwrap_or(0)
            .saturating_add(pending_delta);

        let strikes = if let Some(rest) = key.strip_prefix("word:") {
            if let Some((lang, w)) = rest.split_once(':') {
                self.state
                    .staged_undo_keep
                    .get(&format!("demote:{lang}:{w}"))
                    .copied()
                    .unwrap_or(0)
            } else {
                0
            }
        } else if let Some(rest) = key.strip_prefix("fix:") {
            if let Some((lang, typed)) = rest.split_once(':') {
                let rep = if lang == "en" {
                    self.compiled.corrections.get(typed)
                } else {
                    self.compiled
                        .lang_corrections
                        .get(lang)
                        .and_then(|m| m.get(typed))
                };
                rep.and_then(|r| {
                    self.state
                        .undo_counts
                        .get(&format!("{typed}->{}", r.to_lowercase()))
                        .copied()
                })
                .unwrap_or(0)
            } else {
                0
            }
        } else if let Some(rest) = key.strip_prefix("ctx:") {
            if let Some((prev, typed)) = rest.split_once(' ') {
                self.compiled
                    .context_corrections
                    .get(&(prev.to_string(), typed.to_string()))
                    .and_then(|r| {
                        self.state
                            .undo_counts
                            .get(&format!("{typed}->{}", r.to_lowercase()))
                            .copied()
                    })
                    .unwrap_or(0)
            } else {
                0
            }
        } else {
            0
        };

        if let Some(w) = key.strip_prefix("word:en:") {
            if self.compiled.pinned.contains(w) {
                return (ConfidenceTier::Manual, stat, effective_hits, strikes);
            }
        }

        let tier = match stat {
            None => {
                if strikes > 0 {
                    ConfidenceTier::Suspect
                } else {
                    ConfidenceTier::Manual
                }
            }
            Some(s) => {
                if s.origin == RuleOrigin::Manual {
                    ConfidenceTier::Manual
                } else if strikes > 0 {
                    ConfidenceTier::Suspect
                } else if effective_hits >= 3 {
                    ConfidenceTier::Confirmed
                } else if s.origin == RuleOrigin::Untouched3x && effective_hits == 0 {
                    ConfidenceTier::Suspect
                } else {
                    ConfidenceTier::Provisional
                }
            }
        };
        (tier, stat, effective_hits, strikes)
    }

    #[inline]
    fn should_flush_passive_state(&self) -> bool {
        self.compiled.learning.mode != LearningMode::Off || self.compiled.diagnostics.event_log
    }

    /// Flushes `learner_state.json` only when in-memory personal-word hit increments are pending.
    pub fn flush_dirty_state(&mut self) -> io::Result<()> {
        if self.pending_personal_hits.is_empty() || !self.should_flush_passive_state() {
            return Ok(());
        }
        if self.flush_policy == FlushPolicy::Deferred && self.flush_worker.is_some() {
            return self.flush_state();
        }
        self.with_file_lock(|this| {
            this.sync_external_state_before_write();
            this.flush_state()
        })
    }

    pub fn flush_state(&mut self) -> io::Result<()> {
        self.merge_pending_personal_hits();
        self.state.sanitize();
        if self.flush_policy == FlushPolicy::Deferred && self.lock_depth == 0 {
            if let Some(worker) = self.flush_worker.as_ref() {
                let base = std::mem::replace(&mut self.base_state, self.state.clone());
                worker.enqueue(base, self.state.clone());
                return Ok(());
            }
        }
        if self.flush_policy == FlushPolicy::Deferred && self.lock_depth > 0 {
            let _ = self.flush_now();
        }
        self.with_file_lock(|this| {
            if let Some(path) = this.state_path.as_ref().cloned() {
                if FileStamp::of(&path) != this.last_state_stamp && path.exists() {
                    let (mut merged, stamp) =
                        FlushWorker::flush_one_unlocked(&path, &this.base_state, &this.state)?;
                    merged.sanitize();
                    this.state = merged.clone();
                    this.base_state = merged;
                    this.last_state_stamp = stamp;
                    this.rebuild_undo_shielded_words();
                } else {
                    let json = serde_json::to_vec(&this.state).map_err(io::Error::other)?;
                    atomic_write_bytes(&path, &json)?;
                    this.last_state_stamp = FileStamp::of(&path);
                    this.base_state = this.state.clone();
                }
            }
            Ok(())
        })
    }

    pub fn log_autocorrect_applied(&mut self, typed: &str, applied: &str, kind: MatchKind) {
        self.log_autocorrect_applied_with_context(None, typed, applied, kind);
    }

    pub fn log_autocorrect_applied_with_context(
        &mut self,
        prev_word: Option<&str>,
        typed: &str,
        applied: &str,
        kind: MatchKind,
    ) {
        self.with_file_lock(|this| {
            if !this.should_flush_passive_state() {
                return;
            }
            this.sync_external_state_before_write();
            this.record_rule_hit_from_autocorrect(prev_word, typed, applied, kind);
            let key = format!("{}->{}", typed.to_lowercase(), applied.to_lowercase());
            let total_count = {
                let e = this.state.applied_counts.entry(key).or_insert(0);
                *e = e.saturating_add(1);
                *e
            };
            let ev = DiagnosticEvent::AutocorrectApplied {
                typed: typed.to_string(),
                applied: applied.to_string(),
                kind,
                total_count,
            };
            this.record_event_only(&ev);
            this.state.push_event(ev);
            let _ = this.flush_state();
        });
    }

    pub fn log_backspace_undo(&mut self, typed: &str, rejected: &str, resolution: UndoResolution) {
        self.with_file_lock(|this| {
            if !this.should_flush_passive_state() {
                return;
            }
            this.sync_external_state_before_write();
            let key = format!("{}->{}", typed.to_lowercase(), rejected.to_lowercase());
            let undo_count = {
                let e = this.state.undo_counts.entry(key).or_insert(0);
                *e = e.saturating_add(1);
                *e
            };
            let is_triggered = matches!(resolution, UndoResolution::Triggered);
            let ev = DiagnosticEvent::BackspaceUndo {
                typed: typed.to_string(),
                rejected: rejected.to_string(),
                resolution,
                undo_count,
            };
            if !is_triggered {
                this.record_event_only(&ev);
            }
            this.state.push_event(ev);
            let _ = this.flush_state();
        });
    }

    /// Updates the most recent `Triggered` `BackspaceUndo` entry in place once the user finishes
    /// keeping, editing, self-confirming, or erasing the restored word.
    pub fn resolve_pending_undo_log(
        &mut self,
        typed: &str,
        rejected: &str,
        resolution: UndoResolution,
    ) {
        self.with_file_lock(|this| {
            if !this.should_flush_passive_state() {
                return;
            }
            this.sync_external_state_before_write();
            let mut resolved_count = None;
            if let Some(DiagnosticEvent::BackspaceUndo {
                typed: t,
                rejected: r,
                resolution: res_slot,
                undo_count,
            }) = this.state.recent_events.iter_mut().rev().find(|ev| {
                matches!(
                    ev,
                    DiagnosticEvent::BackspaceUndo {
                        resolution: UndoResolution::Triggered,
                        ..
                    }
                )
            }) {
                if t == typed && r == rejected {
                    *res_slot = resolution.clone();
                    resolved_count = Some(*undo_count);
                }
            }
            if let Some(undo_count) = resolved_count {
                let _ = this.flush_state();
                let ev = DiagnosticEvent::BackspaceUndo {
                    typed: typed.to_string(),
                    rejected: rejected.to_string(),
                    resolution,
                    undo_count,
                };
                this.record_event_only(&ev);
                return;
            }
            this.log_backspace_undo(typed, rejected, resolution);
        });
    }

    pub fn record_space_habit(&mut self, habit: SpaceHabitKind) -> u32 {
        self.with_file_lock(|this| {
            if !this.should_flush_passive_state() {
                return match habit {
                    SpaceHabitKind::MissedSpace => this.state.space_habits.missed_space,
                    SpaceHabitKind::LateSpace => this.state.space_habits.late_space,
                    SpaceHabitKind::EarlySpace => this.state.space_habits.early_space,
                    SpaceHabitKind::ExtraSpace => this.state.space_habits.extra_space,
                };
            }
            this.sync_external_state_before_write();
            let slot = match habit {
                SpaceHabitKind::MissedSpace => &mut this.state.space_habits.missed_space,
                SpaceHabitKind::LateSpace => &mut this.state.space_habits.late_space,
                SpaceHabitKind::EarlySpace => &mut this.state.space_habits.early_space,
                SpaceHabitKind::ExtraSpace => &mut this.state.space_habits.extra_space,
            };
            *slot = slot.saturating_add(1);
            let count = *slot;
            let _ = this.flush_state();
            count
        })
    }

    pub fn record_space_fix_undo(&mut self) -> u32 {
        self.with_file_lock(|this| {
            if !this.should_flush_passive_state() {
                return this.state.space_habits.space_fix_undos;
            }
            this.sync_external_state_before_write();
            let slot = &mut this.state.space_habits.space_fix_undos;
            *slot = slot.saturating_add(1);
            let count = *slot;
            let _ = this.flush_state();
            count
        })
    }

    pub fn log_manual_backspace_fix(&mut self, orig: &str, fixed: &str, outcome: &str) {
        let orig_t = orig.trim();
        let fixed_t = fixed.trim();
        let orig_l = orig_t.to_lowercase();
        let fixed_l = fixed_t.to_lowercase();
        if orig_t.is_empty() || fixed_t.is_empty() || orig_t == fixed_t {
            return;
        }
        self.with_file_lock(|this| {
            if !this.should_flush_passive_state() {
                return;
            }
            this.sync_external_state_before_write();
            let key = if orig_l == fixed_l {
                format!("{orig_t}->{fixed_t}")
            } else {
                format!("{orig_l}->{fixed_l}")
            };
            let attempt_count = {
                let e = this.state.manual_fix_counts.entry(key).or_insert(0);
                *e = e.saturating_add(1);
                *e
            };
            let ev = DiagnosticEvent::ManualBackspaceFix {
                orig: orig_t.to_string(),
                fixed: fixed_t.to_string(),
                outcome: outcome.to_string(),
                attempt_count,
            };
            this.record_event_only(&ev);
            this.state.push_event(ev);
            let _ = this.flush_state();
        });
    }

    pub fn log_unfixed_unknown(
        &mut self,
        word: &str,
        best_candidate: Option<&str>,
        best_score: f32,
        threshold: f32,
    ) {
        if !self.compiled.diagnostics.event_log {
            return;
        }
        let word_t = word.trim();
        let word_l = word_t.to_lowercase();
        if word_l.is_empty() {
            return;
        }
        self.with_file_lock(|this| {
            this.sync_external_state_before_write();
            let total_count = {
                let e = this
                    .state
                    .unfixed_unknown_counts
                    .entry(word_l.clone())
                    .or_insert(0);
                *e = e.saturating_add(1);
                *e
            };
            let ev = DiagnosticEvent::UnfixedUnknown {
                word: word_t.to_string(),
                best_candidate: best_candidate.map(str::to_string),
                best_score,
                threshold,
                total_count,
            };
            this.record_event_only(&ev);
            this.state.push_event(ev);
            let _ = this.flush_state();
        });
    }

    /// Reverts the tentative `log_unfixed_unknown` counter and trailing diagnostic event when the user
    /// immediately backspaces into or deletes a just-committed unknown word.
    pub fn cancel_pending_unfixed_unknown(&mut self, word: &str) {
        let word_trimmed = word.trim();
        let word_l = word_trimmed.to_lowercase();
        if word_l.is_empty() {
            return;
        }
        self.with_file_lock(|this| {
            if !this.should_flush_passive_state() {
                return;
            }
            this.sync_external_state_before_write();
            if let Some(cnt) = this.state.unfixed_unknown_counts.get_mut(&word_l) {
                if *cnt <= 1 {
                    this.state.unfixed_unknown_counts.remove(&word_l);
                } else {
                    *cnt -= 1;
                }
            }
            if let Some(pos) = this.state.recent_events.iter().rposition(|ev| {
                matches!(
                    ev,
                    DiagnosticEvent::UnfixedUnknown { word: w, .. }
                        if w.eq_ignore_ascii_case(word_trimmed) || w.to_lowercase() == word_l
                )
            }) {
                this.state.recent_events.remove(pos);
            }
            let _ = this.flush_state();
        });
    }

    pub fn log_real_word_declined(
        &mut self,
        word: &str,
        prev: &str,
        candidate: &str,
        candidate_score: f32,
        typed_score: f32,
    ) {
        let ev = DiagnosticEvent::RealWordDeclined {
            word: word.to_string(),
            prev: prev.to_string(),
            candidate: candidate.to_string(),
            candidate_score,
            typed_score,
        };
        self.record_event_only(&ev);
    }

    pub fn log_app_bypass(&mut self, app: &str, profile: AppProfile, reason: &str) {
        let ev = DiagnosticEvent::AppBypass {
            app: app.to_string(),
            profile,
            reason: reason.to_string(),
        };
        self.record_event_only(&ev);
    }

    pub fn log_word_unchanged(&mut self, word: &str, reason: MatchKind) {
        let ev = DiagnosticEvent::WordUnchanged {
            word: word.to_string(),
            reason,
        };
        self.record_event_only(&ev);
    }

    pub fn log_rule_learned(&mut self, rule: &str, stage: &str, previous: Option<String>) {
        let ev = DiagnosticEvent::RuleLearned {
            rule: rule.to_string(),
            stage: stage.to_string(),
            previous,
        };
        self.record_event_only(&ev);
    }

    /// Logs a dictionary pack notice (`"legacy_pack_ignored"` / `"invalid_pack_ignored"`) to
    /// the JSONL event log only (never into `learner_state.json::recent_events`). If `log_dir`
    /// is not yet configured (e.g. startup before `set_log_dir`), buffers it until `set_log_dir`.
    pub fn log_pack_notice(&mut self, notice: &str, detail: &str) {
        if self.event_log.dir().is_some() {
            let ev = DiagnosticEvent::PackNotice {
                notice: notice.to_string(),
                detail: detail.to_string(),
            };
            self.record_event_only(&ev);
        } else {
            self.pending_pack_notices
                .push((notice.to_string(), detail.to_string()));
        }
    }

    fn format_provenance_comment(&self, label: &str, previous: Option<&str>) -> String {
        let d = date_string(current_epoch_ms());
        let app_part = self
            .event_log
            .app()
            .filter(|a| !a.is_empty())
            .map(|a| format!(" ({a})"))
            .unwrap_or_default();
        let was_part = previous
            .map(|old| format!(" — was: {old:?}"))
            .unwrap_or_default();
        format!(" # {label} {d}{app_part}{was_part}")
    }

    pub fn clear_diagnostic_logs(&mut self) -> io::Result<()> {
        self.with_file_lock(|this| {
            this.sync_external_state_before_write();
            this.state.applied_counts.clear();
            this.state.undo_counts.clear();
            this.state.manual_fix_counts.clear();
            this.state.untouched_unknowns.clear();
            this.state.unfixed_unknown_counts.clear();
            this.state.staged_personal_canonical.clear();
            this.state
                .staged_timestamps_ms
                .retain(|k, _| !k.starts_with("unk:"));
            this.state.recent_events.clear();
            this.state.skipped_edits.clear();
            // Deliberately preserve `self.state.rule_stats` so `smartkey logs clear` never resets
            // rule age/hit counters needed by `smartkey rules prune` and confidence tiers.
            this.flush_state()
        })
    }

    /// Removes one staged candidate entry from `learner_state.json` and flushes atomically.
    pub fn dismiss_staged_entry(&mut self, queue: &str, key: &str) -> io::Result<bool> {
        self.with_file_lock(|this| {
            this.sync_external_state_before_write();
            let removed = match queue {
                "fix" | "case_fix" => {
                    this.state
                        .staged_timestamps_ms
                        .remove(&format!("corr:{key}"));
                    this.state.staged_corrections.remove(key).is_some()
                }
                "context" => {
                    this.state
                        .staged_timestamps_ms
                        .remove(&format!("ctx:{key}"));
                    this.state.staged_context.remove(key).is_some()
                }
                "untouched_word" | "case_upgrade" => {
                    this.state
                        .staged_timestamps_ms
                        .remove(&format!("unk:{key}"));
                    let r1 = this.state.untouched_unknowns.remove(key).is_some();
                    let r2 = this.state.staged_personal_canonical.remove(key).is_some();
                    r1 || r2
                }
                "telex_passthrough" => {
                    this.state.staged_timestamps_ms.remove(&format!("pt:{key}"));
                    this.state
                        .staged_timestamps_ms
                        .remove(&format!("ptrep:{key}"));
                    let r1 = this.state.staged_telex_passthrough.remove(key).is_some();
                    let r2 = this.state.staged_telex_repairs.remove(key).is_some();
                    r1 || r2
                }
                _ => false,
            };
            if removed {
                this.flush_state()?;
            }
            Ok(removed)
        })
    }

    /// Permanently adds `(typed, rejected)` to `blocklist` in `rules.toml` (comment-preserving),
    /// and removes any learned `[corrections]` entry that mapped `typed_lower -> rejected_lower`.
    pub fn add_permanent_block(&mut self, typed_lower: &str, rejected_lower: &str) {
        self.add_permanent_block_with_origin(typed_lower, rejected_lower, RuleOrigin::UndoReject);
    }

    pub fn add_permanent_block_with_origin(
        &mut self,
        typed_lower: &str,
        rejected_lower: &str,
        origin: RuleOrigin,
    ) {
        let _ = self.try_add_permanent_block_with_origin(typed_lower, rejected_lower, origin);
    }

    fn try_add_permanent_block_with_origin(
        &mut self,
        typed_lower: &str,
        rejected_lower: &str,
        origin: RuleOrigin,
    ) -> io::Result<()> {
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.session_blocked_pairs
                    .insert((typed_lower.to_string(), rejected_lower.to_string()));
                return Ok(());
            }
            let mut modified = false;
            let mut state_changed = false;

            let can_delete_fix = |state: &LearnerState, lang_id: &str| {
                !origin.is_machine_learned()
                    || state
                        .rule_stats
                        .get(&Self::stat_key_fix(lang_id, typed_lower))
                        .is_some_and(|s| s.origin.is_machine_learned())
            };

            if can_delete_fix(&this.state, "en")
                && this.compiled.corrections.get(typed_lower).is_some_and(|t| {
                    t.eq_ignore_ascii_case(rejected_lower) || t.to_lowercase() == rejected_lower
                })
            {
                this.compiled.corrections.remove(typed_lower);
                if let Some(tbl) = this.doc.get_mut("corrections").and_then(Item::as_table_mut) {
                    tbl.remove(typed_lower);
                }
                this.state
                    .rule_stats
                    .remove(&Self::stat_key_fix("en", typed_lower));
                modified = true;
                state_changed = true;
            }

            let matching_lang_keys: Vec<String> = this
                .compiled
                .lang_corrections
                .iter()
                .filter(|(lang_key, map)| {
                    can_delete_fix(&this.state, lang_key)
                        && map
                            .get(typed_lower)
                            .is_some_and(|t| t.to_lowercase() == rejected_lower)
                })
                .map(|(lang_key, _)| lang_key.clone())
                .collect();
            for lang_key in matching_lang_keys {
                if let Some(map) = this.compiled.lang_corrections.get_mut(&lang_key) {
                    map.remove(typed_lower);
                }
                if let Some(corr_tbl) = this
                    .doc
                    .get_mut("lang")
                    .and_then(Item::as_table_mut)
                    .and_then(|t| t.get_mut(lang_key.as_str()))
                    .and_then(Item::as_table_mut)
                    .and_then(|t| t.get_mut("corrections"))
                    .and_then(Item::as_table_mut)
                {
                    corr_tbl.remove(typed_lower);
                }
                this.state
                    .rule_stats
                    .remove(&Self::stat_key_fix(&lang_key, typed_lower));
                modified = true;
                state_changed = true;
            }

            let matching_ctx_prevs: Vec<String> = this
                .compiled
                .context_corrections
                .iter()
                .filter(|((prev, orig), target)| {
                    orig == typed_lower
                        && target.to_lowercase() == rejected_lower
                        && (!origin.is_machine_learned()
                            || this
                                .state
                                .rule_stats
                                .get(&Self::stat_key_ctx(prev, orig))
                                .is_some_and(|s| s.origin.is_machine_learned()))
                })
                .map(|((prev, _), _)| prev.clone())
                .collect();
            for prev in matching_ctx_prevs {
                if this.remove_context_correction_entry(&prev, typed_lower) {
                    this.state
                        .rule_stats
                        .remove(&Self::stat_key_ctx(&prev, typed_lower));
                    modified = true;
                    state_changed = true;
                }
            }

            let pair_suffix = format!(":{typed_lower}->{rejected_lower}");
            let ctx_suffix = format!("|{typed_lower}->{rejected_lower}");
            let dead_corr: Vec<String> = this
                .state
                .staged_corrections
                .keys()
                .filter(|k| k.ends_with(&pair_suffix))
                .cloned()
                .collect();
            for k in dead_corr {
                this.state.staged_corrections.remove(&k);
                this.state.staged_timestamps_ms.remove(&format!("corr:{k}"));
                state_changed = true;
            }
            let dead_ctx: Vec<String> = this
                .state
                .staged_context
                .keys()
                .filter(|k| k.ends_with(&ctx_suffix))
                .cloned()
                .collect();
            for k in dead_ctx {
                this.state.staged_context.remove(&k);
                this.state.staged_timestamps_ms.remove(&format!("ctx:{k}"));
                state_changed = true;
            }

            let pair = (typed_lower.to_string(), rejected_lower.to_string());
            let inserted = this.compiled.blocklist.insert(pair);
            this.compiled.scoped_blocklist.insert((
                None,
                typed_lower.to_string(),
                rejected_lower.to_string(),
            ));
            this.rebuild_undo_shielded_words();
            if inserted {
                if !this.doc.contains_key("blocklist") {
                    this.doc["blocklist"] = Item::Value(Value::Array(Array::new()));
                }
                if let Some(arr) = this.doc["blocklist"].as_array_mut() {
                    let mut tbl = InlineTable::new();
                    tbl.insert("typed", Value::from(typed_lower));
                    tbl.insert("rejected", Value::from(rejected_lower));
                    arr.push_formatted(Value::InlineTable(tbl));
                } else if let Some(arr) = this.doc["blocklist"].as_array_of_tables_mut() {
                    let mut tbl = Table::new();
                    tbl.insert("typed", Item::Value(Value::from(typed_lower)));
                    tbl.insert("rejected", Item::Value(Value::from(rejected_lower)));
                    arr.push(tbl);
                }
                this.upsert_rule_stat_in_memory(
                    Self::stat_key_block(typed_lower, rejected_lower),
                    origin,
                    true,
                );
                modified = true;
                state_changed = true;
            } else if origin == RuleOrigin::Manual {
                this.upsert_rule_stat_in_memory(
                    Self::stat_key_block(typed_lower, rejected_lower),
                    RuleOrigin::Manual,
                    false,
                );
                state_changed = true;
            }
            if modified {
                this.flush_rules()?;
            }
            if state_changed {
                this.flush_state()?;
            }
            if inserted && origin.is_machine_learned() {
                this.log_rule_learned(
                    &format!("block:{typed_lower}->{rejected_lower}"),
                    "block_permanent",
                    None,
                );
            }
            Ok(())
        })
    }

    /// Returns true if `lower_word` is explicitly stored in `[lang.<id>].personal_dict`
    /// (without falling through to global English `personal_dict`), preventing English homographs
    /// from blocking Vietnamese Telex typo rescue unless explicitly added under `[lang.vi]`.
    pub fn is_lang_only_personal_word(&self, lang: &str, lower_word: &str) -> bool {
        if self
            .session_shielded_words
            .contains(&(lang.to_string(), lower_word.to_string()))
        {
            return true;
        }
        self.compiled
            .lang_personal_dict
            .get(lang)
            .is_some_and(|s| s.contains(lower_word))
    }

    /// Returns true if `lower_word` is explicitly stored in `personal_dict` (excluding session shields).
    pub fn is_explicit_personal_word(&self, lang: &LangId, lower_word: &str) -> bool {
        if lang.as_str() != "en"
            && self
                .compiled
                .lang_personal_dict
                .get(lang.as_str())
                .is_some_and(|s| s.contains(lower_word))
        {
            return true;
        }
        self.compiled.personal_dict.contains(lower_word)
    }

    /// Permanently adds `word` to `personal_dict` (or `[lang.<id>].personal_dict` for non-English),
    /// preserving canonical casing (`"Hyprland"`, `"PyTorch"`, `"FastAPI"`).
    pub fn add_personal_word(&mut self, lang: &LangId, word: &str) {
        self.add_personal_word_with_stage(lang, word, "personal_graduated");
    }

    fn origin_for_personal_stage(stage: &str) -> RuleOrigin {
        match stage {
            "manual_cli" => RuleOrigin::Manual,
            "undo_keep_2x" => RuleOrigin::UndoReject,
            "untouched_3x" | "personal_graduated" => RuleOrigin::Untouched3x,
            _ => RuleOrigin::ManualFix2x,
        }
    }

    pub fn add_personal_word_with_stage(&mut self, lang: &LangId, word: &str, stage: &str) {
        let _ = self.try_add_personal_word_with_stage(lang, word, stage);
    }

    fn try_add_personal_word_with_stage(
        &mut self,
        lang: &LangId,
        word: &str,
        stage: &str,
    ) -> io::Result<()> {
        let word_trimmed = word.trim();
        let word_lower = word_trimmed.to_lowercase();
        if word_lower.is_empty() {
            return Ok(());
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.session_shielded_words
                    .insert((lang.as_str().to_string(), word_lower));
                return Ok(());
            }
            if stage != "undo_keep_2x" {
                this.session_shielded_words
                    .remove(&(lang.as_str().to_string(), word_lower.clone()));
            }
            let origin = Self::origin_for_personal_stage(stage);
            let stat_key = Self::stat_key_word(lang.as_str(), &word_lower);

            if lang.as_str() == "en" {
                let is_new = this.compiled.personal_dict.insert(word_lower.clone());
                if !is_new {
                    // Upgrade canonical casing if previously lowercase and now explicitly cased
                    if word_trimmed.chars().any(char::is_uppercase)
                        && this
                            .compiled
                            .personal_dict_canonical
                            .get(&word_lower)
                            .is_none_or(|c| c != word_trimmed)
                    {
                        let prev_canon = this
                            .compiled
                            .personal_dict_canonical
                            .insert(word_lower.clone(), word_trimmed.to_string());
                        if let Some(arr) = this
                            .doc
                            .get_mut("personal_dict")
                            .and_then(Item::as_array_mut)
                        {
                            for item in arr.iter_mut() {
                                if item
                                    .as_str()
                                    .is_some_and(|s| s.to_lowercase() == word_lower)
                                {
                                    *item = Value::from(word_trimmed);
                                }
                            }
                        }
                        this.upsert_rule_stat_in_memory(stat_key, origin, false);
                        this.flush_rules()?;
                        this.flush_state()?;
                        if origin.is_machine_learned() {
                            this.log_rule_learned(
                                &format!("personal_dict:{word_trimmed}"),
                                stage,
                                prev_canon,
                            );
                        }
                    } else if origin == RuleOrigin::Manual {
                        this.upsert_rule_stat_in_memory(stat_key, RuleOrigin::Manual, false);
                        this.flush_state()?;
                    }
                    return Ok(());
                }
                this.compiled
                    .personal_dict_canonical
                    .insert(word_lower.clone(), word_trimmed.to_string());
                if !this.doc.contains_key("personal_dict") {
                    this.doc["personal_dict"] = Item::Value(Value::Array(Array::new()));
                }
                if let Some(arr) = this.doc["personal_dict"].as_array_mut() {
                    arr.push(word_trimmed);
                }
            } else {
                if Self::validate_table_path(&this.doc, &["lang", lang.as_str()]).is_err() {
                    return Ok(());
                }
                let set = this
                    .compiled
                    .lang_personal_dict
                    .entry(lang.as_str().to_string())
                    .or_default();
                let is_new = set.insert(word_lower.clone());
                let canon_map = this
                    .compiled
                    .lang_personal_dict_canonical
                    .entry(lang.as_str().to_string())
                    .or_default();
                if !is_new {
                    if word_trimmed.chars().any(char::is_uppercase)
                        && canon_map.get(&word_lower).is_none_or(|c| c != word_trimmed)
                    {
                        let prev_canon =
                            canon_map.insert(word_lower.clone(), word_trimmed.to_string());
                        if let Some(arr) = this
                            .doc
                            .get_mut("lang")
                            .and_then(Item::as_table_mut)
                            .and_then(|t| t.get_mut(lang.as_str()))
                            .and_then(Item::as_table_mut)
                            .and_then(|t| t.get_mut("personal_dict"))
                            .and_then(Item::as_array_mut)
                        {
                            for item in arr.iter_mut() {
                                if item
                                    .as_str()
                                    .is_some_and(|s| s.to_lowercase() == word_lower)
                                {
                                    *item = Value::from(word_trimmed);
                                }
                            }
                        }
                        this.upsert_rule_stat_in_memory(stat_key, origin, false);
                        this.flush_rules()?;
                        this.flush_state()?;
                        if origin.is_machine_learned() {
                            this.log_rule_learned(
                                &format!("personal_dict:{word_trimmed}"),
                                stage,
                                prev_canon,
                            );
                        }
                    } else if origin == RuleOrigin::Manual {
                        this.upsert_rule_stat_in_memory(stat_key, RuleOrigin::Manual, false);
                        this.flush_state()?;
                    }
                    return Ok(());
                }
                let Ok(lang_root) = Self::ensure_table_mut(
                    this.doc.entry("lang").or_insert(Item::Table(Table::new())),
                    "lang",
                ) else {
                    return Ok(());
                };
                let lang_section = format!("lang.{}", lang.as_str());
                let Ok(sub) = Self::ensure_table_mut(
                    lang_root
                        .entry(lang.as_str())
                        .or_insert(Item::Table(Table::new())),
                    &lang_section,
                ) else {
                    return Ok(());
                };
                canon_map.insert(word_lower.clone(), word_trimmed.to_string());
                if !sub.contains_key("personal_dict") {
                    sub["personal_dict"] = Item::Value(Value::Array(Array::new()));
                }
                if let Some(arr) = sub["personal_dict"].as_array_mut() {
                    arr.push(word_trimmed);
                }
            }
            this.upsert_rule_stat_in_memory(stat_key, origin, true);
            this.flush_rules()?;
            this.flush_state()?;
            if origin.is_machine_learned() {
                this.log_rule_learned(&format!("personal_dict:{word_trimmed}"), stage, None);
            }
            Ok(())
        })
    }

    /// Clears any staged `untouched_unknowns` counters for `word_lower` (both raw and lang-prefixed).
    pub fn clear_untouched_unknown(&mut self, lang: &LangId, word_lower: &str) {
        self.state.untouched_unknowns.remove(word_lower);
        let key = format!("{}:{word_lower}", lang.as_str());
        let up_key = format!("case_upgrade:{}:{word_lower}", lang.as_str());
        self.state.untouched_unknowns.remove(&key);
        self.state.untouched_unknowns.remove(&up_key);
        self.state.staged_personal_canonical.remove(word_lower);
        self.state.staged_personal_canonical.remove(&key);
        self.state.staged_timestamps_ms.remove(&format!("unk:{key}"));
        self.state
            .staged_timestamps_ms
            .remove(&format!("unk:{up_key}"));
    }

    /// Looks up canonical `personal_dict` casing for `lower_word` under `lang`, falling back to
    /// global English `personal_dict` when `lang != "en"`.
    pub fn lookup_personal_canonical_for(&self, lang: &LangId, lower_word: &str) -> Option<&str> {
        if lang.as_str() != "en" {
            if let Some(c) = self
                .compiled
                .lang_personal_dict_canonical
                .get(lang.as_str())
                .and_then(|m| m.get(lower_word))
            {
                return Some(c.as_str());
            }
        }
        self.compiled
            .personal_dict_canonical
            .get(lower_word)
            .map(String::as_str)
    }

    /// Downgrades a cased `personal_dict` entry (`"Domixi"`) to lowercase (`"domixi"`) while
    /// keeping the word in `personal_dict`, returning `true` if `rules.toml` was updated.
    pub fn downgrade_personal_word_case(&mut self, lang: &LangId, word_lower: &str) -> bool {
        let word_l = word_lower.trim().to_lowercase();
        if word_l.is_empty() {
            return false;
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                return false;
            }
            let staged_key = format!("{}:{word_l}", lang.as_str());
            let mut state_changed = this
                .state
                .staged_personal_canonical
                .remove(&word_l)
                .is_some();
            state_changed |= this
                .state
                .staged_personal_canonical
                .remove(&staged_key)
                .is_some();

            let prev_canon = if lang.as_str() == "en" {
                if this
                    .compiled
                    .personal_dict_canonical
                    .get(&word_l)
                    .is_some_and(|c| c.chars().any(char::is_uppercase))
                {
                    let prev = this
                        .compiled
                        .personal_dict_canonical
                        .insert(word_l.clone(), word_l.clone());
                    if let Some(arr) = this
                        .doc
                        .get_mut("personal_dict")
                        .and_then(Item::as_array_mut)
                    {
                        for item in arr.iter_mut() {
                            if item.as_str().is_some_and(|s| s.to_lowercase() == word_l) {
                                let decor = item.decor().clone();
                                let mut val = Value::from(word_l.as_str());
                                *val.decor_mut() = decor;
                                *item = val;
                            }
                        }
                    }
                    prev
                } else {
                    None
                }
            } else if this
                .compiled
                .lang_personal_dict_canonical
                .get(lang.as_str())
                .and_then(|m| m.get(&word_l))
                .is_some_and(|c| c.chars().any(char::is_uppercase))
            {
                let prev = this
                    .compiled
                    .lang_personal_dict_canonical
                    .get_mut(lang.as_str())
                    .and_then(|m| m.insert(word_l.clone(), word_l.clone()));
                if let Some(arr) = this
                    .doc
                    .get_mut("lang")
                    .and_then(Item::as_table_mut)
                    .and_then(|t| t.get_mut(lang.as_str()))
                    .and_then(Item::as_table_mut)
                    .and_then(|t| t.get_mut("personal_dict"))
                    .and_then(Item::as_array_mut)
                {
                    for item in arr.iter_mut() {
                        if item.as_str().is_some_and(|s| s.to_lowercase() == word_l) {
                            let decor = item.decor().clone();
                            let mut val = Value::from(word_l.as_str());
                            *val.decor_mut() = decor;
                            *item = val;
                        }
                    }
                }
                prev
            } else {
                None
            };

            if let Some(prev) = prev_canon {
                let _ = this.flush_rules();
                let _ = this.flush_state();
                this.log_rule_learned(
                    &format!("personal_dict:{word_l}"),
                    "case_downgrade_2x",
                    Some(prev),
                );
                return true;
            }
            if state_changed {
                let _ = this.flush_state();
            }
            false
        })
    }

    /// Clears any `1x` undo-keep shield and untouched-unknown staging for `word_lower` when the user
    /// manually edits `word_lower` into a different word.
    pub fn clear_undo_shield(&mut self, lang: &LangId, word_lower: &str) {
        let sid = self.active_session_id;
        if sid == 0 {
            self.session_shielded_words
                .remove(&(lang.as_str().to_string(), word_lower.to_string()));
        } else if let Some(slot) = self.session_slots.get_mut(&sid) {
            slot.session_shielded_words
                .remove(&(lang.as_str().to_string(), word_lower.to_string()));
        }
        let prefix = format!("{}:{word_lower}->", lang.as_str());
        self.state
            .staged_undo_keep
            .retain(|k, _| !k.starts_with(&prefix));
        let ts_prefix = format!("undo:{prefix}");
        self.state
            .staged_timestamps_ms
            .retain(|k, _| !k.starts_with(&ts_prefix));
        self.rebuild_undo_shielded_words();
        self.clear_untouched_unknown(lang, word_lower);
    }

    fn remove_personal_word_entry(&mut self, lang_id: &str, word_l: &str) -> bool {
        if lang_id == "en" {
            self.compiled.personal_dict_canonical.remove(word_l);
            let did_remove = self.compiled.personal_dict.remove(word_l);
            if did_remove {
                if let Some(arr) = self
                    .doc
                    .get_mut("personal_dict")
                    .and_then(Item::as_array_mut)
                {
                    arr.retain(|v| {
                        !v.as_str().is_some_and(|s| {
                            s.eq_ignore_ascii_case(word_l) || s.to_lowercase() == word_l
                        })
                    });
                }
            }
            did_remove
        } else {
            if let Some(m) = self.compiled.lang_personal_dict_canonical.get_mut(lang_id) {
                m.remove(word_l);
            }
            let did_remove = self
                .compiled
                .lang_personal_dict
                .get_mut(lang_id)
                .is_some_and(|s| s.remove(word_l));
            if did_remove {
                if let Some(arr) = self
                    .doc
                    .get_mut("lang")
                    .and_then(Item::as_table_mut)
                    .and_then(|t| t.get_mut(lang_id))
                    .and_then(Item::as_table_mut)
                    .and_then(|t| t.get_mut("personal_dict"))
                    .and_then(Item::as_array_mut)
                {
                    arr.retain(|v| {
                        !v.as_str().is_some_and(|s| {
                            s.eq_ignore_ascii_case(word_l) || s.to_lowercase() == word_l
                        })
                    });
                }
            }
            did_remove
        }
    }

    /// Removes `word_lower` from `personal_dict` (used when a user repeatedly corrects or rejects
    /// a mistaken `personal_dict` entry — automatic "un-dictionary").
    pub fn remove_personal_word(&mut self, lang: &LangId, word_lower: &str) -> bool {
        let word_l = word_lower.trim().to_lowercase();
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                return false;
            }
            this.clear_undo_shield(lang, &word_l);
            let removed = this.remove_personal_word_entry(lang.as_str(), &word_l);
            if removed {
                let skey = Self::stat_key_word(lang.as_str(), &word_l);
                this.state.rule_stats.remove(&skey);
                this.pending_personal_hits.remove(&skey);
                let _ = this.flush_rules();
                let _ = this.flush_state();
                this.log_rule_learned(
                    &format!("personal_dict:{word_l}"),
                    "personal_demoted_2x",
                    Some(word_l),
                );
            }
            removed
        })
    }

    /// Permanently adds `typed_lower = fixed` to `[corrections]` (or `[lang.<id>.corrections]`).
    pub fn add_correction(&mut self, lang: &LangId, typed_lower: &str, fixed: &str) {
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                return;
            }
            let valid = if lang.as_str() == "en" {
                Self::validate_table_path(&this.doc, &["corrections"])
            } else {
                Self::validate_table_path(&this.doc, &["lang", lang.as_str(), "corrections"])
            };
            if valid.is_err() {
                return;
            }
            let prev_target = if lang.as_str() == "en" {
                this.compiled
                    .corrections
                    .get(typed_lower)
                    .cloned()
            } else {
                this.compiled
                    .lang_corrections
                    .get(lang.as_str())
                    .and_then(|m| m.get(typed_lower))
                    .cloned()
            };
            let superseded = prev_target.as_deref().filter(|old| *old != fixed);

            let mut item_val = Value::from(fixed);
            if this.compiled.diagnostics.annotate_rules {
                let comment = this.format_provenance_comment("learned 2x", superseded);
                item_val.decor_mut().set_suffix(comment);
            }

            if lang.as_str() == "en" {
                let Ok(tbl) = Self::ensure_table_mut(
                    this.doc
                        .entry("corrections")
                        .or_insert(Item::Table(Table::new())),
                    "corrections",
                ) else {
                    return;
                };
                tbl[typed_lower] = Item::Value(item_val);
                this.compiled
                    .corrections
                    .insert(typed_lower.to_string(), fixed.to_string());
            } else {
                let Ok(lang_root) = Self::ensure_table_mut(
                    this.doc.entry("lang").or_insert(Item::Table(Table::new())),
                    "lang",
                ) else {
                    return;
                };
                let lang_section = format!("lang.{}", lang.as_str());
                let Ok(sub) = Self::ensure_table_mut(
                    lang_root
                        .entry(lang.as_str())
                        .or_insert(Item::Table(Table::new())),
                    &lang_section,
                ) else {
                    return;
                };
                let corr_section = format!("lang.{}.corrections", lang.as_str());
                let Ok(corr) = Self::ensure_table_mut(
                    sub.entry("corrections").or_insert(Item::Table(Table::new())),
                    &corr_section,
                ) else {
                    return;
                };
                corr[typed_lower] = Item::Value(item_val);
                this.compiled
                    .lang_corrections
                    .entry(lang.as_str().to_string())
                    .or_default()
                    .insert(typed_lower.to_string(), fixed.to_string());
            }
            this.upsert_rule_stat_in_memory(
                Self::stat_key_fix(lang.as_str(), typed_lower),
                RuleOrigin::ManualFix2x,
                prev_target.as_deref() != Some(fixed),
            );
            let _ = this.flush_rules();
            let _ = this.flush_state();

            let rule_str = format!("{typed_lower}->{fixed}");
            if let Some(old) = superseded {
                this.log_rule_learned(&rule_str, "superseded", Some(old.to_string()));
            } else if prev_target.is_none() {
                this.log_rule_learned(&rule_str, "graduated_2x", None);
            }
        });
    }

    /// Permanently adds `"prev typed" = "fixed"` to `[context_corrections]`.
    pub fn add_context_correction(&mut self, prev_lower: &str, typed_lower: &str, fixed: &str) {
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                return;
            }
            if Self::validate_table_path(&this.doc, &["context_corrections"]).is_err() {
                return;
            }
            let prev_target = this
                .compiled
                .context_corrections
                .get(&(prev_lower.to_string(), typed_lower.to_string()))
                .cloned();
            let superseded = prev_target.as_deref().filter(|old| *old != fixed);

            let mut item_val = Value::from(fixed);
            if this.compiled.diagnostics.annotate_rules {
                let comment = this.format_provenance_comment("learned 2x", superseded);
                item_val.decor_mut().set_suffix(comment);
            }

            let key = format!("{prev_lower} {typed_lower}");
            let Ok(tbl) = Self::ensure_table_mut(
                this.doc
                    .entry("context_corrections")
                    .or_insert(Item::Table(Table::new())),
                "context_corrections",
            ) else {
                return;
            };
            tbl[&key] = Item::Value(item_val);
            this.compiled.context_corrections.insert(
                (prev_lower.to_string(), typed_lower.to_string()),
                fixed.to_string(),
            );
            this.upsert_rule_stat_in_memory(
                Self::stat_key_ctx(prev_lower, typed_lower),
                RuleOrigin::ManualFix2x,
                prev_target.as_deref() != Some(fixed),
            );
            let _ = this.flush_rules();
            let _ = this.flush_state();

            let rule_str = format!("{prev_lower} {typed_lower}->{fixed}");
            if let Some(old) = superseded {
                this.log_rule_learned(&rule_str, "superseded", Some(old.to_string()));
            } else if prev_target.is_none() {
                this.log_rule_learned(&rule_str, "graduated_2x", None);
            }
        });
    }

    /// Permanently adds an ASCII word to `telex_passthrough`, propagating write errors.
    pub fn add_telex_passthrough(&mut self, raw_ascii_lower: &str) {
        self.add_telex_passthrough_with_origin(raw_ascii_lower, RuleOrigin::ManualFix2x);
    }

    pub fn add_telex_passthrough_with_origin(&mut self, raw_ascii_lower: &str, origin: RuleOrigin) {
        let _ = self.try_add_telex_passthrough_with_origin(raw_ascii_lower, origin);
    }

    fn try_add_telex_passthrough_with_origin(
        &mut self,
        raw_ascii_lower: &str,
        origin: RuleOrigin,
    ) -> io::Result<()> {
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                return Ok(());
            }
            let cleared_staged = this
                .state
                .staged_telex_passthrough
                .remove(raw_ascii_lower)
                .is_some()
                | this
                    .state
                    .staged_telex_repairs
                    .remove(raw_ascii_lower)
                    .is_some();
            this.state
                .staged_timestamps_ms
                .remove(&format!("pt:{raw_ascii_lower}"));
            this.state
                .staged_timestamps_ms
                .remove(&format!("ptrep:{raw_ascii_lower}"));
            let is_new = this
                .compiled
                .telex_passthrough
                .insert(raw_ascii_lower.to_string());
            if !is_new {
                let mut state_changed = cleared_staged;
                if origin == RuleOrigin::Manual {
                    this.upsert_rule_stat_in_memory(
                        Self::stat_key_pt(raw_ascii_lower),
                        RuleOrigin::Manual,
                        false,
                    );
                    state_changed = true;
                }
                if state_changed {
                    this.flush_state()?;
                }
                return Ok(());
            }
            if !this.doc.contains_key("telex_passthrough") {
                this.doc["telex_passthrough"] = Item::Value(Value::Array(Array::new()));
            }
            if let Some(arr) = this.doc["telex_passthrough"].as_array_mut() {
                arr.push(raw_ascii_lower);
            }
            this.upsert_rule_stat_in_memory(Self::stat_key_pt(raw_ascii_lower), origin, true);
            this.flush_rules()?;
            this.flush_state()?;
            if origin.is_machine_learned() {
                this.log_rule_learned(
                    &format!("telex_passthrough:{raw_ascii_lower}"),
                    "telex_passthrough_2x",
                    None,
                );
            }
            Ok(())
        })
    }

    /// Removes a machine-learned `telex_passthrough` entry (preserving manually added
    /// entries) and clears any staged candidate count for `raw_ascii`.
    pub fn remove_telex_passthrough_if_machine_learned(&mut self, raw_ascii: &str) -> bool {
        let word_l = raw_ascii.trim().to_lowercase();
        if word_l.is_empty() {
            return false;
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                return false;
            }
            let mut state_changed = this.state.staged_telex_passthrough.remove(&word_l).is_some()
                | this.state.staged_telex_repairs.remove(&word_l).is_some();
            this.state.staged_timestamps_ms.remove(&format!("pt:{word_l}"));
            this.state
                .staged_timestamps_ms
                .remove(&format!("ptrep:{word_l}"));
            let mut rules_changed = false;
            let is_machine = this
                .state
                .rule_stats
                .get(&Self::stat_key_pt(&word_l))
                .is_some_and(|s| s.origin.is_machine_learned());
            if is_machine && this.remove_telex_passthrough_entry(&word_l) {
                this.state.rule_stats.remove(&Self::stat_key_pt(&word_l));
                rules_changed = true;
                state_changed = true;
            }
            if rules_changed {
                let _ = this.flush_rules();
            }
            if state_changed {
                let _ = this.flush_state();
            }
            rules_changed
        })
    }

    // -------------------------------------------------------------------------
    // Explicit User / CLI Rule CRUD & Settings Accessors (error-propagating)
    // -------------------------------------------------------------------------

    /// Inserts or updates a user-authored `[corrections]` (or `[lang.<id>.corrections]`) rule
    /// without stamping machine-learned provenance comments, propagating write/lock errors.
    pub fn set_user_correction(
        &mut self,
        lang: &LangId,
        typed: &str,
        fixed: &str,
    ) -> io::Result<Option<String>> {
        let typed_lower = typed.trim().to_lowercase();
        let fixed_trimmed = fixed.trim();
        if typed_lower.is_empty() || fixed_trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "typed token and replacement must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let stat_key = Self::stat_key_fix(lang.as_str(), &typed_lower);
            let prev_target = if lang.as_str() == "en" {
                let tbl = Self::ensure_table_mut(
                    this.doc
                        .entry("corrections")
                        .or_insert(Item::Table(Table::new())),
                    "corrections",
                )?;
                let stale_keys: Vec<String> = tbl
                    .iter()
                    .filter(|(k, _)| *k != typed_lower && k.to_lowercase() == typed_lower)
                    .map(|(k, _)| k.to_string())
                    .collect();
                for k in stale_keys {
                    tbl.remove(&k);
                }
                tbl[&typed_lower] = toml_edit::value(fixed_trimmed);
                this.compiled
                    .corrections
                    .insert(typed_lower, fixed_trimmed.to_string())
            } else {
                Self::validate_table_path(&this.doc, &["lang", lang.as_str(), "corrections"])?;
                let lang_root = Self::ensure_table_mut(
                    this.doc.entry("lang").or_insert(Item::Table(Table::new())),
                    "lang",
                )?;
                let lang_section = format!("lang.{}", lang.as_str());
                let sub = Self::ensure_table_mut(
                    lang_root
                        .entry(lang.as_str())
                        .or_insert(Item::Table(Table::new())),
                    &lang_section,
                )?;
                let corr_section = format!("lang.{}.corrections", lang.as_str());
                let corr = Self::ensure_table_mut(
                    sub.entry("corrections").or_insert(Item::Table(Table::new())),
                    &corr_section,
                )?;
                let stale_keys: Vec<String> = corr
                    .iter()
                    .filter(|(k, _)| *k != typed_lower && k.to_lowercase() == typed_lower)
                    .map(|(k, _)| k.to_string())
                    .collect();
                for k in stale_keys {
                    corr.remove(&k);
                }
                corr[&typed_lower] = toml_edit::value(fixed_trimmed);
                this.compiled
                    .lang_corrections
                    .entry(lang.as_str().to_string())
                    .or_default()
                    .insert(typed_lower, fixed_trimmed.to_string())
            };
            this.sync_external_state_before_write();
            this.upsert_rule_stat_in_memory(
                stat_key,
                RuleOrigin::Manual,
                prev_target.as_deref() != Some(fixed_trimmed),
            );
            this.flush_rules()?;
            this.flush_state()?;
            Ok(prev_target)
        })
    }

    fn remove_correction_entry(&mut self, lang_id: &str, typed_lower: &str) -> bool {
        if lang_id == "en" {
            let did = self.compiled.corrections.remove(typed_lower).is_some();
            if let Some(tbl) = self.doc.get_mut("corrections").and_then(Item::as_table_mut) {
                let keys: Vec<String> = tbl
                    .iter()
                    .filter(|(k, _)| k.to_lowercase() == typed_lower)
                    .map(|(k, _)| k.to_string())
                    .collect();
                for k in keys {
                    tbl.remove(&k);
                }
            }
            did
        } else {
            let did = self
                .compiled
                .lang_corrections
                .get_mut(lang_id)
                .is_some_and(|m| m.remove(typed_lower).is_some());
            if let Some(corr) = self
                .doc
                .get_mut("lang")
                .and_then(Item::as_table_mut)
                .and_then(|t| t.get_mut(lang_id))
                .and_then(Item::as_table_mut)
                .and_then(|t| t.get_mut("corrections"))
                .and_then(Item::as_table_mut)
            {
                let keys: Vec<String> = corr
                    .iter()
                    .filter(|(k, _)| k.to_lowercase() == typed_lower)
                    .map(|(k, _)| k.to_string())
                    .collect();
                for k in keys {
                    corr.remove(&k);
                }
            }
            did
        }
    }

    /// Removes `typed` from `[corrections]` (or `[lang.<id>.corrections]`).
    pub fn remove_correction(&mut self, lang: &LangId, typed: &str) -> io::Result<bool> {
        let typed_lower = typed.trim().to_lowercase();
        if typed_lower.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "typed token must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let removed = this.remove_correction_entry(lang.as_str(), &typed_lower);
            if removed {
                this.sync_external_state_before_write();
                this.state
                    .rule_stats
                    .remove(&Self::stat_key_fix(lang.as_str(), &typed_lower));
                this.flush_rules()?;
                this.flush_state()?;
            }
            Ok(removed)
        })
    }

    /// Inserts or updates `"prev typed" = "fixed"` in `[context_corrections]` without machine provenance comments.
    pub fn set_user_context_correction(
        &mut self,
        prev: &str,
        typed: &str,
        fixed: &str,
    ) -> io::Result<Option<String>> {
        let prev_lower = prev.trim().to_lowercase();
        let typed_lower = typed.trim().to_lowercase();
        let fixed_trimmed = fixed.trim();
        if prev_lower.is_empty()
            || typed_lower.is_empty()
            || fixed_trimmed.is_empty()
            || prev_lower.contains(char::is_whitespace)
            || typed_lower.contains(char::is_whitespace)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "prev, typed, and replacement must be non-empty single words (forprev/typed)",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let key = format!("{prev_lower} {typed_lower}");
            let stat_key = Self::stat_key_ctx(&prev_lower, &typed_lower);
            let tbl = Self::ensure_table_mut(
                this.doc
                    .entry("context_corrections")
                    .or_insert(Item::Table(Table::new())),
                "context_corrections",
            )?;
            let stale_keys: Vec<String> = tbl
                .iter()
                .filter_map(|(k, _)| {
                    k.split_once(' ').and_then(|(p, t)| {
                        (k != key
                            && p.trim().to_lowercase() == prev_lower
                            && t.trim().to_lowercase() == typed_lower)
                            .then(|| k.to_string())
                    })
                })
                .collect();
            for k in stale_keys {
                tbl.remove(&k);
            }
            tbl[&key] = toml_edit::value(fixed_trimmed);
            let prev_target = this
                .compiled
                .context_corrections
                .insert((prev_lower, typed_lower), fixed_trimmed.to_string());
            this.sync_external_state_before_write();
            this.upsert_rule_stat_in_memory(
                stat_key,
                RuleOrigin::Manual,
                prev_target.as_deref() != Some(fixed_trimmed),
            );
            this.flush_rules()?;
            this.flush_state()?;
            Ok(prev_target)
        })
    }

    fn remove_context_correction_entry(&mut self, prev_lower: &str, typed_lower: &str) -> bool {
        let removed = self
            .compiled
            .context_corrections
            .remove(&(prev_lower.to_string(), typed_lower.to_string()))
            .is_some();
        if let Some(tbl) = self
            .doc
            .get_mut("context_corrections")
            .and_then(Item::as_table_mut)
        {
            let keys: Vec<String> = tbl
                .iter()
                .filter_map(|(k, _)| {
                    k.split_once(' ').and_then(|(p, t)| {
                        (p.trim().to_lowercase() == prev_lower
                            && t.trim().to_lowercase() == typed_lower)
                            .then(|| k.to_string())
                    })
                })
                .collect();
            for k in keys {
                tbl.remove(&k);
            }
        }
        removed
    }

    /// Removes a misfiring machine-learned `[corrections]` or `[context_corrections]` rule
    /// matching `rejected_lower` from both `CompiledRules` and `rules.toml`, persisting immediately.
    pub fn remove_misfiring_machine_rule(
        &mut self,
        lang: &LangId,
        prev_word: Option<&str>,
        typed_lower: &str,
        rejected_lower: &str,
    ) -> bool {
        let mut removed = false;
        let fix_key = Self::stat_key_fix(lang.as_str(), typed_lower);
        let fix_is_machine = self
            .state
            .rule_stats
            .get(&fix_key)
            .is_some_and(|s| s.origin.is_machine_learned());
        let fix_matches = self
            .view_for(lang.as_str())
            .lookup_correction(typed_lower)
            .is_some_and(|t| t.to_lowercase() == rejected_lower);
        if fix_is_machine && fix_matches && self.remove_correction_entry(lang.as_str(), typed_lower)
        {
            self.state.rule_stats.remove(&fix_key);
            removed = true;
        }
        if let Some(prev_l) = prev_word
            .map(|p| p.trim().to_lowercase())
            .filter(|p| !p.is_empty())
        {
            let ctx_key = Self::stat_key_ctx(&prev_l, typed_lower);
            let ctx_is_machine = self
                .state
                .rule_stats
                .get(&ctx_key)
                .is_some_and(|s| s.origin.is_machine_learned());
            let ctx_matches = self
                .view_for(lang.as_str())
                .lookup_context_rule(&prev_l, typed_lower)
                .is_some_and(|t| t.to_lowercase() == rejected_lower);
            if ctx_is_machine
                && ctx_matches
                && self.remove_context_correction_entry(&prev_l, typed_lower)
            {
                self.state.rule_stats.remove(&ctx_key);
                removed = true;
            }
        }
        if removed {
            let _ = self.flush_rules();
            let _ = self.flush_state();
        }
        removed
    }

    /// Removes `"prev typed"` from `[context_corrections]`.
    pub fn remove_context_correction(&mut self, prev: &str, typed: &str) -> io::Result<bool> {
        let prev_lower = prev.trim().to_lowercase();
        let typed_lower = typed.trim().to_lowercase();
        if prev_lower.is_empty() || typed_lower.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "prev and typed tokens must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let removed = this.remove_context_correction_entry(&prev_lower, &typed_lower);
            if removed {
                this.sync_external_state_before_write();
                this.state
                    .rule_stats
                    .remove(&Self::stat_key_ctx(&prev_lower, &typed_lower));
                this.flush_rules()?;
                this.flush_state()?;
            }
            Ok(removed)
        })
    }

    /// Inserts or updates a snippet expansion (`trigger = expansion`) in `[snippets]`.
    pub fn set_snippet(&mut self, trigger: &str, expansion: &str) -> io::Result<Option<String>> {
        let trig = trigger.trim();
        if trig.is_empty() || expansion.is_empty() || trig.chars().any(char::is_whitespace) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "snippet trigger must be a non-empty token without whitespace, and expansion must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let tbl = Self::ensure_table_mut(
                this.doc.entry("snippets").or_insert(Item::Table(Table::new())),
                "snippets",
            )?;
            tbl[trig] = toml_edit::value(expansion);
            let prev = this
                .compiled
                .snippets
                .insert(trig.to_string(), expansion.to_string());
            this.flush_rules()?;
            Ok(prev)
        })
    }

    /// Removes `trigger` from `[snippets]`.
    pub fn remove_snippet(&mut self, trigger: &str) -> io::Result<bool> {
        let trig = trigger.trim();
        if trig.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "snippet trigger must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let removed = this.compiled.snippets.remove(trig).is_some();
            if let Some(tbl) = this.doc.get_mut("snippets").and_then(Item::as_table_mut) {
                tbl.remove(trig);
            }
            if removed {
                this.flush_rules()?;
            }
            Ok(removed)
        })
    }

    /// Adds `word` to `personal_dict` (or `[lang.<id>].personal_dict`), returning `Ok(true)` if modified.
    pub fn add_user_personal_word(&mut self, lang: &LangId, word: &str) -> io::Result<bool> {
        let word_trimmed = word.trim();
        let word_lower = word_trimmed.to_lowercase();
        if word_lower.is_empty() || word_trimmed.chars().any(char::is_whitespace) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "personal word must be a non-empty single word",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let already_same = if lang.as_str() == "en" {
                this.compiled.personal_dict.contains(&word_lower)
                    && this
                        .compiled
                        .personal_dict_canonical
                        .get(&word_lower)
                        .is_some_and(|c| c == word_trimmed)
            } else {
                this.compiled
                    .lang_personal_dict
                    .get(lang.as_str())
                    .is_some_and(|s| s.contains(&word_lower))
                    && this
                        .compiled
                        .lang_personal_dict_canonical
                        .get(lang.as_str())
                        .and_then(|m| m.get(&word_lower))
                        .is_some_and(|c| c == word_trimmed)
            };
            if already_same {
                this.upsert_rule_stat_in_memory(
                    Self::stat_key_word(lang.as_str(), &word_lower),
                    RuleOrigin::Manual,
                    false,
                );
                this.flush_state()?;
                return Ok(false);
            }
            if lang.as_str() != "en" {
                Self::validate_table_path(&this.doc, &["lang", lang.as_str()])?;
            }
            this.try_add_personal_word_with_stage(lang, word_trimmed, "manual_cli")?;
            Ok(true)
        })
    }

    /// Removes `word` from `personal_dict` (or `[lang.<id>].personal_dict`), propagating write errors.
    pub fn remove_user_personal_word(&mut self, lang: &LangId, word: &str) -> io::Result<bool> {
        let word_l = word.trim().to_lowercase();
        if word_l.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "personal word must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let removed = this.remove_personal_word(lang, &word_l);
            if removed {
                this.flush_rules()?;
            }
            Ok(removed)
        })
    }

    /// Adds `(typed, rejected)` to `blocklist`, propagating write errors.
    pub fn add_user_blocklist_pair(&mut self, typed: &str, rejected: &str) -> io::Result<bool> {
        let typed_l = typed.trim().to_lowercase();
        let rejected_l = rejected.trim().to_lowercase();
        if typed_l.is_empty() || rejected_l.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "typed and rejected words must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let already = this
                .compiled
                .blocklist
                .contains(&(typed_l.clone(), rejected_l.clone()));
            this.try_add_permanent_block_with_origin(&typed_l, &rejected_l, RuleOrigin::Manual)?;
            Ok(!already)
        })
    }

    fn remove_blocklist_pair_entry(&mut self, typed_l: &str, rejected_l: &str) -> bool {
        let pair = (typed_l.to_string(), rejected_l.to_string());
        self.session_blocked_pairs.remove(&pair);
        for slot in self.session_slots.values_mut() {
            slot.session_blocked_pairs
                .retain(|(_, t, r)| !(t == typed_l && r == rejected_l));
        }
        let removed = self.compiled.blocklist.remove(&pair);
        self.compiled
            .scoped_blocklist
            .retain(|(_, t, r)| !(t == typed_l && r == rejected_l));
        if let Some(arr) = self.doc.get_mut("blocklist").and_then(Item::as_array_mut) {
            arr.retain(|v| {
                !v.as_inline_table().is_some_and(|tbl| {
                    let t_match = tbl
                        .get("typed")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.to_lowercase() == typed_l);
                    let r_match = tbl
                        .get("rejected")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.to_lowercase() == rejected_l);
                    t_match && r_match
                })
            });
        } else if let Some(arr) = self
            .doc
            .get_mut("blocklist")
            .and_then(Item::as_array_of_tables_mut)
        {
            arr.retain(|tbl| {
                let t_match = tbl
                    .get("typed")
                    .and_then(Item::as_str)
                    .is_some_and(|t| t.to_lowercase() == typed_l);
                let r_match = tbl
                    .get("rejected")
                    .and_then(Item::as_str)
                    .is_some_and(|r| r.to_lowercase() == rejected_l);
                !(t_match && r_match)
            });
        }
        let suffix = format!(":{typed_l}->{rejected_l}");
        let before_keep = self.state.staged_undo_keep.len();
        self.state
            .staged_undo_keep
            .retain(|k, _| !k.ends_with(&suffix));
        let before_crej = self.state.staged_contraction_rejects.len();
        self.state
            .staged_contraction_rejects
            .retain(|k, _| !k.ends_with(&suffix));
        self.state
            .staged_contraction_reject_applied_at
            .retain(|k, _| !k.ends_with(&suffix));
        let state_removed = self.state.staged_undo_keep.len() != before_keep
            || self.state.staged_contraction_rejects.len() != before_crej;
        let word_mid = format!(":{typed_l}->");
        if !self
            .state
            .staged_undo_keep
            .keys()
            .any(|k| k.contains(&word_mid))
        {
            self.session_shielded_words.retain(|(_, w)| w != typed_l);
            for slot in self.session_slots.values_mut() {
                slot.session_shielded_words.retain(|(_, w)| w != typed_l);
            }
        }
        self.rebuild_undo_shielded_words();
        removed || state_removed
    }

    /// Removes `(typed, rejected)` from `blocklist`.
    pub fn remove_blocklist_pair(&mut self, typed: &str, rejected: &str) -> io::Result<bool> {
        let typed_l = typed.trim().to_lowercase();
        let rejected_l = rejected.trim().to_lowercase();
        if typed_l.is_empty() || rejected_l.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "typed and rejected words must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let removed = this.remove_blocklist_pair_entry(&typed_l, &rejected_l);
            if removed {
                this.state
                    .rule_stats
                    .remove(&Self::stat_key_block(&typed_l, &rejected_l));
                this.flush_rules()?;
                this.flush_state()?;
            }
            Ok(removed)
        })
    }

    /// True when `word` is pinned: its curated capitalization always applies.
    pub fn is_pinned(&self, lower_word: &str) -> bool {
        self.compiled.pinned.contains(lower_word)
    }

    /// Pins `word` (`pinned = [...]` in `rules.toml`) and lifts any block on its capitalization
    /// pair, so `english -> English` always applies again.
    pub fn add_user_pinned_word(&mut self, word: &str) -> io::Result<bool> {
        let word_l = word.trim().to_lowercase();
        if word_l.is_empty() || word_l.chars().any(char::is_whitespace) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pinned entry must be a single non-empty word",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            if !this.compiled.pinned.insert(word_l.clone()) {
                return Ok(false);
            }
            if !this.doc.contains_key("pinned") {
                this.doc["pinned"] = Item::Value(Value::Array(Array::new()));
            }
            if let Some(arr) = this.doc["pinned"].as_array_mut() {
                arr.push(word_l.as_str());
            }
            this.flush_rules()?;
            Ok(true)
        })
    }

    /// Removes `word` from `pinned`.
    pub fn remove_user_pinned_word(&mut self, word: &str) -> io::Result<bool> {
        let word_l = word.trim().to_lowercase();
        if word_l.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pinned entry must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let removed = this.compiled.pinned.remove(&word_l);
            if let Some(arr) = this.doc.get_mut("pinned").and_then(Item::as_array_mut) {
                arr.retain(|v| {
                    !v.as_str()
                        .is_some_and(|s| s.trim().to_lowercase() == word_l)
                });
            }
            if removed {
                this.flush_rules()?;
            }
            Ok(removed)
        })
    }

    /// Adds an ASCII word to `telex_passthrough`, propagating write errors.
    pub fn add_user_telex_passthrough(&mut self, raw_ascii: &str) -> io::Result<bool> {
        let word_l = raw_ascii.trim().to_lowercase();
        if word_l.is_empty() || !word_l.is_ascii() || word_l.chars().any(char::is_whitespace) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "telex_passthrough entry must be a non-empty ASCII word",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let is_new = !this.compiled.telex_passthrough.contains(&word_l);
            this.try_add_telex_passthrough_with_origin(&word_l, RuleOrigin::Manual)?;
            Ok(is_new)
        })
    }

    fn remove_telex_passthrough_entry(&mut self, word_l: &str) -> bool {
        let removed = self.compiled.telex_passthrough.remove(word_l);
        if let Some(arr) = self
            .doc
            .get_mut("telex_passthrough")
            .and_then(Item::as_array_mut)
        {
            arr.retain(|v| !v.as_str().is_some_and(|s| s.to_lowercase() == word_l));
        }
        removed
    }

    /// Removes an ASCII word from `telex_passthrough`.
    pub fn remove_telex_passthrough(&mut self, raw_ascii: &str) -> io::Result<bool> {
        let word_l = raw_ascii.trim().to_lowercase();
        if word_l.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "telex_passthrough entry must be non-empty",
            ));
        }
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }
            let removed = this.remove_telex_passthrough_entry(&word_l);
            if removed {
                this.sync_external_state_before_write();
                this.state.rule_stats.remove(&Self::stat_key_pt(&word_l));
                this.flush_rules()?;
                this.flush_state()?;
            }
            Ok(removed)
        })
    }

    fn remove_app_from_doc_bucket(
        apps_tbl: &mut Table,
        profile: AppProfile,
        app_norm: &str,
    ) -> bool {
        let key = app_profile_key(profile);
        let Some(arr) = apps_tbl.get_mut(key).and_then(Item::as_array_mut) else {
            return false;
        };
        let before = arr.len();
        arr.retain(|v| {
            !v.as_str()
                .is_some_and(|s| normalize_program_id(s) == app_norm)
        });
        arr.len() != before
    }

    /// Adds a program ID override to `[app_profiles].<profile>` in `rules.toml`, removing it
    /// from any competing profile bucket first. Returns `Ok(true)` if `rules.toml` changed.
    pub fn add_app_profile_override(
        &mut self,
        profile: AppProfile,
        raw_app: &str,
    ) -> io::Result<bool> {
        let app_norm = normalize_program_id(raw_app);
        if app_norm.is_empty() || app_norm.chars().any(char::is_whitespace) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "program id must be a non-empty single token",
            ));
        }

        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }

            const ALL_PROFILES: [AppProfile; 4] = [
                AppProfile::Bypass,
                AppProfile::Browser,
                AppProfile::Chat,
                AppProfile::Prose,
            ];
            let in_target = this
                .compiled
                .app_profiles
                .bucket(profile)
                .contains(&app_norm);
            let in_other = ALL_PROFILES
                .iter()
                .any(|&p| p != profile && this.compiled.app_profiles.bucket(p).contains(&app_norm));
            if in_target && !in_other {
                return Ok(false);
            }

            if let Some(existing) = this.doc.get("app_profiles") {
                if !existing.is_table() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "[app_profiles] in rules.toml is not a table",
                    ));
                }
            }

            let apps_tbl = Self::ensure_table_mut(
                this.doc
                    .entry("app_profiles")
                    .or_insert(Item::Table(Table::new())),
                "app_profiles",
            )?;

            for &other in &ALL_PROFILES {
                Self::remove_app_from_doc_bucket(apps_tbl, other, &app_norm);
                if other != profile {
                    this.compiled
                        .app_profiles
                        .bucket_mut(other)
                        .remove(&app_norm);
                }
            }

            let target_key = app_profile_key(profile);
            if !apps_tbl.contains_key(target_key) {
                apps_tbl.insert(target_key, Item::Value(Value::Array(Array::new())));
            }
            let arr = apps_tbl
                .get_mut(target_key)
                .and_then(Item::as_array_mut)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("[app_profiles].{target_key} in rules.toml is not an array"),
                    )
                })?;
            arr.push(app_norm.as_str());
            this.compiled
                .app_profiles
                .bucket_mut(profile)
                .insert(app_norm);

            this.flush_rules()?;
            Ok(true)
        })
    }

    /// Removes a program ID override from `[app_profiles]` (either a specific bucket or all buckets
    /// when `profile` is `None`). Returns `Ok(true)` if an entry was removed.
    pub fn remove_app_profile_override(
        &mut self,
        profile: Option<AppProfile>,
        raw_app: &str,
    ) -> io::Result<bool> {
        let app_norm = normalize_program_id(raw_app);
        if app_norm.is_empty() || app_norm.chars().any(char::is_whitespace) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "program id must be a non-empty single token",
            ));
        }

        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }

            let targets: Vec<AppProfile> = match profile {
                Some(p) => vec![p],
                None => vec![
                    AppProfile::Bypass,
                    AppProfile::Browser,
                    AppProfile::Chat,
                    AppProfile::Prose,
                ],
            };

            let mut removed = false;
            for &target in &targets {
                if this
                    .compiled
                    .app_profiles
                    .bucket_mut(target)
                    .remove(&app_norm)
                {
                    removed = true;
                }
            }
            if let Some(apps_tbl) = this
                .doc
                .get_mut("app_profiles")
                .and_then(Item::as_table_mut)
            {
                for &target in &targets {
                    if Self::remove_app_from_doc_bucket(apps_tbl, target, &app_norm) {
                        removed = true;
                    }
                }
            }
            if removed {
                this.flush_rules()?;
            }
            Ok(removed)
        })
    }

    /// Inspects or removes stale rules matching age, hit count, kind, and origin filters.
    /// Hand-edited untracked rules (absent from `rule_stats`) and pinned personal words are spared.
    pub fn prune_rules(&mut self, now_ms: u64, opts: &PruneOptions) -> io::Result<PruneReport> {
        enum PruneTarget {
            Correction { lang: String, typed: String },
            Context { prev: String, typed: String },
            Word { lang: String, word: String },
            Block { typed: String, rejected: String },
            Passthrough(String),
        }

        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if !opts.dry_run && this.parse_locked {
                this.flush_rules()?;
            }

            let mut pool: Vec<(PruneTarget, String, &'static str, String)> = Vec::new();
            if opts.kinds.fix {
                for (typed, fixed) in &this.compiled.corrections {
                    pool.push((
                        PruneTarget::Correction {
                            lang: "en".to_string(),
                            typed: typed.clone(),
                        },
                        Self::stat_key_fix("en", typed),
                        "fix",
                        format!("{typed} -> {fixed}"),
                    ));
                }
                for (lang, map) in &this.compiled.lang_corrections {
                    for (typed, fixed) in map {
                        let display = if lang == "en" {
                            format!("{typed} -> {fixed}")
                        } else {
                            format!("[{lang}] {typed} -> {fixed}")
                        };
                        pool.push((
                            PruneTarget::Correction {
                                lang: lang.clone(),
                                typed: typed.clone(),
                            },
                            Self::stat_key_fix(lang, typed),
                            "fix",
                            display,
                        ));
                    }
                }
            }
            if opts.kinds.context {
                for ((prev, typed), fixed) in &this.compiled.context_corrections {
                    pool.push((
                        PruneTarget::Context {
                            prev: prev.clone(),
                            typed: typed.clone(),
                        },
                        Self::stat_key_ctx(prev, typed),
                        "context",
                        format!("{prev} {typed} -> {fixed}"),
                    ));
                }
            }
            if opts.kinds.word {
                for w in &this.compiled.personal_dict {
                    if this.compiled.pinned.contains(w) {
                        continue;
                    }
                    let canon = this
                        .compiled
                        .personal_dict_canonical
                        .get(w)
                        .map(String::as_str)
                        .unwrap_or(w);
                    pool.push((
                        PruneTarget::Word {
                            lang: "en".to_string(),
                            word: w.clone(),
                        },
                        Self::stat_key_word("en", w),
                        "word",
                        canon.to_string(),
                    ));
                }
                for (lang, set) in &this.compiled.lang_personal_dict {
                    if lang == "en" {
                        continue;
                    }
                    let canon_map = this.compiled.lang_personal_dict_canonical.get(lang);
                    for w in set {
                        let canon = canon_map
                            .and_then(|m| m.get(w))
                            .map(String::as_str)
                            .unwrap_or(w);
                        pool.push((
                            PruneTarget::Word {
                                lang: lang.clone(),
                                word: w.clone(),
                            },
                            Self::stat_key_word(lang, w),
                            "word",
                            format!("[{lang}] {canon}"),
                        ));
                    }
                }
            }
            if opts.kinds.block {
                for (typed, rejected) in &this.compiled.blocklist {
                    pool.push((
                        PruneTarget::Block {
                            typed: typed.clone(),
                            rejected: rejected.clone(),
                        },
                        Self::stat_key_block(typed, rejected),
                        "block",
                        format!("{typed} !-> {rejected}"),
                    ));
                }
            }
            if opts.kinds.passthrough {
                for w in &this.compiled.telex_passthrough {
                    pool.push((
                        PruneTarget::Passthrough(w.clone()),
                        Self::stat_key_pt(w),
                        "passthrough",
                        w.clone(),
                    ));
                }
            }

            let mut skipped_untracked = 0usize;
            let mut matched = Vec::new();
            let mut to_remove: Vec<(PruneTarget, String)> = Vec::new();

            for (target, key, kind_label, display) in pool {
                let (tier, stat, effective_hits, _strikes) = this.classify_rule_confidence(&key);
                let Some(s) = stat else {
                    skipped_untracked += 1;
                    continue;
                };
                if !opts.include_manual && s.origin == RuleOrigin::Manual {
                    continue;
                }
                let ref_ms = s.last_hit_epoch_ms.unwrap_or(s.created_epoch_ms);
                if effective_hits <= opts.max_hits
                    && now_ms.saturating_sub(ref_ms) >= opts.older_than_ms
                {
                    matched.push(PruneCandidate {
                        kind: kind_label.to_string(),
                        key: key.clone(),
                        display,
                        tier,
                        origin: s.origin,
                        created_epoch_ms: s.created_epoch_ms,
                        last_hit_epoch_ms: s.last_hit_epoch_ms,
                        hits: effective_hits,
                    });
                    to_remove.push((target, key));
                }
            }

            let mut removed_count = 0usize;
            if !opts.dry_run && !to_remove.is_empty() {
                for (target, key) in to_remove {
                    let did_remove = match target {
                        PruneTarget::Correction { lang, typed } => {
                            this.remove_correction_entry(&lang, &typed)
                        }
                        PruneTarget::Context { prev, typed } => {
                            this.remove_context_correction_entry(&prev, &typed)
                        }
                        PruneTarget::Word { lang, word } => {
                            this.clear_undo_shield(&LangId(lang.clone()), &word);
                            this.remove_personal_word_entry(&lang, &word)
                        }
                        PruneTarget::Block { typed, rejected } => {
                            this.remove_blocklist_pair_entry(&typed, &rejected)
                        }
                        PruneTarget::Passthrough(w) => this.remove_telex_passthrough_entry(&w),
                    };
                    if did_remove {
                        removed_count += 1;
                    }
                    this.state.rule_stats.remove(&key);
                    this.pending_personal_hits.remove(&key);
                }
                if removed_count > 0 {
                    this.flush_rules()?;
                }
                this.flush_state()?;
            }

            Ok(PruneReport {
                matched,
                removed_count,
                skipped_untracked,
                dry_run: opts.dry_run,
            })
        })
    }

    /// Normalizes a short or section-prefixed setting key to its canonical dotted name.
    pub fn normalize_setting_key(key: &str) -> Option<&'static str> {
        let lower = key.trim().to_ascii_lowercase();
        for desc in SETTINGS_SCHEMA {
            if desc.canonical == lower || desc.aliases.iter().any(|&a| a == lower) {
                return Some(desc.canonical);
            }
        }
        None
    }

    /// Returns all canonical setting keys and their current effective string representations.
    pub fn list_settings(&self) -> Vec<(&'static str, String)> {
        SETTINGS_SCHEMA
            .iter()
            .filter_map(|desc| self.get_setting(desc.canonical).map(|v| (desc.canonical, v)))
            .collect()
    }

    /// Reads the effective value of `key` as a canonical string.
    pub fn get_setting(&self, key: &str) -> Option<String> {
        let canon = Self::normalize_setting_key(key)?;
        let c = &self.compiled;
        let sc = &c.scorer_config;
        let val = match canon {
            "settings.enabled" => c.enabled.to_string(),
            "settings.dialect" => match sc.dialect {
                Dialect::Mixed => "mixed".to_string(),
                Dialect::EnUs => "en_US".to_string(),
                Dialect::EnGb => "en_GB".to_string(),
            },
            "settings.aggressiveness" => match sc.aggressiveness {
                Aggressiveness::Conservative => "conservative".to_string(),
                Aggressiveness::Balanced => "balanced".to_string(),
                Aggressiveness::Aggressive => "aggressive".to_string(),
            },
            "settings.undo_window_ms" => c.undo_window_ms.to_string(),
            "settings.undo_mode" => match c.undo_mode {
                UndoMode::Step => "step".to_string(),
                UndoMode::Immediate => "immediate".to_string(),
                UndoMode::Off => "off".to_string(),
            },
            "settings.auto_capitalize_i" => sc.auto_capitalize_i.to_string(),
            "settings.auto_capitalize_sentence" => sc.auto_capitalize_sentence.to_string(),
            "settings.fix_shift_slips" => sc.fix_shift_slips.to_string(),
            "settings.fix_proper_nouns" => sc.fix_proper_nouns.to_string(),
            "settings.enable_contractions" => sc.enable_contractions.to_string(),
            "settings.enable_missed_space_split" => sc.enable_missed_space_split.to_string(),
            "settings.expand_shorthand" => sc.expand_shorthand.to_string(),
            "plugins.vi_lotus" => c.vi_lotus_enabled.to_string(),
            "diagnostics.event_log" => c.diagnostics.event_log.to_string(),
            "diagnostics.trace_log" => c.diagnostics.trace_log.to_string(),
            "diagnostics.log_level" => match c.diagnostics.log_level {
                EventLogLevel::Interesting => "interesting".to_string(),
                EventLogLevel::All => "all".to_string(),
            },
            "diagnostics.keep_days" => c.diagnostics.keep_days.to_string(),
            "diagnostics.near_miss_band" => format!("{:.2}", c.diagnostics.near_miss_band),
            "diagnostics.annotate_rules" => c.diagnostics.annotate_rules.to_string(),
            "app_profiles.unknown_app_policy" => match c.app_profiles.unknown_app_policy {
                None => "default".to_string(),
                Some(AppProfile::Bypass) => "bypass".to_string(),
                Some(AppProfile::Browser) => "browser".to_string(),
                Some(AppProfile::Chat) => "chat".to_string(),
                Some(AppProfile::Prose) => "prose".to_string(),
            },
            "learning.mode" => match c.learning.mode {
                LearningMode::Full => "full".to_string(),
                LearningMode::FixesOnly => "fixes_only".to_string(),
                LearningMode::Off => "off".to_string(),
            },
            "learning.unknown_words_scope" => match c.learning.unknown_words_scope {
                PassiveLearningScope::Everywhere => "everywhere".to_string(),
                PassiveLearningScope::SkipBrowsers => "skip_browsers".to_string(),
                PassiveLearningScope::ProseOnly => "prose_only".to_string(),
            },
            "learning.fix_threshold" => c.learning.fix_threshold.to_string(),
            "learning.unknown_threshold" => c.learning.unknown_threshold.to_string(),
            "learning.block_threshold" => c.learning.block_threshold.to_string(),
            "learning.staged_ttl_days" => c.learning.staged_ttl_days.to_string(),
            _ => return None,
        };
        Some(val)
    }

    /// Updates `key` in `rules.toml` (preserving comments), recompiles settings, and returns `(canonical_key, canonical_value)`.
    pub fn set_setting(
        &mut self,
        key: &str,
        raw_value: &str,
    ) -> io::Result<(&'static str, String)> {
        let Some(canon) = Self::normalize_setting_key(key) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown config key {key:?}"),
            ));
        };
        let patch = Self::parse_setting_patch(canon, raw_value)?;

        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }

            Self::apply_toml_patch(&mut this.doc, patch)?;

            this.compiled = Self::extract_compiled(&this.doc);
            this.flush_rules()?;
            let effective = this.get_setting(canon).unwrap_or_default();
            Ok((canon, effective))
        })
    }

    /// Atomically updates multiple canonical settings in `rules.toml` (preserving comments),
    /// recompiling and flushing once after validating every `(key, value)` pair up front.
    pub fn set_settings_batch(&mut self, updates: &[(&str, &str)]) -> io::Result<()> {
        if updates.is_empty() {
            return Ok(());
        }

        let mut patches = Vec::with_capacity(updates.len());
        for &(key, raw_value) in updates {
            let Some(canon) = Self::normalize_setting_key(key) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown config key {key:?}"),
                ));
            };
            patches.push(Self::parse_setting_patch(canon, raw_value)?);
        }

        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }

            for patch in &patches {
                let sec = match patch {
                    TomlPatch::Bool(sec, ..)
                    | TomlPatch::Int(sec, ..)
                    | TomlPatch::Float(sec, ..)
                    | TomlPatch::Str(sec, ..) => Some(*sec),
                    TomlPatch::RemoveKey(..) => None,
                };
                if let Some(sec) = sec {
                    Self::validate_table_path(&this.doc, &[sec])?;
                }
            }

            for patch in patches {
                Self::apply_toml_patch(&mut this.doc, patch)?;
            }

            this.compiled = Self::extract_compiled(&this.doc);
            this.flush_rules()
        })
    }

    fn parse_setting_patch(canon: &'static str, raw_value: &str) -> io::Result<TomlPatch> {
        let parse_bool = |raw: &str| -> io::Result<bool> {
            match raw.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "on" | "yes" => Ok(true),
                "false" | "0" | "off" | "no" => Ok(false),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid boolean {raw:?} for {canon} (expected true or false)"),
                )),
            }
        };

        Ok(match canon {
            "settings.enabled" => TomlPatch::Bool("settings", "enabled", parse_bool(raw_value)?),
            "settings.dialect" => {
                let s = match raw_value.trim() {
                    "mixed" | "Mixed" | "auto" => "mixed",
                    "en_US" | "en_us" | "us" | "US" => "en_US",
                    "en_GB" | "en_gb" | "gb" | "GB" | "uk" | "UK" => "en_GB",
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "invalid dialect {raw_value:?} (expected mixed, en_US, or en_GB)"
                            ),
                        ));
                    }
                };
                TomlPatch::Str("settings", "dialect", s)
            }
            "settings.aggressiveness" => {
                let s = match raw_value.trim().to_ascii_lowercase().as_str() {
                    "conservative" => "conservative",
                    "balanced" => "balanced",
                    "aggressive" => "aggressive",
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "invalid aggressiveness {raw_value:?} (expected conservative, balanced, or aggressive)"
                            ),
                        ));
                    }
                };
                TomlPatch::Str("settings", "aggressiveness", s)
            }
            "settings.undo_window_ms" => {
                let ms: i64 = raw_value.trim().parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "invalid undo_window_ms {raw_value:?} (expected integer 100..=60000)"
                        ),
                    )
                })?;
                if !(100..=60_000).contains(&ms) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("undo_window_ms {ms} out of range (expected 100..=60000)"),
                    ));
                }
                TomlPatch::Int("settings", "undo_window_ms", ms)
            }
            "settings.undo_mode" => {
                let s = match raw_value.trim().to_ascii_lowercase().as_str() {
                    "step" | "stepwise" => "step",
                    "immediate" | "instant" => "immediate",
                    "off" | "none" | "disable" | "disabled" | "false" => "off",
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "invalid undo_mode {raw_value:?} (expected step, immediate, or off)"
                            ),
                        ));
                    }
                };
                TomlPatch::Str("settings", "undo_mode", s)
            }
            "settings.auto_capitalize_i" => {
                TomlPatch::Bool("settings", "auto_capitalize_i", parse_bool(raw_value)?)
            }
            "settings.auto_capitalize_sentence" => TomlPatch::Bool(
                "settings",
                "auto_capitalize_sentence",
                parse_bool(raw_value)?,
            ),
            "settings.fix_shift_slips" => {
                TomlPatch::Bool("settings", "fix_shift_slips", parse_bool(raw_value)?)
            }
            "settings.fix_proper_nouns" => {
                TomlPatch::Bool("settings", "fix_proper_nouns", parse_bool(raw_value)?)
            }
            "settings.enable_contractions" => {
                TomlPatch::Bool("settings", "enable_contractions", parse_bool(raw_value)?)
            }
            "settings.enable_missed_space_split" => TomlPatch::Bool(
                "settings",
                "enable_missed_space_split",
                parse_bool(raw_value)?,
            ),
            "settings.expand_shorthand" => {
                TomlPatch::Bool("settings", "expand_shorthand", parse_bool(raw_value)?)
            }
            "plugins.vi_lotus" => TomlPatch::Bool("plugins", "vi_lotus", parse_bool(raw_value)?),
            "diagnostics.event_log" => {
                TomlPatch::Bool("diagnostics", "event_log", parse_bool(raw_value)?)
            }
            "diagnostics.trace_log" => {
                TomlPatch::Bool("diagnostics", "trace_log", parse_bool(raw_value)?)
            }
            "diagnostics.log_level" => {
                let s = match raw_value.trim().to_ascii_lowercase().as_str() {
                    "interesting" => "interesting",
                    "all" | "verbose" | "debug" => "all",
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "invalid diagnostics.log_level {raw_value:?} (expected interesting or all)"
                            ),
                        ));
                    }
                };
                TomlPatch::Str("diagnostics", "log_level", s)
            }
            "diagnostics.keep_days" => {
                let days: i64 = raw_value.trim().parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "invalid diagnostics.keep_days {raw_value:?} (expected integer >= 0)"
                        ),
                    )
                })?;
                if !(0..=3650).contains(&days) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("diagnostics.keep_days {days} out of range (expected 0..=3650)"),
                    ));
                }
                TomlPatch::Int("diagnostics", "keep_days", days)
            }
            "diagnostics.near_miss_band" => {
                let band: f64 = raw_value.trim().parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "invalid diagnostics.near_miss_band {raw_value:?} (expected float 0.0..=1.0)"
                        ),
                    )
                })?;
                if !(0.0..=1.0).contains(&band) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "diagnostics.near_miss_band {band} out of range (expected 0.0..=1.0)"
                        ),
                    ));
                }
                TomlPatch::Float("diagnostics", "near_miss_band", band)
            }
            "diagnostics.annotate_rules" => {
                TomlPatch::Bool("diagnostics", "annotate_rules", parse_bool(raw_value)?)
            }
            "app_profiles.unknown_app_policy" => {
                match raw_value.trim().to_ascii_lowercase().as_str() {
                    "default" | "none" | "prose_default" => {
                        TomlPatch::RemoveKey("app_profiles", "unknown_app_policy")
                    }
                    "bypass" | "off" | "disable" => {
                        TomlPatch::Str("app_profiles", "unknown_app_policy", "bypass")
                    }
                    "browser" => TomlPatch::Str("app_profiles", "unknown_app_policy", "browser"),
                    "chat" => TomlPatch::Str("app_profiles", "unknown_app_policy", "chat"),
                    "prose" => TomlPatch::Str("app_profiles", "unknown_app_policy", "prose"),
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "invalid unknown_app_policy {raw_value:?} (expected default, bypass, browser, chat, or prose)"
                            ),
                        ));
                    }
                }
            }
            "learning.mode" => {
                let s = match raw_value.trim().to_ascii_lowercase().as_str() {
                    "full" => "full",
                    "fixes_only" | "fixes-only" | "fixesonly" => "fixes_only",
                    "off" | "none" | "disable" | "disabled" | "false" => "off",
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "invalid learning.mode {raw_value:?} (expected full, fixes_only, or off)"
                            ),
                        ));
                    }
                };
                TomlPatch::Str("learning", "mode", s)
            }
            "learning.unknown_words_scope" => {
                let s = match raw_value.trim().to_ascii_lowercase().as_str() {
                    "everywhere" | "all" => "everywhere",
                    "skip_browsers" | "skip-browsers" => "skip_browsers",
                    "prose_only" | "prose-only" | "prose" => "prose_only",
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "invalid learning.unknown_words_scope {raw_value:?} (expected everywhere, skip_browsers, or prose_only)"
                            ),
                        ));
                    }
                };
                TomlPatch::Str("learning", "unknown_words_scope", s)
            }
            "learning.fix_threshold" => {
                let n: i64 = raw_value.trim().parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid learning.fix_threshold {raw_value:?} (expected 1..=5)"),
                    )
                })?;
                if !(1..=5).contains(&n) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("learning.fix_threshold {n} out of range (expected 1..=5)"),
                    ));
                }
                TomlPatch::Int("learning", "fix_threshold", n)
            }
            "learning.unknown_threshold" => {
                let n: i64 = raw_value.trim().parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "invalid learning.unknown_threshold {raw_value:?} (expected 0..=10)"
                        ),
                    )
                })?;
                if !(0..=10).contains(&n) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("learning.unknown_threshold {n} out of range (expected 0..=10)"),
                    ));
                }
                TomlPatch::Int("learning", "unknown_threshold", n)
            }
            "learning.block_threshold" => {
                let n: i64 = raw_value.trim().parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid learning.block_threshold {raw_value:?} (expected 1..=5)"),
                    )
                })?;
                if !(1..=5).contains(&n) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("learning.block_threshold {n} out of range (expected 1..=5)"),
                    ));
                }
                TomlPatch::Int("learning", "block_threshold", n)
            }
            "learning.staged_ttl_days" => {
                let n: i64 = raw_value.trim().parse().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid learning.staged_ttl_days {raw_value:?} (expected 0..=365)"),
                    )
                })?;
                if !(0..=365).contains(&n) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("learning.staged_ttl_days {n} out of range (expected 0..=365)"),
                    ));
                }
                TomlPatch::Int("learning", "staged_ttl_days", n)
            }
            _ => unreachable!(),
        })
    }

    fn apply_toml_patch(doc: &mut DocumentMut, patch: TomlPatch) -> io::Result<()> {
        match patch {
            TomlPatch::Bool(sec, k, b) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                if sec == "settings" && k == "fix_shift_slips" {
                    tbl.remove("fix_double_cap");
                }
                if sec == "plugins" && k == "vi_lotus" {
                    tbl.remove("vi-lotus");
                }
                tbl[k] = toml_edit::value(b);
            }
            TomlPatch::Int(sec, k, n) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                tbl[k] = toml_edit::value(n);
            }
            TomlPatch::Float(sec, k, f) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                tbl[k] = toml_edit::value(f);
            }
            TomlPatch::Str(sec, k, s) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                tbl[k] = toml_edit::value(s);
            }
            TomlPatch::RemoveKey(sec, k) => {
                if let Some(tbl) = doc.get_mut(sec).and_then(Item::as_table_mut) {
                    tbl.remove(k);
                }
            }
        }
        Ok(())
    }

    fn extract_compiled(doc: &DocumentMut) -> CompiledRules {
        let mut out = CompiledRules {
            enabled: true,
            vi_lotus_enabled: true,
            undo_window_ms: 5000,
            undo_mode: UndoMode::Step,
            scorer_config: ScorerConfig::default(),
            learning: LearningConfig::default(),
            ..CompiledRules::default()
        };

        if let Some(plugins) = doc.get("plugins").and_then(Item::as_table) {
            if let Some(b) = plugins
                .get("vi_lotus")
                .or_else(|| plugins.get("vi-lotus"))
                .and_then(Item::as_bool)
            {
                out.vi_lotus_enabled = b;
            }
        }

        if let Some(settings) = doc.get("settings").and_then(Item::as_table) {
            if let Some(b) = settings.get("enabled").and_then(Item::as_bool) {
                out.enabled = b;
            }
            if let Some(ms) = settings.get("undo_window_ms").and_then(Item::as_integer) {
                if ms > 0 {
                    out.undo_window_ms = ms as u64;
                }
            }
            if let Some(um) = settings.get("undo_mode").and_then(Item::as_str) {
                out.undo_mode = match um.trim().to_ascii_lowercase().as_str() {
                    "immediate" | "instant" => UndoMode::Immediate,
                    "off" | "none" | "disable" | "disabled" | "false" => UndoMode::Off,
                    _ => UndoMode::Step,
                };
            } else if let Some(false) = settings.get("undo_mode").and_then(Item::as_bool) {
                out.undo_mode = UndoMode::Off;
            }
            if let Some(d) = settings.get("dialect").and_then(Item::as_str) {
                out.scorer_config.dialect = match d {
                    "en_US" | "us" | "en_us" => Dialect::EnUs,
                    "en_GB" | "gb" | "uk" | "en_gb" => Dialect::EnGb,
                    _ => Dialect::Mixed,
                };
            }
            if let Some(a) = settings.get("aggressiveness").and_then(Item::as_str) {
                out.scorer_config.aggressiveness = match a {
                    "conservative" => Aggressiveness::Conservative,
                    "aggressive" => Aggressiveness::Aggressive,
                    _ => Aggressiveness::Balanced,
                };
            }
            if let Some(b) = settings.get("auto_capitalize_i").and_then(Item::as_bool) {
                out.scorer_config.auto_capitalize_i = b;
            }
            if let Some(b) = settings
                .get("auto_capitalize_sentence")
                .and_then(Item::as_bool)
            {
                out.scorer_config.auto_capitalize_sentence = b;
            }
            if let Some(b) = settings
                .get("fix_shift_slips")
                .or_else(|| settings.get("fix_double_cap"))
                .and_then(Item::as_bool)
            {
                out.scorer_config.fix_shift_slips = b;
            }
            if let Some(b) = settings.get("fix_proper_nouns").and_then(Item::as_bool) {
                out.scorer_config.fix_proper_nouns = b;
            }
            if let Some(b) = settings.get("enable_contractions").and_then(Item::as_bool) {
                out.scorer_config.enable_contractions = b;
            }
            if let Some(b) = settings
                .get("enable_missed_space_split")
                .and_then(Item::as_bool)
            {
                out.scorer_config.enable_missed_space_split = b;
            }
            if let Some(b) = settings.get("expand_shorthand").and_then(Item::as_bool) {
                out.scorer_config.expand_shorthand = b;
            }
        }

        if let Some(diag) = doc.get("diagnostics").and_then(Item::as_table) {
            if let Some(b) = diag.get("event_log").and_then(Item::as_bool) {
                out.diagnostics.event_log = b;
            }
            if let Some(b) = diag.get("trace_log").and_then(Item::as_bool) {
                out.diagnostics.trace_log = b;
            }
            if let Some(lvl) = diag.get("log_level").and_then(Item::as_str) {
                out.diagnostics.log_level = EventLogLevel::parse(lvl);
            }
            if let Some(days) = diag.get("keep_days").and_then(Item::as_integer) {
                if days >= 0 {
                    out.diagnostics.keep_days = days as u32;
                }
            }
            if let Some(band) = diag
                .get("near_miss_band")
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            {
                out.diagnostics.near_miss_band = (band as f32).clamp(0.0, 1.0);
            }
            if let Some(b) = diag.get("annotate_rules").and_then(Item::as_bool) {
                out.diagnostics.annotate_rules = b;
            }
        }

        if let Some(apps) = doc.get("app_profiles").and_then(Item::as_table) {
            if let Some(pol) = apps.get("unknown_app_policy").and_then(Item::as_str) {
                out.app_profiles.unknown_app_policy = match pol.trim().to_ascii_lowercase().as_str()
                {
                    "bypass" | "off" | "disable" => Some(AppProfile::Bypass),
                    "browser" => Some(AppProfile::Browser),
                    "chat" => Some(AppProfile::Chat),
                    "prose" => Some(AppProfile::Prose),
                    "default" | "none" | "prose_default" => None,
                    _ => None,
                };
            }
            let load_set = |key: &str, dst: &mut BTreeSet<String>| {
                if let Some(arr) = apps.get(key).and_then(Item::as_array) {
                    for v in arr {
                        if let Some(s) = v.as_str() {
                            let norm = normalize_program_id(s);
                            if !norm.is_empty() {
                                dst.insert(norm);
                            }
                        }
                    }
                }
            };
            load_set("bypass", &mut out.app_profiles.bypass);
            load_set("browser", &mut out.app_profiles.browser);
            load_set("chat", &mut out.app_profiles.chat);
            load_set("prose", &mut out.app_profiles.prose);
        }

        if let Some(learn) = doc.get("learning").and_then(Item::as_table) {
            if let Some(m) = learn.get("mode").and_then(Item::as_str) {
                out.learning.mode = match m.trim().to_ascii_lowercase().as_str() {
                    "fixes_only" | "fixes-only" | "fixesonly" => LearningMode::FixesOnly,
                    "off" | "none" | "disable" | "disabled" | "false" => LearningMode::Off,
                    _ => LearningMode::Full,
                };
            }
            if let Some(s) = learn.get("unknown_words_scope").and_then(Item::as_str) {
                out.learning.unknown_words_scope = match s.trim().to_ascii_lowercase().as_str() {
                    "everywhere" | "all" => PassiveLearningScope::Everywhere,
                    "prose_only" | "prose-only" | "prose" => PassiveLearningScope::ProseOnly,
                    _ => PassiveLearningScope::SkipBrowsers,
                };
            }
            if let Some(n) = learn.get("fix_threshold").and_then(Item::as_integer) {
                out.learning.fix_threshold = n.clamp(1, 5) as u32;
            }
            if let Some(n) = learn.get("unknown_threshold").and_then(Item::as_integer) {
                out.learning.unknown_threshold = n.clamp(0, 10) as u32;
            }
            if let Some(n) = learn.get("block_threshold").and_then(Item::as_integer) {
                out.learning.block_threshold = n.clamp(1, 5) as u32;
            }
            if let Some(n) = learn.get("staged_ttl_days").and_then(Item::as_integer) {
                out.learning.staged_ttl_days = n.clamp(0, 365) as u32;
            }
        }

        if let Some(arr) = doc.get("personal_dict").and_then(Item::as_array) {
            for val in arr {
                if let Some(s) = val.as_str() {
                    let trimmed = s.trim();
                    let lower = trimmed.to_lowercase();
                    if !lower.is_empty() {
                        out.personal_dict.insert(lower.clone());
                        out.personal_dict_canonical
                            .insert(lower, trimmed.to_string());
                    }
                }
            }
        }

        if let Some(arr) = doc.get("telex_passthrough").and_then(Item::as_array) {
            for val in arr {
                if let Some(s) = val.as_str() {
                    out.telex_passthrough.insert(s.to_lowercase());
                }
            }
        }

        if let Some(arr) = doc.get("pinned").and_then(Item::as_array) {
            for val in arr {
                if let Some(s) = val.as_str() {
                    let lower = s.trim().to_lowercase();
                    if !lower.is_empty() {
                        out.pinned.insert(lower);
                    }
                }
            }
        }

        if let Some(arr) = doc.get("blocklist").and_then(Item::as_array) {
            for val in arr {
                if let Some(tbl) = val.as_inline_table() {
                    if let (Some(t), Some(r)) = (
                        tbl.get("typed").and_then(Value::as_str),
                        tbl.get("rejected").and_then(Value::as_str),
                    ) {
                        let tl = t.to_lowercase();
                        let rl = r.to_lowercase();
                        let lang = tbl
                            .get("lang")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty());
                        out.blocklist.insert((tl.clone(), rl.clone()));
                        out.scoped_blocklist.insert((lang, tl, rl));
                    }
                }
            }
        } else if let Some(arr) = doc.get("blocklist").and_then(Item::as_array_of_tables) {
            for tbl in arr {
                if let (Some(t), Some(r)) = (
                    tbl.get("typed").and_then(Item::as_str),
                    tbl.get("rejected").and_then(Item::as_str),
                ) {
                    let tl = t.to_lowercase();
                    let rl = r.to_lowercase();
                    let lang = tbl
                        .get("lang")
                        .and_then(Item::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    out.blocklist.insert((tl.clone(), rl.clone()));
                    out.scoped_blocklist.insert((lang, tl, rl));
                }
            }
        }

        if let Some(tbl) = doc.get("corrections").and_then(Item::as_table) {
            for (k, v) in tbl {
                if let Some(target) = v.as_str() {
                    out.corrections.insert(k.to_lowercase(), target.to_string());
                }
            }
        }

        if let Some(tbl) = doc.get("context_corrections").and_then(Item::as_table) {
            for (k, v) in tbl {
                if let (Some((prev, typed)), Some(target)) = (k.split_once(' '), v.as_str()) {
                    out.context_corrections.insert(
                        (prev.trim().to_lowercase(), typed.trim().to_lowercase()),
                        target.to_string(),
                    );
                }
            }
        }

        if let Some(tbl) = doc.get("snippets").and_then(Item::as_table) {
            for (k, v) in tbl {
                if let Some(exp) = v.as_str() {
                    out.snippets.insert(k.to_string(), exp.to_string());
                }
            }
        }

        if let Some(lang_tbl) = doc.get("lang").and_then(Item::as_table) {
            for (lang_key, sub_item) in lang_tbl {
                if let Some(sub) = sub_item.as_table() {
                    if let Some(arr) = sub.get("personal_dict").and_then(Item::as_array) {
                        let set = out
                            .lang_personal_dict
                            .entry(lang_key.to_string())
                            .or_default();
                        let canon_map = out
                            .lang_personal_dict_canonical
                            .entry(lang_key.to_string())
                            .or_default();
                        for val in arr {
                            if let Some(s) = val.as_str() {
                                let trimmed = s.trim();
                                let lower = trimmed.to_lowercase();
                                if !lower.is_empty() {
                                    set.insert(lower.clone());
                                    canon_map.insert(lower, trimmed.to_string());
                                }
                            }
                        }
                    }
                    if let Some(corr) = sub.get("corrections").and_then(Item::as_table) {
                        let map = out
                            .lang_corrections
                            .entry(lang_key.to_string())
                            .or_default();
                        for (k, v) in corr {
                            if let Some(t) = v.as_str() {
                                map.insert(k.to_lowercase(), t.to_string());
                            }
                        }
                    }
                }
            }
        }

        out
    }
}

/// Read-only `UserRuleView` scoped to an explicit `lang` and `session_id` without mutating `RuleStore.active_lang`.
pub struct LangRuleView<'a> {
    store: &'a RuleStore,
    lang: &'a str,
    session_id: u64,
}

impl RuleStore {
    pub fn view_for<'a>(&'a self, lang: &'a str) -> LangRuleView<'a> {
        LangRuleView {
            store: self,
            lang,
            session_id: self.active_session_id,
        }
    }

    pub fn view_for_session<'a>(&'a self, lang: &'a str, session_id: u64) -> LangRuleView<'a> {
        LangRuleView {
            store: self,
            lang,
            session_id,
        }
    }
}

impl<'a> LangRuleView<'a> {
    fn snippet_ref(&self, trigger: &str) -> Option<&'a str> {
        self.store.compiled.snippets.get(trigger).map(String::as_str)
    }

    fn context_rule_ref(&self, prev_lower: &str, typed_lower: &str) -> Option<&'a str> {
        self.store
            .compiled
            .context_corrections
            .get(&(prev_lower, typed_lower) as &dyn StrPairKey)
            .map(String::as_str)
    }

    fn correction_ref(&self, typed_lower: &str) -> Option<&'a str> {
        let lang = self.lang;
        if let Some(target) = self
            .store
            .compiled
            .lang_corrections
            .get(lang)
            .and_then(|m| m.get(typed_lower))
            .map(String::as_str)
        {
            return Some(target);
        }
        if lang == "en" || lang.is_empty() {
            self.store
                .compiled
                .corrections
                .get(typed_lower)
                .map(String::as_str)
        } else {
            None
        }
    }

    fn personal_canonical_ref(&self, lower_word: &str) -> Option<&'a str> {
        let lang = self.lang;
        if lang != "en" {
            if let Some(c) = self
                .store
                .compiled
                .lang_personal_dict_canonical
                .get(lang)
                .and_then(|m| m.get(lower_word))
            {
                return Some(c.as_str());
            }
        }
        self.store
            .compiled
            .personal_dict_canonical
            .get(lower_word)
            .map(String::as_str)
    }

    fn personal_words_ref(&self) -> Option<&'a BTreeSet<String>> {
        Some(&self.store.compiled.personal_dict)
    }

    fn lang_personal_words_ref(&self) -> Option<&'a BTreeSet<String>> {
        let lang = self.lang;
        if lang != "en" {
            self.store.compiled.lang_personal_dict.get(lang)
        } else {
            None
        }
    }
}

impl UserRuleView for LangRuleView<'_> {
    fn lookup_snippet(&self, trigger: &str) -> Option<&str> {
        self.snippet_ref(trigger)
    }

    fn lookup_context_rule(&self, prev_lower: &str, typed_lower: &str) -> Option<&str> {
        self.context_rule_ref(prev_lower, typed_lower)
    }

    fn lookup_correction(&self, typed_lower: &str) -> Option<&str> {
        self.correction_ref(typed_lower)
    }

    fn is_personal_word(&self, lower_word: &str) -> bool {
        let lang = self.lang;
        if lang != "en"
            && self
                .store
                .compiled
                .lang_personal_dict
                .get(lang)
                .is_some_and(|s| s.contains(lower_word))
        {
            return true;
        }
        self.store.compiled.personal_dict.contains(lower_word)
    }

    fn lookup_personal_canonical(&self, lower_word: &str) -> Option<&str> {
        self.personal_canonical_ref(lower_word)
    }

    fn is_undo_shielded(&self, lower_word: &str) -> bool {
        let key = &(self.lang, lower_word) as &dyn StrPairKey;
        if self.session_id == 0 {
            if self.store.session_shielded_words.contains(key) {
                return true;
            }
        } else if let Some(slot) = self.store.session_slots.get(&self.session_id) {
            if slot.session_shielded_words.contains(key) {
                return true;
            }
        }
        self.store.undo_shielded_words.contains(key)
    }

    fn is_pair_blocked(&self, typed_lower: &str, candidate_lower: &str) -> bool {
        if self.session_id == 0 {
            if self
                .store
                .session_blocked_pairs
                .contains(&(typed_lower, candidate_lower) as &dyn StrPairKey)
            {
                return true;
            }
        } else if let Some(slot) = self.store.session_slots.get(&self.session_id) {
            if slot
                .session_blocked_pairs
                .contains(&(self.lang, typed_lower, candidate_lower) as &dyn StrTripleKey)
            {
                return true;
            }
        }
        self.store
            .compiled
            .is_blocklisted_for(self.lang, typed_lower, candidate_lower)
    }

    fn is_pinned(&self, lower_word: &str) -> bool {
        self.store.compiled.pinned.contains(lower_word)
    }

    fn trouble_word_boost(&self, candidate_lower: &str) -> f32 {
        match self.store.state.trouble_words.get(candidate_lower).copied() {
            Some(cnt) if cnt >= 2 => (0.06 * (cnt.min(4) as f32)).min(0.22),
            _ => 0.0,
        }
    }

    fn space_habit_boost(&self, habit: SpaceHabitKind) -> f32 {
        let h = &self.store.state.space_habits;
        let hits = match habit {
            SpaceHabitKind::MissedSpace => h.missed_space,
            SpaceHabitKind::LateSpace => h.late_space,
            SpaceHabitKind::EarlySpace => h.early_space,
            SpaceHabitKind::ExtraSpace => h.extra_space,
        };
        let pos = if hits >= 2 {
            (0.025 * (hits.min(6) - 1) as f32).min(0.10)
        } else {
            0.0
        };
        let brake = (0.04 * (h.space_fix_undos.min(4) as f32)).min(0.12);
        (pos - brake).clamp(-0.12, 0.10)
    }

    fn personal_word_freq(&self, lower_word: &str) -> u8 {
        let lang = self.lang;
        let key = if lang != "en"
            && self
                .store
                .compiled
                .lang_personal_dict
                .get(lang)
                .is_some_and(|s| s.contains(lower_word))
        {
            RuleStore::stat_key_word(lang, lower_word)
        } else if self.store.compiled.personal_dict.contains(lower_word) {
            RuleStore::stat_key_word("en", lower_word)
        } else {
            return 175;
        };
        let base_hits = self
            .store
            .state
            .rule_stats
            .get(&key)
            .map(|s| s.hits)
            .unwrap_or(0);
        let pending = self
            .store
            .pending_personal_hits
            .get(&key)
            .map(|(d, _)| *d)
            .unwrap_or(0);
        let total = base_hits.saturating_add(pending);
        (175.0 + 15.0 * ((1.0 + total as f32).ln()))
            .round()
            .clamp(175.0, 225.0) as u8
    }

    fn personal_words(&self) -> Option<&BTreeSet<String>> {
        self.personal_words_ref()
    }

    fn lang_personal_words(&self) -> Option<&BTreeSet<String>> {
        self.lang_personal_words_ref()
    }

    fn is_recent_word(&self, lower_word: &str) -> bool {
        self.store.is_recent_word_for(self.lang, lower_word)
    }

    fn recency_boost(&self, lower_word: &str) -> f32 {
        self.store.recency_boost_for(self.lang, lower_word)
    }

    fn pair_cooldown_penalty(&self, typed_lower: &str, candidate_lower: &str) -> f32 {
        self.store.pair_cooldown_penalty_for_session(
            self.session_id,
            self.lang,
            typed_lower,
            candidate_lower,
        )
    }

    fn trouble_word_count(&self, candidate_lower: &str) -> u32 {
        self.store
            .state
            .trouble_words
            .get(candidate_lower)
            .copied()
            .unwrap_or(0)
    }

    fn trouble_words(&self) -> Option<&BTreeMap<String, u32>> {
        Some(&self.store.state.trouble_words)
    }

    fn motor_edit_boost(&self, typed_lower: &str, cand_lower: &str) -> f32 {
        self.store.motor_edit_boost_for(typed_lower, cand_lower)
    }
}

impl UserRuleView for RuleStore {
    fn lookup_snippet(&self, trigger: &str) -> Option<&str> {
        self.view_for(self.active_lang.as_str()).snippet_ref(trigger)
    }

    fn lookup_context_rule(&self, prev_lower: &str, typed_lower: &str) -> Option<&str> {
        self.view_for(self.active_lang.as_str())
            .context_rule_ref(prev_lower, typed_lower)
    }

    fn lookup_correction(&self, typed_lower: &str) -> Option<&str> {
        self.view_for(self.active_lang.as_str())
            .correction_ref(typed_lower)
    }

    fn is_personal_word(&self, lower_word: &str) -> bool {
        self.view_for(self.active_lang.as_str())
            .is_personal_word(lower_word)
    }

    fn lookup_personal_canonical(&self, lower_word: &str) -> Option<&str> {
        self.view_for(self.active_lang.as_str())
            .personal_canonical_ref(lower_word)
    }

    fn is_undo_shielded(&self, lower_word: &str) -> bool {
        self.view_for(self.active_lang.as_str())
            .is_undo_shielded(lower_word)
    }

    fn is_pair_blocked(&self, typed_lower: &str, candidate_lower: &str) -> bool {
        self.view_for(self.active_lang.as_str())
            .is_pair_blocked(typed_lower, candidate_lower)
    }

    fn is_pinned(&self, lower_word: &str) -> bool {
        self.view_for(self.active_lang.as_str()).is_pinned(lower_word)
    }

    fn trouble_word_boost(&self, candidate_lower: &str) -> f32 {
        self.view_for(self.active_lang.as_str())
            .trouble_word_boost(candidate_lower)
    }

    fn space_habit_boost(&self, habit: SpaceHabitKind) -> f32 {
        self.view_for(self.active_lang.as_str())
            .space_habit_boost(habit)
    }

    fn personal_word_freq(&self, lower_word: &str) -> u8 {
        self.view_for(self.active_lang.as_str())
            .personal_word_freq(lower_word)
    }

    fn personal_words(&self) -> Option<&BTreeSet<String>> {
        self.view_for(self.active_lang.as_str()).personal_words_ref()
    }

    fn lang_personal_words(&self) -> Option<&BTreeSet<String>> {
        self.view_for(self.active_lang.as_str())
            .lang_personal_words_ref()
    }

    fn is_recent_word(&self, lower_word: &str) -> bool {
        self.is_recent_word_for(self.active_lang.as_str(), lower_word)
    }

    fn recency_boost(&self, lower_word: &str) -> f32 {
        self.recency_boost_for(self.active_lang.as_str(), lower_word)
    }

    fn pair_cooldown_penalty(&self, typed_lower: &str, candidate_lower: &str) -> f32 {
        self.pair_cooldown_penalty_for(typed_lower, candidate_lower)
    }

    fn trouble_word_count(&self, candidate_lower: &str) -> u32 {
        self.state
            .trouble_words
            .get(candidate_lower)
            .copied()
            .unwrap_or(0)
    }

    fn trouble_words(&self) -> Option<&BTreeMap<String, u32>> {
        Some(&self.state.trouble_words)
    }

    fn motor_edit_boost(&self, typed_lower: &str, cand_lower: &str) -> f32 {
        self.motor_edit_boost_for(typed_lower, cand_lower)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{KeyInput, SmartKeyEngine, SmartKeySession};

    fn temp_store_dir(tag: &str) -> PathBuf {
        let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "smartkey_store_test_{tag}_{}_{nonce}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_writes_leave_no_tmp_files_and_quarantine_corrupt_state() {
        let dir = temp_store_dir("atomic_quarantine");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        store.add_correction(&LangId::en(), "fomr", "from");
        store.log_autocorrect_applied("fomr", "from", MatchKind::UserCorrectionRule);

        let leftovers: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        // Write truncated JSON to `learner_state.json` -> reload quarantines it instead of silent loss
        let broken_json = b"{\"staged_corrections\": {\"en:fomr->from\": ";
        fs::write(&state_path, broken_json).unwrap();

        let reloaded =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert!(reloaded.state().applied_counts.is_empty());

        let quarantined: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.starts_with("learner_state.json.corrupt-"))
            })
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read(&quarantined[0]).unwrap(), broken_json);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_rules_toml_preserves_disabled_flags_and_surfaces_parse_lock_error() {
        let dir = temp_store_dir("parse_locked");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let broken_toml = "\
version = 1
[settings]
enabled = false
[plugins]
vi_lotus = false
[corrections
fomr = \"from\"
";
        fs::write(&rules_path, broken_toml).unwrap();

        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert!(store.is_parse_locked());
        assert!(store.parse_error().is_some());
        assert!(
            !store.compiled().enabled,
            "broken rules.toml with enabled = false must NOT silently re-enable SmartKey"
        );
        assert!(
            !store.compiled().vi_lotus_enabled,
            "broken rules.toml with vi_lotus = false must NOT silently re-enable vi_lotus"
        );

        // Mutating setters must return InvalidData error instead of claiming success while no-oping
        let err = store.set_enabled(true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            fs::read_to_string(&rules_path).unwrap(),
            broken_toml,
            "user's broken rules.toml must remain untouched in place"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_reset_and_learner_sync_external_edits_before_flushing() {
        let dir = temp_store_dir("sync_ordering");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let store_addon =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        let mut engine = SmartKeyEngine::new_bundled(store_addon).unwrap();
        let mut session = SmartKeySession::new();

        // Addon types an unknown word ("qwfp ") and applies a fix so `applied_counts` is populated
        for ch in "teh qwfp ".chars() {
            session.process_key(&mut engine, KeyInput::Char(ch), 100);
        }
        assert_eq!(
            engine.store().state().applied_counts.get("teh->the"),
            Some(&1)
        );

        // Simulate CLI running `smartkey disable` + `smartkey log --clear` in another process
        let mut store_cli =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        store_cli.set_enabled(false).unwrap();
        store_cli.clear_diagnostic_logs().unwrap();

        // Focus loss triggers `session.reset(&mut engine)`: must reload external edits BEFORE
        // flushing `pending_unknown`, so `applied_counts` stays cleared and `enabled` becomes false!
        let _ = session.reset(&mut engine);
        assert!(!engine.store().compiled().enabled);
        assert!(
            engine.store().state().applied_counts.is_empty(),
            "session.reset must not clobber external CLI log --clear"
        );

        let on_disk: LearnerState =
            serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
        assert!(on_disk.applied_counts.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn confidence_tiers_and_prune_lifecycle() {
        let dir = temp_store_dir("confidence_prune");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        {
            let mut store =
                RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                    .unwrap();
            store.add_correction(&LangId::en(), "teh", "the");
            store.add_correction(&LangId::en(), "oldfix", "fixed");
            store.add_personal_word_with_stage(&LangId::en(), "domixi", "untouched_3x");
            store.add_personal_word_with_stage(&LangId::en(), "hypr", "case_fix_2x");
            store
                .set_user_correction(&LangId::en(), "adn", "and")
                .unwrap();

            assert_eq!(
                store.classify_rule_confidence("word:en:domixi").0,
                ConfidenceTier::Suspect
            );
            assert_eq!(
                store.classify_rule_confidence("fix:en:teh").0,
                ConfidenceTier::Provisional
            );
            assert_eq!(
                store.classify_rule_confidence("word:en:hypr").0,
                ConfidenceTier::Provisional
            );
            assert_eq!(
                store.classify_rule_confidence("fix:en:adn").0,
                ConfidenceTier::Manual
            );

            for _ in 0..3 {
                store.log_autocorrect_applied("teh", "the", MatchKind::UserCorrectionRule);
            }
            assert_eq!(
                store.classify_rule_confidence("fix:en:teh").0,
                ConfidenceTier::Confirmed
            );

            store.log_backspace_undo("teh", "the", UndoResolution::Triggered);
            assert_eq!(
                store.classify_rule_confidence("fix:en:teh").0,
                ConfidenceTier::Suspect
            );

            // Clearing logs must preserve `rule_stats` (hit counts and origin).
            store.clear_diagnostic_logs().unwrap();
            let (tier_dom, stat_dom, _, _) = store.classify_rule_confidence("word:en:domixi");
            assert_eq!(tier_dom, ConfidenceTier::Suspect);
            assert_eq!(stat_dom.map(|s| s.origin), Some(RuleOrigin::Untouched3x));
            assert_eq!(store.classify_rule_confidence("fix:en:teh").2, 3);
        }

        // Append an untracked rule directly in TOML and test dry-run + live prune.
        let mut toml_raw = fs::read_to_string(&rules_path).unwrap();
        toml_raw.push_str("\n# manual raw entry\nrawtypo = \"fixed\"\n");
        let patched =
            toml_raw.replacen("[corrections]", "[corrections]\nhandedited = \"clean\"", 1);
        fs::write(&rules_path, patched).unwrap();

        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert_eq!(
            store.classify_rule_confidence("fix:en:handedited").0,
            ConfidenceTier::Manual
        );

        let future_ms = current_epoch_ms() + 40 * 86_400_000;
        let dry_report = store
            .prune_rules(
                future_ms,
                &PruneOptions {
                    older_than_ms: 30 * 86_400_000,
                    max_hits: 0,
                    kinds: PruneKinds::default(),
                    include_manual: false,
                    dry_run: true,
                },
            )
            .unwrap();
        assert_eq!(dry_report.removed_count, 0);
        assert_eq!(dry_report.skipped_untracked, 1);
        assert_eq!(dry_report.matched.len(), 1);
        assert_eq!(dry_report.matched[0].key, "fix:en:oldfix");
        assert!(store.compiled().corrections.contains_key("oldfix"));

        let real_report = store
            .prune_rules(
                future_ms,
                &PruneOptions {
                    older_than_ms: 30 * 86_400_000,
                    max_hits: 0,
                    kinds: PruneKinds::default(),
                    include_manual: false,
                    dry_run: false,
                },
            )
            .unwrap();
        assert_eq!(real_report.removed_count, 1);
        assert!(!store.compiled().corrections.contains_key("oldfix"));
        assert!(store.compiled().corrections.contains_key("teh"));
        assert!(store.compiled().corrections.contains_key("adn"));
        assert!(store.compiled().corrections.contains_key("handedited"));
        assert!(!store.state().rule_stats.contains_key("fix:en:oldfix"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_profile_classifier_unifies_builtins_overrides_unknown_policy_and_crud() {
        let dir = std::env::temp_dir().join(format!(
            "smartkey_app_profiles_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("state.json");
        fs::write(
            &rules_path,
            "# keep user header\n[app_profiles]\nunknown_app_policy = \"default\"\nbypass = [\"/usr/bin/CustomTerm\"]\n",
        )
        .unwrap();

        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();

        assert_eq!(normalize_program_id("/usr/bin/ZCode"), "zcode");
        assert_eq!(
            store.compiled().app_profiles.unknown_app_policy,
            None,
            "unknown_app_policy = \"default\" must clear override rather than coercing to Prose"
        );
        assert_eq!(
            store.compiled().app_profiles.classify_app("zcode"),
            (AppProfile::Bypass, "program-list")
        );
        assert_eq!(
            store
                .compiled()
                .app_profiles
                .classify_app("/opt/CustomTerm"),
            (AppProfile::Bypass, "user-app-override")
        );
        assert_eq!(
            store
                .compiled()
                .app_profiles
                .classify_app("org.mozilla.firefox"),
            (AppProfile::Browser, "browser")
        );
        assert_eq!(
            store.compiled().app_profiles.classify_app("vesktop"),
            (AppProfile::Chat, "chat")
        );
        assert_eq!(
            store.compiled().app_profiles.classify_app("obsidian"),
            (AppProfile::Prose, "prose")
        );

        // Switching unknown_app_policy to bypass applies both to empty IDs and unknown named apps,
        // while built-in Browser/Chat and explicit Prose overrides keep their intended profiles.
        store
            .set_setting("app_profiles.unknown_app_policy", "bypass")
            .unwrap();
        assert_eq!(
            store.compiled().app_profiles.classify_app(""),
            (AppProfile::Bypass, "unknown-app-policy")
        );
        assert_eq!(
            store
                .compiled()
                .app_profiles
                .classify_app("my-custom-editor"),
            (AppProfile::Bypass, "unknown-app-policy")
        );
        assert_eq!(
            store
                .compiled()
                .app_profiles
                .classify_override("my-custom-editor"),
            Some(AppProfile::Bypass)
        );
        assert_eq!(
            store.compiled().app_profiles.classify_app("firefox"),
            (AppProfile::Browser, "browser")
        );

        // Explicit CRUD moves across buckets cleanly and preserves TOML comments.
        assert!(store
            .add_app_profile_override(AppProfile::Prose, "obsidian")
            .unwrap());
        assert!(!store
            .add_app_profile_override(AppProfile::Prose, "obsidian")
            .unwrap());
        assert_eq!(
            store.compiled().app_profiles.classify_app("obsidian"),
            (AppProfile::Prose, "user-app-override")
        );

        assert!(store
            .add_app_profile_override(AppProfile::Bypass, "/usr/bin/Obsidian")
            .unwrap());
        assert_eq!(
            store.compiled().app_profiles.classify_app("obsidian"),
            (AppProfile::Bypass, "user-app-override")
        );
        assert!(!store.compiled().app_profiles.prose.contains("obsidian"));

        assert!(store.remove_app_profile_override(None, "obsidian").unwrap());
        assert!(!store
            .remove_app_profile_override(Some(AppProfile::Bypass), "obsidian")
            .unwrap());
        assert_eq!(
            store.compiled().app_profiles.classify_app("obsidian"),
            (AppProfile::Bypass, "unknown-app-policy")
        );

        let raw = fs::read_to_string(&rules_path).unwrap();
        assert!(raw.contains("# keep user header"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lookup_correction_scopes_top_level_table_to_en_and_keeps_snippets_global() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        store.add_correction(&LangId::en(), "r", "or");
        store.add_correction(&LangId::vi(), "dak", "Đắk");
        store.add_correction(&LangId("es".to_string()), "xqtypo", "porque");
        store.set_snippet(";sig", "Best regards").unwrap();

        // Active lang "en" sees top-level [corrections], not [lang.vi.corrections] / [lang.es.corrections]
        store.set_active_lang(LangId::en());
        assert_eq!(store.lookup_correction("r"), Some("or"));
        assert_eq!(store.lookup_correction("dak"), None);
        assert_eq!(store.lookup_correction("xqtypo"), None);
        assert_eq!(store.lookup_snippet(";sig"), Some("Best regards"));

        // Empty lang falls back to top-level [corrections]
        store.set_active_lang(LangId(String::new()));
        assert_eq!(store.lookup_correction("r"), Some("or"));
        assert_eq!(store.lookup_correction("dak"), None);
        assert_eq!(store.lookup_snippet(";sig"), Some("Best regards"));

        // Active lang "vi" sees [lang.vi.corrections] ONLY, never top-level English [corrections]
        store.set_active_lang(LangId::vi());
        assert_eq!(store.lookup_correction("r"), None);
        assert_eq!(store.lookup_correction("dak"), Some("Đắk"));
        assert_eq!(store.lookup_correction("xqtypo"), None);
        assert_eq!(store.lookup_snippet(";sig"), Some("Best regards"));

        // Active lang "es" sees [lang.es.corrections] ONLY
        store.set_active_lang(LangId("es".to_string()));
        assert_eq!(store.lookup_correction("r"), None);
        assert_eq!(store.lookup_correction("dak"), None);
        assert_eq!(store.lookup_correction("xqtypo"), Some("porque"));
        assert_eq!(store.lookup_snippet(";sig"), Some("Best regards"));
    }

    #[test]
    fn undo_mode_setting_round_trips_and_validates() {
        let dir = temp_store_dir("undo_mode_setting");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        {
            let mut store =
                RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                    .unwrap();
            assert_eq!(store.compiled().undo_mode, UndoMode::Step);
            assert_eq!(
                store.get_setting("undo_mode").as_deref(),
                Some("step")
            );
            assert!(store
                .list_settings()
                .iter()
                .any(|(k, v)| *k == "settings.undo_mode" && v == "step"));

            let (canon, val) = store.set_setting("undo_mode", "immediate").unwrap();
            assert_eq!(canon, "settings.undo_mode");
            assert_eq!(val, "immediate");
            assert_eq!(store.compiled().undo_mode, UndoMode::Immediate);

            let (_, val2) = store.set_setting("settings.undo_mode", "off").unwrap();
            assert_eq!(val2, "off");
            assert_eq!(store.compiled().undo_mode, UndoMode::Off);

            let err = store.set_setting("undo_mode", "bogus").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        // Verify persisted value reloads cleanly and bool fallback works too.
        let reloaded =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert_eq!(reloaded.compiled().undo_mode, UndoMode::Off);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_store_writers_preserve_all_updates_under_file_lock() {
        let dir = temp_store_dir("concurrent_file_lock");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let mut handles = Vec::new();
        for tid in 0..2 {
            let rp = rules_path.clone();
            let sp = state_path.clone();
            handles.push(std::thread::spawn(move || {
                let mut store = RuleStore::load_or_init(rp, sp, Preset::Balanced).unwrap();
                for i in 0..15 {
                    let word = format!("CustomWord{tid}_{i}");
                    store.add_user_personal_word(&LangId::en(), &word).unwrap();
                    let typed = format!("t{tid}_{i}");
                    let fixed = format!("f{tid}_{i}");
                    store
                        .set_user_correction(&LangId::en(), &typed, &fixed)
                        .unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let reloaded =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        for tid in 0..2 {
            for i in 0..15 {
                let word = format!("customword{tid}_{i}");
                assert!(
                    reloaded.compiled().personal_dict.contains(&word),
                    "missing concurrent personal word {word}"
                );
                let typed = format!("t{tid}_{i}");
                assert_eq!(
                    reloaded.compiled().corrections.get(&typed).map(String::as_str),
                    Some(format!("f{tid}_{i}").as_str()),
                    "missing concurrent correction {typed}"
                );
                assert!(
                    reloaded
                        .state()
                        .rule_stats
                        .contains_key(&RuleStore::stat_key_fix("en", &typed)),
                    "missing concurrent rule_stats for {typed}"
                );
            }
        }

        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            assert!(!name.contains(".tmp."), "leftover tmp file: {name}");
            assert!(!name.contains(".corrupt-"), "unexpected corrupt file: {name}");
        }
        assert!(dir.join(".smartkey.lock").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dismiss_staged_entry_removes_each_queue_and_persists() {
        let dir = temp_store_dir("dismiss_staged");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        {
            let mut store =
                RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                    .unwrap();
            let st = store.state_mut();
            st.staged_corrections
                .insert("en:teh->the".to_string(), 1);
            st.staged_corrections
                .insert("case:en:github".to_string(), 1);
            st.staged_context
                .insert("over|ther->there".to_string(), 1);
            st.untouched_unknowns
                .insert("en:hyprland".to_string(), 2);
            st.staged_personal_canonical
                .insert("en:hyprland".to_string(), "Hyprland".to_string());
            st.staged_telex_passthrough.insert("aur".to_string(), 1);
            st.staged_telex_repairs.insert("was".to_string(), 1);
            store.flush_state().unwrap();

            assert!(store.dismiss_staged_entry("fix", "en:teh->the").unwrap());
            assert!(store
                .dismiss_staged_entry("case_fix", "case:en:github")
                .unwrap());
            assert!(store
                .dismiss_staged_entry("context", "over|ther->there")
                .unwrap());
            assert!(store
                .dismiss_staged_entry("untouched_word", "en:hyprland")
                .unwrap());
            assert!(store
                .dismiss_staged_entry("telex_passthrough", "aur")
                .unwrap());
            assert!(store
                .dismiss_staged_entry("telex_passthrough", "was")
                .unwrap());
            assert!(!store.dismiss_staged_entry("fix", "missing").unwrap());
            assert!(!store.dismiss_staged_entry("unknown_queue", "k").unwrap());
        }

        let reloaded =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        let st = reloaded.state();
        assert!(st.staged_corrections.is_empty());
        assert!(st.staged_context.is_empty());
        assert!(st.untouched_unknowns.is_empty());
        assert!(st.staged_personal_canonical.is_empty());
        assert!(st.staged_telex_passthrough.is_empty());
        assert!(st.staged_telex_repairs.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_exe_paths_normalize_and_classify_correctly() {
        assert_eq!(
            normalize_program_id(r"C:\Program Files\Microsoft VS Code\Code.exe"),
            "code"
        );
        assert_eq!(normalize_program_id(r"C:\Windows\System32\cmd.exe"), "cmd");
        assert_eq!(normalize_program_id("UniKeyNT.exe"), "unikeynt");
        assert_eq!(normalize_program_id("Zalo.exe"), "zalo");
        assert_eq!(normalize_program_id("brave.exe"), "brave");
        assert_eq!(normalize_program_id("notepad.exe"), "notepad");
        assert_eq!(
            normalize_program_id("org.gnome.Console"),
            "org.gnome.console"
        );

        let store = RuleStore::in_memory(Preset::Balanced);
        let apps = &store.compiled().app_profiles;
        assert_eq!(
            apps.classify_app(r"C:\Program Files\Microsoft VS Code\Code.exe"),
            (AppProfile::Bypass, "program-list")
        );
        assert_eq!(
            apps.classify_app(r"C:\Windows\System32\cmd.exe"),
            (AppProfile::Bypass, "program-list")
        );
        assert_eq!(
            apps.classify_app("UniKeyNT.exe"),
            (AppProfile::Bypass, "program-list")
        );
        assert_eq!(apps.classify_app("Zalo.exe"), (AppProfile::Chat, "chat"));
        assert_eq!(
            apps.classify_app("brave.exe"),
            (AppProfile::Browser, "browser")
        );
        assert_eq!(
            apps.classify_app("notepad.exe"),
            (AppProfile::Prose, "prose")
        );
        assert_eq!(
            apps.classify_app("org.gnome.Console"),
            (AppProfile::Bypass, "program-list")
        );
    }

    #[test]
    fn multi_engine_concurrent_learner_graduates_all_rules_without_clobber() {
        use crate::learner::{record_manual_edit, record_undo_keep_verbatim, LearnEvent};
        use crate::lexicon::PackLexicon;

        let dir = temp_store_dir("concurrent_learner_lock");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");
        // Seed initial files before spawning workers.
        let _seed =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        drop(_seed);

        let lex = PackLexicon::from_word_list(&[("form", 200), ("from", 200), ("time", 200)], &[], &[])
            .unwrap();

        std::thread::scope(|scope| {
            let rp1 = rules_path.clone();
            let sp1 = state_path.clone();
            let lex_ref = &lex;
            let t1 = scope.spawn(move || {
                let mut store = RuleStore::load_or_init(rp1, sp1, Preset::Balanced).unwrap();
                let ev1 = record_manual_edit(
                    &mut store,
                    Some(lex_ref),
                    &LangId::en(),
                    None,
                    "fomr",
                    "form",
                );
                let ev2 = record_manual_edit(
                    &mut store,
                    Some(lex_ref),
                    &LangId::en(),
                    None,
                    "fomr",
                    "form",
                );
                assert!(matches!(
                    ev1,
                    LearnEvent::StagedCorrection { count: 1, .. }
                ));
                assert!(matches!(ev2, LearnEvent::GraduatedCorrection { .. }));
            });

            let rp2 = rules_path.clone();
            let sp2 = state_path.clone();
            let t2 = scope.spawn(move || {
                let mut store = RuleStore::load_or_init(rp2, sp2, Preset::Balanced).unwrap();
                let ev1 = record_undo_keep_verbatim(
                    &mut store,
                    Some(lex_ref),
                    &LangId::en(),
                    "customkeep",
                    "time",
                );
                let ev2 = record_undo_keep_verbatim(
                    &mut store,
                    Some(lex_ref),
                    &LangId::en(),
                    "customkeep",
                    "time",
                );
                assert!(matches!(ev1, LearnEvent::ShieldedWordSession { .. }));
                assert!(matches!(ev2, LearnEvent::GraduatedUndoKeep { .. }));
            });

            t1.join().unwrap();
            t2.join().unwrap();
        });

        let reloaded = RuleStore::load_or_init(rules_path, state_path, Preset::Balanced).unwrap();
        assert_eq!(
            reloaded.compiled().corrections.get("fomr").map(String::as_str),
            Some("form"),
            "concurrent manual edit graduation must survive sibling writer"
        );
        assert!(
            reloaded.compiled().personal_dict.contains("customkeep"),
            "concurrent undo-keep graduation must survive sibling writer"
        );
        assert!(reloaded
            .compiled()
            .blocklist
            .contains(&("customkeep".to_string(), "time".to_string())));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_settings_batch_updates_atomically_and_preserves_comments() {
        let dir = temp_store_dir("settings_batch_atomic");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");
        fs::write(
            &rules_path,
            "# user header comment\n[settings]\n# keep enabled comment\nenabled = true\n",
        )
        .unwrap();

        let mut store = RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced).unwrap();
        store
            .set_settings_batch(&[
                ("settings.enabled", "false"),
                ("settings.aggressiveness", "aggressive"),
                ("settings.undo_window_ms", "2500"),
                ("plugins.vi_lotus", "false"),
                ("diagnostics.keep_days", "30"),
                ("diagnostics.near_miss_band", "0.25"),
                ("app_profiles.unknown_app_policy", "chat"),
            ])
            .unwrap();

        let raw = fs::read_to_string(&rules_path).unwrap();
        assert!(raw.contains("# user header comment"));
        assert!(raw.contains("# keep enabled comment"));
        assert!(!store.compiled().enabled);
        assert_eq!(
            store.compiled().scorer_config.aggressiveness,
            Aggressiveness::Aggressive
        );
        assert_eq!(store.compiled().undo_window_ms, 2500);
        assert!(!store.compiled().vi_lotus_enabled);
        assert_eq!(store.compiled().diagnostics.keep_days, 30);
        assert!((store.compiled().diagnostics.near_miss_band - 0.25).abs() < 1e-6);
        assert_eq!(
            store.compiled().app_profiles.unknown_app_policy,
            Some(AppProfile::Chat)
        );

        let reloaded = RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
        assert_eq!(reloaded.get_setting("settings.enabled").as_deref(), Some("false"));
        assert_eq!(
            reloaded
                .get_setting("app_profiles.unknown_app_policy")
                .as_deref(),
            Some("chat")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_settings_batch_rejects_invalid_without_partial_writes() {
        let dir = temp_store_dir("settings_batch_invalid");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let mut store = RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
        let before = fs::read_to_string(&rules_path).unwrap();

        let err = store
            .set_settings_batch(&[
                ("settings.enabled", "false"),
                ("settings.undo_window_ms", "50"),
            ])
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(store.compiled().enabled);
        assert_eq!(fs::read_to_string(&rules_path).unwrap(), before);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_settings_batch_refuses_when_parse_locked() {
        let dir = temp_store_dir("settings_batch_parse_locked");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");
        let broken = "[settings\nenabled = true\n";
        fs::write(&rules_path, broken).unwrap();

        let mut store = RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
        assert!(store.is_parse_locked());

        let err = store
            .set_settings_batch(&[("settings.enabled", "false")])
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(&rules_path).unwrap(), broken);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn learning_settings_round_trip_privacy_gate_and_unix_0600_permissions() {
        let dir = temp_store_dir("learning_settings_privacy");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        {
            let mut store =
                RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                    .unwrap();
            assert_eq!(store.get_setting("learning.mode").as_deref(), Some("full"));
            assert_eq!(
                store.get_setting("learning.unknown_words_scope").as_deref(),
                Some("skip_browsers")
            );
            assert_eq!(store.get_setting("learning.fix_threshold").as_deref(), Some("2"));
            assert_eq!(store.get_setting("learning.unknown_threshold").as_deref(), Some("3"));
            assert_eq!(store.get_setting("learning.block_threshold").as_deref(), Some("1"));
            assert_eq!(store.get_setting("learning.staged_ttl_days").as_deref(), Some("14"));

            store
                .set_settings_batch(&[
                    ("learning.mode", "fixes_only"),
                    ("learning.unknown_words_scope", "prose_only"),
                    ("learning.fix_threshold", "4"),
                    ("learning.unknown_threshold", "5"),
                    ("learning.block_threshold", "2"),
                    ("learning.staged_ttl_days", "30"),
                    ("diagnostics.event_log", "false"),
                ])
                .unwrap();

            // When event_log = false, log_unfixed_unknown and record_skipped_if_logging must not
            // persist diagnostic plaintext into learner_state.json.
            store.log_unfixed_unknown("SecretToken123", None, 0.0, 0.14);
            store.record_skipped_if_logging("en", None, "secrta", "secret", "mind_change_distance");
            assert!(store.state().untouched_unknowns.is_empty());
            assert!(store.state().unfixed_unknown_counts.is_empty());
            assert!(store.state().recent_events.is_empty());
            assert!(store.state().skipped_edits.is_empty());

            // Seed one expired and one fresh staged entry to verify startup TTL sweep on reload.
            let now_ms = current_epoch_ms();
            let old_ms = now_ms.saturating_sub(45 * 86_400_000);
            {
                let st = store.state_mut();
                LearnerState::bump_staged_with_ttl(
                    &mut st.staged_corrections,
                    &mut st.staged_timestamps_ms,
                    "en:oldtypo->oldfix",
                    "corr",
                    1,
                    old_ms,
                    30,
                );
                LearnerState::bump_staged_with_ttl(
                    &mut st.staged_corrections,
                    &mut st.staged_timestamps_ms,
                    "en:newtypo->newfix",
                    "corr",
                    1,
                    now_ms,
                    30,
                );
            }
            store.flush_state().unwrap();
        }

        let reloaded =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert!(!reloaded.state().staged_corrections.contains_key("en:oldtypo->oldfix"));
        assert_eq!(
            reloaded.state().staged_corrections.get("en:newtypo->newfix").copied(),
            Some(1)
        );
        assert_eq!(reloaded.learning_config().mode, LearningMode::FixesOnly);
        assert_eq!(
            reloaded.learning_config().unknown_words_scope,
            PassiveLearningScope::ProseOnly
        );
        assert_eq!(reloaded.learning_config().fix_threshold, 4);
        assert_eq!(reloaded.learning_config().unknown_threshold, 5);
        assert_eq!(reloaded.learning_config().block_threshold, 2);
        assert_eq!(reloaded.learning_config().staged_ttl_days, 30);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let rules_mode = fs::metadata(&rules_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(rules_mode, 0o600);
            if state_path.exists() {
                let state_mode = fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
                assert_eq!(state_mode, 0o600);
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_table_toml_sections_do_not_panic_or_desync_in_memory_state() {
        let dir = temp_store_dir("non_table_sections");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");
        let broken_sections = concat!(
            "settings = 123\n",
            "plugins = \"bad\"\n",
            "corrections = []\n",
            "context_corrections = 42\n",
            "snippets = false\n",
            "lang = \"bad\"\n",
        );
        fs::write(&rules_path, broken_sections).unwrap();

        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();

        // Error-returning mutators must return InvalidData without panicking or mutating compiled state.
        let prev_enabled = store.compiled().enabled;
        assert_eq!(
            store.set_enabled(!prev_enabled).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(store.compiled().enabled, prev_enabled);

        let prev_vi = store.compiled().vi_lotus_enabled;
        assert_eq!(
            store.set_plugin_enabled("vi_lotus", !prev_vi).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(store.compiled().vi_lotus_enabled, prev_vi);

        assert_eq!(
            store
                .set_user_correction(&LangId::en(), "teh", "the")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(store.lookup_correction("teh").is_none());

        assert_eq!(
            store
                .set_user_correction(&LangId("es".into()), "qeu", "que")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(!store.compiled().lang_corrections.contains_key("es"));

        assert_eq!(
            store
                .set_user_context_correction("in", "teh", "the")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(store.compiled().context_corrections.is_empty());

        assert_eq!(
            store.set_snippet(";sig", "Best").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(store.compiled().snippets.is_empty());

        assert_eq!(
            store
                .add_user_personal_word(&LangId("es".into()), "hola")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(!store.compiled().lang_personal_dict.contains_key("es"));

        // `()`-returning mutators must pre-validate TOML tables before mutating compiled or rule_stats.
        store.add_personal_word(&LangId("es".into()), "hola");
        assert!(!store.compiled().lang_personal_dict.contains_key("es"));
        assert!(!store
            .state()
            .rule_stats
            .contains_key(&RuleStore::stat_key_word("es", "hola")));

        store.add_correction(&LangId::en(), "teh", "the");
        assert!(!store.compiled().corrections.contains_key("teh"));
        assert!(!store
            .state()
            .rule_stats
            .contains_key(&RuleStore::stat_key_fix("en", "teh")));

        store.add_correction(&LangId("es".into()), "qeu", "que");
        assert!(!store.compiled().lang_corrections.contains_key("es"));
        assert!(!store
            .state()
            .rule_stats
            .contains_key(&RuleStore::stat_key_fix("es", "qeu")));

        store.add_context_correction("in", "teh", "the");
        assert!(store.compiled().context_corrections.is_empty());
        assert!(!store
            .state()
            .rule_stats
            .contains_key(&RuleStore::stat_key_ctx("in", "teh")));

        // `set_settings_batch` must pre-validate ALL patches before mutating `doc` or `compiled`.
        let err = store
            .set_settings_batch(&[("diagnostics.event_log", "false"), ("settings.enabled", "false")])
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(store.compiled().diagnostics.event_log);
        assert_eq!(fs::read_to_string(&rules_path).unwrap(), broken_sections);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn acquire_lock_file_at_sets_0600_and_refuses_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = temp_store_dir("lock_sec");
        let lock_dir = dir.join("cfg");
        let lock_path = lock_dir.join(".smartkey.lock");

        let lock_file = RuleStore::acquire_lock_file_at(&lock_path).expect("create lock file");
        drop(lock_file);
        assert_eq!(
            fs::metadata(&lock_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let decoy = dir.join("decoy.txt");
        fs::write(&decoy, "decoy").unwrap();
        let sym_lock = dir.join("sym.lock");
        symlink(&decoy, &sym_lock).unwrap();
        assert!(
            RuleStore::acquire_lock_file_at(&sym_lock).is_none(),
            "symlink lockfile must be refused"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_skipped_if_logging_preserves_external_state() {
        let dir = temp_store_dir("f12_skipped_sync");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let mut writer_a =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        let mut writer_b =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();

        writer_a.state_mut().applied_counts.insert("teh->the".into(), 7);
        writer_a.flush_state().unwrap();

        writer_b.record_skipped_if_logging("en", None, "foo", "bar", "shielded");

        let reloaded =
            RuleStore::load_or_init(rules_path, state_path, Preset::Balanced).unwrap();
        assert_eq!(reloaded.state().applied_counts.get("teh->the"), Some(&7));
        assert!(
            reloaded.state().skipped_edits.iter().any(|e| e.orig == "foo" && e.fixed == "bar"),
            "skipped record should be persisted alongside external state"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_locked_mutators_do_not_diverge_and_preserve_session_guards() {
        let dir = temp_store_dir("f14_parse_locked");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        fs::write(&rules_path, "[settings\nbroken = true").unwrap();

        let en = LangId::en();
        store.add_permanent_block_with_origin("teh", "the", RuleOrigin::UndoReject);
        assert!(store.is_pair_blocked("teh", "the"));
        assert!(!store.compiled.blocklist.contains(&("teh".into(), "the".into())));

        store.add_personal_word_with_stage(&en, "Hyprland", "manual_fix_2x");
        assert!(store.is_lang_only_personal_word("en", "hyprland"));
        assert!(!store.compiled.personal_dict.contains("hyprland"));

        assert!(!store.downgrade_personal_word_case(&en, "hyprland"));
        assert!(!store.remove_personal_word(&en, "hyprland"));
        store.add_correction(&en, "recieve", "receive");
        assert!(!store.compiled.corrections.contains_key("recieve"));
        store.add_context_correction("i", "teh", "the");
        assert!(store.compiled.context_corrections.is_empty());
        store.add_telex_passthrough_with_origin("case", RuleOrigin::ManualFix2x);
        assert!(!store.compiled.telex_passthrough.contains("case"));
        assert!(!store.remove_telex_passthrough_if_machine_learned("case"));

        assert!(store.add_user_personal_word(&en, "Neovim").is_err());
        assert!(store.add_user_blocklist_pair("foo", "bar").is_err());
        assert!(store.add_user_telex_passthrough("rust").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocklist_array_of_tables_loads_and_removes() {
        let dir = temp_store_dir("f15_aot_blocklist");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        fs::create_dir_all(&dir).unwrap();
        fs::write(
            &rules_path,
            "[settings]\nenabled = true\n\n[[blocklist]]\ntyped = \"Foo\"\nrejected = \"Bar\"\n\n[[blocklist]]\ntyped = \"keep\"\nrejected = \"me\"\n",
        )
        .unwrap();

        let mut store =
            RuleStore::load_or_init(rules_path.clone(), state_path.clone(), Preset::Balanced)
                .unwrap();
        assert!(store.is_pair_blocked("foo", "bar"));
        assert!(store.is_pair_blocked("keep", "me"));

        assert!(store.remove_blocklist_pair("foo", "bar").unwrap());
        assert!(!store.is_pair_blocked("foo", "bar"));
        assert!(store.is_pair_blocked("keep", "me"));

        store.add_user_blocklist_pair("newt", "newr").unwrap();
        let reloaded =
            RuleStore::load_or_init(rules_path.clone(), state_path, Preset::Balanced).unwrap();
        assert!(reloaded.is_pair_blocked("newt", "newr"));

        let saved = fs::read_to_string(&rules_path).unwrap();
        assert!(!saved.contains("Foo"));
        assert!(saved.contains("keep"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_file_lock_restores_lock_depth_on_unwind() {
        let dir = temp_store_dir("f15_lock_unwind");
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let mut store =
            RuleStore::load_or_init(rules_path, state_path, Preset::Balanced).unwrap();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.with_file_lock(|this| {
                assert_eq!(this.lock_depth, 1);
                panic!("simulated panic inside lock");
            });
        }));
        assert!(res.is_err());
        assert_eq!(store.lock_depth, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_bytes_creates_parent_dir_with_0700() {
        use std::os::unix::fs::PermissionsExt;

        let base = temp_store_dir("f15_atomic_dir_mode");
        let nested = base.join("new_cfg");
        let target = nested.join("rules.toml");
        atomic_write_bytes(&target, b"[settings]\nenabled = true\n").unwrap();
        assert_eq!(
            fs::metadata(&nested).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn overwrite_rules_preset_is_atomic_and_respects_lock_symlink_guard() {
        let base = temp_store_dir("overwrite_rules_preset");
        let cfg_dir = base.join("cfg");
        let rules_path = cfg_dir.join("rules.toml");

        RuleStore::overwrite_rules_preset(&rules_path, Preset::Balanced).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&cfg_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert_eq!(
            fs::read_to_string(&rules_path).unwrap(),
            Preset::Balanced.initial_toml()
        );

        fs::write(&rules_path, "corrupt = [[\n").unwrap();
        RuleStore::overwrite_rules_preset(&rules_path, Preset::DeveloperStrict).unwrap();
        assert_eq!(
            fs::read_to_string(&rules_path).unwrap(),
            Preset::DeveloperStrict.initial_toml()
        );

        let leftovers: Vec<_> = fs::read_dir(&cfg_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());

        #[cfg(unix)]
        {
            let lock_path = cfg_dir.join(".smartkey.lock");
            let decoy = base.join("decoy");
            fs::write(&decoy, b"x").unwrap();
            let _ = fs::remove_file(&lock_path);
            std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
            let err = RuleStore::overwrite_rules_preset(&rules_path, Preset::ChatCasual).unwrap_err();
            assert!(err.to_string().contains(".smartkey.lock"));
            assert_eq!(
                fs::read_to_string(&rules_path).unwrap(),
                Preset::DeveloperStrict.initial_toml()
            );
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn d1_deferred_coalesced_flush_drain_never_deadlocks_or_reverts() {
        let base = temp_store_dir("d1_coalesced_flush_drain");
        let rules_path = base.join("rules.toml");
        let state_path = base.join("learner_state.json");
        let lock_path = base.join(".smartkey.lock");
        let _ = fs::create_dir_all(&base);

        // 1) Directly verify coalesced dirty_gen jump (g -> g+2) drained while .smartkey.lock is held
        //    advances flushed_gen/last_written_gen and never hangs flush_now().
        {
            let worker = FlushWorker::spawn(state_path.clone(), Some(lock_path.clone())).unwrap();
            let flock = RuleStore::acquire_lock_file_at(&lock_path).unwrap();
            let base_state = LearnerState::default();
            let mut s1 = LearnerState::default();
            s1.trouble_words.insert("alpha".to_string(), 1);
            let mut s2 = s1.clone();
            s2.trouble_words.insert("beta".to_string(), 2);
            let _ = worker.enqueue(base_state.clone(), s1);
            let _ = worker.enqueue(base_state, s2);
            let drained = worker.drain_pending_unlocked(&state_path).unwrap();
            assert!(drained.is_some());
            drop(flock);
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let res = worker.flush_now().is_ok();
                drop(worker);
                let _ = tx.send(res);
            });
            assert!(
                rx.recv_timeout(std::time::Duration::from_secs(5))
                    .expect("flush_now/drop must not deadlock after coalesced drain")
            );
            let on_disk: LearnerState =
                serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
            assert_eq!(on_disk.trouble_words.get("beta"), Some(&2));
        }

        // 2) Verify RuleStore under FlushPolicy::Deferred with multiple mutations + with_file_lock
        //    + flush_now() + drop() completes promptly and preserves latest state on disk.
        let (tx, rx) = std::sync::mpsc::channel();
        let rules_p = rules_path.clone();
        let state_p = state_path.clone();
        std::thread::spawn(move || {
            let mut store =
                RuleStore::load_or_init(rules_p, state_p.clone(), Preset::Balanced).unwrap();
            store.set_flush_policy(FlushPolicy::Deferred);
            store.state_mut().trouble_words.insert("gamma".to_string(), 1);
            let _ = store.flush_state();
            store.state_mut().trouble_words.insert("delta".to_string(), 3);
            let _ = store.flush_state();
            let _ = store.with_file_lock(|s| {
                s.state_mut().trouble_words.insert("epsilon".to_string(), 5);
                s.flush_state()
            });
            let _ = store.flush_now();
            drop(store);
            let on_disk: LearnerState =
                serde_json::from_slice(&fs::read(&state_p).unwrap()).unwrap();
            let _ = tx.send((
                on_disk.trouble_words.get("gamma").copied(),
                on_disk.trouble_words.get("delta").copied(),
                on_disk.trouble_words.get("epsilon").copied(),
            ));
        });
        let (g, d, e) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("RuleStore deferred flush/drop must not hang");
        assert_eq!((g, d, e), (Some(1), Some(3), Some(5)));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn d1_err_drain_failure_with_in_flight_gen_never_hangs_or_clears_error() {
        let base = temp_store_dir("d1_err_drain_inflight");
        let _ = fs::create_dir_all(&base);
        let state_path = base.join("learner_state.json");
        let blocker_file = base.join("not_a_dir");
        fs::write(&blocker_file, b"x").unwrap();
        let bad_state_path = blocker_file.join("learner_state.json");

        let worker = FlushWorker::spawn(state_path, None).unwrap();
        // Simulate an active worker generation g=1 and a newer queued generation g=2.
        {
            let (lock, _) = &*worker.shared;
            let mut guard = lock.lock().unwrap();
            guard.dirty_gen = 2;
            guard.in_flight_gen = Some(1);
            guard.pending_snapshot = Some((LearnerState::default(), LearnerState::default()));
        }

        // Draining g=2 fails because `not_a_dir` is a regular file.
        let drain_err = worker.drain_pending_unlocked(&bad_state_path);
        assert!(drain_err.is_err());

        {
            let (lock, _) = &*worker.shared;
            let mut guard = lock.lock().unwrap();
            assert_eq!(guard.last_drained_gen, 2);
            assert!(guard.last_error.is_some());
            // When older in-flight g=1 completes Ok(Ok(Some(_))), flushed_gen must reach 2
            // and the error from g=2 must NOT be cleared.
            guard.finish_flush_generation(1, None, Ok(Ok(Some((LearnerState::default(), None)))));
            assert_eq!(guard.flushed_gen, 2);
            assert!(guard.last_error.is_some());
        }

        // flush_now() must return promptly with Err(...) instead of hanging on flushed_gen < 2.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = worker.flush_now();
            drop(worker);
            let _ = tx.send(res.is_err());
        });
        assert!(rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("flush_now/drop must not hang after drain error with in_flight_gen"));

        let _ = fs::remove_dir_all(&base);
    }
}
