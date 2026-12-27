use crate::fs_guard::{ensure_owner_dir_0700, ManagedRunRoot};
use crate::traits::{ImBackend, ImKind};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Fcitx5Config {
    pub libsmartkey_so: PathBuf,
    pub dict_src_dir: PathBuf,
    pub enable_lotus: bool,
    pub trace_log: bool,
}

/// Strips a trailing `.so` suffix for Fcitx5 addon `Library=` entries.
pub fn format_fcitx5_library_path(so_path: &Path) -> String {
    let raw = so_path.to_string_lossy();
    raw.strip_suffix(".so").unwrap_or(&raw).to_string()
}

/// Generates `$XDG_DATA_HOME/fcitx5/addon/smartkey.conf` pointing directly at `libsmartkey_so`.
pub fn render_smartkey_addon_conf(so_path: &Path) -> String {
    let lib_no_ext = format_fcitx5_library_path(so_path);
    format!(
        "[Addon]\n\
         Name=SmartKey Autocorrect\n\
         Type=SharedLibrary\n\
         Library={lib_no_ext}\n\
         Category=Module\n\
         Version=0.4.2\n\
         OnDemand=False\n\
         Configurable=True\n\n\
         [Addon/Dependencies]\n\
         0=core:5.0.20\n\n\
         [Addon/OptionalDependencies]\n\
         0=notifications\n"
    )
}

/// Generates `$XDG_CONFIG_HOME/fcitx5/profile` activating `keyboard-us` and optional `lotus`.
pub fn render_fcitx5_profile(enable_lotus: bool) -> String {
    let mut out = String::from(
        "[Groups/0]\n\
         Name=Default\n\
         Default Layout=us\n\
         DefaultIM=keyboard-us\n\n\
         [Groups/0/Items/0]\n\
         Name=keyboard-us\n\
         Layout=\n",
    );
    if enable_lotus {
        out.push_str(
            "\n[Groups/0/Items/1]\n\
             Name=lotus\n\
             Layout=\n",
        );
    }
    out.push_str("\n[GroupOrder]\n0=Default\n");
    out
}

/// Generates `$XDG_CONFIG_HOME/fcitx5/config` with explicit `Alt+Z` trigger key and shared IM state.
pub fn render_fcitx5_global_config() -> String {
    "[Hotkey/TriggerKeys]\n0=Alt+Z\n\n[Behavior]\nShareInputState=All\n".to_string()
}

/// Generates `$XDG_CONFIG_HOME/fcitx5/conf/lotus.conf` enforcing rootless Wayland virtual keyboard.
pub fn render_lotus_conf() -> String {
    "Mode=\"Uinput (Super Smooth)\"\nPreferVirtualKeyboard=True\n".to_string()
}

/// Generates minimal isolated `rules.toml`.
pub fn render_rules_toml(trace_log: bool) -> String {
    format!(
        "enabled = true\n\
         \n\
         [diagnostics]\n\
         trace_log = {trace_log}\n"
    )
}

/// Stages isolated Fcitx5 and SmartKey configuration, addon metadata, and `{en,vi}.skdict` files.
pub fn stage_fcitx5_files(run: &ManagedRunRoot, cfg: &Fcitx5Config) -> Result<PathBuf, String> {
    let addon_conf_dir = run.xdg_data.join("fcitx5/addon");
    let fcitx_cfg_dir = run.xdg_config.join("fcitx5");
    let fcitx_mod_dir = fcitx_cfg_dir.join("conf");
    let sk_cfg_dir = run.xdg_config.join("smartkey");
    let sk_log_dir = run.xdg_state.join("smartkey/logs");

    for dir in [
        &run.xdg_data.join("fcitx5"),
        &addon_conf_dir,
        &fcitx_cfg_dir,
        &fcitx_mod_dir,
        &sk_cfg_dir,
        &run.xdg_state.join("smartkey"),
        &sk_log_dir,
        &run.dict_dir,
    ] {
        ensure_owner_dir_0700(dir)?;
    }

    fs::write(
        addon_conf_dir.join("smartkey.conf"),
        render_smartkey_addon_conf(&cfg.libsmartkey_so),
    )
    .map_err(|e| format!("failed to write smartkey.conf: {e}"))?;
    fs::write(
        fcitx_cfg_dir.join("profile"),
        render_fcitx5_profile(cfg.enable_lotus),
    )
    .map_err(|e| format!("failed to write fcitx5/profile: {e}"))?;
    fs::write(fcitx_cfg_dir.join("config"), render_fcitx5_global_config())
        .map_err(|e| format!("failed to write fcitx5/config: {e}"))?;
    fs::write(fcitx_mod_dir.join("lotus.conf"), render_lotus_conf())
        .map_err(|e| format!("failed to write lotus.conf: {e}"))?;
    fs::write(
        sk_cfg_dir.join("rules.toml"),
        render_rules_toml(cfg.trace_log),
    )
    .map_err(|e| format!("failed to write rules.toml: {e}"))?;

    for (src_name, dst_name) in [
        ("en_lexicon.skdict", "en.skdict"),
        ("vi_lexicon.skdict", "vi.skdict"),
    ] {
        let src_direct = cfg.dict_src_dir.join(dst_name);
        let src_asset = cfg.dict_src_dir.join(src_name);
        let chosen = if src_direct.is_file() {
            src_direct
        } else if src_asset.is_file() {
            src_asset
        } else {
            return Err(format!(
                "missing bundled lexicon asset {} (or {}) in {}",
                src_name,
                dst_name,
                cfg.dict_src_dir.display()
            ));
        };
        let dst = run.dict_dir.join(dst_name);
        fs::copy(&chosen, &dst).map_err(|e| {
            format!(
                "failed to stage dict {} -> {}: {e}",
                chosen.display(),
                dst.display()
            )
        })?;
    }

    Ok(sk_log_dir)
}

/// Scans `fcitx5.log` for fatal addon or SmartKey (and optional Lotus) load errors.
pub fn check_fcitx5_log_for_addon_errors(
    log_path: &Path,
    require_lotus: bool,
) -> Result<(), String> {
    let Ok(contents) = fs::read_to_string(log_path) else {
        return Ok(());
    };
    for line in contents.lines() {
        if line.contains("Failed to load addon smartkey")
            || line.contains("Failed to load addon: smartkey")
            || line.contains("Cannot load library")
            || line.contains("SmartKey failed to initialize engine")
        {
            return Err(format!("fcitx5.log reported fatal SmartKey error: {line}"));
        }
        if require_lotus
            && (line.contains("Failed to load addon lotus")
                || line.contains("Failed to load addon: lotus"))
        {
            return Err(format!("fcitx5.log reported fatal Lotus error: {line}"));
        }
    }
    Ok(())
}

/// Scans `fcitx5.log` for fatal addon or SmartKey load errors.
pub fn check_fcitx5_log_for_errors(log_path: &Path) -> Result<(), String> {
    check_fcitx5_log_for_addon_errors(log_path, false)
}

/// Executes `fcitx5-remote` with an isolated environment and a per-call timeout.
///
/// On timeout, the child process is killed and reaped and `Ok((false, String::new()))` is returned.
fn run_fcitx5_remote(
    env: &BTreeMap<String, String>,
    args: &[&str],
    per_call_timeout: Duration,
) -> Result<(bool, String), String> {
    let mut child = Command::new("fcitx5-remote")
        .env_clear()
        .envs(env)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to invoke fcitx5-remote {}: {e}", args.join(" ")))?;

    let deadline = Instant::now() + per_call_timeout;
    loop {
        match child
            .try_wait()
            .map_err(|e| format!("failed polling fcitx5-remote {}: {e}", args.join(" ")))?
        {
            Some(_) => {
                let output = child.wait_with_output().map_err(|e| {
                    format!("failed reading fcitx5-remote {} output: {e}", args.join(" "))
                })?;
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                return Ok((output.status.success(), stdout));
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok((false, String::new()));
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    }
}

pub struct Fcitx5Backend {
    pub cfg: Fcitx5Config,
    pub staged_dict_dir: PathBuf,
    pub rules_path: PathBuf,
    pub log_dir: PathBuf,
    pub daemon_log: PathBuf,
    session_env: BTreeMap<String, String>,
    child: Option<Child>,
}

impl Fcitx5Backend {
    pub fn prepare(run: &ManagedRunRoot, cfg: Fcitx5Config) -> Result<Self, String> {
        let log_dir = stage_fcitx5_files(run, &cfg)?;
        let daemon_log = run.root.join("fcitx5.log");
        let staged_dict_dir = run.dict_dir.clone();
        let rules_path = run.xdg_config.join("smartkey/rules.toml");
        Ok(Self {
            cfg,
            staged_dict_dir,
            rules_path,
            log_dir,
            daemon_log,
            session_env: BTreeMap::new(),
            child: None,
        })
    }

    fn wait_for_dbus_ready(
        &self,
        env: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            check_fcitx5_log_for_addon_errors(&self.daemon_log, self.cfg.enable_lotus)?;
            let (ok, im_name) = run_fcitx5_remote(env, &["-n"], Duration::from_millis(1000))?;
            if ok && !im_name.is_empty() {
                if !self.cfg.enable_lotus {
                    return Ok(());
                }
                let (m_ok, addon) =
                    run_fcitx5_remote(env, &["-m", "lotus"], Duration::from_millis(1000))?;
                if m_ok && addon == "lotus" {
                    return Ok(());
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        Err(format!(
            "timed out waiting for org.fcitx.Fcitx5 readiness (log: {})",
            self.daemon_log.display()
        ))
    }
}

impl ImBackend for Fcitx5Backend {
    fn kind(&self) -> ImKind {
        ImKind::Fcitx5
    }

    fn start(&mut self, env: &BTreeMap<String, String>) -> Result<(), String> {
        let log_file = File::create(&self.daemon_log)
            .map_err(|e| format!("failed to create {}: {e}", self.daemon_log.display()))?;
        let log_err = log_file
            .try_clone()
            .map_err(|e| format!("failed to clone fcitx5.log handle: {e}"))?;

        let mut session_env = env.clone();
        session_env.insert(
            "SMARTKEY_DICT_DIR".to_string(),
            self.staged_dict_dir.display().to_string(),
        );

        let mut cmd = Command::new("fcitx5");
        cmd.env_clear()
            .envs(&session_env)
            .arg("--verbose=default=4")
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                cmd.pre_exec(|| {
                    libc::setsid();
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn fcitx5: {e}"))?;
        self.session_env = session_env;
        self.child = Some(child);

        self.wait_for_dbus_ready(&self.session_env, Duration::from_secs(5))?;
        let _ = writeln!(
            std::io::stderr(),
            "[e2e] fcitx5 ready ({})",
            self.daemon_log.display()
        );
        Ok(())
    }

    fn switch_im(&mut self, im_name: &str) -> Result<(), String> {
        if self.child.is_none() || self.session_env.is_empty() {
            return Err("cannot switch IM: fcitx5 daemon is not started".to_string());
        }

        let (ok, _) =
            run_fcitx5_remote(&self.session_env, &["-s", im_name], Duration::from_secs(2))?;
        if !ok {
            return Err(format!(
                "fcitx5-remote -s {im_name} failed or timed out (log: {})",
                self.daemon_log.display()
            ));
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut last_observed = String::from("<unknown>");
        while Instant::now() < deadline {
            self.check_health()?;
            let (n_ok, current) =
                run_fcitx5_remote(&self.session_env, &["-n"], Duration::from_millis(1000))?;
            if n_ok {
                if current == im_name {
                    return Ok(());
                }
                last_observed = current;
            }
            thread::sleep(Duration::from_millis(15));
        }

        Err(format!(
            "timed out switching fcitx5 IM to {im_name:?} (last observed: {last_observed:?}, log: {})",
            self.daemon_log.display()
        ))
    }

    fn check_health(&self) -> Result<(), String> {
        check_fcitx5_log_for_addon_errors(&self.daemon_log, self.cfg.enable_lotus)
    }

    fn shutdown(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[cfg(target_os = "linux")]
            {
                let pid = child.id() as libc::pid_t;
                unsafe {
                    libc::killpg(pid, libc::SIGTERM);
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    if let Ok(Some(_)) = child.try_wait() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Fcitx5Backend {
    fn drop(&mut self) {
        self.shutdown();
    }
}
