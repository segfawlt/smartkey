use smartkey_core::{
    AppProfile, ConfidenceTier, DiagnosticEvent, LangId, MatchKind, RuleOrigin, RuleStat,
};

pub const ACTIVITY_WINDOW_MS: u64 = 3 * 86_400_000;
pub const ACTIVITY_MAX_ROWS: usize = 400;
pub const MAX_SEEN_APPS: usize = 15;
pub const MAX_ALMOST: usize = 20;
pub const MAX_HISTORY: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Activity,
    Review,
    Dictionary,
    Settings,
}

impl Screen {
    pub const ALL: [Screen; 4] = [
        Screen::Activity,
        Screen::Review,
        Screen::Dictionary,
        Screen::Settings,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::Activity => 0,
            Self::Review => 1,
            Self::Dictionary => 2,
            Self::Settings => 3,
        }
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL[i % 4]
    }

    pub fn label(self, short: bool) -> &'static str {
        match (self, short) {
            (Self::Activity, false) => "Activity",
            (Self::Review, false) => "Review",
            (Self::Dictionary, false) => "Dictionary",
            (Self::Settings, false) => "Settings",
            (Self::Activity, true) => "Act",
            (Self::Review, true) => "Rev",
            (Self::Dictionary, true) => "Dict",
            (Self::Settings, true) => "Set",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityFilter {
    All,
    Fixes,
    ByHand,
    Missed,
    Apps,
}

impl ActivityFilter {
    pub const ALL: [ActivityFilter; 5] = [
        ActivityFilter::All,
        ActivityFilter::Fixes,
        ActivityFilter::ByHand,
        ActivityFilter::Missed,
        ActivityFilter::Apps,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Fixes,
            Self::Fixes => Self::ByHand,
            Self::ByHand => Self::Missed,
            Self::Missed => Self::Apps,
            Self::Apps => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "everything",
            Self::Fixes => "fixes",
            Self::ByHand => "undos and hand fixes",
            Self::Missed => "missed words",
            Self::Apps => "app focus",
        }
    }

    pub fn matches(self, ev: &DiagnosticEvent) -> bool {
        match self {
            Self::All => !matches!(ev, DiagnosticEvent::AppBypass { .. }),
            Self::Fixes => matches!(ev, DiagnosticEvent::AutocorrectApplied { .. }),
            Self::ByHand => matches!(
                ev,
                DiagnosticEvent::BackspaceUndo { .. } | DiagnosticEvent::ManualBackspaceFix { .. }
            ),
            Self::Missed => matches!(
                ev,
                DiagnosticEvent::UnfixedUnknown { .. } | DiagnosticEvent::RealWordDeclined { .. }
            ),
            Self::Apps => matches!(ev, DiagnosticEvent::AppBypass { .. }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityLayout {
    #[default]
    List,
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityPane {
    #[default]
    AutoFixes = 0,
    Telex = 1,
    ByHand = 2,
    Learning = 3,
}

impl ActivityPane {
    pub const ALL: [ActivityPane; 4] = [
        ActivityPane::AutoFixes,
        ActivityPane::Telex,
        ActivityPane::ByHand,
        ActivityPane::Learning,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL[i % 4]
    }

    pub fn toggle_lr(self) -> Self {
        match self {
            Self::AutoFixes => Self::Telex,
            Self::Telex => Self::AutoFixes,
            Self::ByHand => Self::Learning,
            Self::Learning => Self::ByHand,
        }
    }

    pub fn toggle_ud(self) -> Self {
        match self {
            Self::AutoFixes => Self::ByHand,
            Self::ByHand => Self::AutoFixes,
            Self::Telex => Self::Learning,
            Self::Learning => Self::Telex,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::AutoFixes => "Auto-fixes",
            Self::Telex => "Telex / VI",
            Self::ByHand => "Edits & undos",
            Self::Learning => "Learning & missed",
        }
    }

    pub fn empty_msg(self) -> &'static str {
        match self {
            Self::AutoFixes => "No automatic English fixes yet.",
            Self::Telex => "No Vietnamese or Telex activity yet.",
            Self::ByHand => "No hand edits or undos yet.",
            Self::Learning => "No learning notices or missed words yet.",
        }
    }

    pub fn classify(row: &ActivityRow) -> Option<Self> {
        match &row.event {
            DiagnosticEvent::AppBypass { .. } => None,
            DiagnosticEvent::ManualBackspaceFix { .. } | DiagnosticEvent::BackspaceUndo { .. } => {
                Some(Self::ByHand)
            }
            DiagnosticEvent::AutocorrectApplied { kind, .. } => {
                if row.lang == "vi" || *kind == MatchKind::VietnameseTelexRescue {
                    Some(Self::Telex)
                } else {
                    Some(Self::AutoFixes)
                }
            }
            DiagnosticEvent::RuleLearned { rule, stage, .. } => {
                if stage.contains("telex") || rule.starts_with("vi:") {
                    Some(Self::Telex)
                } else {
                    Some(Self::Learning)
                }
            }
            DiagnosticEvent::UnfixedUnknown { .. }
            | DiagnosticEvent::RealWordDeclined { .. }
            | DiagnosticEvent::WordUnchanged { .. }
            | DiagnosticEvent::PackNotice { .. } => Some(Self::Learning),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewTab {
    Queue,
    Changes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictSection {
    Words,
    Fixes,
    Snippets,
    NeverFix,
    TelexKeep,
}

impl DictSection {
    pub const ALL: [DictSection; 5] = [
        DictSection::Words,
        DictSection::Fixes,
        DictSection::Snippets,
        DictSection::NeverFix,
        DictSection::TelexKeep,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Words => "Words",
            Self::Fixes => "Fixes",
            Self::Snippets => "Snippets",
            Self::NeverFix => "Never fix",
            Self::TelexKeep => "Telex keep",
        }
    }

    pub fn headers(self) -> &'static [&'static str] {
        match self {
            Self::Words => &["Word", "Language", "Added by", "Used", "Last used"],
            Self::Fixes => &[
                "Typed",
                "Becomes",
                "Only after",
                "Language",
                "Added by",
                "Used",
            ],
            Self::Snippets => &["Trigger", "Expands to"],
            Self::NeverFix => &["Typed", "Never change to", "Added by"],
            Self::TelexKeep => &["Keys typed", "Added by"],
        }
    }

    pub fn empty_text(self) -> &'static str {
        match self {
            Self::Words => "No words yet. Press n to add a word SmartKey should never correct.",
            Self::Fixes => "No fixes yet. Press n to teach SmartKey a correction.",
            Self::Snippets => "No snippets yet. Press n to add a trigger that expands into text.",
            Self::NeverFix => "Nothing blocked. Fixes you undo twice show up here.",
            Self::TelexKeep => "No Telex exceptions. These keep English words like \"aur\" as typed in Vietnamese mode.",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StoreOp {
    AddWord {
        lang: LangId,
        word: String,
    },
    RemoveWord {
        lang: LangId,
        word: String,
        canonical: String,
    },
    SetFix {
        lang: LangId,
        typed: String,
        fixed: String,
    },
    RemoveFix {
        lang: LangId,
        typed: String,
        fixed: String,
    },
    SetContext {
        prev: String,
        typed: String,
        fixed: String,
    },
    RemoveContext {
        prev: String,
        typed: String,
        fixed: String,
    },
    SetSnippet {
        trigger: String,
        expansion: String,
    },
    RemoveSnippet {
        trigger: String,
        expansion: String,
    },
    AddBlock {
        typed: String,
        rejected: String,
    },
    RemoveBlock {
        typed: String,
        rejected: String,
    },
    AddPassthrough {
        raw: String,
    },
    RemovePassthrough {
        raw: String,
    },
    SetSetting {
        key: String,
        value: String,
    },
    SetAppProfile {
        app: String,
        profile: Option<AppProfile>,
    },
    KeepRule {
        stat_key: Option<String>,
        inner: Box<StoreOp>,
    },
    DeleteRule {
        stat_key: Option<String>,
        inner: Box<StoreOp>,
    },
    RestoreRuleStat {
        stat_key: String,
        stat: Option<RuleStat>,
    },
    PromoteStaged {
        queue: String,
        key: String,
        canonical: Option<String>,
    },
    DismissStaged {
        queue: String,
        key: String,
    },
    RestoreStaged {
        queue: String,
        key: String,
        snapshot: smartkey_core::StagedEntrySnapshot,
    },
    Batch(Vec<StoreOp>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Kept,
    Removed,
    Blocked,
    Changed,
}

impl ChangeKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Added => "+ Added  ",
            Self::Kept => "✓ Kept   ",
            Self::Removed => "× Removed",
            Self::Blocked => "⊘ Blocked",
            Self::Changed => "~ Changed",
        }
    }

    pub fn verb(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Kept => "Kept",
            Self::Removed => "Removed",
            Self::Blocked => "Blocked",
            Self::Changed => "Changed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChangeEntry {
    pub id: u64,
    pub kind: ChangeKind,
    pub summary: String,
    pub screen: Screen,
    pub ts_ms: u64,
    pub forward_ops: Vec<StoreOp>,
    pub inverse_ops: Vec<StoreOp>,
    pub reverted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Warn,
    Muted,
}

#[derive(Debug, Clone)]
pub struct ActivityRow {
    pub ts_ms: u64,
    pub app: Option<String>,
    pub lang: String,
    pub change: String,
    pub why: String,
    pub note: String,
    pub tone: Tone,
    pub repeat: u32,
    pub event: DiagnosticEvent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    Fix,
    Context,
    Snippet,
    Word,
    Block,
    Passthrough,
}

#[derive(Debug, Clone)]
pub struct RuleEntry {
    pub kind: RuleKind,
    pub lang: LangId,
    pub a: String,
    pub b: String,
    pub prev: String,
    pub tier: ConfidenceTier,
    pub origin: Option<RuleOrigin>,
    pub pinned: bool,
    pub hits: u32,
    pub strikes: u32,
    pub created_ms: u64,
    pub last_hit_ms: Option<u64>,
    pub stat_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewSection {
    Learned,
    Blocked,
    Almost,
}

impl ReviewSection {
    pub fn title(self) -> &'static str {
        match self {
            Self::Learned => "Learned rules to check",
            Self::Blocked => "Fixes blocked after you undid them",
            Self::Almost => "Almost learned (most repeated first)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReviewItem {
    pub id: String,
    pub section: ReviewSection,
    pub type_badge: String,
    pub kind_noun: &'static str,
    pub title: String,
    pub item_label: String,
    pub lang_label: String,
    pub problem: String,
    pub source: String,
    pub detail: String,
    pub warning: Option<&'static str>,
    pub added_ms: u64,
    pub last_hit_ms: Option<u64>,
    pub hits: u32,
    pub strikes: u32,
    pub seen_apps: Vec<String>,
    pub keep_effect: String,
    pub remove_effect: String,
    pub keep_op: StoreOp,
    pub remove_op: StoreOp,
}

#[derive(Debug, Clone)]
pub struct DictRow {
    pub section: DictSection,
    pub cols: Vec<String>,
    pub haystack: String,
    pub label: String,
    pub delete_op: StoreOp,
}

#[derive(Debug, Clone, Copy)]
pub enum Control {
    Toggle,
    Choice(&'static [(&'static str, &'static str)]),
    Number {
        step: f64,
        min: f64,
        max: f64,
        decimals: usize,
        unit: &'static str,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct SettingSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub control: Control,
}

pub const STRENGTH: &[(&str, &str)] = &[
    ("conservative", "careful"),
    ("balanced", "balanced"),
    ("aggressive", "eager"),
];
pub const SPELLING: &[(&str, &str)] = &[("mixed", "US + UK"), ("en_US", "US"), ("en_GB", "UK")];
pub const UNDO_MODE: &[(&str, &str)] =
    &[("step", "stepwise"), ("immediate", "instant"), ("off", "off")];
pub const LEARNING_MODE: &[(&str, &str)] = &[
    ("full", "full"),
    ("fixes_only", "fixes only"),
    ("off", "off"),
];
pub const PASSIVE_SCOPE: &[(&str, &str)] = &[
    ("everywhere", "everywhere"),
    ("skip_browsers", "skip browsers"),
    ("prose_only", "prose only"),
];
pub const LOG_DETAIL: &[(&str, &str)] = &[("interesting", "important only"), ("all", "every word")];
pub const UNLISTED: &[(&str, &str)] = &[
    ("default", "built-in"),
    ("prose", "prose"),
    ("bypass", "off"),
    ("browser", "browser"),
    ("chat", "chat"),
];

pub const CORRECTION_SPECS: &[SettingSpec] = &[
    SettingSpec {
        key: "settings.aggressiveness",
        label: "Strength",
        help: "How sure SmartKey must be before it changes a word. Careful fixes fewer words but almost never guesses wrong; eager fixes more and guesses more.",
        control: Control::Choice(STRENGTH),
    },
    SettingSpec {
        key: "settings.dialect",
        label: "Spelling",
        help: "US + UK leaves both colour and color alone. US or UK also rewrites valid words into that spelling.",
        control: Control::Choice(SPELLING),
    },
    SettingSpec {
        key: "settings.enable_missed_space_split",
        label: "Fix missed spaces",
        help: "Splits run-together words such as \"ofthe\" into \"of the\" when both halves are common words.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "settings.enable_contractions",
        label: "Add apostrophes",
        help: "Turns dont into don't, doesnt into doesn't, and similar contractions.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "settings.fix_shift_slips",
        label: "Fix Shift slips",
        help: "Repairs capitals from holding Shift a beat too long, such as THe → The.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "settings.fix_proper_nouns",
        label: "Capitalise names",
        help: "Capitalises known names and places from the language pack.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "settings.expand_shorthand",
        label: "Expand shorthand",
        help: "Expands common shorthand listed in the language pack.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "settings.auto_capitalize_i",
        label: "Capitalise \"i\"",
        help: "Changes a lone i into I.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "settings.auto_capitalize_sentence",
        label: "Capitalise sentences",
        help: "Capitalises the first word after a full stop, question mark, or exclamation mark.",
        control: Control::Toggle,
    },
];

pub const UNDO_SPECS: &[SettingSpec] = &[
    SettingSpec {
        key: "settings.undo_mode",
        label: "Backspace undo",
        help: "Stepwise: the first Backspace removes the space, the second restores what you typed. Instant: one Backspace restores it. Off: Backspace only deletes.",
        control: Control::Choice(UNDO_MODE),
    },
    SettingSpec {
        key: "settings.undo_window_ms",
        label: "Undo window",
        help: "How long after a fix Backspace can still restore what you typed.",
        control: Control::Number {
            step: 500.0,
            min: 100.0,
            max: 60_000.0,
            decimals: 0,
            unit: "ms",
        },
    },
];

pub const LEARNING_SPECS: &[SettingSpec] = &[
    SettingSpec {
        key: "learning.mode",
        label: "Learning mode",
        help: "Full learns fixes, blocks, and repeated new words. Fixes only skips passive unknown words. Off keeps shields in memory only.",
        control: Control::Choice(LEARNING_MODE),
    },
    SettingSpec {
        key: "learning.unknown_words_scope",
        label: "Learn new words in",
        help: "Controls where repeated untouched unknown words can graduate into your personal dictionary.",
        control: Control::Choice(PASSIVE_SCOPE),
    },
    SettingSpec {
        key: "learning.fix_threshold",
        label: "Fixes before learning",
        help: "How many deliberate manual fixes are needed before SmartKey saves a rule (1-5).",
        control: Control::Number {
            step: 1.0,
            min: 1.0,
            max: 5.0,
            decimals: 0,
            unit: "x",
        },
    },
    SettingSpec {
        key: "learning.unknown_threshold",
        label: "Uses before saving word",
        help: "How many untouched uses add an unknown word to your personal dictionary (0 disables it).",
        control: Control::Number {
            step: 1.0,
            min: 0.0,
            max: 10.0,
            decimals: 0,
            unit: "x",
        },
    },
    SettingSpec {
        key: "learning.block_threshold",
        label: "Undos before blocking",
        help: "How many confirmed Backspace undos are needed before permanently blocking a guess (1-5).",
        control: Control::Number {
            step: 1.0,
            min: 1.0,
            max: 5.0,
            decimals: 0,
            unit: "x",
        },
    },
    SettingSpec {
        key: "learning.staged_ttl_days",
        label: "Forget pending counts",
        help: "Days before unfinished staged learning counts expire (0 keeps them forever).",
        control: Control::Number {
            step: 1.0,
            min: 0.0,
            max: 365.0,
            decimals: 0,
            unit: "days",
        },
    },
];

pub const VIETNAMESE_SPECS: &[SettingSpec] = &[SettingSpec {
    key: "plugins.vi_lotus",
    label: "Work with fcitx5-lotus",
    help: "Lets SmartKey run alongside the fcitx5-lotus Vietnamese input method and repair Telex typos.",
    control: Control::Toggle,
}];

pub const UNLISTED_SPEC: SettingSpec = SettingSpec {
    key: "app_profiles.unknown_app_policy",
    label: "Unlisted apps",
    help: "How to treat apps that are not in the built-in lists or your choices above. Built-in treats them as prose.",
    control: Control::Choice(UNLISTED),
};

pub const DIAGNOSTIC_SPECS: &[SettingSpec] = &[
    SettingSpec {
        key: "diagnostics.event_log",
        label: "Activity log",
        help: "Records fixes, undos, and missed words so they appear on the Activity screen.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "diagnostics.log_level",
        label: "Log detail",
        help: "Every word also records words left unchanged. Useful for debugging, but the log grows quickly.",
        control: Control::Choice(LOG_DETAIL),
    },
    SettingSpec {
        key: "diagnostics.keep_days",
        label: "Keep logs",
        help: "Days of activity log to keep on disk.",
        control: Control::Number {
            step: 1.0,
            min: 0.0,
            max: 3650.0,
            decimals: 0,
            unit: "days",
        },
    },
    SettingSpec {
        key: "diagnostics.near_miss_band",
        label: "Near-miss range",
        help: "How close a skipped word must come to the fix threshold to be logged as a missed word. 0 logs every miss.",
        control: Control::Number {
            step: 0.05,
            min: 0.0,
            max: 1.0,
            decimals: 2,
            unit: "",
        },
    },
    SettingSpec {
        key: "diagnostics.trace_log",
        label: "Key trace",
        help: "Records raw key events for bug reports. Leave off unless you are debugging.",
        control: Control::Toggle,
    },
    SettingSpec {
        key: "diagnostics.annotate_rules",
        label: "Comment learned rules",
        help: "Writes a comment next to each learned rule in rules.toml saying where it came from.",
        control: Control::Toggle,
    },
];

#[derive(Debug, Clone)]
pub enum SettingsRow {
    Header(&'static str),
    Setting(SettingSpec),
    App {
        app: String,
        profile: AppProfile,
        reason: &'static str,
        chosen: Option<AppProfile>,
    },
}

#[derive(Debug, Clone)]
pub enum RowAction {
    Ops {
        kind: ChangeKind,
        ops: Vec<StoreOp>,
        msg: String,
    },
    Explain {
        lang: LangId,
        prev: Option<String>,
        token: String,
    },
    PickApp {
        app: String,
    },
    GoReview,
}

#[derive(Debug, Clone)]
pub struct ActionItem {
    pub key: char,
    pub label: String,
    pub hint: String,
    pub action: RowAction,
}

#[derive(Debug, Clone)]
pub struct FormField {
    pub label: &'static str,
    pub value: String,
    pub required: bool,
}

#[derive(Debug, Clone)]
pub struct Form {
    pub section: DictSection,
    pub fields: Vec<FormField>,
    pub focus: usize,
}

impl Form {
    pub fn new(section: DictSection) -> Self {
        let f = |label: &'static str, value: &str, required: bool| FormField {
            label,
            value: value.to_string(),
            required,
        };
        let fields = match section {
            DictSection::Words => vec![f("Word", "", true), f("Language", "en", true)],
            DictSection::Fixes => vec![
                f("Typed", "", true),
                f("Becomes", "", true),
                f("Only after word", "", false),
                f("Language", "en", true),
            ],
            DictSection::Snippets => vec![f("Trigger", "", true), f("Expands to", "", true)],
            DictSection::NeverFix => vec![f("Typed", "", true), f("Never change to", "", true)],
            DictSection::TelexKeep => vec![f("Keys typed", "", true)],
        };
        Self {
            section,
            fields,
            focus: 0,
        }
    }

    pub fn value(&self, i: usize) -> &str {
        self.fields[i].value.trim()
    }

    pub fn first_missing(&self) -> Option<usize> {
        self.fields
            .iter()
            .position(|f| f.required && f.value.trim().is_empty())
    }

    pub fn to_ops(&self) -> (ChangeKind, Vec<StoreOp>, String) {
        match self.section {
            DictSection::Words => (
                ChangeKind::Added,
                vec![StoreOp::AddWord {
                    lang: LangId(self.value(1).to_lowercase()),
                    word: self.value(0).to_string(),
                }],
                format!("Added word \"{}\"", self.value(0)),
            ),
            DictSection::Fixes => {
                let (typed, fixed, after) = (self.value(0), self.value(1), self.value(2));
                if after.is_empty() {
                    (
                        ChangeKind::Added,
                        vec![StoreOp::SetFix {
                            lang: LangId(self.value(3).to_lowercase()),
                            typed: typed.to_string(),
                            fixed: fixed.to_string(),
                        }],
                        format!("Saved fix {typed} → {fixed}"),
                    )
                } else {
                    (
                        ChangeKind::Added,
                        vec![StoreOp::SetContext {
                            prev: after.to_string(),
                            typed: typed.to_string(),
                            fixed: fixed.to_string(),
                        }],
                        format!("Saved fix {typed} → {fixed} after \"{after}\""),
                    )
                }
            }
            DictSection::Snippets => (
                ChangeKind::Added,
                vec![StoreOp::SetSnippet {
                    trigger: self.value(0).to_string(),
                    expansion: self.value(1).to_string(),
                }],
                format!("Saved snippet {}", self.value(0)),
            ),
            DictSection::NeverFix => (
                ChangeKind::Blocked,
                vec![StoreOp::AddBlock {
                    typed: self.value(0).to_string(),
                    rejected: self.value(1).to_string(),
                }],
                format!("Blocked {} → {}", self.value(0), self.value(1)),
            ),
            DictSection::TelexKeep => (
                ChangeKind::Added,
                vec![StoreOp::AddPassthrough {
                    raw: self.value(0).to_string(),
                }],
                format!("Telex will keep \"{}\" as typed", self.value(0)),
            ),
        }
    }
}

pub fn is_valid_lang_code(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return false;
    }
    let mut parts = trimmed.split(['-', '_']);
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    for sub in parts {
        if !(2..=8).contains(&sub.len()) || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
    }
    true
}

pub const APP_CHOICES: [(Option<AppProfile>, &str, &str); 5] = [
    (None, "Built-in", "use SmartKey's own list"),
    (
        Some(AppProfile::Bypass),
        "Off",
        "never touch typing in this app",
    ),
    (
        Some(AppProfile::Browser),
        "Browser",
        "fix text, skip URL and password fields",
    ),
    (Some(AppProfile::Chat), "Chat", "casual messaging"),
    (Some(AppProfile::Prose), "Prose", "documents, notes, email"),
];
