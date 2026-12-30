use std::collections::BTreeMap;

use smartkey_core::{AppProfile, LangId, MatchKind};

use super::types::{Control, SettingSpec};

pub fn truncate(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    }
}

pub fn split_lang_prefix(input: &str) -> (LangId, &str) {
    if let Some((prefix, rest)) = input.split_once(':') {
        let p = prefix.trim();
        if (2..=3).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphabetic()) {
            return (LangId(p.to_ascii_lowercase()), rest);
        }
    }
    (LangId::en(), input)
}

pub fn format_number(v: f64, decimals: usize) -> String {
    if decimals == 0 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.decimals$}")
    }
}

pub fn unit_hint(spec: &SettingSpec) -> &'static str {
    match spec.control {
        Control::Number { unit: "ms", .. } => " in milliseconds",
        Control::Number { unit: "days", .. } => " in days",
        _ => "",
    }
}

pub fn display_setting(spec: &SettingSpec, value: &str) -> String {
    match spec.control {
        Control::Toggle => if value == "true" { "on" } else { "off" }.to_string(),
        Control::Choice(opts) => opts
            .iter()
            .find(|(v, _)| *v == value)
            .map(|(_, l)| l.to_string())
            .unwrap_or_else(|| value.to_string()),
        Control::Number { unit, .. } => match unit {
            "ms" => value
                .parse::<f64>()
                .map(|ms| format!("{:.1} s", ms / 1000.0))
                .unwrap_or_else(|_| value.to_string()),
            "days" => {
                if value.trim() == "1" {
                    "1 day".to_string()
                } else {
                    format!("{value} days")
                }
            }
            _ => value.to_string(),
        },
    }
}

pub fn profile_label(p: AppProfile) -> &'static str {
    match p {
        AppProfile::Bypass => "off",
        AppProfile::Browser => "browser",
        AppProfile::Chat => "chat",
        AppProfile::Prose => "prose",
    }
}

pub fn language_name(code: &str) -> String {
    match code {
        "en" => "English (en)".to_string(),
        "vi" => "Vietnamese (vi)".to_string(),
        "es" => "Spanish (es)".to_string(),
        "fr" => "French (fr)".to_string(),
        other => other.to_string(),
    }
}

pub fn reason_label(reason: &str) -> &'static str {
    match reason {
        "program-list" => "built-in (terminal/editor)",
        "browser" | "chat" => "built-in",
        "prose" => "default",
        "user-app-override" => "your choice",
        "unknown-app-policy" => "unlisted-app rule",
        _ => "built-in",
    }
}

pub fn kind_label(kind: MatchKind) -> &'static str {
    match kind {
        MatchKind::Bypass => "skipped",
        MatchKind::ValidWord => "real word",
        MatchKind::StretchedWord => "stretched word",
        MatchKind::UserSnippet => "your snippet",
        MatchKind::ShorthandExpansion => "shorthand",
        MatchKind::UserContextRule => "your fix (after a word)",
        MatchKind::UserCorrectionRule => "your fix",
        MatchKind::ShiftSlip => "Shift slip",
        MatchKind::ProperNoun => "name capitalised",
        MatchKind::DialectNormalization => "US/UK spelling",
        MatchKind::Contraction => "apostrophe",
        MatchKind::UnmergedCompound => "joined word",
        MatchKind::SemicolonContraction => "; typed for '",
        MatchKind::TransposedApostrophe => "apostrophe moved",
        MatchKind::KnownTypoDict => "common typo",
        MatchKind::SwitchChatter => "double key press",
        MatchKind::MissedSpaceSplit => "missed space",
        MatchKind::SpaceShift => "space in wrong place",
        MatchKind::FuzzyLexicon => "spelling",
        MatchKind::SmashRescue => "scrambled letters",
        MatchKind::PersonalDict => "your word",
        MatchKind::VietnameseTelexRescue => "Telex fix",
    }
}

pub fn manual_outcome_label(outcome: &str) -> String {
    if outcome.starts_with("skipped") {
        "not learned".to_string()
    } else if outcome.starts_with("staged") {
        "learning".to_string()
    } else if outcome.contains("graduat") || outcome.contains("learn") || outcome.contains("promot")
    {
        "learned".to_string()
    } else {
        outcome.replace('_', " ")
    }
}

pub fn build_mode_summary(values: &BTreeMap<String, String>) -> String {
    let aggr = match values.get("settings.aggressiveness").map(String::as_str) {
        Some("conservative") => "careful",
        Some("aggressive") => "eager",
        _ => "balanced",
    };
    let dialect = match values.get("settings.dialect").map(String::as_str) {
        Some("en_US") => "US",
        Some("en_GB") => "UK",
        _ => "US+UK",
    };
    format!("{aggr} {dialect}")
}

pub fn build_undo_summary(values: &BTreeMap<String, String>) -> String {
    let mode = match values.get("settings.undo_mode").map(String::as_str) {
        Some("immediate") => "instant",
        Some("off") => "off",
        _ => "step",
    };
    if mode == "off" {
        return "off".to_string();
    }
    let ms = values
        .get("settings.undo_window_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(5000);
    if ms.is_multiple_of(1000) {
        format!("{mode} · {}s", ms / 1000)
    } else {
        format!("{mode} · {:.1}s", (ms as f64) / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_handles_zero_one_and_multibyte_widths() {
        assert_eq!(truncate("hello", 0), "");
        assert_eq!(truncate("hello", 1), "…");
        assert_eq!(truncate("héllo", 3), "hé…");
        assert_eq!(truncate("hi", 5), "hi");
    }

    #[test]
    fn display_setting_singularizes_one_day() {
        let spec = SettingSpec {
            key: "diagnostics.keep_days",
            label: "Keep logs",
            help: "",
            control: Control::Number {
                min: 0.0,
                max: 365.0,
                step: 1.0,
                decimals: 0,
                unit: "days",
            },
        };
        assert_eq!(display_setting(&spec, "1"), "1 day");
        assert_eq!(display_setting(&spec, "14"), "14 days");
    }
}
