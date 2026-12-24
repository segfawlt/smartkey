use serde::{Deserialize, Serialize};

/// English spelling dialect preference (`rules.toml`: `dialect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    /// Accept both valid US and UK spellings untouched; output US spelling when fixing typos.
    #[default]
    Mixed,
    /// Strict American English (also normalizes valid UK words like `colour -> color`).
    #[serde(alias = "en_US", alias = "us")]
    EnUs,
    /// Strict British English (also normalizes valid US words like `color -> colour`).
    #[serde(alias = "en_GB", alias = "gb", alias = "uk")]
    EnGb,
}

/// Confidence threshold profile (`rules.toml`: `aggressiveness`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Aggressiveness {
    Conservative,
    #[default]
    Balanced,
    Aggressive,
}

impl Aggressiveness {
    /// Returns `(min_score, min_margin)` thresholds matching `LatinScorer::thresholds`.
    pub const fn thresholds(self) -> (f32, f32) {
        match self {
            Self::Conservative => (0.24, 0.09),
            Self::Balanced => (0.14, 0.05),
            Self::Aggressive => (0.06, 0.03),
        }
    }
}

/// Post-autocorrect `BackSpace` behavior (`rules.toml`: `settings.undo_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UndoMode {
    /// `1st BackSpace` deletes trailing space/punctuation (`"resource "` -> `"resource"`),
    /// allowing forgotten `.` / `,` / `s` edits; `2nd BackSpace` into the word snaps back to `raw_typed`.
    #[default]
    Step,
    /// Legacy `1x BackSpace` immediately deletes `applied + trailing_boundaries` and restores `raw_typed`.
    Immediate,
    /// Never snap back to `raw_typed` on `BackSpace`; backspace deletes characters normally.
    Off,
}

/// Active application context resolved by the host adapter (`fcitx5`, CLI, or HeliBoard).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppProfile {
    /// Passwords, URLs, emails, terminals, and code editors: 100% disabled.
    Bypass,
    /// Web browsers (non-URL/non-password text fields).
    Browser,
    /// Messaging apps (`discord`, `vesktop`, `slack`, `telegram`, `signal`).
    Chat,
    /// Notes, documents, email clients, and general prose inputs.
    #[default]
    Prose,
}

/// Origin of a committed token, enabling zero-refactor bilingual integration with `fcitx5-lotus`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum InputOrigin {
    /// Standard raw character typing (Phase 1 default).
    #[default]
    PlainAscii,
    /// `fcitx5-lotus` `AutoNonVnRestore` restored non-Vietnamese ASCII keys.
    LotusRestoredAscii,
    /// `fcitx5-lotus` composed Vietnamese output from `raw_ascii` keystrokes.
    LotusComposed { raw_ascii: String, vi_out: String },
}

/// Opaque language identifier (`"en"` default; `"vi"` passed by `fcitx5-lotus` adapter).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LangId(pub String);

impl Default for LangId {
    fn default() -> Self {
        Self("en".to_string())
    }
}

impl LangId {
    pub fn en() -> Self {
        Self("en".to_string())
    }

    pub fn vi() -> Self {
        Self("vi".to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Layer 1 scorer & normalization settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScorerConfig {
    pub dialect: Dialect,
    pub aggressiveness: Aggressiveness,
    pub auto_capitalize_i: bool,
    pub auto_capitalize_sentence: bool,
    pub fix_shift_slips: bool,
    pub fix_proper_nouns: bool,
    pub enable_contractions: bool,
    pub enable_missed_space_split: bool,
    #[serde(default = "default_true")]
    pub expand_shorthand: bool,
}

fn default_true() -> bool {
    true
}

impl Default for ScorerConfig {
    fn default() -> Self {
        Self {
            dialect: Dialect::Mixed,
            aggressiveness: Aggressiveness::Balanced,
            auto_capitalize_i: true,
            auto_capitalize_sentence: false,
            fix_shift_slips: true,
            fix_proper_nouns: true,
            enable_contractions: true,
            enable_missed_space_split: true,
            expand_shorthand: true,
        }
    }
}

/// Provenance of a candidate replacement for debugging and `smartkey explain`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    Bypass,
    ValidWord,
    StretchedWord,
    UserSnippet,
    ShorthandExpansion,
    UserContextRule,
    UserCorrectionRule,
    ShiftSlip,
    ProperNoun,
    DialectNormalization,
    Contraction,
    UnmergedCompound,
    SemicolonContraction,
    TransposedApostrophe,
    KnownTypoDict,
    SwitchChatter,
    MissedSpaceSplit,
    SpaceShift,
    FuzzyLexicon,
    SmashRescue,
    PersonalDict,
    VietnameseTelexRescue,
}

/// Ranked candidate produced by a `LanguageScorer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub replacement: String,
    pub score: f32,
    pub edit_cost: f32,
    pub freq: u8,
    pub bigram_boost: f32,
    pub kind: MatchKind,
}

/// Outcome of evaluating a single token at a word boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EvalOutcome {
    /// Leave the token untouched (`do_not_learn = true` for code/stretched/valid words).
    Unchanged {
        reason: MatchKind,
        do_not_learn: bool,
    },
    /// Confidently replace the token with `replacement`.
    Autocorrect {
        replacement: String,
        kind: MatchKind,
        score: f32,
        margin: f32,
    },
}

/// Detailed diagnostic report returned by `smartkey explain`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Explanation {
    pub input: String,
    pub prev_word: Option<String>,
    pub boundary_punct: Option<char>,
    pub outcome: EvalOutcome,
    pub top_candidates: Vec<Candidate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceHabitKind {
    MissedSpace,
    LateSpace,
    EarlySpace,
    ExtraSpace,
}

/// Controls which automatic learning paths persist rules/words on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LearningMode {
    /// Learn manual typo/context fixes, undo-keep blocks, and passive unknown words.
    #[default]
    Full,
    /// Learn manual fixes and undo-keep blocks, but disable passive unknown-word graduation.
    FixesOnly,
    /// Keep session-only undo shields in memory without persisting any new rules or blocks.
    Off,
}

/// Controls which application profiles allow passive unknown-word graduation (`[learning].unknown_words_scope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PassiveLearningScope {
    /// Allow passive unknown-word graduation in Prose, Chat, and Browser profiles.
    Everywhere,
    /// Allow passive unknown-word graduation in Prose and Chat, skipping Browser fields.
    #[default]
    SkipBrowsers,
    /// Allow passive unknown-word graduation in Prose apps only.
    ProseOnly,
}

/// Configurable `[learning]` thresholds and guardrails backed by `rules.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LearningConfig {
    pub mode: LearningMode,
    pub unknown_words_scope: PassiveLearningScope,
    pub fix_threshold: u32,
    pub unknown_threshold: u32,
    pub block_threshold: u32,
    pub staged_ttl_days: u32,
}

impl Default for LearningConfig {
    fn default() -> Self {
        Self {
            mode: LearningMode::Full,
            unknown_words_scope: PassiveLearningScope::SkipBrowsers,
            fix_threshold: 2,
            unknown_threshold: 3,
            block_threshold: 1,
            staged_ttl_days: 14,
        }
    }
}

impl LearningConfig {
    /// Returns true when manual typo/context fixes and persistent undo blocks are enabled.
    pub fn allows_fix_learning(&self) -> bool {
        self.mode != LearningMode::Off
    }

    /// Returns true when passive untouched unknown-word graduation may run under `profile`.
    pub fn allows_passive_unknown_in(&self, profile: AppProfile) -> bool {
        if self.mode != LearningMode::Full
            || self.unknown_threshold == 0
            || profile == AppProfile::Bypass
        {
            return false;
        }
        match self.unknown_words_scope {
            PassiveLearningScope::Everywhere => true,
            PassiveLearningScope::SkipBrowsers => profile != AppProfile::Browser,
            PassiveLearningScope::ProseOnly => profile == AppProfile::Prose,
        }
    }
}
