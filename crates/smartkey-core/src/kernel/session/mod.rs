#[cfg(feature = "lang-vi")]
use crate::vi_telex;
#[cfg(not(feature = "lang-vi"))]
mod vi_telex {
    use std::path::Path;
    use std::path::PathBuf;
    use crate::lexicon::PackLexicon;

    #[derive(Debug, Clone, Copy, Default)]
    pub struct LotusOptions;

    #[derive(Debug, Clone, Default)]
    pub struct LotusSimulation {
        pub preedit_before_break: String,
        pub committed_at_break: String,
        pub screen_chars: usize,
        pub needs_uinput_restore_on_break: bool,
        pub is_valid_vietnamese: bool,
        pub is_composed_vietnamese: bool,
    }

    #[derive(Debug, Clone, Default)]
    pub struct TelexRescue {
        pub replacement: String,
    }

    pub fn resolve_lotus_dict_path() -> Option<PathBuf> { None }
    pub fn load_lotus_dict_from_path(_path: &Path) -> Option<Vec<Box<str>>> { None }
    pub fn diff_syllable_sets(_a: &[Box<str>], _b: &[Box<str>]) -> (usize, usize) { (0, 0) }
    pub fn is_dict_word_in(_dict: &[Box<str>], _lower: &str) -> bool { false }
    pub fn simulate_lotus_word_with_dict(
        raw_keys: &str,
        _opts: LotusOptions,
        _dict: &[Box<str>],
    ) -> LotusSimulation {
        LotusSimulation {
            preedit_before_break: raw_keys.to_string(),
            committed_at_break: raw_keys.to_string(),
            screen_chars: raw_keys.chars().count(),
            needs_uinput_restore_on_break: false,
            is_valid_vietnamese: false,
            is_composed_vietnamese: false,
        }
    }
    pub fn rescue_telex_typo_ranked_with_dict(
        _raw_keys: &str,
        _opts: LotusOptions,
        _dict: &[Box<str>],
        _pack: Option<&PackLexicon>,
        _prev: Option<&str>,
    ) -> Option<TelexRescue> { None }
    pub fn rescue_telex_typo_with_dict(
        _raw_keys: &str,
        _opts: LotusOptions,
        _dict: &[Box<str>],
    ) -> Option<TelexRescue> { None }
    pub fn is_impossible_standalone_vi_syllable(_s: &str) -> bool { false }
    pub fn has_vietnamese_mark(_s: &str) -> bool { false }
    pub fn has_any_vietnamese_rune(_s: &str) -> bool { false }
    pub fn backspace_telex_keys(
        buf: &str,
        _opts: LotusOptions,
        _dict: &[Box<str>],
    ) -> String {
        let mut s = buf.to_string();
        s.pop();
        s
    }
}


mod context;
mod engine;
mod handlers;
mod mobile;
mod registry;
mod state_machine;
mod undo;

pub use context::{
    ContextRingBuffer, DeferredLearnQueue, KeyInput, SessionAction, SessionDebugSnapshot,
    SessionOutput,
};
pub use engine::{EngineView, SmartKeyEngine};
pub use registry::LexiconRegistry;
pub use state_machine::{apply_key_to_buffer, SmartKeySession};

#[cfg(test)]
mod tests;
