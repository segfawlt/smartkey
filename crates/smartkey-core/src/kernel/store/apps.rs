use std::collections::BTreeSet;

use crate::types::AppProfile;

/// Normalizes an application / compositor program ID (`app_id`, `WM_CLASS`, or executable path)
/// by stripping any leading Unix/Windows path prefix, trimming whitespace, ASCII-lowercasing,
/// and stripping a trailing `.exe` suffix.
pub fn normalize_program_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    if lower.len() > 4 && lower.ends_with(".exe") {
        lower[..lower.len() - 4].to_string()
    } else {
        lower
    }
}

fn matches_exact_or_app_segment(prog: &str, names: &[&str]) -> bool {
    if names.contains(&prog) {
        return true;
    }
    if prog.contains('.') {
        for seg in prog.split('.').skip(1) {
            if seg.len() >= 3 && names.contains(&seg) {
                return true;
            }
        }
    }
    false
}

fn matches_set_or_app_segment(prog: &str, set: &BTreeSet<String>) -> bool {
    if set.contains(prog) {
        return true;
    }
    if prog.contains('.') {
        for seg in prog.split('.').skip(1) {
            if seg.len() >= 3 && set.contains(seg) {
                return true;
            }
        }
    }
    false
}

fn matches_any_substring(prog: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| prog.contains(needle))
}

/// Classifies a program ID using SmartKey's built-in desktop app table (shared with Fcitx5 C++).
/// Returns `(AppProfile, reason)` where `reason` is `"program-list"`, `"browser"`, `"chat"`, or `"prose"`.
pub fn classify_builtin_program(raw_program: &str) -> (AppProfile, &'static str) {
    let prog = normalize_program_id(raw_program);
    if prog.is_empty() {
        return (AppProfile::Prose, "prose");
    }

    const BYPASS_EXACT: &[&str] = &[
        "alacritty",
        "kitty",
        "foot",
        "footclient",
        "ghostty",
        "wezterm",
        "wezterm-gui",
        "konsole",
        "gnome-terminal",
        "gnome-terminal-server",
        "kgx",
        "org.gnome.console",
        "ptyxis",
        "blackbox",
        "xterm",
        "urxvt",
        "st",
        "tilix",
        "terminator",
        "xfce4-terminal",
        "yakuake",
        "warp",
        "tabby",
        "rio",
        "code",
        "code-oss",
        "codium",
        "vscodium",
        "cursor",
        "windsurf",
        "zcode",
        "zed",
        "zed-editor",
        "nvim",
        "nvim-qt",
        "neovide",
        "vim",
        "gvim",
        "emacs",
        "helix",
        "sublime_text",
        "sublimetext",
        "subl",
        "idea",
        "clion",
        "pycharm",
        "rustrover",
        "goland",
        "webstorm",
        "datagrip",
        "phpstorm",
        "rider",
        "rubymine",
        "aqua",
        "fleet",
        "mps",
        "android-studio",
        "androidstudio",
        "rstudio",
        "qtcreator",
        "geany",
        "lapce",
        "lite-xl",
        "kakoune",
        "micro",
        "cmd",
        "conhost",
        "openconsole",
        "powershell",
        "pwsh",
        "wt",
        "windowsterminal",
        "mintty",
        "devenv",
        "notepad++",
        "unikey",
        "unikeynt",
        "evkey",
        "evkey64",
        "evkey32",
        "openkey",
        "openkey64",
        "openkey32",
        "termux",
        "connectbot",
        "juicessh",
        "acode",
        "spck",
    ];
    const BYPASS_SUBSTR: &[&str] = &["terminal", "jetbrains-", "jetbrains.", "androidstudio"];

    if matches_exact_or_app_segment(&prog, BYPASS_EXACT)
        || matches_any_substring(&prog, BYPASS_SUBSTR)
    {
        return (AppProfile::Bypass, "program-list");
    }

    const BROWSER_EXACT: &[&str] = &[
        "firefox",
        "firefox-developer-edition",
        "librewolf",
        "waterfox",
        "zen",
        "zen-bin",
        "zen_browser",
        "chromium",
        "chrome",
        "google-chrome",
        "google-chrome-stable",
        "brave",
        "brave-browser",
        "vivaldi",
        "vivaldi-stable",
        "epiphany",
        "microsoft-edge",
        "msedge",
        "edge",
        "opera",
        "arc",
        "thorium",
        "floorp",
        "mullvad-browser",
        "ungoogled-chromium",
        "falkon",
        "qutebrowser",
    ];
    const BROWSER_SUBSTR: &[&str] = &["firefox", "chromium", "chrome", "msedge"];

    if matches_exact_or_app_segment(&prog, BROWSER_EXACT)
        || matches_any_substring(&prog, BROWSER_SUBSTR)
    {
        return (AppProfile::Browser, "browser");
    }

    const CHAT_EXACT: &[&str] = &[
        "discord",
        "vesktop",
        "legcord",
        "webcord",
        "telegram",
        "telegram-desktop",
        "org.telegram.desktop",
        "slack",
        "signal",
        "signal-desktop",
        "element",
        "element-desktop",
        "riot",
        "fractal",
        "caprine",
        "teams",
        "ms-teams",
        "zalo",
        "whatsapp",
        "securesms",
        "orca",
    ];
    const CHAT_SUBSTR: &[&str] = &["discord", "telegram", "slack", "signal"];

    if matches_exact_or_app_segment(&prog, CHAT_EXACT) || matches_any_substring(&prog, CHAT_SUBSTR)
    {
        return (AppProfile::Chat, "chat");
    }

    (AppProfile::Prose, "prose")
}

pub fn app_profile_key(profile: AppProfile) -> &'static str {
    match profile {
        AppProfile::Bypass => "bypass",
        AppProfile::Browser => "browser",
        AppProfile::Chat => "chat",
        AppProfile::Prose => "prose",
    }
}

/// Optional user overrides in `[app_profiles]` (`rules.toml`) for custom Flatpak/Wayland app IDs
/// and compositors that omit foreign-toplevel metadata (`unknown_app_policy = "prose" | "bypass"`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppProfileConfig {
    pub unknown_app_policy: Option<AppProfile>,
    pub bypass: BTreeSet<String>,
    pub browser: BTreeSet<String>,
    pub chat: BTreeSet<String>,
    pub prose: BTreeSet<String>,
}

impl AppProfileConfig {
    pub(super) fn bucket(&self, profile: AppProfile) -> &BTreeSet<String> {
        match profile {
            AppProfile::Bypass => &self.bypass,
            AppProfile::Browser => &self.browser,
            AppProfile::Chat => &self.chat,
            AppProfile::Prose => &self.prose,
        }
    }

    pub(super) fn bucket_mut(&mut self, profile: AppProfile) -> &mut BTreeSet<String> {
        match profile {
            AppProfile::Bypass => &mut self.bypass,
            AppProfile::Browser => &mut self.browser,
            AppProfile::Chat => &mut self.chat,
            AppProfile::Prose => &mut self.prose,
        }
    }

    /// Resolves only explicit user overrides in `[app_profiles]` (`bypass`/`browser`/`chat`/`prose`).
    pub fn classify_explicit_override(&self, raw_program: &str) -> Option<AppProfile> {
        let app = normalize_program_id(raw_program);
        if app.is_empty() {
            return None;
        }
        if matches_set_or_app_segment(&app, &self.bypass) {
            return Some(AppProfile::Bypass);
        }
        if matches_set_or_app_segment(&app, &self.browser) {
            return Some(AppProfile::Browser);
        }
        if matches_set_or_app_segment(&app, &self.chat) {
            return Some(AppProfile::Chat);
        }
        if matches_set_or_app_segment(&app, &self.prose) {
            return Some(AppProfile::Prose);
        }
        None
    }

    /// Resolves user overrides in `[app_profiles]`, applying `unknown_app_policy` both when
    /// `raw_program` is empty and when a named program is unlisted by overrides and built-ins.
    pub fn classify_override(&self, normalized_app: &str) -> Option<AppProfile> {
        let app = normalize_program_id(normalized_app);
        if app.is_empty() {
            return self.unknown_app_policy;
        }
        if let Some(prof) = self.classify_explicit_override(&app) {
            return Some(prof);
        }
        if classify_builtin_program(&app).1 == "prose" {
            return self.unknown_app_policy;
        }
        None
    }

    /// Unified desktop app classifier: checks `[app_profiles]` overrides first, then built-in
    /// lists, applying `unknown_app_policy` when `raw_program` is empty or unlisted.
    pub fn classify_app(&self, raw_program: &str) -> (AppProfile, &'static str) {
        let app = normalize_program_id(raw_program);
        if app.is_empty() {
            return self
                .unknown_app_policy
                .map_or((AppProfile::Prose, "prose"), |policy| {
                    (policy, "unknown-app-policy")
                });
        }
        if let Some(prof) = self.classify_explicit_override(&app) {
            return (prof, "user-app-override");
        }
        let builtin = classify_builtin_program(&app);
        if builtin.1 == "prose" {
            if let Some(policy) = self.unknown_app_policy {
                return (policy, "unknown-app-policy");
            }
        }
        builtin
    }
}
