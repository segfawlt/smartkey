use std::env;
#[cfg(not(windows))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;

use serde::Serialize;
use smartkey_core::event_log::current_epoch_ms;
use smartkey_core::{LearnerState, LearningConfig, LearningMode, Preset, RuleStore};

#[derive(Debug, Clone, Serialize)]
pub struct StagedEntryJson {
    pub queue: &'static str,
    pub key: String,
    pub display: String,
    pub count: u32,
    pub threshold: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
}

pub fn default_config_dir() -> PathBuf {
    smartkey_core::default_config_dir()
}

pub fn default_log_dir() -> PathBuf {
    smartkey_core::default_state_log_dir()
}

pub fn load_rule_store_mut(dir: &Path, preset: Preset) -> Result<RuleStore, String> {
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    RuleStore::load_or_init(rules_path, state_path, preset).map_err(|e| e.to_string())
}

pub fn load_rule_store_readonly(dir: &Path, preset: Preset) -> Result<(RuleStore, bool), String> {
    let rules_path = dir.join("rules.toml");
    let state_path = dir.join("learner_state.json");
    RuleStore::load_readonly_or_default(rules_path, state_path, preset).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn linux_config_root() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| smartkey_core::resolve_home_dir().map(|h| h.join(".config")))
}

/// Default timeout for short-lived IM status and reload probes.
#[cfg(any(not(windows), test))]
pub(crate) const DEFAULT_SUBPROCESS_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(1500);

/// Runs a short-lived command with null stdio, polling `try_wait` until `timeout` expires.
#[cfg(any(not(windows), test))]
pub(crate) fn run_status_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(std::time::Duration::from_millis(10)));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Resolves a system CLI tool from `/usr/bin`, `/bin`, or `/usr/local/bin` only.
#[cfg(any(not(windows), test))]
pub fn resolve_system_tool(name: &str) -> Option<PathBuf> {
    for prefix in ["/usr/bin", "/bin", "/usr/local/bin"] {
        let candidate = Path::new(prefix).join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Parses `IBUS_DAEMON_PID=<pid>` from an IBus session bus file (`~/.config/ibus/bus/*`).
pub fn parse_ibus_daemon_pid(bus_file_contents: &str) -> Option<u32> {
    for raw_line in bus_file_contents.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("IBUS_DAEMON_PID=") {
            let trimmed = rest.trim().trim_matches(|c| c == '\'' || c == '"');
            if let Ok(pid) = trimmed.parse::<u32>() {
                if pid > 0 {
                    return Some(pid);
                }
            }
        }
    }
    None
}

pub fn detect_ibus_running() -> bool {
    #[cfg(windows)]
    {
        false
    }
    #[cfg(not(windows))]
    {
        if let Some(cfg_root) = linux_config_root() {
            let bus_dir = cfg_root.join("ibus/bus");
            if let Ok(entries) = fs::read_dir(bus_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let Ok(contents) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let Some(pid) = parse_ibus_daemon_pid(&contents) else {
                        continue;
                    };
                    let comm_path = PathBuf::from(format!("/proc/{pid}/comm"));
                    if let Ok(comm) = fs::read_to_string(comm_path) {
                        if comm.trim().contains("ibus") {
                            return true;
                        }
                    }
                }
            }
        }
        let Some(pgrep) = resolve_system_tool("pgrep") else {
            return false;
        };
        let mut cmd = Command::new(pgrep);
        cmd.args(["-x", "ibus-daemon"]);
        run_status_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT).is_some_and(|s| s.success())
    }
}

pub fn detect_ibus_component() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        if let Some(override_path) = env::var_os("SMARTKEY_IBUS_COMPONENT").filter(|v| !v.is_empty())
        {
            let p = PathBuf::from(override_path);
            if p.exists() {
                return Some(p);
            }
        }
        if let Some(home) = smartkey_core::resolve_home_dir() {
            let user_xml = home.join(".local/share/ibus/component/smartkey.xml");
            if user_xml.exists() {
                return Some(user_xml);
            }
        }
        for path in [
            "/usr/local/share/ibus/component/smartkey.xml",
            "/usr/share/ibus/component/smartkey.xml",
        ] {
            let p = Path::new(path);
            if p.exists() {
                return Some(p.to_path_buf());
            }
        }
        None
    }
}

pub fn detect_ibus_engine_bin() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = smartkey_core::resolve_home_dir() {
            for rel in [
                ".local/lib/ibus/ibus-engine-smartkey",
                ".local/libexec/ibus-engine-smartkey",
            ] {
                let p = home.join(rel);
                if p.exists() {
                    return Some(p);
                }
            }
        }
        for path in [
            "/usr/local/lib/ibus/ibus-engine-smartkey",
            "/usr/local/libexec/ibus-engine-smartkey",
            "/usr/lib/ibus/ibus-engine-smartkey",
            "/usr/libexec/ibus-engine-smartkey",
            "/usr/lib/x86_64-linux-gnu/ibus/ibus-engine-smartkey",
            "/usr/lib/aarch64-linux-gnu/ibus/ibus-engine-smartkey",
        ] {
            let p = Path::new(path);
            if p.exists() {
                return Some(p.to_path_buf());
            }
        }
        if let Ok(entries) = fs::read_dir("/usr/lib") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s.contains("linux-") {
                    let p = entry.path().join("ibus/ibus-engine-smartkey");
                    if p.exists() {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
}

pub fn notify_ibus_reload() -> bool {
    #[cfg(windows)]
    {
        false
    }
    #[cfg(not(windows))]
    {
        if !detect_ibus_running() {
            return false;
        }
        let Some(busctl) = resolve_system_tool("busctl") else {
            return false;
        };
        let mut cmd = Command::new(busctl);
        cmd.args([
            "--user",
            "call",
            "org.smartkey.IBus1",
            "/org/smartkey/IBus1",
            "org.smartkey.IBus1",
            "Reload",
        ]);
        run_status_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT).is_some_and(|s| s.success())
    }
}

pub fn notify_fcitx5_reload() -> bool {
    #[cfg(windows)]
    {
        false
    }
    #[cfg(not(windows))]
    {
        let mut fcitx_ok = false;
        if let Some(fcitx5_remote) = resolve_system_tool("fcitx5-remote") {
            let mut cmd = Command::new(fcitx5_remote);
            cmd.arg("-r");
            if run_status_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT)
                .is_some_and(|s| s.success())
            {
                fcitx_ok = true;
            }
        }
        if !fcitx_ok {
            if let Some(busctl) = resolve_system_tool("busctl") {
                let mut cmd = Command::new(busctl);
                cmd.args([
                    "--user",
                    "call",
                    "org.fcitx.Fcitx5",
                    "/controller",
                    "org.fcitx.Fcitx.Controller1",
                    "ReloadConfig",
                ]);
                if run_status_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT)
                    .is_some_and(|s| s.success())
                {
                    fcitx_ok = true;
                }
            }
        }
        let ibus_ok = notify_ibus_reload();
        fcitx_ok || ibus_ok
    }
}

pub fn detect_fcitx5_running() -> bool {
    #[cfg(windows)]
    {
        smartkey_tsf::register::is_clsid_registered().is_some_and(|p| p.exists())
    }
    #[cfg(not(windows))]
    {
        let Some(fcitx5_remote) = resolve_system_tool("fcitx5-remote") else {
            return false;
        };
        let mut cmd = Command::new(fcitx5_remote);
        cmd.arg("--check");
        run_status_with_timeout(&mut cmd, DEFAULT_SUBPROCESS_TIMEOUT).is_some_and(|s| s.success())
    }
}

/// Searches user-local (`~/.local/lib/fcitx5`), standard (`/usr/lib`, `/usr/lib64`, `/usr/local/lib`),
/// and Debian/Ubuntu multiarch (`/usr/lib/<triplet>/fcitx5`) addon directories for `so_name`.
pub fn detect_fcitx5_module_so(so_name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let _ = so_name;
        None
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = smartkey_core::resolve_home_dir() {
            let user_so = home.join(".local/lib/fcitx5").join(so_name);
            if user_so.exists() {
                return Some(user_so);
            }
        }
        for base in [
            "/usr/local/lib/fcitx5",
            "/usr/local/lib64/fcitx5",
            "/usr/lib/fcitx5",
            "/usr/lib64/fcitx5",
            "/usr/lib/x86_64-linux-gnu/fcitx5",
            "/usr/lib/aarch64-linux-gnu/fcitx5",
        ] {
            let p = Path::new(base).join(so_name);
            if p.exists() {
                return Some(p);
            }
        }
        if let Ok(entries) = fs::read_dir("/usr/lib") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s.contains("linux-") {
                    let p = entry.path().join("fcitx5").join(so_name);
                    if p.exists() {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
}

#[cfg(any(not(windows), test))]
fn inspect_linux_im_env(
    is_wayland: bool,
    has_display: bool,
    fcitx5_running: bool,
    ibus_running: bool,
    xmodifiers: Option<&str>,
    gtk_im: Option<&str>,
    qt_im: Option<&str>,
) -> (bool, Vec<String>) {
    let mut warnings = Vec::new();
    if ibus_running && !fcitx5_running {
        if is_wayland {
            if gtk_im.is_some_and(|s| s.contains("fcitx")) {
                warnings.push(
                    "GTK_IM_MODULE=fcitx conflicts with the active IBus session; unset GTK_IM_MODULE on GNOME Wayland"
                        .to_string(),
                );
            }
        } else if has_display {
            if !xmodifiers.is_some_and(|v| v.contains("@im=ibus")) {
                warnings.push(
                    "XMODIFIERS does not include '@im=ibus' (X11 apps may bypass IBus)"
                        .to_string(),
                );
            }
            if !gtk_im.is_some_and(|s| s.contains("ibus")) {
                warnings.push("GTK_IM_MODULE is not set to 'ibus' on X11".to_string());
            }
            if !qt_im.is_some_and(|s| s.contains("ibus")) {
                warnings.push("QT_IM_MODULE is not set to 'ibus' on X11".to_string());
            }
        }
        return (warnings.is_empty(), warnings);
    }

    match xmodifiers {
        Some(v) if v.contains("@im=fcitx") => {}
        _ => {
            warnings.push(
                "XMODIFIERS does not include '@im=fcitx' (XWayland/X11 apps may bypass Fcitx5)"
                    .to_string(),
            );
        }
    }

    if is_wayland {
        if gtk_im.is_some_and(|s| s.contains("fcitx")) {
            warnings.push(
                "GTK_IM_MODULE=fcitx on Wayland routes GTK4 apps via legacy DBus instead of native Wayland text-input; consider unsetting GTK_IM_MODULE on Wayland"
                    .to_string(),
            );
        }
    } else if has_display {
        if !gtk_im.is_some_and(|s| s.contains("fcitx")) {
            warnings.push("GTK_IM_MODULE is not set to 'fcitx' on X11".to_string());
        }
        if !qt_im.is_some_and(|s| s.contains("fcitx")) {
            warnings.push("QT_IM_MODULE is not set to 'fcitx' on X11".to_string());
        }
    }

    (warnings.is_empty(), warnings)
}

/// Validates desktop input-method routing environment variables using precomputed daemon state.
pub(crate) fn inspect_im_environment_with_running(
    fcitx5_running: bool,
    ibus_running: bool,
) -> (bool, Vec<String>) {
    #[cfg(windows)]
    {
        let _ = (fcitx5_running, ibus_running);
        let mut warnings = Vec::new();
        match smartkey_tsf::register::is_clsid_registered() {
            None => warnings.push(
                "SmartKey Windows TSF service is not registered (run `smartkey install`)"
                    .to_string(),
            ),
            Some(path) if !path.exists() => warnings.push(format!(
                "Registered TSF DLL missing at {} (re-run `smartkey install`)",
                path.display()
            )),
            Some(_) => {}
        }
        (warnings.is_empty(), warnings)
    }
    #[cfg(not(windows))]
    {
        let is_wayland = env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || env::var("XDG_SESSION_TYPE")
                .map(|s| s.eq_ignore_ascii_case("wayland"))
                .unwrap_or(false);
        let has_display = env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        let xmodifiers = env::var("XMODIFIERS").ok();
        let gtk_im = env::var("GTK_IM_MODULE").ok();
        let qt_im = env::var("QT_IM_MODULE").ok();

        inspect_linux_im_env(
            is_wayland,
            has_display,
            fcitx5_running,
            ibus_running,
            xmodifiers.as_deref(),
            gtk_im.as_deref(),
            qt_im.as_deref(),
        )
    }
}

/// Validates desktop input-method routing environment variables without printing raw env values.
pub fn inspect_im_environment() -> (bool, Vec<String>) {
    inspect_im_environment_with_running(detect_fcitx5_running(), detect_ibus_running())
}

pub fn format_age_ago(now_ms: u64, ts_ms: u64) -> String {
    if ts_ms == 0 {
        return "untracked".to_string();
    }
    let diff_s = now_ms.saturating_sub(ts_ms) / 1000;
    if diff_s < 60 {
        format!("{diff_s}s")
    } else if diff_s < 3600 {
        format!("{}m", diff_s / 60)
    } else if diff_s < 86_400 {
        format!("{}h", diff_s / 3600)
    } else {
        format!("{}d", diff_s / 86_400)
    }
}

pub fn collect_staged_entries(st: &LearnerState) -> Vec<StagedEntryJson> {
    collect_staged_entries_with_config(st, &LearningConfig::default(), current_epoch_ms())
}

pub fn collect_staged_entries_with_config(
    st: &LearnerState,
    cfg: &LearningConfig,
    now_ms: u64,
) -> Vec<StagedEntryJson> {
    if cfg.mode == LearningMode::Off {
        return Vec::new();
    }
    let fix_thresh = cfg.fix_threshold.max(1);
    let mut staged = Vec::new();
    for (k, &count) in &st.staged_corrections {
        if st.is_staged_expired(&format!("corr:{k}"), now_ms, cfg.staged_ttl_days) {
            continue;
        }
        if let Some(rest) = k.strip_prefix("case:") {
            let display = rest
                .split_once(':')
                .map(|(l, w)| format!("[{l}] {w}"))
                .unwrap_or_else(|| rest.to_string());
            staged.push(StagedEntryJson {
                queue: "case_fix",
                key: k.clone(),
                display,
                count,
                threshold: fix_thresh,
                canonical: None,
            });
        } else {
            let display = k
                .split_once(':')
                .map(|(l, pair)| format!("[{l}] {pair}"))
                .unwrap_or_else(|| k.clone());
            staged.push(StagedEntryJson {
                queue: "fix",
                key: k.clone(),
                display,
                count,
                threshold: fix_thresh,
                canonical: None,
            });
        }
    }
    for (k, &count) in &st.staged_context {
        if st.is_staged_expired(&format!("ctx:{k}"), now_ms, cfg.staged_ttl_days) {
            continue;
        }
        staged.push(StagedEntryJson {
            queue: "context",
            key: k.clone(),
            display: format!("[en] {}", k.replace('|', " ")),
            count,
            threshold: fix_thresh,
            canonical: None,
        });
    }
    for (k, &count) in &st.untouched_unknowns {
        if st.is_staged_expired(&format!("unk:{k}"), now_ms, cfg.staged_ttl_days) {
            continue;
        }
        if let Some(rest) = k.strip_prefix("case_upgrade:") {
            let display = rest
                .split_once(':')
                .map(|(l, w)| format!("[{l}] {w}"))
                .unwrap_or_else(|| rest.to_string());
            staged.push(StagedEntryJson {
                queue: "case_upgrade",
                key: k.clone(),
                display,
                count,
                threshold: fix_thresh,
                canonical: None,
            });
        } else if let Some((l, w)) = k.split_once(':') {
            if cfg.mode != LearningMode::Full || cfg.unknown_threshold == 0 {
                continue;
            }
            // Skip bare diagnostic hit counters from `log_unfixed_unknown`; only show lang-prefixed staging queues.
            let canon = st.staged_personal_canonical.get(k).cloned();
            let display = match &canon {
                Some(c) => format!("[{l}] {c}"),
                None => format!("[{l}] {w}"),
            };
            staged.push(StagedEntryJson {
                queue: "untouched_word",
                key: k.clone(),
                display,
                count,
                threshold: cfg.unknown_threshold,
                canonical: canon,
            });
        }
    }
    for (k, &count) in &st.staged_undo_keep {
        if st.is_staged_expired(&format!("undo:{k}"), now_ms, cfg.staged_ttl_days) {
            continue;
        }
        if let Some(rest) = k.strip_prefix("demote:") {
            let display = rest
                .split_once(':')
                .map(|(l, w)| format!("[{l}] {w}"))
                .unwrap_or_else(|| rest.to_string());
            staged.push(StagedEntryJson {
                queue: "personal_demote",
                key: k.clone(),
                display,
                count,
                threshold: fix_thresh,
                canonical: None,
            });
        } else {
            let display = k
                .split_once(':')
                .map(|(l, pair)| format!("[{l}] {pair}"))
                .unwrap_or_else(|| k.clone());
            staged.push(StagedEntryJson {
                queue: "undo_keep",
                key: k.clone(),
                display,
                count,
                threshold: fix_thresh,
                canonical: None,
            });
        }
    }
    for (k, &count) in &st.staged_contraction_rejects {
        if st.is_staged_expired(&format!("crej:{k}"), now_ms, cfg.staged_ttl_days) {
            continue;
        }
        let display = k
            .split_once(':')
            .map(|(l, pair)| format!("[{l}] {pair}"))
            .unwrap_or_else(|| k.clone());
        staged.push(StagedEntryJson {
            queue: "contraction_reject",
            key: k.clone(),
            display,
            count,
            threshold: cfg.block_threshold.max(2),
            canonical: None,
        });
    }
    let mut telex_merged: std::collections::BTreeMap<&String, u32> =
        std::collections::BTreeMap::new();
    for (k, &count) in &st.staged_telex_passthrough {
        if !st.is_staged_expired(&format!("pt:{k}"), now_ms, cfg.staged_ttl_days) {
            telex_merged
                .entry(k)
                .and_modify(|c| *c = (*c).max(count))
                .or_insert(count);
        }
    }
    for (k, &count) in &st.staged_telex_repairs {
        if !st.is_staged_expired(&format!("ptrep:{k}"), now_ms, cfg.staged_ttl_days) {
            telex_merged
                .entry(k)
                .and_modify(|c| *c = (*c).max(count))
                .or_insert(count);
        }
    }
    for (k, count) in telex_merged {
        staged.push(StagedEntryJson {
            queue: "telex_passthrough",
            key: k.clone(),
            display: format!("[vi] {k}"),
            count,
            threshold: fix_thresh,
            canonical: None,
        });
    }
    staged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ibus_daemon_pid_from_bus_file() {
        let sample = "# This file is created by ibus-daemon, please do not modify it.\n\
                      IBUS_ADDRESS=unix:abstract=/home/user/.cache/ibus/dbus-abc\n\
                      IBUS_DAEMON_PID=4219\n";
        assert_eq!(parse_ibus_daemon_pid(sample), Some(4219));
        assert_eq!(parse_ibus_daemon_pid("IBUS_DAEMON_PID=0\n"), None);
        assert_eq!(parse_ibus_daemon_pid("IBUS_ADDRESS=unix:...\n"), None);
    }

    #[test]
    fn inspect_linux_im_env_handles_fcitx5_and_ibus_sessions() {
        let (ok, warnings) = inspect_linux_im_env(true, true, false, true, None, None, None);
        assert!(ok, "IBus Wayland with unset IM vars should be clean: {warnings:?}");

        let (ok, warnings) =
            inspect_linux_im_env(true, true, false, true, None, Some("fcitx"), None);
        assert!(!ok);
        assert!(warnings[0].contains("conflicts with the active IBus session"));

        let (ok, warnings) = inspect_linux_im_env(false, true, false, true, None, None, None);
        assert!(!ok);
        assert_eq!(warnings.len(), 3);

        let (ok, warnings) =
            inspect_linux_im_env(true, true, true, false, Some("@im=fcitx"), None, None);
        assert!(ok, "Fcitx5 Wayland with @im=fcitx should be clean: {warnings:?}");
    }

    #[test]
    fn resolve_system_tool_prefers_system_dirs_or_fails_closed() {
        let missing = "smartkey-nonexistent-tool-xyz-999";
        assert_eq!(resolve_system_tool(missing), None);

        let sh = resolve_system_tool("sh").expect("sh should exist in a system bin dir");
        assert!(
            sh == Path::new("/usr/bin/sh")
                || sh == Path::new("/bin/sh")
                || sh == Path::new("/usr/local/bin/sh"),
            "unexpected resolved path for sh: {}",
            sh.display()
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn run_status_with_timeout_kills_hung_child_within_budget() {
        let sh = resolve_system_tool("sh").expect("sh should exist");
        let mut cmd = std::process::Command::new(sh);
        cmd.args(["-c", "sleep 5"]);
        let start = std::time::Instant::now();
        let res = run_status_with_timeout(&mut cmd, std::time::Duration::from_millis(80));
        assert!(res.is_none(), "hung child should time out");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "timeout kill took too long: {:?}",
            start.elapsed()
        );
    }
}
