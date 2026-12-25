use smartkey_core::{KeyInput, SessionAction, SmartKeyEngine, SmartKeySession};

use crate::verify::verify_pre_cursor_utf8;

/// Declares the editing capabilities supported by the host IME client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostCapabilities {
    pub supports_preedit: bool,
    pub supports_surrounding_text: bool,
}

/// Atomic single-turn instruction returned to an OS adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterTurn {
    ForwardKey,
    ConsumeNoop,
    UpdatePreedit {
        text: String,
    },
    ClearPreeditAndCommit {
        committed: String,
        forward_trigger: bool,
    },
    ReplaceCommitted {
        delete_chars: usize,
        replacement: String,
        forward_trigger: bool,
    },
}

/// Stateless/stateful turn coordinator translating `SmartKeySession::process_key` into one atomic `AdapterTurn`.
#[derive(Debug, Clone, Default)]
pub struct AdapterTurnRunner {
    pub active_preedit: String,
}

impl AdapterTurnRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_active_preedit(&mut self, preedit: impl Into<String>) {
        self.active_preedit = preedit.into();
    }

    pub fn clear_preedit(&mut self) {
        self.active_preedit.clear();
    }

    pub fn step(
        &mut self,
        session: &mut SmartKeySession,
        engine: &mut SmartKeyEngine,
        input: KeyInput,
        now_ms: u64,
        caps: HostCapabilities,
        pre_cursor_utf8: Option<&str>,
    ) -> AdapterTurn {
        step_turn(
            &mut self.active_preedit,
            session,
            engine,
            input,
            now_ms,
            caps,
            pre_cursor_utf8,
        )
    }
}

/// Runs one keystroke turn atomically against `active_preedit`, `session`, and `engine`.
///
/// When `active_preedit` is non-empty and the session produces a `Replace` action at a boundary,
/// the runner collapses the transition into a single atomic `ReplaceCommitted` (or
/// `ClearPreeditAndCommit` when `delete_chars == 0`), avoiding split delete+commit flicker.
/// When replacing already-committed text with no active preedit and `pre_cursor_utf8` is provided
/// on a surrounding-text-capable client, a failed suffix check fails safe to `AdapterTurn::ForwardKey`.
pub fn step_turn(
    active_preedit: &mut String,
    session: &mut SmartKeySession,
    engine: &mut SmartKeyEngine,
    input: KeyInput,
    now_ms: u64,
    caps: HostCapabilities,
    pre_cursor_utf8: Option<&str>,
) -> AdapterTurn {
    let prev_preedit = active_preedit.clone();
    let prev_session = session.clone();
    let preedit_before = if !prev_preedit.is_empty() {
        Some(std::mem::take(active_preedit))
    } else {
        None
    };
    let tracked_word_before = if preedit_before.is_none() {
        let b = session.debug_snapshot().active_buf;
        (!b.is_empty()).then(|| b.to_string())
    } else {
        None
    };

    let is_precheck_trigger = matches!(
        input,
        KeyInput::BackSpace | KeyInput::CtrlBackSpace | KeyInput::Enter | KeyInput::Tab
    ) || matches!(
        input,
        KeyInput::Char(c) if !c.is_alphanumeric() && c != '\'' && c != '-'
    );
    if prev_preedit.is_empty() && caps.supports_surrounding_text && is_precheck_trigger {
        if let (Some(surrounding), Some(word)) = (pre_cursor_utf8, tracked_word_before.as_deref()) {
            if !verify_pre_cursor_utf8(surrounding, word) {
                session.reconcile_surrounding(
                    engine,
                    surrounding,
                    surrounding.chars().count(),
                    now_ms,
                );
                return AdapterTurn::ForwardKey;
            }
        }
    }

    let output = session.process_key(engine, input, now_ms);
    match output.action {
        SessionAction::Replace {
            delete_chars,
            insert,
        } => {
            if let Some(p) = preedit_before {
                let prev_chars = p.chars().count();
                if delete_chars == 0 {
                    return AdapterTurn::ClearPreeditAndCommit {
                        committed: format!("{p}{insert}"),
                        forward_trigger: false,
                    };
                }
                if delete_chars <= prev_chars {
                    let keep_chars = prev_chars - delete_chars;
                    let prefix: String = p.chars().take(keep_chars).collect();
                    let committed = format!("{prefix}{insert}");
                    return AdapterTurn::ReplaceCommitted {
                        delete_chars: 0,
                        replacement: committed,
                        forward_trigger: false,
                    };
                }
                let committed_delete = delete_chars - prev_chars;
                if caps.supports_surrounding_text {
                    if let Some(surrounding) = pre_cursor_utf8 {
                        if !verify_committed_delete(surrounding, committed_delete, None) {
                            session.restore_state_from(prev_session);
                            *active_preedit = prev_preedit;
                            return AdapterTurn::ForwardKey;
                        }
                    }
                }
                return AdapterTurn::ReplaceCommitted {
                    delete_chars: committed_delete,
                    replacement: insert,
                    forward_trigger: false,
                };
            }

            if caps.supports_surrounding_text && delete_chars > 0 {
                if let Some(surrounding) = pre_cursor_utf8 {
                    if !verify_committed_delete(
                        surrounding,
                        delete_chars,
                        tracked_word_before.as_deref(),
                    ) {
                        session.restore_state_from(prev_session);
                        *active_preedit = prev_preedit;
                        return AdapterTurn::ForwardKey;
                    }
                }
            }

            AdapterTurn::ReplaceCommitted {
                delete_chars,
                replacement: insert,
                forward_trigger: false,
            }
        }
        SessionAction::PassThrough => {
            if let Some(prev_preedit) = preedit_before {
                match input {
                    KeyInput::Char(' ') | KeyInput::Enter | KeyInput::Tab => {
                        return AdapterTurn::ClearPreeditAndCommit {
                            committed: prev_preedit,
                            forward_trigger: true,
                        };
                    }
                    KeyInput::FocusLost | KeyInput::NavOrClick => {
                        return AdapterTurn::ClearPreeditAndCommit {
                            committed: prev_preedit,
                            forward_trigger: false,
                        };
                    }
                    KeyInput::BackSpace => {
                        let mut updated = prev_preedit;
                        updated.pop();
                        if caps.supports_preedit && !updated.is_empty() {
                            *active_preedit = updated.clone();
                            return AdapterTurn::UpdatePreedit { text: updated };
                        }
                        if updated.is_empty() {
                            return AdapterTurn::ClearPreeditAndCommit {
                                committed: String::new(),
                                forward_trigger: false,
                            };
                        }
                        return AdapterTurn::ClearPreeditAndCommit {
                            committed: updated,
                            forward_trigger: false,
                        };
                    }
                    KeyInput::CtrlBackSpace => {
                        return AdapterTurn::ClearPreeditAndCommit {
                            committed: String::new(),
                            forward_trigger: false,
                        };
                    }
                    KeyInput::Char(ch) => {
                        if caps.supports_preedit {
                            let mut updated = prev_preedit;
                            updated.push(ch);
                            *active_preedit = updated.clone();
                            return AdapterTurn::UpdatePreedit { text: updated };
                        }
                        return AdapterTurn::ClearPreeditAndCommit {
                            committed: format!("{prev_preedit}{ch}"),
                            forward_trigger: false,
                        };
                    }
                }
            }
            AdapterTurn::ForwardKey
        }
    }
}

fn verify_committed_delete(
    surrounding: &str,
    delete_chars: usize,
    tracked_word_before: Option<&str>,
) -> bool {
    let expected_chars: Vec<char> = surrounding.chars().collect();
    if expected_chars.len() < delete_chars {
        return false;
    }
    let tail: String = expected_chars[expected_chars.len() - delete_chars..]
        .iter()
        .collect();
    if let Some(word) = tracked_word_before {
        if delete_chars <= word.chars().count() {
            return verify_pre_cursor_utf8(surrounding, word);
        }
    }
    verify_pre_cursor_utf8(surrounding, &tail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartkey_core::{AppProfile, LexiconRegistry, Preset, RuleStore};

    #[test]
    fn rf5_active_preedit_transitions_atomically_to_replace_or_commit() {
        let store = RuleStore::in_memory(Preset::Balanced);
        let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
        let mut session = SmartKeySession::new();
        session.set_profile(AppProfile::Prose);

        let caps = HostCapabilities {
            supports_preedit: true,
            supports_surrounding_text: true,
        };
        let mut runner = AdapterTurnRunner::new();
        runner.set_active_preedit("vi");

        let turn = runner.step(&mut session, &mut engine, KeyInput::Char(' '), 100, caps, Some("vi"));
        assert!(runner.active_preedit.is_empty());
        assert!(matches!(
            turn,
            AdapterTurn::ClearPreeditAndCommit { .. } | AdapterTurn::ReplaceCommitted { .. }
        ));
    }

    #[test]
    fn preedit_typing_updates_and_backspace_pops() {
        let store = RuleStore::in_memory(Preset::Balanced);
        let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
        let mut session = SmartKeySession::new();
        session.set_profile(AppProfile::Prose);

        let caps = HostCapabilities {
            supports_preedit: true,
            supports_surrounding_text: true,
        };
        let mut runner = AdapterTurnRunner::new();
        runner.set_active_preedit("a");

        let t1 = runner.step(&mut session, &mut engine, KeyInput::Char('b'), 100, caps, None);
        assert_eq!(t1, AdapterTurn::UpdatePreedit { text: "ab".to_string() });

        let t2 = runner.step(&mut session, &mut engine, KeyInput::BackSpace, 120, caps, None);
        assert_eq!(t2, AdapterTurn::UpdatePreedit { text: "a".to_string() });
    }

    #[test]
    fn replaces_committed_text_and_fails_safe_on_short_surrounding() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        store.set_snippet("brb", "be right back").unwrap();
        let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
        let mut session = SmartKeySession::new();
        session.set_profile(AppProfile::Prose);

        let caps = HostCapabilities {
            supports_preedit: false,
            supports_surrounding_text: true,
        };
        let mut runner = AdapterTurnRunner::new();
        for (i, ch) in ['b', 'r', 'b'].into_iter().enumerate() {
            let _ = runner.step(
                &mut session,
                &mut engine,
                KeyInput::Char(ch),
                100 + i as u64 * 10,
                caps,
                None,
            );
        }

        let safe = runner.step(
            &mut session,
            &mut engine,
            KeyInput::Char(' '),
            200,
            caps,
            Some("b"),
        );
        assert_eq!(safe, AdapterTurn::ForwardKey);
    }

    #[test]
    fn active_preedit_replacement_does_not_double_delete_committed_text() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        store.set_snippet("teh", "the").unwrap();
        let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
        let mut session = SmartKeySession::new();
        session.set_profile(AppProfile::Prose);

        let caps = HostCapabilities {
            supports_preedit: true,
            supports_surrounding_text: true,
        };
        let mut runner = AdapterTurnRunner::new();
        for (i, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
            let _ = runner.step(
                &mut session,
                &mut engine,
                KeyInput::Char(ch),
                100 + i as u64 * 10,
                caps,
                None,
            );
        }
        runner.set_active_preedit("teh");

        let turn = runner.step(
            &mut session,
            &mut engine,
            KeyInput::Char(' '),
            200,
            caps,
            Some("hello "),
        );
        assert_eq!(
            turn,
            AdapterTurn::ReplaceCommitted {
                delete_chars: 0,
                replacement: "the ".to_string(),
                forward_trigger: false,
            }
        );
    }

    #[test]
    fn empty_preedit_fails_safe_on_mid_word_and_desync_surrounding() {
        let caps = HostCapabilities {
            supports_preedit: false,
            supports_surrounding_text: true,
        };

        for (surrounding, expected) in [
            ("footeh", AdapterTurn::ForwardKey),
            ("foobar", AdapterTurn::ForwardKey),
            (
                "hello teh",
                AdapterTurn::ReplaceCommitted {
                    delete_chars: 3,
                    replacement: "the ".to_string(),
                    forward_trigger: false,
                },
            ),
        ] {
            let mut store = RuleStore::in_memory(Preset::Balanced);
            store.set_snippet("teh", "the").unwrap();
            let mut engine = SmartKeyEngine::from_registry(LexiconRegistry::new(), store);
            let mut session = SmartKeySession::new();
            session.set_profile(AppProfile::Prose);
            let mut runner = AdapterTurnRunner::new();
            for (i, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
                let _ = runner.step(
                    &mut session,
                    &mut engine,
                    KeyInput::Char(ch),
                    100 + i as u64 * 10,
                    caps,
                    None,
                );
            }
            let turn = runner.step(
                &mut session,
                &mut engine,
                KeyInput::Char(' '),
                200,
                caps,
                Some(surrounding),
            );
            assert_eq!(turn, expected, "surrounding={surrounding:?}");
        }
    }
}
