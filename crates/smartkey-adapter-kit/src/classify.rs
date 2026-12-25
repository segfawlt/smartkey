use smartkey_core::{AppProfile, RuleStore};

/// Bitmask of host-reported text-field hints (fail-closed on sensitive or unknown bits).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct FieldHintFlags(pub u32);

impl FieldHintFlags {
    pub const NONE: Self = Self(0);
    pub const PASSWORD: Self = Self(1 << 0);
    pub const PIN: Self = Self(1 << 1);
    pub const OTP: Self = Self(1 << 2);
    pub const CREDIT_CARD: Self = Self(1 << 3);
    pub const EMAIL: Self = Self(1 << 4);
    pub const URL: Self = Self(1 << 5);
    pub const SEARCH: Self = Self(1 << 6);
    pub const TERMINAL: Self = Self(1 << 7);
    pub const CODE: Self = Self(1 << 8);
    pub const NO_SPELLCHECK: Self = Self(1 << 9);
    pub const NO_AUTOCORRECT: Self = Self(1 << 10);
    pub const CHAT: Self = Self(1 << 11);
    pub const PROSE: Self = Self(1 << 12);
    pub const PERSONAL_NAME: Self = Self(1 << 13);
    pub const DATE_OR_TIME: Self = Self(1 << 14);
    pub const NUMBER: Self = Self(1 << 15);

    pub const KNOWN_MASK: u32 = Self::PASSWORD.0
        | Self::PIN.0
        | Self::OTP.0
        | Self::CREDIT_CARD.0
        | Self::EMAIL.0
        | Self::URL.0
        | Self::SEARCH.0
        | Self::TERMINAL.0
        | Self::CODE.0
        | Self::NO_SPELLCHECK.0
        | Self::NO_AUTOCORRECT.0
        | Self::CHAT.0
        | Self::PROSE.0
        | Self::PERSONAL_NAME.0
        | Self::DATE_OR_TIME.0
        | Self::NUMBER.0;

    pub const SENSITIVE_BYPASS_MASK: u32 = Self::PASSWORD.0
        | Self::PIN.0
        | Self::OTP.0
        | Self::CREDIT_CARD.0
        | Self::EMAIL.0
        | Self::URL.0
        | Self::TERMINAL.0
        | Self::NO_SPELLCHECK.0
        | Self::NO_AUTOCORRECT.0
        | Self::PERSONAL_NAME.0
        | Self::DATE_OR_TIME.0
        | Self::NUMBER.0;

    #[inline]
    pub const fn from_bits_preserve(bits: u32) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn has_unknown_bits(self) -> bool {
        (self.0 & !Self::KNOWN_MASK) != 0
    }

    /// Returns `true` for any sensitive field hint or unknown future bit (fail-closed).
    #[inline]
    pub const fn forces_bypass(self) -> bool {
        (self.0 & Self::SENSITIVE_BYPASS_MASK) != 0 || self.has_unknown_bits()
    }
}

/// Resolves the effective `AppProfile` from field hints, app ID, and optional `RuleStore`.
///
/// Fails closed to `AppProfile::Bypass` when `hints.forces_bypass()` is true or `store` is `None`.
/// Explicit `AppProfile::Bypass` rules from `store` always take precedence over `CHAT`/`PROSE` hints.
pub fn classify_field_and_app(
    hints: FieldHintFlags,
    app_id: Option<&str>,
    window_title: Option<&str>,
    store: Option<&RuleStore>,
) -> AppProfile {
    classify_field_and_app_with_reason(hints, app_id, window_title, store).0
}

/// Resolves the effective `AppProfile` and a stable classification reason string.
///
/// Fails closed to `(AppProfile::Bypass, "field_hint_bypass")` for sensitive/unknown hints or
/// `(AppProfile::Bypass, "invalid_engine")` when `store` is `None`. Explicit store `Bypass`
/// rules always take precedence over `CODE`/`CHAT`/`PROSE` hints.
pub fn classify_field_and_app_with_reason(
    hints: FieldHintFlags,
    app_id: Option<&str>,
    window_title: Option<&str>,
    store: Option<&RuleStore>,
) -> (AppProfile, &'static str) {
    if hints.forces_bypass() {
        return (AppProfile::Bypass, "field_hint_bypass");
    }
    let Some(store) = store else {
        return (AppProfile::Bypass, "invalid_engine");
    };

    let raw_app = app_id.filter(|s| !s.trim().is_empty()).or(window_title);
    let (store_profile, store_reason) = raw_app
        .map(|name| store.compiled().app_profiles.classify_app(name))
        .unwrap_or((AppProfile::Prose, "prose"));

    if store_profile == AppProfile::Bypass {
        return (AppProfile::Bypass, store_reason);
    }
    if hints.contains(FieldHintFlags::CODE) {
        return (AppProfile::Bypass, "field_hint_bypass");
    }
    if hints.contains(FieldHintFlags::CHAT) {
        return (
            AppProfile::Chat,
            if store_profile == AppProfile::Chat {
                store_reason
            } else {
                "field_hint_chat"
            },
        );
    }
    if hints.contains(FieldHintFlags::PROSE) {
        return (
            AppProfile::Prose,
            if store_profile == AppProfile::Prose {
                store_reason
            } else {
                "field_hint_prose"
            },
        );
    }
    (store_profile, store_reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartkey_core::Preset;

    #[test]
    fn rf5_unknown_bits_and_sensitive_hints_force_bypass() {
        let unknown = FieldHintFlags::from_bits_preserve(1 << 31);
        assert!(unknown.has_unknown_bits());
        assert!(unknown.forces_bypass());

        let store = RuleStore::in_memory(Preset::Balanced);
        assert_eq!(
            classify_field_and_app(unknown, Some("notes"), None, Some(&store)),
            AppProfile::Bypass
        );
        assert_eq!(
            classify_field_and_app(FieldHintFlags::NONE, Some("notes"), None, None),
            AppProfile::Bypass
        );

        for flag in [
            FieldHintFlags::PASSWORD,
            FieldHintFlags::PIN,
            FieldHintFlags::OTP,
            FieldHintFlags::CREDIT_CARD,
            FieldHintFlags::EMAIL,
            FieldHintFlags::URL,
            FieldHintFlags::TERMINAL,
            FieldHintFlags::NO_SPELLCHECK,
            FieldHintFlags::NO_AUTOCORRECT,
            FieldHintFlags::PERSONAL_NAME,
            FieldHintFlags::DATE_OR_TIME,
            FieldHintFlags::NUMBER,
        ] {
            assert!(flag.forces_bypass(), "expected {flag:?} to force bypass");
            assert_eq!(
                classify_field_and_app(flag, Some("libreoffice"), None, Some(&store)),
                AppProfile::Bypass
            );
        }
    }

    #[test]
    fn store_bypass_wins_and_non_sensitive_hints_map_cleanly() {
        let store = RuleStore::in_memory(Preset::Balanced);
        assert_eq!(
            classify_field_and_app(FieldHintFlags::CHAT, Some("kitty"), None, Some(&store)),
            AppProfile::Bypass
        );
        assert_eq!(
            classify_field_and_app(FieldHintFlags::CODE, Some("libreoffice"), None, Some(&store)),
            AppProfile::Bypass
        );
        assert_eq!(
            classify_field_and_app(FieldHintFlags::CHAT, Some("notes"), None, Some(&store)),
            AppProfile::Chat
        );
        assert_eq!(
            classify_field_and_app(FieldHintFlags::PROSE, Some("discord"), None, Some(&store)),
            AppProfile::Prose
        );
        assert_eq!(
            classify_field_and_app(FieldHintFlags::NONE, Some("firefox"), None, Some(&store)),
            AppProfile::Browser
        );
    }

    #[test]
    fn classify_with_reason_preserves_precedence_and_whitespace_fallback() {
        let store = RuleStore::in_memory(Preset::Balanced);
        assert_eq!(
            classify_field_and_app_with_reason(
                FieldHintFlags::PASSWORD,
                Some("libreoffice"),
                None,
                Some(&store)
            ),
            (AppProfile::Bypass, "field_hint_bypass")
        );
        assert_eq!(
            classify_field_and_app_with_reason(FieldHintFlags::PROSE, Some("notes"), None, None),
            (AppProfile::Bypass, "invalid_engine")
        );
        let kitty_reason = store.compiled().app_profiles.classify_app("kitty").1;
        assert_eq!(
            classify_field_and_app_with_reason(
                FieldHintFlags::CHAT,
                Some("kitty"),
                None,
                Some(&store)
            ),
            (AppProfile::Bypass, kitty_reason)
        );
        assert_eq!(
            classify_field_and_app_with_reason(
                FieldHintFlags::CODE,
                Some("libreoffice"),
                None,
                Some(&store)
            ),
            (AppProfile::Bypass, "field_hint_bypass")
        );
        assert_eq!(
            classify_field_and_app_with_reason(
                FieldHintFlags::CHAT,
                Some("libreoffice"),
                None,
                Some(&store)
            ),
            (AppProfile::Chat, "field_hint_chat")
        );
        assert_eq!(
            classify_field_and_app_with_reason(
                FieldHintFlags::PROSE,
                Some("discord"),
                None,
                Some(&store)
            ),
            (AppProfile::Prose, "field_hint_prose")
        );
        let discord_expected = store.compiled().app_profiles.classify_app("discord");
        for blank in [Some("   "), Some(""), None] {
            assert_eq!(
                classify_field_and_app_with_reason(
                    FieldHintFlags::NONE,
                    blank,
                    Some("discord"),
                    Some(&store)
                ),
                discord_expected
            );
            assert_eq!(
                classify_field_and_app_with_reason(
                    FieldHintFlags::NONE,
                    blank,
                    None,
                    Some(&store)
                ),
                (AppProfile::Prose, "prose")
            );
        }
    }
}
