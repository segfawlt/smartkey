use std::collections::BTreeSet;
use std::io;

use toml_edit::{DocumentMut, Item, Table, Value};

use crate::event_log::EventLogLevel;
use crate::types::{
    Aggressiveness, AppProfile, Dialect, LearningConfig, LearningMode,
    PassiveLearningScope, ScorerConfig, UndoMode,
};

use super::apps::normalize_program_id;
use super::rule_view::CompiledRules;
use super::RuleStore;

/// Built-in onboarding presets (`smartkey init --preset ...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Preset {
    #[default]
    Balanced,
    ChatCasual,
    DeveloperStrict,
}

impl Preset {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "balanced" | "default" => Some(Self::Balanced),
            "chat" | "chat_casual" | "casual" => Some(Self::ChatCasual),
            "dev" | "developer" | "developer_strict" | "strict" => Some(Self::DeveloperStrict),
            _ => None,
        }
    }

    pub fn initial_toml(self) -> String {
        let (aggr, auto_cap_sent, split_spaces, fix_proper) = match self {
            Self::Balanced => ("balanced", false, true, true),
            Self::ChatCasual => ("balanced", false, true, true),
            Self::DeveloperStrict => ("conservative", false, false, false),
        };
        format!(
            r#"# SmartKey Configuration & Personal Rule Brain (v1)
# Editing this file directly edits SmartKey's behavior; comments are preserved automatically.
version = 1

# Vocabulary kept immune from statistical autocorrect (graduated at 2x undo+keep or 3x untouched use).
personal_dict = []

# ASCII tokens kept immune from Vietnamese Telex composition in fcitx5-lotus (Phase 2).
telex_passthrough = []

# Pair-level rejections ({{ typed = "...", rejected = "..." }}).
blocklist = []

[settings]
enabled = true
dialect = "mixed"               # "mixed" | "en_US" | "en_GB"
aggressiveness = "{aggr}"       # "conservative" | "balanced" | "aggressive"
undo_window_ms = 5000
undo_mode = "step"              # "step" | "immediate" | "off"
auto_capitalize_i = true
auto_capitalize_sentence = {auto_cap_sent}
fix_shift_slips = true          # THat's -> That's, situatioN: -> situation:, tHIS -> This
fix_proper_nouns = {fix_proper}         # english -> English, monday -> Monday
enable_contractions = true
enable_missed_space_split = {split_spaces}
expand_shorthand = true         # pls -> please, rn -> right now, ko -> không, dc -> được

# Modular language & input-method bridge plugins (`smartkey plugin list|enable|disable|toggle`).
[plugins]
vi_lotus = true                 # Zero-fork Vietnamese Telex typo rescue & bilingual bridge for fcitx5-lotus

# Durable decision & learning provenance log (`~/.local/state/smartkey/logs/events-YYYY-MM-DD.jsonl`).
[diagnostics]
event_log = true                # Durable decision log on/off
trace_log = false               # Low-overhead keystroke & screen flight recorder (smartkey trace on|off)
log_level = "interesting"       # "interesting" | "all" ("all" = every committed word)
keep_days = 14                  # Prune logs older than N days (0 = keep forever)
near_miss_band = 0.5            # Log declined unknowns scoring >= band * threshold
annotate_rules = true           # Provenance comments on machine-learned rules.toml entries

# Adaptive learning thresholds and passive-word guardrails.
[learning]
mode = "full"                   # "full" | "fixes_only" | "off"
unknown_words_scope = "skip_browsers" # "everywhere" | "skip_browsers" | "prose_only"
fix_threshold = 2               # 1..=5 manual fixes before graduating a rule
unknown_threshold = 3           # 0..=10 untouched uses before saving a personal word (0 = off)
block_threshold = 1             # 1..=5 confirmed undos before permanently blocking a pair
staged_ttl_days = 14            # 0..=365 days before unfinished staged counts expire (0 = never)

# Learned unigram typo repairs (graduated after 2x manual fixes).
[corrections]

# Context-scoped repairs ("prev typed" = "fixed", guarded against valid-word hijacking).
[context_corrections]

# Intentional expansions (1x BackSpace reverts to trigger WITHOUT blocklisting).
[snippets]
"#
        )
    }
}

/// Declarative descriptor for a canonical `rules.toml` setting key and its accepted aliases.
pub struct SettingDescriptor {
    pub canonical: &'static str,
    pub aliases: &'static [&'static str],
}

macro_rules! define_settings_schema {
    (
        $(
            {
                canon: $canon:literal,
                section: $sec:literal,
                key: $key:literal,
                aliases: [ $( $alias:literal ),* $(,)? ],
                get: |$c_get:ident| $get_expr:expr,
                parse: |$raw:ident| $parse_expr:expr,
                extract: |$doc:ident, $out:ident| $extract_expr:expr $(,)?
            }
        ),* $(,)?
    ) => {
        /// Single source of truth for canonical setting keys and aliases across CLI, UI, and core.
        pub const SETTINGS_SCHEMA: &[SettingDescriptor] = &[
            $(
                SettingDescriptor {
                    canonical: $canon,
                    aliases: &[ $( $alias ),* ],
                },
            )*
        ];

        impl RuleStore {
            /// Reads the effective value of `key` as a canonical string.
            pub fn get_setting(&self, key: &str) -> Option<String> {
                let canon = Self::normalize_setting_key(key)?;
                let val = match canon {
                    $(
                        $canon => {
                            let $c_get = &self.compiled;
                            $get_expr
                        }
                    )*
                    _ => return None,
                };
                Some(val)
            }

            fn parse_setting_patch(canon: &'static str, raw_value: &str) -> io::Result<TomlPatch> {
                Ok(match canon {
                    $(
                        $canon => {
                            let $raw = raw_value;
                            $parse_expr
                        }
                    )*
                    _ => unreachable!(),
                })
            }

            pub(super) fn extract_schema_settings(doc: &DocumentMut, out: &mut CompiledRules) {
                $(
                    {
                        let $doc = doc;
                        let $out = &mut *out;
                        $extract_expr
                    }
                )*
            }
        }
    };
}

fn parse_setting_bool(canon: &'static str, raw: &str) -> io::Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" => Ok(false),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid boolean {raw:?} for {canon} (expected true or false)"),
        )),
    }
}

fn parse_setting_int_range(
    raw: &str,
    min: i64,
    max: i64,
    parse_err: &str,
    range_label: &str,
) -> io::Result<i64> {
    let n: i64 = raw
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, parse_err.to_string()))?;
    if !(min..=max).contains(&n) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{range_label} {n} out of range (expected {min}..={max})"),
        ));
    }
    Ok(n)
}

define_settings_schema! {
    {
        canon: "settings.enabled",
        section: "settings",
        key: "enabled",
        aliases: ["enabled"],
        get: |c| c.enabled.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "enabled", parse_setting_bool("settings.enabled", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("enabled")).and_then(Item::as_bool) {
                out.enabled = b;
            }
        },
    },
    {
        canon: "settings.dialect",
        section: "settings",
        key: "dialect",
        aliases: ["dialect"],
        get: |c| match c.scorer_config.dialect {
            Dialect::Mixed => "mixed".to_string(),
            Dialect::EnUs => "en_US".to_string(),
            Dialect::EnGb => "en_GB".to_string(),
        },
        parse: |raw| {
            let s = match raw.trim() {
                "mixed" | "Mixed" | "auto" => "mixed",
                "en_US" | "en_us" | "us" | "US" => "en_US",
                "en_GB" | "en_gb" | "gb" | "GB" | "uk" | "UK" => "en_GB",
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid dialect {raw:?} (expected mixed, en_US, or en_GB)"),
                    ));
                }
            };
            TomlPatch::Str("settings", "dialect", s)
        },
        extract: |doc, out| {
            if let Some(d) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("dialect")).and_then(Item::as_str) {
                out.scorer_config.dialect = match d {
                    "en_US" | "us" | "en_us" => Dialect::EnUs,
                    "en_GB" | "gb" | "uk" | "en_gb" => Dialect::EnGb,
                    _ => Dialect::Mixed,
                };
            }
        },
    },
    {
        canon: "settings.aggressiveness",
        section: "settings",
        key: "aggressiveness",
        aliases: ["aggressiveness"],
        get: |c| match c.scorer_config.aggressiveness {
            Aggressiveness::Conservative => "conservative".to_string(),
            Aggressiveness::Balanced => "balanced".to_string(),
            Aggressiveness::Aggressive => "aggressive".to_string(),
        },
        parse: |raw| {
            let s = match raw.trim().to_ascii_lowercase().as_str() {
                "conservative" => "conservative",
                "balanced" => "balanced",
                "aggressive" => "aggressive",
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "invalid aggressiveness {raw:?} (expected conservative, balanced, or aggressive)"
                        ),
                    ));
                }
            };
            TomlPatch::Str("settings", "aggressiveness", s)
        },
        extract: |doc, out| {
            if let Some(a) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("aggressiveness")).and_then(Item::as_str) {
                out.scorer_config.aggressiveness = match a {
                    "conservative" => Aggressiveness::Conservative,
                    "aggressive" => Aggressiveness::Aggressive,
                    _ => Aggressiveness::Balanced,
                };
            }
        },
    },
    {
        canon: "settings.undo_window_ms",
        section: "settings",
        key: "undo_window_ms",
        aliases: ["undo_window_ms"],
        get: |c| c.undo_window_ms.to_string(),
        parse: |raw| {
            let ms = parse_setting_int_range(
                raw,
                100,
                60_000,
                &format!("invalid undo_window_ms {raw:?} (expected integer 100..=60000)"),
                "undo_window_ms",
            )?;
            TomlPatch::Int("settings", "undo_window_ms", ms)
        },
        extract: |doc, out| {
            if let Some(ms) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("undo_window_ms")).and_then(Item::as_integer) {
                if ms > 0 {
                    out.undo_window_ms = ms as u64;
                }
            }
        },
    },
    {
        canon: "settings.undo_mode",
        section: "settings",
        key: "undo_mode",
        aliases: ["undo_mode"],
        get: |c| match c.undo_mode {
            UndoMode::Step => "step".to_string(),
            UndoMode::Immediate => "immediate".to_string(),
            UndoMode::Off => "off".to_string(),
        },
        parse: |raw| {
            let s = match raw.trim().to_ascii_lowercase().as_str() {
                "step" | "stepwise" => "step",
                "immediate" | "instant" => "immediate",
                "off" | "none" | "disable" | "disabled" | "false" => "off",
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid undo_mode {raw:?} (expected step, immediate, or off)"),
                    ));
                }
            };
            TomlPatch::Str("settings", "undo_mode", s)
        },
        extract: |doc, out| {
            if let Some(settings) = doc.get("settings").and_then(Item::as_table) {
                if let Some(um) = settings.get("undo_mode").and_then(Item::as_str) {
                    out.undo_mode = match um.trim().to_ascii_lowercase().as_str() {
                        "immediate" | "instant" => UndoMode::Immediate,
                        "off" | "none" | "disable" | "disabled" | "false" => UndoMode::Off,
                        _ => UndoMode::Step,
                    };
                } else if let Some(false) = settings.get("undo_mode").and_then(Item::as_bool) {
                    out.undo_mode = UndoMode::Off;
                }
            }
        },
    },
    {
        canon: "settings.auto_capitalize_i",
        section: "settings",
        key: "auto_capitalize_i",
        aliases: ["auto_capitalize_i"],
        get: |c| c.scorer_config.auto_capitalize_i.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "auto_capitalize_i", parse_setting_bool("settings.auto_capitalize_i", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("auto_capitalize_i")).and_then(Item::as_bool) {
                out.scorer_config.auto_capitalize_i = b;
            }
        },
    },
    {
        canon: "settings.auto_capitalize_sentence",
        section: "settings",
        key: "auto_capitalize_sentence",
        aliases: ["auto_capitalize_sentence"],
        get: |c| c.scorer_config.auto_capitalize_sentence.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "auto_capitalize_sentence", parse_setting_bool("settings.auto_capitalize_sentence", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("auto_capitalize_sentence")).and_then(Item::as_bool) {
                out.scorer_config.auto_capitalize_sentence = b;
            }
        },
    },
    {
        canon: "settings.fix_shift_slips",
        section: "settings",
        key: "fix_shift_slips",
        aliases: ["fix_shift_slips", "fix_double_cap", "settings.fix_double_cap"],
        get: |c| c.scorer_config.fix_shift_slips.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "fix_shift_slips", parse_setting_bool("settings.fix_shift_slips", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc
                .get("settings")
                .and_then(Item::as_table)
                .and_then(|t| t.get("fix_shift_slips").or_else(|| t.get("fix_double_cap")))
                .and_then(Item::as_bool)
            {
                out.scorer_config.fix_shift_slips = b;
            }
        },
    },
    {
        canon: "settings.fix_proper_nouns",
        section: "settings",
        key: "fix_proper_nouns",
        aliases: ["fix_proper_nouns"],
        get: |c| c.scorer_config.fix_proper_nouns.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "fix_proper_nouns", parse_setting_bool("settings.fix_proper_nouns", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("fix_proper_nouns")).and_then(Item::as_bool) {
                out.scorer_config.fix_proper_nouns = b;
            }
        },
    },
    {
        canon: "settings.enable_contractions",
        section: "settings",
        key: "enable_contractions",
        aliases: ["enable_contractions"],
        get: |c| c.scorer_config.enable_contractions.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "enable_contractions", parse_setting_bool("settings.enable_contractions", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("enable_contractions")).and_then(Item::as_bool) {
                out.scorer_config.enable_contractions = b;
            }
        },
    },
    {
        canon: "settings.enable_missed_space_split",
        section: "settings",
        key: "enable_missed_space_split",
        aliases: ["enable_missed_space_split"],
        get: |c| c.scorer_config.enable_missed_space_split.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "enable_missed_space_split", parse_setting_bool("settings.enable_missed_space_split", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("enable_missed_space_split")).and_then(Item::as_bool) {
                out.scorer_config.enable_missed_space_split = b;
            }
        },
    },
    {
        canon: "settings.expand_shorthand",
        section: "settings",
        key: "expand_shorthand",
        aliases: ["expand_shorthand"],
        get: |c| c.scorer_config.expand_shorthand.to_string(),
        parse: |raw| TomlPatch::Bool("settings", "expand_shorthand", parse_setting_bool("settings.expand_shorthand", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("settings").and_then(Item::as_table).and_then(|t| t.get("expand_shorthand")).and_then(Item::as_bool) {
                out.scorer_config.expand_shorthand = b;
            }
        },
    },
    {
        canon: "plugins.vi_lotus",
        section: "plugins",
        key: "vi_lotus",
        aliases: ["vi_lotus", "vi-lotus", "plugins.vi-lotus"],
        get: |c| c.vi_lotus_enabled.to_string(),
        parse: |raw| TomlPatch::Bool("plugins", "vi_lotus", parse_setting_bool("plugins.vi_lotus", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc
                .get("plugins")
                .and_then(Item::as_table)
                .and_then(|t| t.get("vi_lotus").or_else(|| t.get("vi-lotus")))
                .and_then(Item::as_bool)
            {
                out.vi_lotus_enabled = b;
            }
        },
    },
    {
        canon: "diagnostics.event_log",
        section: "diagnostics",
        key: "event_log",
        aliases: ["event_log"],
        get: |c| c.diagnostics.event_log.to_string(),
        parse: |raw| TomlPatch::Bool("diagnostics", "event_log", parse_setting_bool("diagnostics.event_log", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("diagnostics").and_then(Item::as_table).and_then(|t| t.get("event_log")).and_then(Item::as_bool) {
                out.diagnostics.event_log = b;
            }
        },
    },
    {
        canon: "diagnostics.trace_log",
        section: "diagnostics",
        key: "trace_log",
        aliases: ["trace_log"],
        get: |c| c.diagnostics.trace_log.to_string(),
        parse: |raw| TomlPatch::Bool("diagnostics", "trace_log", parse_setting_bool("diagnostics.trace_log", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("diagnostics").and_then(Item::as_table).and_then(|t| t.get("trace_log")).and_then(Item::as_bool) {
                out.diagnostics.trace_log = b;
            }
        },
    },
    {
        canon: "diagnostics.log_level",
        section: "diagnostics",
        key: "log_level",
        aliases: ["log_level"],
        get: |c| match c.diagnostics.log_level {
            EventLogLevel::Interesting => "interesting".to_string(),
            EventLogLevel::All => "all".to_string(),
        },
        parse: |raw| {
            let s = match raw.trim().to_ascii_lowercase().as_str() {
                "interesting" => "interesting",
                "all" | "verbose" | "debug" => "all",
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid diagnostics.log_level {raw:?} (expected interesting or all)"),
                    ));
                }
            };
            TomlPatch::Str("diagnostics", "log_level", s)
        },
        extract: |doc, out| {
            if let Some(lvl) = doc.get("diagnostics").and_then(Item::as_table).and_then(|t| t.get("log_level")).and_then(Item::as_str) {
                out.diagnostics.log_level = EventLogLevel::parse(lvl);
            }
        },
    },
    {
        canon: "diagnostics.keep_days",
        section: "diagnostics",
        key: "keep_days",
        aliases: ["keep_days"],
        get: |c| c.diagnostics.keep_days.to_string(),
        parse: |raw| {
            let days = parse_setting_int_range(
                raw,
                0,
                3650,
                &format!("invalid diagnostics.keep_days {raw:?} (expected integer >= 0)"),
                "diagnostics.keep_days",
            )?;
            TomlPatch::Int("diagnostics", "keep_days", days)
        },
        extract: |doc, out| {
            if let Some(days) = doc.get("diagnostics").and_then(Item::as_table).and_then(|t| t.get("keep_days")).and_then(Item::as_integer) {
                if days >= 0 {
                    out.diagnostics.keep_days = days as u32;
                }
            }
        },
    },
    {
        canon: "diagnostics.near_miss_band",
        section: "diagnostics",
        key: "near_miss_band",
        aliases: ["near_miss_band"],
        get: |c| format!("{:.2}", c.diagnostics.near_miss_band),
        parse: |raw| {
            let band: f64 = raw.trim().parse().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "invalid diagnostics.near_miss_band {raw:?} (expected float 0.0..=1.0)"
                    ),
                )
            })?;
            if !(0.0..=1.0).contains(&band) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("diagnostics.near_miss_band {band} out of range (expected 0.0..=1.0)"),
                ));
            }
            TomlPatch::Float("diagnostics", "near_miss_band", band)
        },
        extract: |doc, out| {
            if let Some(band) = doc
                .get("diagnostics")
                .and_then(Item::as_table)
                .and_then(|t| t.get("near_miss_band"))
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            {
                out.diagnostics.near_miss_band = (band as f32).clamp(0.0, 1.0);
            }
        },
    },
    {
        canon: "diagnostics.annotate_rules",
        section: "diagnostics",
        key: "annotate_rules",
        aliases: ["annotate_rules"],
        get: |c| c.diagnostics.annotate_rules.to_string(),
        parse: |raw| TomlPatch::Bool("diagnostics", "annotate_rules", parse_setting_bool("diagnostics.annotate_rules", raw)?),
        extract: |doc, out| {
            if let Some(b) = doc.get("diagnostics").and_then(Item::as_table).and_then(|t| t.get("annotate_rules")).and_then(Item::as_bool) {
                out.diagnostics.annotate_rules = b;
            }
        },
    },
    {
        canon: "app_profiles.unknown_app_policy",
        section: "app_profiles",
        key: "unknown_app_policy",
        aliases: ["unknown_app_policy"],
        get: |c| match c.app_profiles.unknown_app_policy {
            None => "default".to_string(),
            Some(AppProfile::Bypass) => "bypass".to_string(),
            Some(AppProfile::Browser) => "browser".to_string(),
            Some(AppProfile::Chat) => "chat".to_string(),
            Some(AppProfile::Prose) => "prose".to_string(),
        },
        parse: |raw| match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "none" | "prose_default" => TomlPatch::RemoveKey("app_profiles", "unknown_app_policy"),
            "bypass" | "off" | "disable" => TomlPatch::Str("app_profiles", "unknown_app_policy", "bypass"),
            "browser" => TomlPatch::Str("app_profiles", "unknown_app_policy", "browser"),
            "chat" => TomlPatch::Str("app_profiles", "unknown_app_policy", "chat"),
            "prose" => TomlPatch::Str("app_profiles", "unknown_app_policy", "prose"),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "invalid unknown_app_policy {raw:?} (expected default, bypass, browser, chat, or prose)"
                    ),
                ));
            }
        },
        extract: |doc, out| {
            if let Some(pol) = doc.get("app_profiles").and_then(Item::as_table).and_then(|t| t.get("unknown_app_policy")).and_then(Item::as_str) {
                out.app_profiles.unknown_app_policy = match pol.trim().to_ascii_lowercase().as_str() {
                    "bypass" | "off" | "disable" => Some(AppProfile::Bypass),
                    "browser" => Some(AppProfile::Browser),
                    "chat" => Some(AppProfile::Chat),
                    "prose" => Some(AppProfile::Prose),
                    "default" | "none" | "prose_default" => None,
                    _ => None,
                };
            }
        },
    },
    {
        canon: "learning.mode",
        section: "learning",
        key: "mode",
        aliases: ["learning_mode"],
        get: |c| match c.learning.mode {
            LearningMode::Full => "full".to_string(),
            LearningMode::FixesOnly => "fixes_only".to_string(),
            LearningMode::Off => "off".to_string(),
        },
        parse: |raw| {
            let s = match raw.trim().to_ascii_lowercase().as_str() {
                "full" => "full",
                "fixes_only" | "fixes-only" | "fixesonly" => "fixes_only",
                "off" | "none" | "disable" | "disabled" | "false" => "off",
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid learning.mode {raw:?} (expected full, fixes_only, or off)"),
                    ));
                }
            };
            TomlPatch::Str("learning", "mode", s)
        },
        extract: |doc, out| {
            if let Some(m) = doc.get("learning").and_then(Item::as_table).and_then(|t| t.get("mode")).and_then(Item::as_str) {
                out.learning.mode = match m.trim().to_ascii_lowercase().as_str() {
                    "fixes_only" | "fixes-only" | "fixesonly" => LearningMode::FixesOnly,
                    "off" | "none" | "disable" | "disabled" | "false" => LearningMode::Off,
                    _ => LearningMode::Full,
                };
            }
        },
    },
    {
        canon: "learning.unknown_words_scope",
        section: "learning",
        key: "unknown_words_scope",
        aliases: ["unknown_words_scope"],
        get: |c| match c.learning.unknown_words_scope {
            PassiveLearningScope::Everywhere => "everywhere".to_string(),
            PassiveLearningScope::SkipBrowsers => "skip_browsers".to_string(),
            PassiveLearningScope::ProseOnly => "prose_only".to_string(),
        },
        parse: |raw| {
            let s = match raw.trim().to_ascii_lowercase().as_str() {
                "everywhere" | "all" => "everywhere",
                "skip_browsers" | "skip-browsers" => "skip_browsers",
                "prose_only" | "prose-only" | "prose" => "prose_only",
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "invalid learning.unknown_words_scope {raw:?} (expected everywhere, skip_browsers, or prose_only)"
                        ),
                    ));
                }
            };
            TomlPatch::Str("learning", "unknown_words_scope", s)
        },
        extract: |doc, out| {
            if let Some(s) = doc.get("learning").and_then(Item::as_table).and_then(|t| t.get("unknown_words_scope")).and_then(Item::as_str) {
                out.learning.unknown_words_scope = match s.trim().to_ascii_lowercase().as_str() {
                    "everywhere" | "all" => PassiveLearningScope::Everywhere,
                    "prose_only" | "prose-only" | "prose" => PassiveLearningScope::ProseOnly,
                    _ => PassiveLearningScope::SkipBrowsers,
                };
            }
        },
    },
    {
        canon: "learning.fix_threshold",
        section: "learning",
        key: "fix_threshold",
        aliases: ["fix_threshold"],
        get: |c| c.learning.fix_threshold.to_string(),
        parse: |raw| {
            let n = parse_setting_int_range(
                raw,
                1,
                5,
                &format!("invalid learning.fix_threshold {raw:?} (expected 1..=5)"),
                "learning.fix_threshold",
            )?;
            TomlPatch::Int("learning", "fix_threshold", n)
        },
        extract: |doc, out| {
            if let Some(n) = doc.get("learning").and_then(Item::as_table).and_then(|t| t.get("fix_threshold")).and_then(Item::as_integer) {
                out.learning.fix_threshold = n.clamp(1, 5) as u32;
            }
        },
    },
    {
        canon: "learning.unknown_threshold",
        section: "learning",
        key: "unknown_threshold",
        aliases: ["unknown_threshold"],
        get: |c| c.learning.unknown_threshold.to_string(),
        parse: |raw| {
            let n = parse_setting_int_range(
                raw,
                0,
                10,
                &format!("invalid learning.unknown_threshold {raw:?} (expected 0..=10)"),
                "learning.unknown_threshold",
            )?;
            TomlPatch::Int("learning", "unknown_threshold", n)
        },
        extract: |doc, out| {
            if let Some(n) = doc.get("learning").and_then(Item::as_table).and_then(|t| t.get("unknown_threshold")).and_then(Item::as_integer) {
                out.learning.unknown_threshold = n.clamp(0, 10) as u32;
            }
        },
    },
    {
        canon: "learning.block_threshold",
        section: "learning",
        key: "block_threshold",
        aliases: ["block_threshold"],
        get: |c| c.learning.block_threshold.to_string(),
        parse: |raw| {
            let n = parse_setting_int_range(
                raw,
                1,
                5,
                &format!("invalid learning.block_threshold {raw:?} (expected 1..=5)"),
                "learning.block_threshold",
            )?;
            TomlPatch::Int("learning", "block_threshold", n)
        },
        extract: |doc, out| {
            if let Some(n) = doc.get("learning").and_then(Item::as_table).and_then(|t| t.get("block_threshold")).and_then(Item::as_integer) {
                out.learning.block_threshold = n.clamp(1, 5) as u32;
            }
        },
    },
    {
        canon: "learning.staged_ttl_days",
        section: "learning",
        key: "staged_ttl_days",
        aliases: ["staged_ttl_days"],
        get: |c| c.learning.staged_ttl_days.to_string(),
        parse: |raw| {
            let n = parse_setting_int_range(
                raw,
                0,
                365,
                &format!("invalid learning.staged_ttl_days {raw:?} (expected 0..=365)"),
                "learning.staged_ttl_days",
            )?;
            TomlPatch::Int("learning", "staged_ttl_days", n)
        },
        extract: |doc, out| {
            if let Some(n) = doc.get("learning").and_then(Item::as_table).and_then(|t| t.get("staged_ttl_days")).and_then(Item::as_integer) {
                out.learning.staged_ttl_days = n.clamp(0, 365) as u32;
            }
        },
    },
}

enum TomlPatch {
    Bool(&'static str, &'static str, bool),
    Int(&'static str, &'static str, i64),
    Float(&'static str, &'static str, f64),
    Str(&'static str, &'static str, &'static str),
    RemoveKey(&'static str, &'static str),
}


impl RuleStore {
    /// Normalizes a short or section-prefixed setting key to its canonical dotted name.
    pub fn normalize_setting_key(key: &str) -> Option<&'static str> {
        let lower = key.trim().to_ascii_lowercase();
        for desc in SETTINGS_SCHEMA {
            if desc.canonical == lower || desc.aliases.iter().any(|&a| a == lower) {
                return Some(desc.canonical);
            }
        }
        None
    }

    /// Returns all canonical setting keys and their current effective string representations.
    pub fn list_settings(&self) -> Vec<(&'static str, String)> {
        SETTINGS_SCHEMA
            .iter()
            .filter_map(|desc| self.get_setting(desc.canonical).map(|v| (desc.canonical, v)))
            .collect()
    }

    /// Updates `key` in `rules.toml` (preserving comments), recompiles settings, and returns `(canonical_key, canonical_value)`.
    pub fn set_setting(
        &mut self,
        key: &str,
        raw_value: &str,
    ) -> io::Result<(&'static str, String)> {
        let Some(canon) = Self::normalize_setting_key(key) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown config key {key:?}"),
            ));
        };
        let patch = Self::parse_setting_patch(canon, raw_value)?;

        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }

            Self::apply_toml_patch(&mut this.doc, patch)?;

            this.compiled = Self::extract_compiled(&this.doc);
            this.flush_rules()?;
            let effective = this.get_setting(canon).unwrap_or_default();
            Ok((canon, effective))
        })
    }

    /// Atomically updates multiple canonical settings in `rules.toml` (preserving comments),
    /// recompiling and flushing once after validating every `(key, value)` pair up front.
    pub fn set_settings_batch(&mut self, updates: &[(&str, &str)]) -> io::Result<()> {
        if updates.is_empty() {
            return Ok(());
        }

        let mut patches = Vec::with_capacity(updates.len());
        for &(key, raw_value) in updates {
            let Some(canon) = Self::normalize_setting_key(key) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown config key {key:?}"),
                ));
            };
            patches.push(Self::parse_setting_patch(canon, raw_value)?);
        }

        self.with_file_lock(|this| {
            this.sync_external_edits_before_write();
            if this.parse_locked {
                this.flush_rules()?;
            }

            for patch in &patches {
                let sec = match patch {
                    TomlPatch::Bool(sec, ..)
                    | TomlPatch::Int(sec, ..)
                    | TomlPatch::Float(sec, ..)
                    | TomlPatch::Str(sec, ..) => Some(*sec),
                    TomlPatch::RemoveKey(..) => None,
                };
                if let Some(sec) = sec {
                    Self::validate_table_path(&this.doc, &[sec])?;
                }
            }

            for patch in patches {
                Self::apply_toml_patch(&mut this.doc, patch)?;
            }

            this.compiled = Self::extract_compiled(&this.doc);
            this.flush_rules()
        })
    }

    fn set_table_scalar(tbl: &mut Table, key: &str, mut next_val: toml_edit::Value) {
        if let Some(existing) = tbl.get_mut(key).and_then(Item::as_value_mut) {
            *next_val.decor_mut() = existing.decor().clone();
            *existing = next_val;
        } else {
            tbl[key] = Item::Value(next_val);
        }
    }

    fn apply_toml_patch(doc: &mut DocumentMut, patch: TomlPatch) -> io::Result<()> {
        match patch {
            TomlPatch::Bool(sec, k, b) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                if sec == "settings" && k == "fix_shift_slips" {
                    tbl.remove("fix_double_cap");
                }
                if sec == "plugins" && k == "vi_lotus" {
                    tbl.remove("vi-lotus");
                }
                Self::set_table_scalar(tbl, k, toml_edit::Value::from(b));
            }
            TomlPatch::Int(sec, k, n) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                Self::set_table_scalar(tbl, k, toml_edit::Value::from(n));
            }
            TomlPatch::Float(sec, k, f) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                Self::set_table_scalar(tbl, k, toml_edit::Value::from(f));
            }
            TomlPatch::Str(sec, k, s) => {
                let tbl = Self::ensure_table_mut(
                    doc.entry(sec).or_insert(Item::Table(Table::new())),
                    sec,
                )?;
                Self::set_table_scalar(tbl, k, toml_edit::Value::from(s));
            }
            TomlPatch::RemoveKey(sec, k) => {
                if let Some(tbl) = doc.get_mut(sec).and_then(Item::as_table_mut) {
                    tbl.remove(k);
                }
            }
        }
        Ok(())
    }

    pub(super) fn extract_compiled(doc: &DocumentMut) -> CompiledRules {
        let mut out = CompiledRules {
            enabled: true,
            vi_lotus_enabled: true,
            undo_window_ms: 5000,
            undo_mode: UndoMode::Step,
            scorer_config: ScorerConfig::default(),
            learning: LearningConfig::default(),
            ..CompiledRules::default()
        };

        Self::extract_schema_settings(doc, &mut out);

        if let Some(apps) = doc.get("app_profiles").and_then(Item::as_table) {
            let load_set = |key: &str, dst: &mut BTreeSet<String>| {
                if let Some(arr) = apps.get(key).and_then(Item::as_array) {
                    for v in arr {
                        if let Some(s) = v.as_str() {
                            let norm = normalize_program_id(s);
                            if !norm.is_empty() {
                                dst.insert(norm);
                            }
                        }
                    }
                }
            };
            load_set("bypass", &mut out.app_profiles.bypass);
            load_set("browser", &mut out.app_profiles.browser);
            load_set("chat", &mut out.app_profiles.chat);
            load_set("prose", &mut out.app_profiles.prose);
        }

        if let Some(arr) = doc.get("personal_dict").and_then(Item::as_array) {
            for val in arr {
                if let Some(s) = val.as_str() {
                    let trimmed = s.trim();
                    let lower = trimmed.to_lowercase();
                    if !lower.is_empty() {
                        out.personal_dict.insert(lower.clone());
                        out.personal_dict_canonical
                            .insert(lower, trimmed.to_string());
                    }
                }
            }
        }

        if let Some(arr) = doc.get("telex_passthrough").and_then(Item::as_array) {
            for val in arr {
                if let Some(s) = val.as_str() {
                    out.telex_passthrough.insert(s.to_lowercase());
                }
            }
        }

        if let Some(arr) = doc.get("pinned").and_then(Item::as_array) {
            for val in arr {
                if let Some(s) = val.as_str() {
                    let lower = s.trim().to_lowercase();
                    if !lower.is_empty() {
                        out.pinned.insert(lower);
                    }
                }
            }
        }

        if let Some(arr) = doc.get("blocklist").and_then(Item::as_array) {
            for val in arr {
                if let Some(tbl) = val.as_inline_table() {
                    if let (Some(t), Some(r)) = (
                        tbl.get("typed").and_then(Value::as_str),
                        tbl.get("rejected").and_then(Value::as_str),
                    ) {
                        let tl = t.to_lowercase();
                        let rl = r.to_lowercase();
                        let lang = tbl
                            .get("lang")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty());
                        out.blocklist.insert((tl.clone(), rl.clone()));
                        out.scoped_blocklist.insert((lang, tl, rl));
                    }
                }
            }
        } else if let Some(arr) = doc.get("blocklist").and_then(Item::as_array_of_tables) {
            for tbl in arr {
                if let (Some(t), Some(r)) = (
                    tbl.get("typed").and_then(Item::as_str),
                    tbl.get("rejected").and_then(Item::as_str),
                ) {
                    let tl = t.to_lowercase();
                    let rl = r.to_lowercase();
                    let lang = tbl
                        .get("lang")
                        .and_then(Item::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    out.blocklist.insert((tl.clone(), rl.clone()));
                    out.scoped_blocklist.insert((lang, tl, rl));
                }
            }
        }

        if let Some(tbl) = doc.get("corrections").and_then(Item::as_table) {
            for (k, v) in tbl {
                if let Some(target) = v.as_str() {
                    out.corrections.insert(k.to_lowercase(), target.to_string());
                }
            }
        }

        if let Some(tbl) = doc.get("context_corrections").and_then(Item::as_table) {
            for (k, v) in tbl {
                if let (Some((prev, typed)), Some(target)) = (k.split_once(' '), v.as_str()) {
                    out.context_corrections.insert(
                        (prev.trim().to_lowercase(), typed.trim().to_lowercase()),
                        target.to_string(),
                    );
                }
            }
        }

        if let Some(tbl) = doc.get("snippets").and_then(Item::as_table) {
            for (k, v) in tbl {
                if let Some(exp) = v.as_str() {
                    out.snippets.insert(k.to_string(), exp.to_string());
                }
            }
        }

        if let Some(lang_tbl) = doc.get("lang").and_then(Item::as_table) {
            for (lang_key, sub_item) in lang_tbl {
                if let Some(sub) = sub_item.as_table() {
                    if let Some(arr) = sub.get("personal_dict").and_then(Item::as_array) {
                        let set = out
                            .lang_personal_dict
                            .entry(lang_key.to_string())
                            .or_default();
                        let canon_map = out
                            .lang_personal_dict_canonical
                            .entry(lang_key.to_string())
                            .or_default();
                        for val in arr {
                            if let Some(s) = val.as_str() {
                                let trimmed = s.trim();
                                let lower = trimmed.to_lowercase();
                                if !lower.is_empty() {
                                    set.insert(lower.clone());
                                    canon_map.insert(lower, trimmed.to_string());
                                }
                            }
                        }
                    }
                    if let Some(corr) = sub.get("corrections").and_then(Item::as_table) {
                        let map = out
                            .lang_corrections
                            .entry(lang_key.to_string())
                            .or_default();
                        for (k, v) in corr {
                            if let Some(t) = v.as_str() {
                                map.insert(k.to_lowercase(), t.to_string());
                            }
                        }
                    }
                }
            }
        }

        out
    }
}
