//! Isolated nested `cage -d` and `niri` desktop session with dedicated `dbus-daemon`,
//! `PR_SET_PDEATHSIG`, and process-group `killpg` teardown.
#![cfg(target_os = "linux")]

use crate::fs_guard::ManagedRunRoot;
use crate::traits::{build_clean_base_env, DesktopSession};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct ProcessGuard {
    label: &'static str,
    child: Option<Child>,
}

impl ProcessGuard {
    fn spawn(label: &'static str, mut cmd: Command) -> Result<Self, String> {
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn {label}: {e}"))?;
        Ok(Self {
            label,
            child: Some(child),
        })
    }

    fn shutdown(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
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
        let _ = child.wait();
        let _ = self.label;
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn has_dri_render_node() -> bool {
    let Ok(rd) = fs::read_dir("/dev/dri") else {
        return false;
    };
    rd.filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().starts_with("renderD"))
}

fn wait_for_wayland_socket(runtime_dir: &Path, timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(rd) = fs::read_dir(runtime_dir) {
            let mut candidates: Vec<String> = rd
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with("wayland-") && !name.ends_with(".lock") {
                        Some(name)
                    } else {
                        None
                    }
                })
                .collect();
            candidates.sort();
            if let Some(sock) = candidates.into_iter().next() {
                if UnixStream::connect(runtime_dir.join(&sock)).is_ok() {
                    return Ok(sock);
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    Err(format!(
        "timed out waiting for Wayland socket in {}",
        runtime_dir.display()
    ))
}

fn wait_for_unix_socket(sock_path: &Path, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if sock_path.exists() && UnixStream::connect(sock_path).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(format!(
        "timed out waiting for Unix socket {}",
        sock_path.display()
    ))
}

fn wait_for_niri_socket(runtime_dir: &Path, timeout: Duration) -> Result<PathBuf, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(rd) = fs::read_dir(runtime_dir) {
            if let Some(sock) = rd.filter_map(Result::ok).map(|e| e.path()).find(|p| {
                p.file_name().is_some_and(|n| {
                    let s = n.to_string_lossy();
                    s.starts_with("niri.") && s.ends_with(".sock")
                })
            }) {
                if UnixStream::connect(&sock).is_ok() {
                    return Ok(sock);
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    Err(format!(
        "timed out waiting for NIRI_SOCKET in {}",
        runtime_dir.display()
    ))
}

pub fn render_test_niri_kdl() -> &'static str {
    "environment {\n\
       GTK_IM_MODULE null\n\
       QT_IM_MODULE null\n\
     }\n\
     input {\n\
       keyboard {\n\
         xkb {\n\
           layout \"us\"\n\
         }\n\
       }\n\
     }\n\
     layout {\n\
       gaps 0\n\
       center-focused-column \"never\"\n\
     }\n\
     animations {\n\
       off\n\
     }\n\
     hotkey-overlay {\n\
       skip-at-startup\n\
     }\n"
}

pub struct CageNiriSession {
    dbus: ProcessGuard,
    sink: ProcessGuard,
    niri: ProcessGuard,
    wayland_display: String,
    inner_env: BTreeMap<String, String>,
    niri_socket: PathBuf,
}

impl CageNiriSession {
    pub fn start(run: &ManagedRunRoot) -> Result<Self, String> {
        let host_env: BTreeMap<String, String> = std::env::vars().collect();
        let base_env = build_clean_base_env(
            &host_env,
            &run.home,
            &run.xdg_config,
            &run.xdg_data,
            &run.xdg_state,
            &run.dict_dir,
        );
        let software_gl = !has_dri_render_node();

        // 1. Dedicated isolated session D-Bus shared by `niri`, `fcitx5`, and `fcitx5-remote`.
        let dbus_addr = format!("unix:path={}", run.dbus_sock.display());
        let mut dbus_cmd = Command::new("dbus-daemon");
        dbus_cmd
            .env_clear()
            .envs(&base_env)
            .env("XDG_RUNTIME_DIR", &run.runtime_inner)
            .args([
                "--session",
                "--nofork",
                "--nopidfile",
                &format!("--address={dbus_addr}"),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let dbus = ProcessGuard::spawn("isolated-dbus-daemon", dbus_cmd)?;
        wait_for_unix_socket(&run.dbus_sock, Duration::from_secs(5))?;

        // 2. Outer headless `cage -d` sink in `runtime_sink`.
        let cage_log = File::create(run.root.join("cage.log"))
            .map_err(|e| format!("failed to create cage.log: {e}"))?;
        let mut sink_cmd = Command::new("cage");
        sink_cmd
            .env_clear()
            .envs(&base_env)
            .args(["-d", "--", "sleep", "3600"])
            .env("XDG_RUNTIME_DIR", &run.runtime_sink)
            .env("DBUS_SESSION_BUS_ADDRESS", &dbus_addr)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .env("LIBSEAT_BACKEND", "noop")
            .env("vblank_mode", "0")
            .stdout(Stdio::null())
            .stderr(Stdio::from(cage_log));
        if software_gl {
            sink_cmd
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .env("GALLIUM_DRIVER", "llvmpipe");
        }
        let sink = ProcessGuard::spawn("cage-headless-sink", sink_cmd)?;
        let outer_display = wait_for_wayland_socket(&run.runtime_sink, Duration::from_secs(8))?;

        // 3. Inner `/usr/bin/niri` nested via `winit` against outer headless `cage`.
        let kdl_path = run.root.join("test-niri.kdl");
        fs::write(&kdl_path, render_test_niri_kdl())
            .map_err(|e| format!("failed to write {}: {e}", kdl_path.display()))?;
        let niri_log = File::create(run.root.join("niri.log"))
            .map_err(|e| format!("failed to create niri.log: {e}"))?;

        let mut niri_cmd = Command::new("niri");
        niri_cmd
            .env_clear()
            .envs(&base_env)
            .arg("--config")
            .arg(&kdl_path)
            .env("XDG_RUNTIME_DIR", &run.runtime_inner)
            .env("WAYLAND_DISPLAY", format!("{}/{outer_display}", run.runtime_sink.display()))
            .env("DBUS_SESSION_BUS_ADDRESS", &dbus_addr)
            .env("EGL_PLATFORM", "wayland")
            .env("vblank_mode", "0")
            .stdout(Stdio::null())
            .stderr(Stdio::from(niri_log));
        if software_gl {
            niri_cmd
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .env("GALLIUM_DRIVER", "llvmpipe");
        }
        let niri = ProcessGuard::spawn("nested-niri", niri_cmd)?;
        let inner_display = wait_for_wayland_socket(&run.runtime_inner, Duration::from_secs(10))?;
        let niri_socket = wait_for_niri_socket(&run.runtime_inner, Duration::from_secs(10))?;

        let mut inner_env = base_env;
        inner_env.insert(
            "XDG_RUNTIME_DIR".to_string(),
            run.runtime_inner.display().to_string(),
        );
        inner_env.insert("WAYLAND_DISPLAY".to_string(), inner_display.clone());
        inner_env.insert("DBUS_SESSION_BUS_ADDRESS".to_string(), dbus_addr);
        inner_env.insert(
            "NIRI_SOCKET".to_string(),
            niri_socket.display().to_string(),
        );

        Ok(Self {
            dbus,
            sink,
            niri,
            wayland_display: inner_display,
            inner_env,
            niri_socket,
        })
    }
}

impl DesktopSession for CageNiriSession {
    fn wayland_display(&self) -> &str {
        &self.wayland_display
    }

    fn inner_env(&self) -> &BTreeMap<String, String> {
        &self.inner_env
    }

    fn focus_window(&mut self, app_id: &str, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let mut list_cmd = Command::new("niri");
            list_cmd
                .env_clear()
                .envs(&self.inner_env)
                .env("NIRI_SOCKET", &self.niri_socket)
                .args(["msg", "--json", "windows"]);
            if let Ok(output) = list_cmd.output() {
                if output.status.success() {
                    if let Ok(windows) =
                        serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout)
                    {
                        if let Some(id) = windows.iter().find_map(|w| {
                            (w.get("app_id").and_then(serde_json::Value::as_str) == Some(app_id))
                                .then(|| w.get("id").and_then(serde_json::Value::as_u64))
                                .flatten()
                        }) {
                            let mut focus_cmd = Command::new("niri");
                            focus_cmd
                                .env_clear()
                                .envs(&self.inner_env)
                                .env("NIRI_SOCKET", &self.niri_socket)
                                .args(["msg", "action", "focus-window", "--id", &id.to_string()]);
                            let _ = focus_cmd.status();

                            let mut check_cmd = Command::new("niri");
                            check_cmd
                                .env_clear()
                                .envs(&self.inner_env)
                                .env("NIRI_SOCKET", &self.niri_socket)
                                .args(["msg", "--json", "focused-window"]);
                            if let Ok(focused) = check_cmd.output() {
                                if focused.status.success() {
                                    if let Ok(val) =
                                        serde_json::from_slice::<serde_json::Value>(&focused.stdout)
                                    {
                                        if val.get("app_id").and_then(serde_json::Value::as_str)
                                            == Some(app_id)
                                        {
                                            return Ok(());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        Err(format!(
            "timed out focusing window app_id='{app_id}' via niri msg --json"
        ))
    }

    fn shutdown(&mut self) {
        self.niri.shutdown();
        self.sink.shutdown();
        self.dbus.shutdown();
    }
}

impl Drop for CageNiriSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}
