use std::collections::{BTreeMap, BTreeSet};

use crate::event_log::DiagnosticsConfig;
use crate::traits::UserRuleView;
use crate::types::{LearningConfig, ScorerConfig, SpaceHabitKind, UndoMode};

use super::apps::AppProfileConfig;
use super::RuleStore;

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
