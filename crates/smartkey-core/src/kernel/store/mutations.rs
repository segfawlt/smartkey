use std::io;

use toml_edit::{Array, InlineTable, Item, Table, Value};

use crate::traits::UserRuleView;
use crate::types::{AppProfile, LangId};

use super::apps::{app_profile_key, normalize_program_id};
use super::state::{LearnerState, PruneCandidate, PruneOptions, PruneReport, RuleOrigin};
use super::RuleStore;

impl RuleStore {
    /// Permanently adds `(typed, rejected)` to `blocklist` in `rules.toml` (comment-preserving),
    /// and removes any learned `[corrections]` entry that mapped `typed_lower -> rejected_lower`.
    pub fn add_permanent_block(&mut self, typed_lower: &str, rejected_lower: &str) {
        self.add_permanent_block_with_origin(typed_lower, rejected_lower, RuleOrigin::UndoReject);
    }

    pub fn add_permanent_block_for_session(
        &mut self,
        session_id: u64,
        lang: &str,
        typed_lower: &str,
        rejected_lower: &str,
    ) {
        let _ = self.try_add_permanent_block_with_origin(
            session_id,
            lang,
            typed_lower,
            rejected_lower,
            RuleOrigin::UndoReject,
        );
    }

    pub fn add_permanent_block_with_origin(
        &mut self,
        typed_lower: &str,
        rejected_lower: &str,
        origin: RuleOrigin,
    ) {
        let _ = self.try_add_permanent_block_with_origin(0, "en", typed_lower, rejected_lower, origin);
    }

    fn try_add_permanent_block_with_origin(
        &mut self,
        session_id: u64,
        lang: &str,
        typed_lower: &str,
        rejected_lower: &str,
        origin: RuleOrigin,
    ) -> io::Result<()> {
        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            this.sync_external_state_before_write();
            if this.parse_locked {
                this.slot_mut(session_id).session_blocked_pairs.insert((
                    lang.to_string(),
                    typed_lower.to_string(),
                    rejected_lower.to_string(),
                ));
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
        self.is_lang_only_personal_word_for_session(0, lang, lower_word)
    }

    pub fn is_lang_only_personal_word_for_session(
        &self,
        session_id: u64,
        lang: &str,
        lower_word: &str,
    ) -> bool {
        if let Some(slot) = self.session_slots.get(&session_id) {
            self.touch_session_read(session_id);
            if slot
                .session_shielded_words
                .contains(&(lang.to_string(), lower_word.to_string()))
            {
                return true;
            }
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
        let _ = self.try_add_personal_word_with_stage(0, lang, word, stage);
    }

    pub fn add_personal_word_with_stage_for_session(
        &mut self,
        session_id: u64,
        lang: &LangId,
        word: &str,
        stage: &str,
    ) {
        let _ = self.try_add_personal_word_with_stage(session_id, lang, word, stage);
    }

    fn try_add_personal_word_with_stage(
        &mut self,
        session_id: u64,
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
                this.slot_mut(session_id)
                    .session_shielded_words
                    .insert((lang.as_str().to_string(), word_lower));
                return Ok(());
            }
            if stage != "undo_keep_2x" {
                if let Some(slot) = this.session_slots.get_mut(&session_id) {
                    slot.session_shielded_words
                        .remove(&(lang.as_str().to_string(), word_lower.clone()));
                }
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
        self.clear_undo_shield_for_session(0, lang, word_lower);
    }

    pub fn clear_undo_shield_for_session(
        &mut self,
        session_id: u64,
        lang: &LangId,
        word_lower: &str,
    ) {
        if let Some(slot) = self.session_slots.get_mut(&session_id) {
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
            this.try_add_personal_word_with_stage(0, lang, word_trimmed, "manual_cli")?;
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
            this.try_add_permanent_block_with_origin(0, "en", &typed_l, &rejected_l, RuleOrigin::Manual)?;
            Ok(!already)
        })
    }

    fn remove_blocklist_pair_entry(&mut self, typed_l: &str, rejected_l: &str) -> bool {
        let pair = (typed_l.to_string(), rejected_l.to_string());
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
}
