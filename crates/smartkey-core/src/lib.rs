mod kernel;
mod langs;
mod plugins;

#[cfg(test)]
mod session_tests;

pub use kernel::{
    casing, event_log, hash, keyboard, learner, neural_ctx, session, store, traits, types,
};
pub use hash as dict_fetch;
pub mod lexicon {
    pub use crate::kernel::lexicon::*;
    pub use crate::plugins::{
        is_unconditional_contraction_pair, lookup_english_shorthand, EnglishLexicon,
    };
}
pub mod reranker {
    pub use crate::kernel::reranker::*;
    pub use crate::plugins::bundled_en_reranker;
}
#[cfg(feature = "lang-latin")]
pub use langs::latin::scorer;
#[cfg(feature = "lang-vi")]
pub use langs::vi::vi_telex;

pub use casing::project_shorthand_case;
pub use event_log::{
    default_config_dir, default_state_log_dir, parse_trace_filename_days, resolve_home_dir,
    DiagnosticsConfig, EventLog, EventLogLevel, LoggedDiagnosticRecord,
};
pub use hash::{
    parse_sha256_checksum_text, sha256_bytes, sha256_hex, sha256_reader, sha256_reader_hex, Sha256,
};
pub use learner::{LearnEvent, SkipReason};
pub use lexicon::{
    default_user_dict_dir, lookup_english_shorthand, peek_skdict_header,
    peek_skdict_header_and_manifest, resolve_dict_path, system_dict_dirs, BigramBoost,
    CasingRules, CliticRules, EnglishLexicon, LanguageRules, LexiconError, PackHeader,
    PackLexicon, PackTier, ReplacementKind, ReplacementRule, SourceManifestEntry, WordMeta,
};
pub use plugins::default_pack_plugin_builder;
#[cfg(feature = "lang-latin")]
pub use scorer::{EnglishScorer, LatinScorer, SpaceShiftCandidate};
pub use session::{
    apply_key_to_buffer, DeferredLearnQueue, KeyInput, LexiconRegistry, SessionAction,
    SessionDebugSnapshot, SessionOutput, SmartKeyEngine, SmartKeySession,
};
pub use store::{
    classify_builtin_program, merge_learner_state_three_way, normalize_program_id, BlockPair,
    CompiledRules, ConfidenceTier, DiagnosticEvent, FlushPolicy, LearnerState, Preset,
    PruneCandidate, PruneKinds, PruneOptions, PruneReport, RuleOrigin, RuleStat, RuleStore,
    SessionRuntimeSlot, SettingDescriptor, SkippedEditEntry, SpaceHabitStats, UndoResolution,
    MAX_TRACKED_SESSIONS, SETTINGS_SCHEMA,
};
pub use traits::{
    EmptyUserRules, EvalContext, ExternalPreeditAdapter, KeyboardLayout, LanguagePlugin,
    LanguageScorer, PreeditSimulation, SessionKinematics, SpaceShiftQuery, SpaceShiftResult,
    UnavailableVocabOracle, UserRuleView, VocabularyOracle, WordValidity,
};
pub use types::{
    Aggressiveness, AppProfile, Candidate, Dialect, EvalOutcome, Explanation, InputOrigin, LangId,
    LearningConfig, LearningMode, MatchKind, PassiveLearningScope, ScorerConfig, SpaceHabitKind,
    UndoMode,
};
#[cfg(feature = "lang-vi")]
pub use vi_telex::{
    has_any_vietnamese_rune, is_impossible_standalone_vi_syllable, is_vietnamese_dict_word,
    is_vietnamese_slang_word, lookup_vietnamese_shorthand, rescue_telex_typo,
    rescue_telex_typo_with_options, resolve_lotus_dict_path, simulate_lotus_word,
    simulate_lotus_word_with_options, LotusOptions, LotusSimulation, TelexRescue, ViInputMethod,
    W2uMode,
};
