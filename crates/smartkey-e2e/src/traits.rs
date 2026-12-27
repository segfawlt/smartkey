use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Host desktop environment variables stripped before launching isolated compositor and IM children.
pub const SCRUBBED_HOST_ENV_VARS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "NIRI_SOCKET",
    "DISPLAY",
    "SWAYSOCK",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_SESSION_ID",
    "GTK_IM_MODULE",
    "QT_IM_MODULE",
    "XMODIFIERS",
];

/// Allowlisted base environment keys preserved from the host environment when present.
pub const ALLOWLISTED_HOST_ENV_VARS: &[&str] = &["PATH", "LANG", "LC_ALL", "USER", "LOGNAME"];

/// Linux `sockaddr_un::sun_path` limit (108 bytes including trailing NUL byte).
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 108;

/// Scrubs all host compositor, D-Bus, and IM routing variables from `cmd`.
pub fn scrub_host_env(cmd: &mut Command) {
    for var in SCRUBBED_HOST_ENV_VARS {
        cmd.env_remove(var);
    }
}

/// Builds a strict allowlisted child environment map from `host_env` and isolated XDG paths.
pub fn build_clean_base_env(
    host_env: &BTreeMap<String, String>,
    home: &Path,
    xdg_config: &Path,
    xdg_data: &Path,
    xdg_state: &Path,
    dict_dir: &Path,
) -> BTreeMap<String, String> {
    let mut clean = BTreeMap::new();
    for key in ALLOWLISTED_HOST_ENV_VARS {
        if let Some(val) = host_env.get(*key) {
            clean.insert((*key).to_string(), val.clone());
        }
    }
    clean.insert(
        "XDG_DATA_DIRS".to_string(),
        "/usr/local/share:/usr/share".to_string(),
    );
    clean.insert("HOME".to_string(), home.display().to_string());
    clean.insert(
        "XDG_CONFIG_HOME".to_string(),
        xdg_config.display().to_string(),
    );
    clean.insert("XDG_DATA_HOME".to_string(), xdg_data.display().to_string());
    clean.insert(
        "XDG_STATE_HOME".to_string(),
        xdg_state.display().to_string(),
    );
    clean.insert(
        "SMARTKEY_DICT_DIR".to_string(),
        dict_dir.display().to_string(),
    );
    clean
}

/// Filters a raw environment map by removing all scrubbed host desktop variables.
pub fn filter_scrubbed_env(input: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    input
        .iter()
        .filter(|(k, _)| !SCRUBBED_HOST_ENV_VARS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Validates that a Unix domain socket path fits strictly inside `sun_path` (`< 108` bytes).
pub fn validate_unix_socket_path(path: &Path) -> Result<(), String> {
    let raw = path.to_string_lossy();
    let len = raw.len();
    if len == 0 {
        return Err("Unix socket path must not be empty".to_string());
    }
    if len >= MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(format!(
            "Unix socket path length {len} exceeds sun_path limit (< {MAX_UNIX_SOCKET_PATH_BYTES} bytes): {raw}"
        ));
    }
    if raw.contains('\0') {
        return Err("Unix socket path contains interior NUL byte".to_string());
    }
    Ok(())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentPurpose {
    #[default]
    Normal,
    Password,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImKind {
    Fcitx5,
    Ibus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsyncedPolicy {
    /// Fcitx5 Wayland fallback deletes via `forwardKey(BackSpace)` plus `15 ms` delayed commit.
    Fcitx5Fallback,
    /// IBus without synced surrounding text bypasses autocorrection (`"no-surrounding-text"`).
    IbusBypass,
}

impl ImKind {
    pub fn unsynced_policy(self) -> UnsyncedPolicy {
        match self {
            ImKind::Fcitx5 => UnsyncedPolicy::Fcitx5Fallback,
            ImKind::Ibus => UnsyncedPolicy::IbusBypass,
        }
    }

    pub fn expected_unsynced_teh(self) -> &'static str {
        match self.unsynced_policy() {
            UnsyncedPolicy::Fcitx5Fallback => "the ",
            UnsyncedPolicy::IbusBypass => "teh ",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScenarioTag {
    CommonCore,
    UnsyncedPolicy,
    ViLotus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyChord {
    /// XKB modifier mask (`1` = Shift, `4` = Control, `8` = Mod1/Alt).
    pub mods: u32,
    /// Linux `evdev` keycode (without XKB `+8` offset).
    pub evdev_key: u32,
    /// Hold duration between press and release in milliseconds.
    pub hold_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeSnapshot {
    pub text: String,
    pub cursor_chars: usize,
    pub anchor_chars: usize,
    pub focused: bool,
    pub purpose: ContentPurpose,
    pub drop_delete_surrounding: bool,
    pub surrounding_enabled: bool,
    pub last_ctrl_s_seen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ProbeCommand {
    Snapshot,
    Reset {
        text: String,
        purpose: ContentPurpose,
        surrounding_enabled: bool,
        drop_delete_surrounding: bool,
    },
    SetCursor {
        cursor_chars: usize,
    },
    SetPurpose {
        purpose: ContentPurpose,
    },
    SetDropDelete {
        drop: bool,
    },
    SetSurroundingEnabled {
        enabled: bool,
    },
    Quit,
}

/// Isolated desktop compositor session (`CageNiriSession` in Phase 1).
pub trait DesktopSession {
    fn wayland_display(&self) -> &str;
    fn inner_env(&self) -> &BTreeMap<String, String>;
    fn focus_window(&mut self, app_id: &str, timeout: Duration) -> Result<(), String>;
    fn shutdown(&mut self);
}

/// Persistent virtual keyboard injector (`WaylandVkInjector` in Phase 1).
pub trait KeyInjector {
    fn send_chord(&mut self, chord: KeyChord) -> Result<(), String>;
    fn type_ascii(&mut self, text: &str, inter_key_ms: u64) -> Result<(), String>;
    fn reset_modifiers(&mut self) -> Result<(), String>;
}

/// Input-method backend lifecycle and diagnostics (`Fcitx5Backend` in Phase 1).
pub trait ImBackend {
    fn kind(&self) -> ImKind;
    fn start(&mut self, env: &BTreeMap<String, String>) -> Result<(), String>;
    fn switch_im(&mut self, im_name: &str) -> Result<(), String>;
    fn check_health(&self) -> Result<(), String>;
    fn shutdown(&mut self);
}

/// Observable client text-input probe (`TextInputV3Probe` or external JSONL toolkit bridge).
pub trait ProbeOracle {
    fn snapshot(&mut self) -> Result<ProbeSnapshot, String>;
    fn reset(
        &mut self,
        text: &str,
        purpose: ContentPurpose,
        surrounding_enabled: bool,
        drop_delete_surrounding: bool,
    ) -> Result<(), String>;
    fn move_cursor(&mut self, cursor_chars: usize) -> Result<(), String>;
    fn pump(&mut self, timeout: Duration) -> Result<(), String>;
}
