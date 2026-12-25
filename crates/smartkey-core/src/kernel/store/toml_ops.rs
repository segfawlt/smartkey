use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;

use toml_edit::{DocumentMut, Item, Table};

use crate::event_log::{current_epoch_ms, date_string};
use crate::types::{AppProfile, LangId, LearningMode, MatchKind, SpaceHabitKind};

use super::flush_worker::FlushWorker;
use super::schema::Preset;
use super::state::{
    atomic_write_bytes, merge_learner_state_three_way, quarantine_corrupt_file,
    salvage_safety_flags_from_broken_toml, ConfidenceTier, DiagnosticEvent, FileStamp,
    LearnerState, RuleOrigin, RuleStat, UndoResolution,
};
use super::{FlushPolicy, RuleStore};

impl RuleStore {
    /// Reloads `rules.toml` and `learner_state.json` (plus sibling `lotus.conf`) from disk if modified externally.
    pub fn reload_if_modified(&mut self) {
        if self.lock_depth == 0 {
            let _ = self.flush_now();
        }
        self.reload_rules_if_modified();
        self.reload_state_if_modified();
        if let Some(hook) = self.on_reload_hook {
            hook(self);
        }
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
                        self.base_state = std::sync::Arc::new(fresh_state);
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
                self.state = LearnerState::default();
                self.base_state = std::sync::Arc::new(LearnerState::default());
                self.last_state_stamp = None;
                self.rebuild_undo_shielded_words();
            }
            Err(_) => {}
        }
    }

    pub fn state_path(&self) -> Option<&Path> {
        self.state_path.as_deref()
    }

    /// Reloads `rules.toml` from disk if modified externally (e.g. Syncthing or user editor) before writing.
    pub(super) fn sync_external_edits_before_write(&mut self) {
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

    pub(super) fn sync_external_state_before_write(&mut self) {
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
                            self.base_state = std::sync::Arc::new(fresh_state);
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
                    self.state = LearnerState::default();
                    self.base_state = std::sync::Arc::new(LearnerState::default());
                    self.last_state_stamp = None;
                    self.rebuild_undo_shielded_words();
                }
                Err(_) => {}
            }
        }
    }

    pub(super) fn ensure_table_mut<'a>(item: &'a mut Item, section: &str) -> io::Result<&'a mut Table> {
        item.as_table_mut().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("[{section}] in rules.toml is not a table"),
            )
        })
    }

    pub(super) fn validate_table_path(doc: &DocumentMut, path: &[&str]) -> io::Result<()> {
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

    pub(super) fn acquire_lock_file_at_result(lp: &Path) -> io::Result<fs::File> {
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

    pub(super) fn acquire_lock_file_at(lp: &Path) -> Option<fs::File> {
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

    pub(super) fn upsert_rule_stat_in_memory(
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
        lang: &str,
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
    pub(crate) fn should_flush_passive_state(&self) -> bool {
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
                let snapshot = std::sync::Arc::new(self.state.clone());
                let base = std::mem::replace(&mut self.base_state, std::sync::Arc::clone(&snapshot));
                worker.enqueue(base, snapshot);
                return Ok(());
            }
        }
        self.with_file_lock(|this| {
            if let Some(path) = this.state_path.as_ref().cloned() {
                if FileStamp::of(&path) != this.last_state_stamp && path.exists() {
                    let (mut merged, stamp) =
                        FlushWorker::flush_one_unlocked(&path, &this.base_state, &this.state)?;
                    merged.sanitize();
                    this.state = merged.clone();
                    this.base_state = std::sync::Arc::new(merged);
                    this.last_state_stamp = stamp;
                    this.rebuild_undo_shielded_words();
                } else {
                    let json = serde_json::to_vec(&this.state).map_err(io::Error::other)?;
                    atomic_write_bytes(&path, &json)?;
                    this.last_state_stamp = FileStamp::of(&path);
                    this.base_state = std::sync::Arc::new(this.state.clone());
                }
            }
            Ok(())
        })
    }

    pub fn log_autocorrect_applied(&mut self, typed: &str, applied: &str, kind: MatchKind) {
        self.log_autocorrect_applied_with_context_in("en", None, None, typed, applied, kind);
    }

    pub fn log_autocorrect_applied_with_context(
        &mut self,
        prev_word: Option<&str>,
        typed: &str,
        applied: &str,
        kind: MatchKind,
    ) {
        self.log_autocorrect_applied_with_context_in("en", None, prev_word, typed, applied, kind);
    }

    pub fn log_autocorrect_applied_with_context_in(
        &mut self,
        lang: &str,
        app: Option<&str>,
        prev_word: Option<&str>,
        typed: &str,
        applied: &str,
        kind: MatchKind,
    ) {
        if !self.should_flush_passive_state() {
            return;
        }
        self.mutate_state_passive(|this| {
            this.record_rule_hit_from_autocorrect(lang, prev_word, typed, applied, kind);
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
            this.record_event_only_in(lang, app, &ev);
            this.state.push_event(ev);
        });
    }

    pub fn log_backspace_undo(&mut self, typed: &str, rejected: &str, resolution: UndoResolution) {
        self.log_backspace_undo_in("en", None, typed, rejected, resolution);
    }

    pub(crate) fn log_backspace_undo_in_unflushed(
        &mut self,
        lang: &str,
        app: Option<&str>,
        typed: &str,
        rejected: &str,
        resolution: UndoResolution,
    ) {
        if !self.should_flush_passive_state() {
            return;
        }
        let key = format!("{}->{}", typed.to_lowercase(), rejected.to_lowercase());
        let undo_count = {
            let e = self.state.undo_counts.entry(key).or_insert(0);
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
            self.record_event_only_in(lang, app, &ev);
        }
        self.state.push_event(ev);
    }

    pub fn log_backspace_undo_in(
        &mut self,
        lang: &str,
        app: Option<&str>,
        typed: &str,
        rejected: &str,
        resolution: UndoResolution,
    ) {
        if !self.should_flush_passive_state() {
            return;
        }
        self.mutate_state_passive(|this| {
            this.log_backspace_undo_in_unflushed(lang, app, typed, rejected, resolution);
        });
    }

    pub(crate) fn resolve_pending_undo_log_in_unflushed(
        &mut self,
        lang: Option<&str>,
        app: Option<&str>,
        typed: &str,
        rejected: &str,
        resolution: UndoResolution,
    ) {
        if !self.should_flush_passive_state() {
            return;
        }
        let mut resolved_count = None;
        if let Some(DiagnosticEvent::BackspaceUndo {
            typed: t,
            rejected: r,
            resolution: res_slot,
            undo_count,
        }) = self.state.recent_events.iter_mut().rev().find(|ev| {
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
        let ev = if let Some(undo_count) = resolved_count {
            DiagnosticEvent::BackspaceUndo {
                typed: typed.to_string(),
                rejected: rejected.to_string(),
                resolution,
                undo_count,
            }
        } else {
            let key = format!("{}->{}", typed.to_lowercase(), rejected.to_lowercase());
            let undo_count = {
                let e = self.state.undo_counts.entry(key).or_insert(0);
                *e = e.saturating_add(1);
                *e
            };
            let ev = DiagnosticEvent::BackspaceUndo {
                typed: typed.to_string(),
                rejected: rejected.to_string(),
                resolution,
                undo_count,
            };
            self.state.push_event(ev.clone());
            ev
        };
        if !matches!(
            ev,
            DiagnosticEvent::BackspaceUndo {
                resolution: UndoResolution::Triggered,
                ..
            }
        ) {
            if let Some(lang) = lang {
                self.record_event_only_in(lang, app, &ev);
            } else {
                self.record_event_only(&ev);
            }
        }
    }

    /// Updates the most recent `Triggered` `BackspaceUndo` entry in place once the user finishes
    /// keeping, editing, self-confirming, or erasing the restored word.
    pub fn resolve_pending_undo_log(
        &mut self,
        typed: &str,
        rejected: &str,
        resolution: UndoResolution,
    ) {
        if !self.should_flush_passive_state() {
            return;
        }
        self.mutate_state_passive(|this| {
            this.resolve_pending_undo_log_in_unflushed(None, None, typed, rejected, resolution);
        });
    }

    pub(crate) fn record_space_habit_unflushed(&mut self, habit: SpaceHabitKind) -> u32 {
        if !self.should_flush_passive_state() {
            return match habit {
                SpaceHabitKind::MissedSpace => self.state.space_habits.missed_space,
                SpaceHabitKind::LateSpace => self.state.space_habits.late_space,
                SpaceHabitKind::EarlySpace => self.state.space_habits.early_space,
                SpaceHabitKind::ExtraSpace => self.state.space_habits.extra_space,
            };
        }
        let slot = match habit {
            SpaceHabitKind::MissedSpace => &mut self.state.space_habits.missed_space,
            SpaceHabitKind::LateSpace => &mut self.state.space_habits.late_space,
            SpaceHabitKind::EarlySpace => &mut self.state.space_habits.early_space,
            SpaceHabitKind::ExtraSpace => &mut self.state.space_habits.extra_space,
        };
        *slot = slot.saturating_add(1);
        *slot
    }

    pub fn record_space_habit(&mut self, habit: SpaceHabitKind) -> u32 {
        if !self.should_flush_passive_state() {
            return match habit {
                SpaceHabitKind::MissedSpace => self.state.space_habits.missed_space,
                SpaceHabitKind::LateSpace => self.state.space_habits.late_space,
                SpaceHabitKind::EarlySpace => self.state.space_habits.early_space,
                SpaceHabitKind::ExtraSpace => self.state.space_habits.extra_space,
            };
        }
        self.mutate_state_passive(|this| this.record_space_habit_unflushed(habit))
    }

    pub fn record_space_fix_undo(&mut self) -> u32 {
        if !self.should_flush_passive_state() {
            return self.state.space_habits.space_fix_undos;
        }
        self.mutate_state_passive(|this| {
            let slot = &mut this.state.space_habits.space_fix_undos;
            *slot = slot.saturating_add(1);
            *slot
        })
    }

    pub fn log_manual_backspace_fix(&mut self, orig: &str, fixed: &str, outcome: &str) {
        self.log_manual_backspace_fix_in("en", None, orig, fixed, outcome);
    }

    pub(crate) fn log_manual_backspace_fix_in_unflushed(
        &mut self,
        lang: &str,
        app: Option<&str>,
        orig: &str,
        fixed: &str,
        outcome: &str,
    ) {
        let orig_t = orig.trim();
        let fixed_t = fixed.trim();
        let orig_l = orig_t.to_lowercase();
        let fixed_l = fixed_t.to_lowercase();
        if orig_t.is_empty() || fixed_t.is_empty() || orig_t == fixed_t {
            return;
        }
        if !self.should_flush_passive_state() {
            return;
        }
        let key = if orig_l == fixed_l {
            format!("{orig_t}->{fixed_t}")
        } else {
            format!("{orig_l}->{fixed_l}")
        };
        let attempt_count = {
            let e = self.state.manual_fix_counts.entry(key).or_insert(0);
            *e = e.saturating_add(1);
            *e
        };
        let ev = DiagnosticEvent::ManualBackspaceFix {
            orig: orig_t.to_string(),
            fixed: fixed_t.to_string(),
            outcome: outcome.to_string(),
            attempt_count,
        };
        self.record_event_only_in(lang, app, &ev);
        self.state.push_event(ev);
    }

    pub fn log_manual_backspace_fix_in(
        &mut self,
        lang: &str,
        app: Option<&str>,
        orig: &str,
        fixed: &str,
        outcome: &str,
    ) {
        let orig_t = orig.trim();
        let fixed_t = fixed.trim();
        if orig_t.is_empty() || fixed_t.is_empty() || orig_t == fixed_t {
            return;
        }
        if !self.should_flush_passive_state() {
            return;
        }
        self.mutate_state_passive(|this| {
            this.log_manual_backspace_fix_in_unflushed(lang, app, orig, fixed, outcome);
        });
    }

    pub fn log_unfixed_unknown(
        &mut self,
        word: &str,
        best_candidate: Option<&str>,
        best_score: f32,
        threshold: f32,
    ) {
        self.log_unfixed_unknown_in("en", None, word, best_candidate, best_score, threshold);
    }

    pub fn log_unfixed_unknown_in(
        &mut self,
        lang: &str,
        app: Option<&str>,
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
        self.mutate_state_passive(|this| {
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
            this.record_event_only_in(lang, app, &ev);
            this.state.push_event(ev);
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
        self.log_word_unchanged_in("en", None, word, reason);
    }

    pub fn log_word_unchanged_in(
        &mut self,
        lang: &str,
        app_id: Option<&str>,
        word: &str,
        reason: MatchKind,
    ) {
        let ev = DiagnosticEvent::WordUnchanged {
            word: word.to_string(),
            reason,
        };
        self.record_event_only_in(lang, app_id, &ev);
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

    pub(super) fn format_provenance_comment(&self, label: &str, previous: Option<&str>) -> String {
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

}
