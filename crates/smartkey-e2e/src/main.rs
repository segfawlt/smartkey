#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("smartkey-e2e is supported on Linux only");
}

#[cfg(target_os = "linux")]
struct CliArgs {
    libsmartkey: Option<std::path::PathBuf>,
    dict_dir: std::path::PathBuf,
    enable_lotus: bool,
    keep_run_dir: bool,
    with_toolkits: bool,
    dry_run_stage: bool,
    filter: Option<String>,
}

#[cfg(target_os = "linux")]
fn run_cli(cli: CliArgs) -> Result<(), (i32, String)> {
    use smartkey_e2e::fcitx5::{Fcitx5Backend, Fcitx5Config};
    use smartkey_e2e::fs_guard::ManagedRunRoot;
    use smartkey_e2e::scenarios::{
        run_all_scenarios, run_ctrl_s_preflight, scenario_enabled, ScenarioRunConfig, CORE_SCENARIOS,
    };
    use smartkey_e2e::session::{render_test_niri_kdl, CageNiriSession};
    use smartkey_e2e::traits::{build_clean_base_env, DesktopSession, ImBackend, ImKind};
    use smartkey_e2e::wayland_probe::{TextInputV3Probe, UnixJsonlProbeServer};
    use smartkey_e2e::wayland_vk::{WaylandVkInjector, EVDEV_BACKSPACE, EVDEV_KEY_S, MOD_CTRL};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::Duration;

    let run = ManagedRunRoot::create(cli.keep_run_dir).map_err(|e| (1, format!("error: {e}")))?;

    if cli.dry_run_stage {
        let lib_path = cli
            .libsmartkey
            .unwrap_or_else(|| PathBuf::from("/usr/lib/fcitx5/libsmartkey.so"));
        let _im = Fcitx5Backend::prepare(
            &run,
            Fcitx5Config {
                libsmartkey_so: lib_path,
                dict_src_dir: cli.dict_dir,
                enable_lotus: cli.enable_lotus,
                trace_log: true,
            },
        )
        .map_err(|e| (1, format!("dry-run stage failed: {e}")))?;
        std::fs::write(run.root.join("test-niri.kdl"), render_test_niri_kdl())
            .map_err(|e| (1, format!("dry-run niri config write failed: {e}")))?;
        let host_env: BTreeMap<String, String> = std::env::vars().collect();
        let _clean = build_clean_base_env(
            &host_env,
            &run.home,
            &run.xdg_config,
            &run.xdg_data,
            &run.xdg_state,
            &run.dict_dir,
        );
        let active_count = CORE_SCENARIOS
            .iter()
            .filter(|s| {
                scenario_enabled(**s, ImKind::Fcitx5, cli.enable_lotus, cli.filter.as_deref())
            })
            .count();
        println!(
            "smartkey-e2e dry-run OK: staged {} scenario(s) in {} (with_toolkits={}, with_lotus={})",
            active_count,
            run.root.display(),
            cli.with_toolkits,
            cli.enable_lotus
        );
        return Ok(());
    }

    let Some(lib_path) = cli.libsmartkey else {
        return Err((2, "error: --addon-lib <path> is required".to_string()));
    };

    let mut im = Fcitx5Backend::prepare(
        &run,
        Fcitx5Config {
            libsmartkey_so: lib_path,
            dict_src_dir: cli.dict_dir,
            enable_lotus: cli.enable_lotus,
            trace_log: true,
        },
    )
    .map_err(|e| (1, format!("error preparing fcitx5: {e}")))?;

    let mut desktop = CageNiriSession::start(&run)
        .map_err(|e| (1, format!("error starting nested cage+niri session: {e}")))?;

    im.start(desktop.inner_env())
        .map_err(|e| (1, format!("error starting fcitx5: {e}")))?;

    let inner_sock = run.runtime_inner.join(desktop.wayland_display());
    let mut injector = WaylandVkInjector::connect(&inner_sock)
        .map_err(|e| (1, format!("error connecting WaylandVkInjector: {e}")))?;

    let app_id = "org.gnome.TextEditor";
    let mut probe = TextInputV3Probe::connect(&inner_sock, app_id)
        .map_err(|e| (1, format!("error connecting TextInputV3Probe: {e}")))?;

    desktop
        .focus_window(app_id, Duration::from_secs(5))
        .map_err(|e| (1, format!("error focusing probe window: {e}")))?;

    let toolkit_server = if cli.with_toolkits {
        let srv = UnixJsonlProbeServer::bind(&run.probe_sock)
            .map_err(|e| (1, format!("error binding toolkit socket: {e}")))?;
        println!("toolkit JSONL probe socket ready at {}", srv.path.display());
        Some(srv)
    } else {
        None
    };

    match run_ctrl_s_preflight(&mut injector, &mut probe, MOD_CTRL, EVDEV_KEY_S) {
        Ok(true) => println!("preflight Ctrl+S: PASS"),
        Ok(false) => println!("preflight Ctrl+S: XFAIL (niri#4808 modifier propagation)"),
        Err(e) => eprintln!("preflight Ctrl+S warning: {e}"),
    }

    let log_dir = im.log_dir.clone();
    let rules_path = im.rules_path.clone();
    let run_cfg = ScenarioRunConfig {
        im: ImKind::Fcitx5,
        lotus_enabled: cli.enable_lotus,
        filter: cli.filter.as_deref(),
        log_dir: &log_dir,
        rules_path: &rules_path,
        backspace_evdev: EVDEV_BACKSPACE,
    };
    let passed = run_all_scenarios(&run_cfg, &mut im, &mut injector, &mut probe)
        .map_err(|e| (1, format!("smartkey-e2e FAILED: {e}")))?;

    im.check_health()
        .map_err(|e| (1, format!("fcitx5 health check failed: {e}")))?;

    println!("smartkey-e2e: passed {} scenario(s)", passed.len());
    for id in passed {
        println!("  PASS {id}");
    }

    if let Some(srv) = toolkit_server {
        let mut ext_oracle = srv
            .accept_oracle_timeout(Duration::from_secs(10))
            .map_err(|e| (1, format!("toolkit oracle accept failed: {e}")))?;
        let ext_passed = run_all_scenarios(&run_cfg, &mut im, &mut injector, &mut ext_oracle)
            .map_err(|e| (1, format!("smartkey-e2e toolkit FAILED: {e}")))?;
        im.check_health()
            .map_err(|e| (1, format!("fcitx5 health check failed after toolkits: {e}")))?;
        println!(
            "smartkey-e2e toolkits: passed {} scenario(s)",
            ext_passed.len()
        );
        for id in ext_passed {
            println!("  PASS [toolkit] {id}");
        }
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn main() {
    use smartkey_e2e::scenarios::{scenario_enabled, CORE_SCENARIOS};
    use smartkey_e2e::traits::ImKind;
    use std::path::PathBuf;

    let mut libsmartkey: Option<PathBuf> = None;
    let mut dict_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|root| root.join("crates/smartkey-core/assets"))
        .unwrap_or_else(|| PathBuf::from("crates/smartkey-core/assets"));
    let mut enable_lotus = false;
    let mut keep_run_dir = false;
    let mut with_toolkits = false;
    let mut list_only = false;
    let mut dry_run_stage = false;
    let mut filter: Option<String> = None;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--addon-lib" | "--libsmartkey" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --addon-lib requires a path");
                    std::process::exit(2);
                };
                libsmartkey = Some(PathBuf::from(val));
            }
            "--dict-dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --dict-dir requires a path");
                    std::process::exit(2);
                };
                dict_dir = PathBuf::from(val);
            }
            "--with-lotus" | "--enable-lotus" => enable_lotus = true,
            "--keep-logs" | "--keep-run-dir" => keep_run_dir = true,
            "--with-toolkits" => with_toolkits = true,
            "--list-scenarios" => list_only = true,
            "--dry-run-stage" | "--self-test" => dry_run_stage = true,
            "--scenario" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --scenario requires a substring");
                    std::process::exit(2);
                };
                filter = Some(val.clone());
            }
            "--help" | "-h" => {
                println!(
                    "USAGE: smartkey-e2e [--addon-lib <path>] [--dict-dir <path>] \
                     [--dry-run-stage] [--with-lotus] [--with-toolkits] \
                     [--keep-logs] [--scenario <filter>] [--list-scenarios]"
                );
                return;
            }
            other => {
                eprintln!("unknown flag: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    if list_only {
        for s in CORE_SCENARIOS {
            if scenario_enabled(*s, ImKind::Fcitx5, enable_lotus, filter.as_deref()) {
                println!("{} [{:?}] - {}", s.id, s.tag, s.description);
            }
        }
        return;
    }

    let cli = CliArgs {
        libsmartkey,
        dict_dir,
        enable_lotus,
        keep_run_dir,
        with_toolkits,
        dry_run_stage,
        filter,
    };
    if let Err((code, msg)) = run_cli(cli) {
        eprintln!("{msg}");
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use smartkey_e2e::fcitx5::{
        check_fcitx5_log_for_errors, format_fcitx5_library_path, render_fcitx5_global_config,
        render_fcitx5_profile, render_lotus_conf, render_smartkey_addon_conf, stage_fcitx5_files,
        Fcitx5Config,
    };
    use smartkey_e2e::fs_guard::{ensure_owner_dir_0700, ManagedRunRoot};
    use smartkey_e2e::scenarios::{scenario_enabled, CORE_SCENARIOS};
    use smartkey_e2e::trace::{record_matches_ev_out, TraceCursor};
    use smartkey_e2e::traits::{
        build_clean_base_env, filter_scrubbed_env, validate_unix_socket_path, ContentPurpose,
        ImKind, ProbeCommand, ProbeSnapshot, ScenarioTag, UnsyncedPolicy,
        MAX_UNIX_SOCKET_PATH_BYTES, SCRUBBED_HOST_ENV_VARS,
    };
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        PathBuf::from(format!("/tmp/ske2e-ut-{tag}-{}-{id}", std::process::id()))
    }

    #[test]
    fn env_scrubber_strips_host_niri_and_wayland_vars_and_bounds_socket_path() {
        let mut host = BTreeMap::new();
        for key in SCRUBBED_HOST_ENV_VARS {
            host.insert((*key).to_string(), "host-leak".to_string());
        }
        host.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
        host.insert("UNLISTED_SECRET".to_string(), "drop-me".to_string());

        let filtered = filter_scrubbed_env(&host);
        for key in SCRUBBED_HOST_ENV_VARS {
            assert!(!filtered.contains_key(*key), "leaked host env var: {key}");
        }

        let clean = build_clean_base_env(
            &host,
            Path::new("/tmp/sk/h"),
            Path::new("/tmp/sk/c"),
            Path::new("/tmp/sk/d"),
            Path::new("/tmp/sk/s"),
            Path::new("/tmp/sk/dicts"),
        );
        for key in SCRUBBED_HOST_ENV_VARS {
            assert!(!clean.contains_key(*key), "clean env leaked host var: {key}");
        }
        assert!(!clean.contains_key("UNLISTED_SECRET"));
        assert_eq!(clean.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        assert_eq!(
            clean.get("XDG_DATA_DIRS").map(String::as_str),
            Some("/usr/local/share:/usr/share")
        );
        assert_eq!(
            clean.get("SMARTKEY_DICT_DIR").map(String::as_str),
            Some("/tmp/sk/dicts")
        );

        let ok_sock = PathBuf::from(format!("/tmp/{}.sock", "a".repeat(90)));
        assert!(ok_sock.to_string_lossy().len() < MAX_UNIX_SOCKET_PATH_BYTES);
        assert!(validate_unix_socket_path(&ok_sock).is_ok());

        let exact_limit_sock = PathBuf::from(format!("/tmp/{}.sock", "a".repeat(98)));
        assert_eq!(
            exact_limit_sock.to_string_lossy().len(),
            MAX_UNIX_SOCKET_PATH_BYTES
        );
        assert!(validate_unix_socket_path(&exact_limit_sock).is_err());
        assert!(validate_unix_socket_path(Path::new("")).is_err());
    }

    #[test]
    fn trace_cursor_reads_across_utc_date_rollover_and_branches_unsynced_policy() {
        let dir = unique_tmp_dir("trace-rollover");
        fs::create_dir_all(&dir).unwrap();

        let day1 = dir.join("trace-2026-12-24.jsonl");
        let day2 = dir.join("trace-2026-12-25.jsonl");
        fs::write(
            &day1,
            "{\"ev\":\"pre_key\",\"out\":\"direct_pass\",\"ch\":\"t\"}\n\
             {\"ev\":\"replace\",\"out\":\"delete_surround\",\"txt\":\"the \"}\n",
        )
        .unwrap();

        let mut cursor = TraceCursor::new();
        let batch1 = cursor.read_new_records(&dir);
        assert_eq!(batch1.len(), 2);
        assert!(record_matches_ev_out(&batch1[1], "replace", "delete_surround"));
        assert_eq!(cursor.last_file.as_deref(), Some("trace-2026-12-24.jsonl"));
        assert_eq!(cursor.lines_read, 2);

        fs::write(
            &day1,
            "{\"ev\":\"pre_key\",\"out\":\"direct_pass\",\"ch\":\"t\"}\n\
             {\"ev\":\"replace\",\"out\":\"delete_surround\",\"txt\":\"the \"}\n\
             {\"ev\":\"post_key\",\"out\":\"tracked\"}\n",
        )
        .unwrap();
        fs::write(
            &day2,
            "{\"ev\":\"surround\",\"out\":\"synced\",\"sync\":1}\n\
             {\"ev\":\"delayed_flush\",\"out\":\"committed\",\"txt\":\"the \"}\n",
        )
        .unwrap();

        let batch2 = cursor.read_new_records(&dir);
        assert_eq!(batch2.len(), 3);
        assert!(record_matches_ev_out(&batch2[0], "post_key", "tracked"));
        assert!(record_matches_ev_out(&batch2[1], "surround", "synced"));
        assert!(record_matches_ev_out(&batch2[2], "delayed_flush", "committed"));
        assert_eq!(cursor.last_file.as_deref(), Some("trace-2026-12-25.jsonl"));
        assert_eq!(cursor.lines_read, 2);
        assert!(cursor.read_new_records(&dir).is_empty());

        assert_eq!(
            ImKind::Fcitx5.unsynced_policy(),
            UnsyncedPolicy::Fcitx5Fallback
        );
        assert_eq!(ImKind::Fcitx5.expected_unsynced_teh(), "the ");
        assert_eq!(ImKind::Ibus.unsynced_policy(), UnsyncedPolicy::IbusBypass);
        assert_eq!(ImKind::Ibus.expected_unsynced_teh(), "teh ");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owner_dir_0700_enforces_mode_and_rejects_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let base = unique_tmp_dir("dir0700");
        let loose = base.join("loose");
        fs::create_dir_all(&loose).unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).unwrap();

        ensure_owner_dir_0700(&loose).unwrap();
        let mode = fs::metadata(&loose).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let target = base.join("real_target");
        fs::create_dir_all(&target).unwrap();
        let link = base.join("symlink_dir");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(
            ensure_owner_dir_0700(&link).is_err(),
            "O_NOFOLLOW must reject symlink directory"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fcitx5_staging_strips_so_and_writes_lotus_and_trace_config() {
        assert_eq!(
            format_fcitx5_library_path(Path::new("/tmp/lib/libsmartkey.so")),
            "/tmp/lib/libsmartkey"
        );
        let addon_conf = render_smartkey_addon_conf(Path::new("/tmp/lib/libsmartkey.so"));
        assert!(addon_conf.contains("Library=/tmp/lib/libsmartkey\n"));
        assert!(!addon_conf.contains("libsmartkey.so"));

        let profile = render_fcitx5_profile(true);
        assert!(profile.contains("DefaultIM=keyboard-us"));
        assert!(profile.contains("Name=keyboard-us"));
        assert!(profile.contains("Name=lotus"));
        let global_cfg = render_fcitx5_global_config();
        assert!(global_cfg.contains("0=Alt+Z"));
        assert!(global_cfg.contains("ShareInputState=All"));
        assert!(render_lotus_conf().contains("PreferVirtualKeyboard=True"));

        let run = ManagedRunRoot::create(false).unwrap();
        let fake_dicts = unique_tmp_dir("fake-dicts");
        fs::create_dir_all(&fake_dicts).unwrap();
        fs::write(fake_dicts.join("en_lexicon.skdict"), b"EN").unwrap();
        fs::write(fake_dicts.join("vi_lexicon.skdict"), b"VI").unwrap();

        let log_dir = stage_fcitx5_files(
            &run,
            &Fcitx5Config {
                libsmartkey_so: PathBuf::from("/tmp/lib/libsmartkey.so"),
                dict_src_dir: fake_dicts.clone(),
                enable_lotus: true,
                trace_log: true,
            },
        )
        .unwrap();

        assert!(log_dir.exists());
        assert!(run.dict_dir.join("en.skdict").is_file());
        assert!(run.dict_dir.join("vi.skdict").is_file());
        let rules = fs::read_to_string(run.xdg_config.join("smartkey/rules.toml")).unwrap();
        assert!(rules.contains("[diagnostics]"));
        assert!(rules.contains("trace_log = true"));

        let bad_log = run.root.join("fcitx5.log");
        fs::write(&bad_log, "E2026 Failed to load addon smartkey: missing symbol\n").unwrap();
        assert!(check_fcitx5_log_for_errors(&bad_log).is_err());

        let _ = fs::remove_dir_all(&fake_dicts);
    }

    #[test]
    fn fcitx5_log_scanner_catches_lotus_load_failure() {
        use smartkey_e2e::fcitx5::check_fcitx5_log_for_addon_errors;

        let dir = unique_tmp_dir("lotus-log");
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("fcitx5.log");

        fs::write(
            &log_path,
            "E2026 Failed to load addon lotus: missing liblotus.so\n",
        )
        .unwrap();
        assert!(check_fcitx5_log_for_addon_errors(&log_path, false).is_ok());
        assert!(check_fcitx5_log_for_addon_errors(&log_path, true).is_err());

        fs::write(
            &log_path,
            "E2026 Failed to load addon: lotus: init failed\n",
        )
        .unwrap();
        assert!(check_fcitx5_log_for_addon_errors(&log_path, false).is_ok());
        assert!(check_fcitx5_log_for_addon_errors(&log_path, true).is_err());

        fs::write(&log_path, "E2026 Cannot load library liblotus.so\n").unwrap();
        assert!(check_fcitx5_log_for_addon_errors(&log_path, false).is_err());
        assert!(check_fcitx5_log_for_addon_errors(&log_path, true).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_all_scenarios_switches_im_between_common_core_and_vi_lotus() {
        use smartkey_e2e::scenarios::{run_all_scenarios, ScenarioRunConfig};
        use smartkey_e2e::traits::{ImBackend, KeyChord, KeyInjector, ProbeOracle};
        use std::time::Duration;

        struct MockIm {
            switched: Vec<String>,
        }
        impl ImBackend for MockIm {
            fn kind(&self) -> ImKind {
                ImKind::Fcitx5
            }
            fn start(&mut self, _env: &BTreeMap<String, String>) -> Result<(), String> {
                Ok(())
            }
            fn switch_im(&mut self, im_name: &str) -> Result<(), String> {
                self.switched.push(im_name.to_string());
                Ok(())
            }
            fn check_health(&self) -> Result<(), String> {
                Ok(())
            }
            fn shutdown(&mut self) {}
        }

        #[derive(Clone)]
        struct SharedProbeState {
            text: String,
            purpose: ContentPurpose,
            surrounding_enabled: bool,
            drop_delete_surrounding: bool,
        }

        struct MockInjector {
            state: std::rc::Rc<std::cell::RefCell<SharedProbeState>>,
            trace_file: PathBuf,
        }
        impl KeyInjector for MockInjector {
            fn send_chord(&mut self, chord: KeyChord) -> Result<(), String> {
                if chord.evdev_key == 14 {
                    self.state.borrow_mut().text.pop();
                }
                Ok(())
            }
            fn type_ascii(&mut self, s: &str, _inter_key_ms: u64) -> Result<(), String> {
                let (purpose, drop_delete) = {
                    let mut st = self.state.borrow_mut();
                    st.text.push_str(s);
                    let next = if st.purpose == ContentPurpose::Normal {
                        match st.text.as_str() {
                            "teh " => Some("the "),
                            "tieengs vieetj " => Some("tiếng việt "),
                            "ttieengs hoagfn " => Some("tiếng hoàng "),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(rep) = next {
                        st.text.clear();
                        st.text.push_str(rep);
                    }
                    (st.purpose, st.drop_delete_surrounding)
                };
                if purpose == ContentPurpose::Normal {
                    use std::io::Write;
                    let mut f = fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&self.trace_file)
                        .unwrap();
                    writeln!(f, "{{\"ev\":\"pre_key\",\"out\":\"direct_pass\"}}").unwrap();
                    if drop_delete {
                        writeln!(
                            f,
                            "{{\"ev\":\"surround\",\"out\":\"dropped_delete_untrusted\"}}"
                        )
                        .unwrap();
                    } else {
                        writeln!(
                            f,
                            "{{\"ev\":\"replace\",\"out\":\"delete_surround\",\"txt\":\"the \"}}"
                        )
                        .unwrap();
                    }
                }
                Ok(())
            }
            fn reset_modifiers(&mut self) -> Result<(), String> {
                Ok(())
            }
        }

        struct MockProbe {
            state: std::rc::Rc<std::cell::RefCell<SharedProbeState>>,
        }
        impl ProbeOracle for MockProbe {
            fn snapshot(&mut self) -> Result<ProbeSnapshot, String> {
                let st = self.state.borrow();
                let cursor_chars = st.text.chars().count();
                Ok(ProbeSnapshot {
                    text: st.text.clone(),
                    cursor_chars,
                    anchor_chars: cursor_chars,
                    focused: true,
                    purpose: st.purpose,
                    drop_delete_surrounding: st.drop_delete_surrounding,
                    surrounding_enabled: st.surrounding_enabled,
                    last_ctrl_s_seen: false,
                })
            }
            fn reset(
                &mut self,
                text: &str,
                purpose: ContentPurpose,
                surrounding_enabled: bool,
                drop_delete_surrounding: bool,
            ) -> Result<(), String> {
                let mut st = self.state.borrow_mut();
                st.text = text.to_string();
                st.purpose = purpose;
                st.surrounding_enabled = surrounding_enabled;
                st.drop_delete_surrounding = drop_delete_surrounding;
                Ok(())
            }
            fn move_cursor(&mut self, _cursor_chars: usize) -> Result<(), String> {
                Ok(())
            }
            fn pump(&mut self, _timeout: Duration) -> Result<(), String> {
                Ok(())
            }
        }

        let dir = unique_tmp_dir("rf-l3");
        fs::create_dir_all(&dir).unwrap();
        let rules_path = dir.join("rules.toml");
        fs::write(&rules_path, "enabled = true\n").unwrap();
        let trace_file = dir.join("trace-2026-12-27.jsonl");
        fs::write(
            &trace_file,
            "{\"ev\":\"pre_key\",\"out\":\"direct_pass\"}\n\
             {\"ev\":\"replace\",\"out\":\"delete_surround\",\"txt\":\"the \"}\n",
        )
        .unwrap();

        let shared = std::rc::Rc::new(std::cell::RefCell::new(SharedProbeState {
            text: String::new(),
            purpose: ContentPurpose::Normal,
            surrounding_enabled: true,
            drop_delete_surrounding: false,
        }));
        let mut im = MockIm { switched: vec![] };
        let mut trace_inj = MockInjector {
            state: shared.clone(),
            trace_file,
        };
        let mut probe = MockProbe { state: shared };

        // 1. CommonCore scenario switches to keyboard-us.
        let cfg_en = ScenarioRunConfig {
            im: ImKind::Fcitx5,
            lotus_enabled: true,
            filter: Some("en_autocorrect_surround_sync"),
            log_dir: &dir,
            rules_path: &rules_path,
            backspace_evdev: 14,
        };
        let passed_en = run_all_scenarios(&cfg_en, &mut im, &mut trace_inj, &mut probe).unwrap();
        assert_eq!(passed_en, vec!["en_autocorrect_surround_sync"]);
        assert_eq!(im.switched, vec!["keyboard-us"]);

        // 2. ViLotus scenario switches to lotus.
        let cfg_vi = ScenarioRunConfig {
            im: ImKind::Fcitx5,
            lotus_enabled: true,
            filter: Some("vi_lotus"),
            log_dir: &dir,
            rules_path: &rules_path,
            backspace_evdev: 14,
        };
        let passed_vi = run_all_scenarios(&cfg_vi, &mut im, &mut trace_inj, &mut probe).unwrap();
        assert_eq!(passed_vi, vec!["vi_lotus_bilingual_and_echo_bs"]);
        assert_eq!(im.switched, vec!["keyboard-us", "lotus"]);

        // 3. Single run_all_scenarios call matching 2 consecutive CommonCore + ViLotus emits
        //    only ["keyboard-us", "lotus"] with zero duplicate consecutive switches.
        im.switched.clear();
        let cfg_single_pass = ScenarioRunConfig {
            im: ImKind::Fcitx5,
            lotus_enabled: true,
            filter: Some("b"),
            log_dir: &dir,
            rules_path: &rules_path,
            backspace_evdev: 14,
        };
        let passed_single =
            run_all_scenarios(&cfg_single_pass, &mut im, &mut trace_inj, &mut probe).unwrap();
        assert_eq!(
            passed_single,
            vec![
                "canvas_drop_delete_circuit_breaker",
                "bypass_password_and_terminal",
                "vi_lotus_bilingual_and_echo_bs",
            ]
        );
        assert_eq!(im.switched, vec!["keyboard-us", "lotus"]);
        assert!(im.switched.windows(2).all(|w| w[0] != w[1]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn jsonl_probe_oracle_live_unix_socket_roundtrip_and_scenario_tags() {
        use smartkey_e2e::wayland_probe::{UnixJsonlProbeClient, UnixJsonlProbeServer};
        use std::io::Write;

        let base = unique_tmp_dir("sock");
        fs::create_dir_all(&base).unwrap();
        let sock = base.join("probe.sock");
        let server = UnixJsonlProbeServer::bind(&sock).unwrap();

        let sock_client = sock.clone();
        let handle = std::thread::spawn(move || {
            let mut client = UnixJsonlProbeClient::connect(&sock_client).unwrap();
            client
                .send(&ProbeCommand::Reset {
                    text: "teh ".to_string(),
                    purpose: ContentPurpose::Password,
                    surrounding_enabled: true,
                    drop_delete_surrounding: true,
                })
                .unwrap()
        });

        let (received_cmd, mut stream) = server.accept_one().unwrap();
        assert_eq!(
            received_cmd,
            ProbeCommand::Reset {
                text: "teh ".to_string(),
                purpose: ContentPurpose::Password,
                surrounding_enabled: true,
                drop_delete_surrounding: true,
            }
        );
        let reply = ProbeSnapshot {
            text: "teh ".to_string(),
            cursor_chars: 4,
            anchor_chars: 4,
            focused: true,
            purpose: ContentPurpose::Password,
            drop_delete_surrounding: true,
            surrounding_enabled: true,
            last_ctrl_s_seen: false,
        };
        writeln!(stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
        let snap = handle.join().unwrap();
        assert_eq!(snap, reply);

        assert_eq!(CORE_SCENARIOS.len(), 8);
        let vi = CORE_SCENARIOS
            .iter()
            .find(|s| s.tag == ScenarioTag::ViLotus)
            .unwrap();
        assert!(scenario_enabled(*vi, ImKind::Fcitx5, true, None));
        assert!(!scenario_enabled(*vi, ImKind::Fcitx5, false, None));
        assert!(!scenario_enabled(*vi, ImKind::Ibus, true, None));

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_run_root_cleans_up_on_err_return() {
        let captured = std::cell::RefCell::new(None);
        let res: Result<(), (i32, String)> = (|| {
            let run = ManagedRunRoot::create(false).map_err(|e| (1, e))?;
            *captured.borrow_mut() = Some(run.root.clone());
            assert!(run.root.exists());
            Err((1, "simulated failure".to_string()))
        })();
        assert_eq!(res.unwrap_err().0, 1);
        let root = captured.into_inner().expect("captured root path");
        assert!(
            !root.exists(),
            "ManagedRunRoot must remove {} when helper returns Err",
            root.display()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_jsonl_probe_oracle_roundtrips_probe_oracle_methods() {
        use smartkey_e2e::traits::ProbeOracle;
        use smartkey_e2e::wayland_probe::UnixJsonlProbeServer;
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let base = unique_tmp_dir("ext-oracle");
        fs::create_dir_all(&base).unwrap();
        let sock = base.join("probe.sock");
        let server = UnixJsonlProbeServer::bind(&sock).unwrap();

        let sock_client = sock.clone();
        let mock_app = std::thread::spawn(move || {
            let stream = UnixStream::connect(&sock_client).unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut text = String::new();
            let mut cursor_chars = 0usize;
            let mut purpose = ContentPurpose::Normal;
            let mut surrounding_enabled = true;
            let mut drop_delete_surrounding = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let cmd: ProbeCommand = serde_json::from_str(&line).unwrap();
                match cmd {
                    ProbeCommand::Reset {
                        text: t,
                        purpose: p,
                        surrounding_enabled: se,
                        drop_delete_surrounding: dd,
                    } => {
                        text = t;
                        cursor_chars = text.chars().count();
                        purpose = p;
                        surrounding_enabled = se;
                        drop_delete_surrounding = dd;
                    }
                    ProbeCommand::SetCursor { cursor_chars: c } => {
                        cursor_chars = c.min(text.chars().count());
                    }
                    ProbeCommand::Snapshot => {}
                    ProbeCommand::Quit => break,
                    _ => {}
                }
                let snap = ProbeSnapshot {
                    text: text.clone(),
                    cursor_chars,
                    anchor_chars: cursor_chars,
                    focused: true,
                    purpose,
                    drop_delete_surrounding,
                    surrounding_enabled,
                    last_ctrl_s_seen: false,
                };
                writeln!(writer, "{}", serde_json::to_string(&snap).unwrap()).unwrap();
                writer.flush().unwrap();
            }
        });

        let mut oracle = server
            .accept_oracle_timeout(Duration::from_secs(5))
            .unwrap();
        oracle
            .reset("the ", ContentPurpose::Normal, true, false)
            .unwrap();
        oracle.move_cursor(1).unwrap();
        oracle.pump(Duration::from_millis(20)).unwrap();
        let snap = oracle.snapshot().unwrap();
        assert_eq!(snap.text, "the ");
        assert_eq!(snap.cursor_chars, 1);
        assert!(snap.focused);
        drop(oracle);
        mock_app.join().unwrap();

        let _ = fs::remove_dir_all(&base);
    }
}
