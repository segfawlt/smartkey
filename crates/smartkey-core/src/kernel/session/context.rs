use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::learner::LearnEvent;
use crate::types::{AppProfile, InputOrigin, LangId, MatchKind};

/// Normalized input event delivered by the host adapter (`fcitx5`, CLI REPL, or test harness)
/// BEFORE the key reaches the client application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyInput {
    Char(char),
    BackSpace,
    CtrlBackSpace,
    Enter,
    Tab,
    NavOrClick,
    FocusLost,
}

/// Imperative host action returned by `SmartKeySession::process_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionAction {
    /// Do not filter the key event; let the client application handle it normally.
    PassThrough,
    /// Consume/filter the current key event, delete `delete_chars` Unicode scalar characters
    /// before the cursor, and insert `insert`.
    Replace { delete_chars: usize, insert: String },
}

/// Result of processing a single keystroke or mobile word hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOutput {
    pub action: SessionAction,
    pub matched_kind: Option<MatchKind>,
    pub learn_events: Vec<LearnEvent>,
}

impl SessionOutput {
    pub fn passthrough() -> Self {
        Self {
            action: SessionAction::PassThrough,
            matched_kind: None,
            learn_events: Vec::new(),
        }
    }

    pub(super) fn with_events(learn_events: Vec<LearnEvent>) -> Self {
        Self {
            action: SessionAction::PassThrough,
            matched_kind: None,
            learn_events: learn_events
                .into_iter()
                .filter(|e| !matches!(e, LearnEvent::None))
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ContiguousPrevWord {
    #[cfg(feature = "lang-latin")]
    pub(super) raw_typed: String,
    pub(super) on_screen: String,
    pub(super) prev_before: Option<String>,
    pub(super) space_count: usize,
    #[cfg(feature = "lang-latin")]
    pub(super) at_sentence_start: bool,
}

#[derive(Debug, Clone)]
pub(super) enum PendingSplit {
    ManualEdit {
        orig_word: String,
        prev_word_before: Option<String>,
        w1: String,
    },
    RestoredEdit {
        raw_typed: String,
        rejected: String,
        prev_word_before: Option<String>,
        w1: String,
        was_space_fix: bool,
        orig_lang: LangId,
    },
}

pub(super) fn is_split_prose_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars().any(|c| c.is_alphabetic())
        && s.chars()
            .all(|c| c.is_alphabetic() || c == '\'' || c == '’')
}

pub(super) fn should_defer_pending_split(lang: &LangId, is_pure_space: bool, orig: &str, w1: &str) -> bool {
    if lang.as_str() == "vi" || !is_pure_space {
        return false;
    }
    let orig_l = orig.trim().to_lowercase();
    let w1_l = w1.trim().to_lowercase();
    if !is_split_prose_token(&orig_l) || !is_split_prose_token(&w1_l) {
        return false;
    }
    let orig_chars: Vec<char> = orig_l.chars().collect();
    let w1_chars: Vec<char> = w1_l.chars().collect();
    if orig_chars.len() <= w1_chars.len() || !orig_chars.starts_with(&w1_chars) {
        return false;
    }
    let deleted = &orig_chars[w1_chars.len()..];
    deleted.len() >= 2 || matches!(deleted, ['a' | 'i'])
}

#[derive(Debug, Clone)]
pub(super) struct PostAutocorrectOrigin {
    pub(super) raw_typed: String,
    pub(super) prev_word_before: Option<String>,
    pub(super) is_snippet: bool,
    pub(super) was_space_fix: bool,
    pub(super) orig_lang: LangId,
}

pub(super) fn eq_ignore_unicode_case(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

#[derive(Clone)]
pub(super) enum Mode {
    Idle,
    Composing {
        buf: String,
        peak_before_bs: Option<String>,
        origin: InputOrigin,
    },
    /// Saw `.`, `:`, or `;` right after `word`; waiting 1 key to distinguish prose (`"chagnes. "`,
    /// `"chagnes; "`) from URLs/filenames/ports/contractions (`"teh.com"`, `"localhost:8080"`, `"don;t"`).
    PendingPunct {
        word: String,
        peak_before_bs: Option<String>,
        punct: char,
        on_screen_word_chars: Option<usize>,
        lotus_composing: bool,
        post_autocorrect: Option<PostAutocorrectOrigin>,
    },
    /// Word was just committed untouched followed by `trailing_spaces` spaces (`' '`),
    /// allowing post-Space `BackSpace` or `Ctrl+BackSpace` manual typo learning.
    AfterWord {
        word: String,
        prev_word_before: Option<String>,
        prev_pair: Option<(String, Option<String>)>,
        trailing_spaces: usize,
    },
    /// Word was just autocorrected (`raw_typed -> applied + trailing_boundaries`);
    /// post-correction `BackSpace` follows `settings.undo_mode` (`"step"`, `"immediate"`, `"off"`)
    /// within `undo_window_ms`.
    JustAutocorrected {
        raw_typed: String,
        applied: String,
        prev_word_before: Option<String>,
        trailing_boundaries: String,
        is_snippet: bool,
        corrected_at_ms: u64,
        was_space_fix: bool,
        orig_lang: LangId,
    },
    /// User pressed `1x BackSpace` on `JustAutocorrected`, restoring `buf = raw_typed`.
    EditingRestored {
        raw_typed: String,
        rejected: String,
        prev_word_before: Option<String>,
        buf: String,
        is_snippet: bool,
        was_space_fix: bool,
        orig_lang: LangId,
    },
    /// User backspaced across `Space` into the previously committed untouched word.
    EditingPrevious {
        orig_word: String,
        prev_word_before: Option<String>,
        prev_pair: Option<(String, Option<String>)>,
        buf: String,
    },
    /// User backspaced across a second `Space` into a `(word1, word2)` pair.
    EditingPreviousPair {
        orig_w1: String,
        orig_w2: String,
        prev_word_before: Option<String>,
        buf_w1: String,
        committed_w1: Option<String>,
        buf_w2: String,
    },
}

/// Zero-allocation borrowed snapshot of `SmartKeySession`'s live shadow buffer and mode
/// for the flight-recorder diagnostic trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionDebugSnapshot<'a> {
    pub mode: &'static str,
    pub active_buf: &'a str,
    pub aux_text: &'a str,
    pub prev_word: &'a str,
    pub trailing_count: usize,
    pub lotus_composing: bool,
}

/// Fixed-capacity stateless RAM ring buffer tracking up to 10 confirmed prose words
/// in the current clause for zero-allocation trigram and context lookups.
#[derive(Debug, Clone, Default)]
pub struct ContextRingBuffer {
    words: VecDeque<String>, // cap = 10, lowercased prose tokens
}

impl ContextRingBuffer {
    pub const CAPACITY: usize = 10;

    pub fn new() -> Self {
        Self {
            words: VecDeque::with_capacity(Self::CAPACITY),
        }
    }

    pub fn push(&mut self, word: &str) {
        let trimmed =
            word.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_lowercase();
        if self.words.len() == Self::CAPACITY {
            self.words.pop_front();
        }
        self.words.push_back(lower);
    }

    pub fn pop_last(&mut self) -> Option<String> {
        self.words.pop_back()
    }

    pub fn clear(&mut self) {
        self.words.clear();
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn words(&self) -> &VecDeque<String> {
        &self.words
    }

    /// Returns `(w_{t-2}, w_{t-1})` for zero-allocation trigram lookup.
    pub fn prev_pair(&self) -> (Option<&str>, Option<&str>) {
        let n = self.words.len();
        match n {
            0 => (None, None),
            1 => (None, Some(self.words[0].as_str())),
            _ => (Some(self.words[n - 2].as_str()), Some(self.words[n - 1].as_str())),
        }
    }

    /// Writes up to `Self::CAPACITY` (`10`) lowercased context words in chronological order
    /// (`oldest..=newest`) into `buf` with zero heap allocations and returns the count written.
    pub fn fill_slice<'a>(&'a self, buf: &mut [&'a str; Self::CAPACITY]) -> usize {
        let mut count = 0usize;
        for w in &self.words {
            if count >= Self::CAPACITY {
                break;
            }
            buf[count] = w.as_str();
            count += 1;
        }
        count
    }

    /// Reconstructs up to the last `10` alphabetic tokens in the current clause after
    /// `reconcile_surrounding` detects a cursor jump (`NavOrClick`).
    ///
    /// If `surrounding_before_cursor` is empty or ends with sentence/clause punctuation,
    /// clears the ring. If `surrounding_before_cursor` does NOT end with whitespace
    /// (cursor jumped mid-word, e.g. `"the qui"`), strips the trailing incomplete
    /// non-whitespace token before extracting up to 10 tokens after the nearest
    /// preceding clause/sentence boundary.
    pub fn reconcile_whitespace_jump(&mut self, surrounding_before_cursor: &str) {
        self.words.clear();
        if surrounding_before_cursor.is_empty() {
            return;
        }
        let completed_prefix = if surrounding_before_cursor
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
        {
            surrounding_before_cursor
        } else {
            match surrounding_before_cursor.rfind(char::is_whitespace) {
                Some(ws_idx) => {
                    let ws_len = surrounding_before_cursor[ws_idx..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                    &surrounding_before_cursor[..ws_idx + ws_len]
                }
                None => return,
            }
        };

        let trimmed_end = completed_prefix.trim_end();
        if trimmed_end.is_empty() {
            return;
        }
        if trimmed_end
            .chars()
            .next_back()
            .is_some_and(|c| matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | ')'))
        {
            return;
        }

        let clause = match trimmed_end.rfind(['.', '!', '?', ',', ';', ':', ')', '\n', '\r']) {
            Some(idx) => {
                let ch_len = trimmed_end[idx..].chars().next().map_or(1, char::len_utf8);
                &trimmed_end[idx + ch_len..]
            }
            None => trimmed_end,
        };

        let mut collected: Vec<&str> = Vec::new();
        for tok in clause.split_whitespace() {
            let core = tok.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’');
            if !core.is_empty() {
                collected.push(core);
            }
        }
        let start = collected.len().saturating_sub(Self::CAPACITY);
        for tok in &collected[start..] {
            self.push(tok);
        }
    }
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn alloc_session_id() -> u64 {
    let id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed)
    } else {
        id
    }
}

/// Per-window (`InputContext`) shadow-buffer state machine.
/// Queued deferred learning events waiting for one-word confirmation before mutating `RuleStore`.
#[derive(Debug, Clone, Default)]
pub struct DeferredLearnQueue {
    /// Unknown non-word (`do_not_learn == false`) waiting for confirmation that the user moved on
    /// without backspacing it (`3x -> personal_dict`), tagged with the `AppProfile` active at commit.
    pub pending_unknown: Option<(LangId, String, AppProfile)>,
    /// Confirmed prose word waiting for the user to move on without backspacing before entering `RecentWordCache`.
    pub pending_recent_word: Option<(LangId, String)>,
    /// Tracks pending mobile `revertCommit` for HeliBoard word-level hooks.
    pub mobile_pending_undo: Option<(String, String, Option<String>)>,
    /// Deferred manual edit waiting one word to detect `orig -> "w1 w2"` missed-space splits.
    pub(super) pending_split: Option<PendingSplit>,
}

impl DeferredLearnQueue {
    pub fn clear(&mut self) {
        self.pending_unknown = None;
        self.pending_recent_word = None;
        self.mobile_pending_undo = None;
        self.pending_split = None;
    }
}

