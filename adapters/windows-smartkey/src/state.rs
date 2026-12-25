use smartkey_adapter_kit::{
    classify_field_and_app_with_reason, verify_pre_cursor_utf16_len, FieldHintFlags,
};
use smartkey_core::{
    AppProfile, KeyInput, SessionAction, SmartKeyEngine, SmartKeySession, UserRuleView,
};

// Win32 virtual key constants (mirroring Win32_UI_Input_KeyboardAndMouse so tests run on Linux).
pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_CAPITAL: u16 = 0x14;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_PRIOR: u16 = 0x21;
pub const VK_NEXT: u16 = 0x22;
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_LEFT: u16 = 0x25;
pub const VK_UP: u16 = 0x26;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_DOWN: u16 = 0x28;
pub const VK_INSERT: u16 = 0x2D;
pub const VK_DELETE: u16 = 0x2E;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_APPS: u16 = 0x5D;
pub const VK_NUMLOCK: u16 = 0x90;
pub const VK_SCROLL: u16 = 0x91;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_RSHIFT: u16 = 0xA1;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_RCONTROL: u16 = 0xA3;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_RMENU: u16 = 0xA5;
pub const VK_PACKET: u16 = 0xE7;

// InputScope integer discriminants (matching Win32::UI::TextServices::InputScope).
pub const IS_URL: i32 = 1;
pub const IS_EMAIL_USERNAME: i32 = 4;
pub const IS_EMAIL_SMTPEMAILADDRESS: i32 = 5;
pub const IS_PERSONALFULLNAME: i32 = 7;
pub const IS_PERSONALNAMEPREFIX: i32 = 8;
pub const IS_PERSONALGIVENNAME: i32 = 9;
pub const IS_PERSONALMIDDLENAME: i32 = 10;
pub const IS_PERSONALSURNAME: i32 = 11;
pub const IS_PERSONALNAMESUFFIX: i32 = 12;
pub const IS_CURRENCY_AMOUNTANDSYMBOL: i32 = 20;
pub const IS_CURRENCY_AMOUNT: i32 = 21;
pub const IS_DATE_MONTH: i32 = 22;
pub const IS_DATE_DAY: i32 = 23;
pub const IS_DATE_YEAR: i32 = 24;
pub const IS_DATE_MONTHNAME: i32 = 25;
pub const IS_DATE_DAYNAME: i32 = 26;
pub const IS_DIGITS: i32 = 28;
pub const IS_NUMBER: i32 = 29;
pub const IS_PASSWORD: i32 = 31;
pub const IS_TELEPHONE_FULLTELEPHONENUMBER: i32 = 32;
pub const IS_TELEPHONE_COUNTRYCODE: i32 = 33;
pub const IS_TELEPHONE_AREACODE: i32 = 34;
pub const IS_TELEPHONE_LOCALNUMBER: i32 = 35;
pub const IS_TIME: i32 = 37;
pub const IS_TIME_HOUR: i32 = 38;
pub const IS_TIME_MINORSEC: i32 = 39;
pub const IS_ALPHANUMERIC_HALFWIDTH: i32 = 40;
pub const IS_SEARCH: i32 = 50;
pub const IS_CHAT: i32 = 58;
pub const IS_NAMEORPHONENUMBER: i32 = 59;
pub const IS_LOGINNAME: i32 = 60;
pub const IS_PRIVATE: i32 = 61;
pub const IS_NUMERIC_PASSWORD: i32 = 63;
pub const IS_NUMERIC_PIN: i32 = 64;
pub const IS_ALPHANUMERIC_PIN: i32 = 65;
pub const IS_ALPHANUMERIC_PIN_SET: i32 = 66;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEventInput {
    pub vkey: u16,
    pub scan_code: u16,
    pub unicode_char: Option<char>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub is_injected: bool,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingReplace {
    pub vkey: u16,
    pub delete_chars: u32,
    pub insert: String,
    pub expected_suffix: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedKey {
    IgnoreModifier,
    InjectedOrNonAscii,
    ShortcutReset,
    EngineKey(KeyInput),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineAction {
    PassThrough,
    Replace {
        delete_chars: u32,
        insert: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub mode: String,
    pub buf: String,
    pub aux: String,
    pub prev: String,
    pub trailing_count: u32,
}

pub trait SessionBridge {
    fn snapshot(&self) -> SnapshotInfo;
    fn process_key(&mut self, key: KeyInput, now_ms: u64) -> EngineAction;
    fn is_english_word(&self, word: &str) -> bool;
    fn is_vi_dict_word(&self, word: &str) -> bool;
}

pub struct CoreSessionBridge<'a> {
    pub session: &'a mut SmartKeySession,
    pub engine: &'a mut SmartKeyEngine,
}

impl SessionBridge for CoreSessionBridge<'_> {
    fn snapshot(&self) -> SnapshotInfo {
        let snap = self.session.debug_snapshot();
        SnapshotInfo {
            mode: snap.mode.to_string(),
            buf: snap.active_buf.to_string(),
            aux: snap.aux_text.to_string(),
            prev: snap.prev_word.to_string(),
            trailing_count: snap.trailing_count.min(u32::MAX as usize) as u32,
        }
    }

    fn process_key(&mut self, key: KeyInput, now_ms: u64) -> EngineAction {
        let out = self.session.process_key(self.engine, key, now_ms);
        match out.action {
            SessionAction::PassThrough => EngineAction::PassThrough,
            SessionAction::Replace {
                delete_chars,
                insert,
            } => EngineAction::Replace {
                delete_chars: delete_chars.min(u32::MAX as usize) as u32,
                insert,
            },
        }
    }

    fn is_english_word(&self, word: &str) -> bool {
        if word.is_empty() {
            return false;
        }
        let lower = word.to_lowercase();
        if self.engine.store().is_personal_word(&lower) {
            return true;
        }
        if let Some(lex) = self.engine.lexicon() {
            let dialect = self.engine.store().scorer_config().dialect;
            if let Some(meta) = lex.lookup_word(&lower) {
                return meta.is_valid_for_dialect(dialect);
            }
        }
        false
    }

    fn is_vi_dict_word(&self, word: &str) -> bool {
        if word.is_empty() {
            return false;
        }
        let lower = word.to_lowercase();
        self.engine.is_vi_dict_word(&lower) || self.engine.is_vi_slang_word(&lower)
    }
}

pub fn handle_focus_loss_and_flush(
    tracker: &mut TsfKeyTracker,
    session: &mut SmartKeySession,
    engine: &mut SmartKeyEngine,
    lang_switch_active: bool,
    now_ms: u64,
) {
    tracker.reset();
    if lang_switch_active {
        let _ = session.reset_for_lang_switch(engine);
    } else {
        let _ = session.process_key(engine, KeyInput::FocusLost, now_ms);
    }
    let _ = engine.flush_now();
}

pub fn deactivate_and_release_session(
    tracker: &mut TsfKeyTracker,
    session_opt: &mut Option<SmartKeySession>,
    engine_opt: &mut Option<SmartKeyEngine>,
) {
    tracker.reset();
    if let (Some(sess), Some(eng)) = (session_opt.as_mut(), engine_opt.as_mut()) {
        let _ = sess.reset_for_lang_switch(eng);
        eng.release_session(sess.session_id());
        let _ = eng.flush_now();
    } else if let Some(eng) = engine_opt.as_mut() {
        let _ = eng.flush_now();
    }
    *session_opt = None;
    *engine_opt = None;
}

pub fn is_modifier_vkey(vkey: u16) -> bool {
    matches!(
        vkey,
        VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_APPS
            | VK_CAPITAL
            | VK_NUMLOCK
            | VK_SCROLL
    )
}

pub fn is_ctrl_vkey(vkey: u16) -> bool {
    matches!(vkey, VK_CONTROL | VK_LCONTROL | VK_RCONTROL)
}

pub fn is_shift_vkey(vkey: u16) -> bool {
    matches!(vkey, VK_SHIFT | VK_LSHIFT | VK_RSHIFT)
}

pub fn is_boundary_char(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | ','
            | '.'
            | '!'
            | '?'
            | ';'
            | ':'
            | ')'
            | ']'
            | '}'
            | '"'
            | '('
            | '['
            | '{'
            | '`'
            | '\u{201C}'
            | '\u{201D}'
    )
}

pub fn input_scopes_to_field_hints(secure_mode: bool, input_scopes: &[i32]) -> FieldHintFlags {
    let mut hints = FieldHintFlags::NONE;
    if secure_mode {
        hints = hints.with(FieldHintFlags::PASSWORD);
    }
    for &scope in input_scopes {
        match scope {
            IS_PASSWORD | IS_PRIVATE | IS_NUMERIC_PASSWORD => {
                hints = hints.with(FieldHintFlags::PASSWORD);
            }
            IS_NUMERIC_PIN | IS_ALPHANUMERIC_PIN | IS_ALPHANUMERIC_PIN_SET => {
                hints = hints.with(FieldHintFlags::PIN);
            }
            IS_URL => {
                hints = hints.with(FieldHintFlags::URL);
            }
            IS_EMAIL_USERNAME | IS_EMAIL_SMTPEMAILADDRESS | IS_LOGINNAME => {
                hints = hints.with(FieldHintFlags::EMAIL);
            }
            IS_PERSONALFULLNAME
            | IS_PERSONALNAMEPREFIX
            | IS_PERSONALGIVENNAME
            | IS_PERSONALMIDDLENAME
            | IS_PERSONALSURNAME
            | IS_PERSONALNAMESUFFIX
            | IS_NAMEORPHONENUMBER => {
                hints = hints.with(FieldHintFlags::PERSONAL_NAME);
            }
            IS_DATE_MONTH | IS_DATE_DAY | IS_DATE_YEAR | IS_DATE_MONTHNAME | IS_DATE_DAYNAME
            | IS_TIME | IS_TIME_HOUR | IS_TIME_MINORSEC => {
                hints = hints.with(FieldHintFlags::DATE_OR_TIME);
            }
            IS_ALPHANUMERIC_HALFWIDTH => {
                hints = hints.with(FieldHintFlags::NO_SPELLCHECK);
            }
            IS_DIGITS
            | IS_NUMBER
            | IS_CURRENCY_AMOUNTANDSYMBOL
            | IS_CURRENCY_AMOUNT
            | IS_TELEPHONE_FULLTELEPHONENUMBER
            | IS_TELEPHONE_COUNTRYCODE
            | IS_TELEPHONE_AREACODE
            | IS_TELEPHONE_LOCALNUMBER => {
                hints = hints.with(FieldHintFlags::NUMBER);
            }
            IS_SEARCH => {
                hints = hints.with(FieldHintFlags::SEARCH);
            }
            IS_CHAT => {
                hints = hints.with(FieldHintFlags::CHAT);
            }
            _ => {}
        }
    }
    hints
}

pub fn classify_tsf_context<F>(
    secure_mode: bool,
    input_scopes: &[i32],
    classify_app: F,
) -> (AppProfile, &'static str)
where
    F: FnOnce() -> (AppProfile, &'static str),
{
    if secure_mode {
        return (AppProfile::Bypass, "capability:secure_mode");
    }
    let hints = input_scopes_to_field_hints(false, input_scopes);
    if hints.forces_bypass() {
        let reason = if hints.contains(FieldHintFlags::PASSWORD)
            || hints.contains(FieldHintFlags::PIN)
        {
            "capability:password"
        } else if hints.contains(FieldHintFlags::URL) {
            "capability:url"
        } else if hints.contains(FieldHintFlags::EMAIL) {
            "capability:email"
        } else if hints.contains(FieldHintFlags::NUMBER) {
            "capability:numeric_or_disabled"
        } else if hints.contains(FieldHintFlags::PERSONAL_NAME)
            || hints.contains(FieldHintFlags::DATE_OR_TIME)
        {
            "capability:name_or_datetime"
        } else if hints.contains(FieldHintFlags::NO_SPELLCHECK) {
            "capability:no_spellcheck"
        } else {
            "capability:bypass_hint"
        };
        return (AppProfile::Bypass, reason);
    }
    classify_app()
}

pub fn classify_app_direct(
    engine: Option<&SmartKeyEngine>,
    app_utf8: &str,
) -> (AppProfile, &'static str) {
    let Some(eng) = engine else {
        return (AppProfile::Bypass, "bypass");
    };
    classify_field_and_app_with_reason(
        FieldHintFlags::NONE,
        Some(app_utf8),
        None,
        Some(eng.store()),
    )
}

pub fn decode_key_input(ev: &KeyEventInput) -> DecodedKey {
    if ev.is_injected
        || ev.vkey == VK_PACKET
        || ev
            .unicode_char
            .is_some_and(|ch| !ch.is_ascii() && !is_boundary_char(ch))
    {
        return DecodedKey::InjectedOrNonAscii;
    }

    if is_modifier_vkey(ev.vkey) {
        return DecodedKey::IgnoreModifier;
    }

    if ev.vkey == VK_BACK && ev.ctrl && !ev.alt && !ev.win {
        return DecodedKey::EngineKey(KeyInput::CtrlBackSpace);
    }

    if ev.ctrl || ev.alt || ev.win {
        return DecodedKey::ShortcutReset;
    }

    match ev.vkey {
        VK_BACK => DecodedKey::EngineKey(KeyInput::BackSpace),
        VK_RETURN => DecodedKey::EngineKey(KeyInput::Enter),
        VK_TAB => DecodedKey::EngineKey(KeyInput::Tab),
        VK_ESCAPE | VK_PRIOR | VK_NEXT | VK_END | VK_HOME | VK_LEFT | VK_UP | VK_RIGHT
        | VK_DOWN | VK_INSERT | VK_DELETE => DecodedKey::EngineKey(KeyInput::NavOrClick),
        _ => {
            if let Some(ch) = ev.unicode_char {
                let cp = ch as u32;
                if cp >= 0x20 && cp != 0x7F {
                    return DecodedKey::EngineKey(KeyInput::Char(ch));
                }
            }
            DecodedKey::IgnoreModifier
        }
    }
}

/// Validates the pre-caret UTF-16 buffer read from TSF against `delete_chars` and
/// optional `expected_suffix`, returning the exact UTF-16 `WCHAR` count to replace.
pub fn verify_pre_cursor_utf16(
    pre_utf16: &[u16],
    delete_chars: u32,
    expected_suffix: Option<&str>,
) -> Option<usize> {
    verify_pre_cursor_utf16_len(pre_utf16, delete_chars, expected_suffix)
}

#[derive(Debug, Default)]
pub struct TsfKeyTracker {
    vi_mode_likely: bool,
    en_only_word_streak: u8,
    word_tainted: bool,
    current_word: String,
    pending_replace: Option<PendingReplace>,
    ctrl_shift_chord_clean: bool,
    last_backspace_ms: Option<u64>,
}

impl TsfKeyTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn vi_mode_likely(&self) -> bool {
        self.vi_mode_likely
    }

    pub fn word_tainted(&self) -> bool {
        self.word_tainted
    }

    pub fn en_only_word_streak(&self) -> u8 {
        self.en_only_word_streak
    }

    pub fn reset(&mut self) {
        self.word_tainted = false;
        self.current_word.clear();
        self.pending_replace = None;
        self.ctrl_shift_chord_clean = false;
        self.last_backspace_ms = None;
    }

    pub fn on_key_up(&mut self, vkey: u16, ctrl: bool, shift: bool, alt: bool, win: bool) {
        if self.ctrl_shift_chord_clean && (is_ctrl_vkey(vkey) || is_shift_vkey(vkey)) {
            if !alt && !win && (ctrl || shift) {
                self.vi_mode_likely = false;
                self.en_only_word_streak = 0;
            }
            self.ctrl_shift_chord_clean = false;
        }
    }

    pub fn on_test_key_down<B: SessionBridge>(
        &mut self,
        bridge: &mut B,
        ev: KeyEventInput,
    ) -> bool {
        self.pending_replace = None;
        if let Some(rep) = self.evaluate_key_down(bridge, ev) {
            self.pending_replace = Some(rep);
            true
        } else {
            false
        }
    }

    pub fn on_key_down<B: SessionBridge>(
        &mut self,
        bridge: &mut B,
        ev: KeyEventInput,
    ) -> Option<PendingReplace> {
        if let Some(stashed) = self.pending_replace.take() {
            if stashed.vkey == ev.vkey {
                return Some(stashed);
            }
        }
        self.evaluate_key_down(bridge, ev)
    }

    fn clear_vi_mode(&mut self) {
        self.vi_mode_likely = false;
        self.en_only_word_streak = 0;
    }

    fn note_word_boundary(&mut self, bridge: &mut impl SessionBridge, now_ms: u64) -> bool {
        let word = std::mem::take(&mut self.current_word);
        let tainted = self.word_tainted;
        self.word_tainted = false;
        if tainted {
            let _ = bridge.process_key(KeyInput::NavOrClick, now_ms);
            return false;
        }
        if word.is_empty() {
            return true;
        }
        let is_vi = bridge.is_vi_dict_word(&word);
        if self.vi_mode_likely && is_vi {
            self.en_only_word_streak = 0;
            let _ = bridge.process_key(KeyInput::NavOrClick, now_ms);
            return false;
        }
        if self.vi_mode_likely
            && word.chars().count() >= 3
            && bridge.is_english_word(&word)
            && !is_vi
        {
            self.en_only_word_streak = self.en_only_word_streak.saturating_add(1);
            if self.en_only_word_streak >= 2 {
                self.clear_vi_mode();
            }
        } else if !is_vi && word.chars().count() >= 2 {
            self.en_only_word_streak = 0;
        }
        true
    }

    fn evaluate_key_down<B: SessionBridge>(
        &mut self,
        bridge: &mut B,
        ev: KeyEventInput,
    ) -> Option<PendingReplace> {
        if is_modifier_vkey(ev.vkey) {
            if (is_ctrl_vkey(ev.vkey) || is_shift_vkey(ev.vkey))
                && ev.ctrl
                && ev.shift
                && !ev.alt
                && !ev.win
            {
                self.ctrl_shift_chord_clean = true;
            } else if !is_ctrl_vkey(ev.vkey) && !is_shift_vkey(ev.vkey) {
                self.ctrl_shift_chord_clean = false;
            }
            return None;
        }
        self.ctrl_shift_chord_clean = false;

        // Alt+Z is UniKey/OpenKey's default V/E toggle shortcut.
        if ev.alt && !ev.ctrl && !ev.win && (ev.vkey == b'Z' as u16) {
            self.clear_vi_mode();
            self.word_tainted = false;
            self.current_word.clear();
            let _ = bridge.process_key(KeyInput::NavOrClick, ev.now_ms);
            return None;
        }

        match decode_key_input(&ev) {
            DecodedKey::IgnoreModifier => None,
            DecodedKey::InjectedOrNonAscii => {
                self.vi_mode_likely = true;
                self.en_only_word_streak = 0;
                self.current_word.clear();
                self.word_tainted = !(ev.vkey == VK_PACKET
                    && ev.unicode_char.is_some_and(is_boundary_char));
                let _ = bridge.process_key(KeyInput::NavOrClick, ev.now_ms);
                None
            }
            DecodedKey::ShortcutReset => {
                self.word_tainted = false;
                self.current_word.clear();
                let _ = bridge.process_key(KeyInput::NavOrClick, ev.now_ms);
                None
            }
            DecodedKey::EngineKey(key) => {
                if matches!(key, KeyInput::BackSpace) {
                    if let Some(prev_bs) = self.last_backspace_ms {
                        if ev.now_ms.saturating_sub(prev_bs) < 12 && !self.current_word.is_empty() {
                            // Synthetic rapid backspace burst from SendInput without dwExtraInfo.
                            self.vi_mode_likely = true;
                            self.en_only_word_streak = 0;
                            self.word_tainted = true;
                            self.current_word.clear();
                            self.last_backspace_ms = Some(ev.now_ms);
                            let _ = bridge.process_key(KeyInput::NavOrClick, ev.now_ms);
                            return None;
                        }
                    }
                    self.last_backspace_ms = Some(ev.now_ms);
                } else {
                    self.last_backspace_ms = None;
                }

                match key {
                    KeyInput::Char(ch) => {
                        if is_boundary_char(ch) {
                            if !self.note_word_boundary(bridge, ev.now_ms) {
                                return None;
                            }
                        } else if self.word_tainted {
                            return None;
                        } else {
                            self.current_word.push(ch);
                        }
                    }
                    KeyInput::BackSpace => {
                        if self.word_tainted {
                            self.current_word.pop();
                            return None;
                        }
                        self.current_word.pop();
                    }
                    KeyInput::Enter | KeyInput::Tab => {
                        if !self.note_word_boundary(bridge, ev.now_ms) {
                            return None;
                        }
                    }
                    KeyInput::NavOrClick | KeyInput::CtrlBackSpace | KeyInput::FocusLost => {
                        self.word_tainted = false;
                        self.current_word.clear();
                    }
                }

                let snap_before = bridge.snapshot();
                match bridge.process_key(key, ev.now_ms) {
                    EngineAction::PassThrough => None,
                    EngineAction::Replace {
                        delete_chars,
                        insert,
                    } => {
                        let buf_chars = snap_before.buf.chars().count();
                        let expected_suffix = if (matches!(key, KeyInput::Char(_))
                            && matches!(
                                snap_before.mode.as_str(),
                                "Composing" | "EditingRestored" | "EditingPrevious"
                            )
                            && delete_chars as usize == buf_chars)
                            || (matches!(key, KeyInput::BackSpace)
                                && snap_before.mode == "JustAutocorrected"
                                && snap_before.trailing_count == 0
                                && delete_chars as usize == buf_chars)
                        {
                            Some(snap_before.buf)
                        } else {
                            None
                        };
                        self.current_word.clear();
                        self.word_tainted = false;
                        Some(PendingReplace {
                            vkey: ev.vkey,
                            delete_chars,
                            insert,
                            expected_suffix,
                        })
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartkey_core::{FlushPolicy, LangId, Preset, RuleStore};

    fn ev_char(ch: char, now_ms: u64) -> KeyEventInput {
        KeyEventInput {
            vkey: ch.to_ascii_uppercase() as u16,
            scan_code: 0,
            unicode_char: Some(ch),
            ctrl: false,
            alt: false,
            shift: ch.is_ascii_uppercase(),
            win: false,
            is_injected: false,
            now_ms,
        }
    }

    fn ev_key(vkey: u16, now_ms: u64) -> KeyEventInput {
        KeyEventInput {
            vkey,
            scan_code: 0,
            unicode_char: None,
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            is_injected: false,
            now_ms,
        }
    }

    fn with_core_bridge(f: impl FnOnce(&mut CoreSessionBridge<'_>)) {
        let mut engine = SmartKeyEngine::in_memory_default().expect("in-memory engine");
        let mut session = SmartKeySession::new();
        session.set_lang(LangId::en());
        session.set_profile(AppProfile::Prose);
        let mut bridge = CoreSessionBridge {
            session: &mut session,
            engine: &mut engine,
        };
        f(&mut bridge);
    }

    #[test]
    fn test_key_down_stashes_action_and_falls_back_when_test_skipped() {
        with_core_bridge(|bridge| {
            let mut tracker = TsfKeyTracker::new();
            for (idx, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
                let e = ev_char(ch, 100 + idx as u64 * 20);
                assert!(!tracker.on_test_key_down(bridge, e));
            }
            let space = ev_char(' ', 180);
            assert!(
                tracker.on_test_key_down(bridge, space),
                "OnTestKeyDown must eat boundary space when correction fires"
            );
            let act = tracker
                .on_key_down(bridge, space)
                .expect("OnKeyDown must pop stashed Replace once without double-eval");
            assert_eq!(act.delete_chars, 3);
            assert_eq!(act.insert, "the ");
            assert_eq!(act.expected_suffix.as_deref(), Some("teh"));

            let bs1 = ev_key(VK_BACK, 240);
            assert!(!tracker.on_test_key_down(bridge, bs1));
            let bs2 = ev_key(VK_BACK, 300);
            let undo = tracker
                .on_key_down(bridge, bs2)
                .expect("OnKeyDown without prior OnTestKeyDown must still evaluate");
            assert_eq!(undo.delete_chars, 3);
            assert_eq!(undo.insert, "teh");
            assert_eq!(undo.expected_suffix.as_deref(), Some("the"));
        });
    }

    #[test]
    fn vi_mode_likely_shields_unaccented_vietnamese_and_recovers() {
        with_core_bridge(|bridge| {
            let mut tracker = TsfKeyTracker::new();

            let packet = KeyEventInput {
                vkey: VK_PACKET,
                scan_code: 'ệ' as u16,
                unicode_char: Some('ệ'),
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                is_injected: true,
                now_ms: 100,
            };
            assert!(!tracker.on_test_key_down(bridge, packet));
            assert!(tracker.vi_mode_likely());
            assert!(tracker.word_tainted());
            assert!(!tracker.on_test_key_down(bridge, ev_char(' ', 120)));
            assert!(!tracker.word_tainted());

            for (idx, ch) in ['a', 'n', 'h'].into_iter().enumerate() {
                assert!(!tracker.on_test_key_down(bridge, ev_char(ch, 200 + idx as u64 * 20)));
            }
            assert!(
                !tracker.on_test_key_down(bridge, ev_char(' ', 280)),
                "valid Vietnamese syllable 'anh' must stay untouched in vi_mode_likely"
            );

            for (idx, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
                assert!(!tracker.on_test_key_down(bridge, ev_char(ch, 400 + idx as u64 * 20)));
            }
            assert!(tracker.on_test_key_down(bridge, ev_char(' ', 480)));
            let fixed = tracker.on_key_down(bridge, ev_char(' ', 480)).unwrap();
            assert_eq!(fixed.insert, "the ");

            for word in ["world", "system"] {
                for ch in word.chars() {
                    assert!(!tracker.on_test_key_down(bridge, ev_char(ch, 600)));
                }
                assert!(!tracker.on_test_key_down(bridge, ev_char(' ', 620)));
            }
            assert!(!tracker.vi_mode_likely());

            assert!(!tracker.on_test_key_down(bridge, packet));
            assert!(tracker.vi_mode_likely());
            assert!(!tracker.on_test_key_down(
                bridge,
                KeyEventInput {
                    vkey: VK_LCONTROL,
                    scan_code: 0,
                    unicode_char: None,
                    ctrl: true,
                    alt: false,
                    shift: false,
                    win: false,
                    is_injected: false,
                    now_ms: 800,
                }
            ));
            assert!(!tracker.on_test_key_down(
                bridge,
                KeyEventInput {
                    vkey: VK_LSHIFT,
                    scan_code: 0,
                    unicode_char: None,
                    ctrl: true,
                    alt: false,
                    shift: true,
                    win: false,
                    is_injected: false,
                    now_ms: 810,
                }
            ));
            tracker.on_key_up(VK_LSHIFT, true, true, false, false);
            assert!(!tracker.vi_mode_likely());
        });
    }

    #[test]
    fn verify_pre_cursor_utf16_checks_exact_suffix_delimiters_and_surrogates() {
        let teh: Vec<u16> = "hello teh".encode_utf16().collect();
        assert_eq!(verify_pre_cursor_utf16(&teh, 3, Some("teh")), Some(3));
        assert_eq!(verify_pre_cursor_utf16(&teh, 3, Some("foo")), None);
        assert_eq!(verify_pre_cursor_utf16(&teh, 20, Some("teh")), None);

        let newline_before: Vec<u16> = "a\nb".encode_utf16().collect();
        assert_eq!(verify_pre_cursor_utf16(&newline_before, 2, None), None);

        let astral: Vec<u16> = "a😀b".encode_utf16().collect();
        assert_eq!(verify_pre_cursor_utf16(&astral, 2, Some("😀b")), Some(3));

        assert_eq!(verify_pre_cursor_utf16(&[0xD83D, b'a' as u16], 1, None), None);
    }

    #[test]
    fn input_scope_and_secure_mode_precedence() {
        assert_eq!(
            classify_tsf_context(true, &[], || (AppProfile::Browser, "browser")),
            (AppProfile::Bypass, "capability:secure_mode")
        );
        assert_eq!(
            classify_tsf_context(false, &[IS_PRIVATE], || (AppProfile::Prose, "prose")),
            (AppProfile::Bypass, "capability:password")
        );
        assert_eq!(
            classify_tsf_context(false, &[IS_NUMERIC_PIN], || (AppProfile::Prose, "prose")),
            (AppProfile::Bypass, "capability:password")
        );
        assert_eq!(
            classify_tsf_context(false, &[IS_URL], || (AppProfile::Prose, "prose")),
            (AppProfile::Bypass, "capability:url")
        );
        assert_eq!(
            classify_tsf_context(false, &[IS_EMAIL_USERNAME], || (AppProfile::Prose, "prose")),
            (AppProfile::Bypass, "capability:email")
        );
        assert_eq!(
            classify_tsf_context(false, &[IS_DIGITS], || (AppProfile::Prose, "prose")),
            (AppProfile::Bypass, "capability:numeric_or_disabled")
        );
        assert_eq!(
            classify_tsf_context(false, &[], || (AppProfile::Browser, "browser")),
            (AppProfile::Browser, "browser")
        );
    }

    #[test]
    fn rf5_now_ms_forwarding_and_field_hint_bypass() {
        struct RecordingBridge {
            calls: Vec<(KeyInput, u64)>,
        }
        impl SessionBridge for RecordingBridge {
            fn snapshot(&self) -> SnapshotInfo {
                SnapshotInfo::default()
            }
            fn process_key(&mut self, key: KeyInput, now_ms: u64) -> EngineAction {
                self.calls.push((key, now_ms));
                EngineAction::PassThrough
            }
            fn is_english_word(&self, _word: &str) -> bool {
                false
            }
            fn is_vi_dict_word(&self, word: &str) -> bool {
                word == "anh"
            }
        }

        let mut tracker = TsfKeyTracker::new();
        let mut bridge = RecordingBridge { calls: Vec::new() };
        let injected = KeyEventInput {
            vkey: VK_PACKET,
            scan_code: 'ệ' as u16,
            unicode_char: Some('ệ'),
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            is_injected: true,
            now_ms: 1000,
        };
        let _ = tracker.on_test_key_down(&mut bridge, injected);
        bridge.calls.clear();

        let _ = tracker.on_test_key_down(&mut bridge, ev_char(' ', 1234));
        assert_eq!(bridge.calls, vec![(KeyInput::NavOrClick, 1234)]);

        for (i, ch) in ['a', 'n', 'h'].into_iter().enumerate() {
            let _ = tracker.on_test_key_down(&mut bridge, ev_char(ch, 2000 + i as u64 * 10));
        }
        bridge.calls.clear();
        let _ = tracker.on_test_key_down(&mut bridge, ev_char(' ', 2500));
        assert_eq!(bridge.calls, vec![(KeyInput::NavOrClick, 2500)]);

        let (prof, reason) = classify_app_direct(None, "notepad");
        assert_eq!(prof, AppProfile::Bypass);
        assert_eq!(reason, "bypass");

        for scope in [
            IS_PERSONALFULLNAME,
            IS_NAMEORPHONENUMBER,
            IS_DATE_MONTH,
            IS_TIME,
            IS_ALPHANUMERIC_HALFWIDTH,
        ] {
            let (p, _) = classify_tsf_context(false, &[scope], || (AppProfile::Prose, "prose"));
            assert_eq!(p, AppProfile::Bypass, "scope {scope} must bypass");
        }
        assert!(FieldHintFlags::TERMINAL.forces_bypass());
        assert!(FieldHintFlags::PERSONAL_NAME.forces_bypass());
        assert!(FieldHintFlags::DATE_OR_TIME.forces_bypass());
        assert!(FieldHintFlags::from_bits_preserve(1 << 31).forces_bypass());
    }

    #[test]
    fn rf4_pure_rust_windows_autocorrect_undo_deferred_flush_and_session_release() {
        let dir = std::env::temp_dir().join(format!(
            "smartkey_tsf_rf4_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let rules_path = dir.join("rules.toml");
        let state_path = dir.join("learner_state.json");

        let mut store = RuleStore::load_or_init(rules_path, state_path.clone(), Preset::Balanced)
            .expect("load_or_init temp store");
        store.set_flush_policy(FlushPolicy::Deferred);

        let mut engine = Some(SmartKeyEngine::new_auto(store));
        let mut session = Some(SmartKeySession::new());
        let mut tracker = TsfKeyTracker::new();

        let sid = session.as_ref().unwrap().session_id();
        {
            let sess = session.as_mut().unwrap();
            let eng = engine.as_mut().unwrap();
            sess.set_lang(LangId::en());
            sess.set_profile(AppProfile::Prose);
            let mut bridge = CoreSessionBridge {
                session: sess,
                engine: eng,
            };

            for (idx, ch) in ['t', 'e', 'h'].into_iter().enumerate() {
                assert!(!tracker.on_test_key_down(&mut bridge, ev_char(ch, 100 + idx as u64 * 10)));
            }
            let space = ev_char(' ', 150);
            assert!(tracker.on_test_key_down(&mut bridge, space));
            let fix = tracker.on_key_down(&mut bridge, space).unwrap();
            assert_eq!(fix.delete_chars, 3);
            assert_eq!(fix.insert.to_lowercase(), "the ");

            assert!(!tracker.on_test_key_down(&mut bridge, ev_key(VK_BACK, 200)));
            let undo = tracker
                .on_key_down(&mut bridge, ev_key(VK_BACK, 250))
                .expect("2nd backspace restores raw word");
            assert_eq!(undo.insert.to_lowercase(), "teh");

            handle_focus_loss_and_flush(
                &mut tracker,
                bridge.session,
                bridge.engine,
                false,
                300,
            );

            let view = bridge.engine.store().view_for_session("en", sid);
            assert!(
                view.is_pair_blocked("teh", "the"),
                "undone pair must be session-blocked after focus loss"
            );
            assert!(
                state_path.exists(),
                "deferred learner_state.json must flush to disk on focus loss"
            );
        }

        assert!(engine.as_ref().unwrap().store().active_session_slot_count() > 0);
        deactivate_and_release_session(&mut tracker, &mut session, &mut engine);
        assert!(session.is_none());
        assert!(engine.is_none());

        let mut reloaded_store =
            RuleStore::load_or_init(dir.join("rules.toml"), state_path.clone(), Preset::Balanced)
                .unwrap();
        reloaded_store.set_flush_policy(FlushPolicy::Deferred);
        let mut eng2 = Some(SmartKeyEngine::new_auto(reloaded_store));
        let mut sess2 = Some(SmartKeySession::new());
        {
            let sess = sess2.as_mut().unwrap();
            let eng = eng2.as_mut().unwrap();
            sess.set_lang(LangId::en());
            sess.set_profile(AppProfile::Prose);
            let _ = sess.process_key(eng, KeyInput::Char('t'), 10);
            let _ = sess.process_key(eng, KeyInput::Char('e'), 20);
            let _ = sess.process_key(eng, KeyInput::Char('h'), 30);
            let _ = sess.process_key(eng, KeyInput::Char(' '), 40);
            let _ = sess.process_key(eng, KeyInput::BackSpace, 60);
            let _ = sess.process_key(eng, KeyInput::BackSpace, 80);
            let _ = sess.process_key(eng, KeyInput::FocusLost, 100);
        }
        assert_eq!(eng2.as_ref().unwrap().store().active_session_slot_count(), 1);
        let sid2 = sess2.as_ref().unwrap().session_id();
        eng2.as_mut().unwrap().release_session(sid2);
        assert_eq!(eng2.as_ref().unwrap().store().active_session_slot_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
