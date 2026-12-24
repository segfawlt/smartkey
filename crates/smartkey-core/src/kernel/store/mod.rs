mod apps;
mod flush_worker;
mod mutations;
mod rule_view;
mod schema;
mod state;
mod toml_ops;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use toml_edit::DocumentMut;

use crate::event_log::{current_epoch_ms, DiagnosticsConfig, EventLog};
use crate::types::{LangId, LearningConfig, ScorerConfig};
#[cfg(feature = "lang-vi")]
use crate::vi_telex::LotusOptions;

pub use self::apps::{classify_builtin_program, normalize_program_id, AppProfileConfig};
use self::flush_worker::FlushWorker;
pub use self::rule_view::{CompiledRules, LangRuleView};
pub use self::schema::{Preset, SettingDescriptor, SETTINGS_SCHEMA};
pub(crate) use self::state::atomic_write_bytes;
use self::state::{quarantine_corrupt_file, salvage_safety_flags_from_broken_toml, FileStamp};
pub use self::state::{
    merge_learner_state_three_way, BlockPair, ConfidenceTier, DiagnosticEvent, LearnerState,
    PruneCandidate, PruneKinds, PruneOptions, PruneReport, RuleOrigin, RuleStat,
    SkippedEditEntry, SpaceHabitStats, UndoResolution,
};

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
}
