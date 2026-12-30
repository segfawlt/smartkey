mod activity;
mod app;
mod dictionary;
mod modals;
mod review;
mod settings;
mod sidebar;
mod theme;
mod types;

use smartkey_ui::ops;

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;

use crate::{default_config_dir, CliError, CliResult};

#[cfg(test)]
pub(crate) use app::App;

const AUTO_REFRESH: Duration = Duration::from_secs(4);

struct TerminalGuard {
    mouse_enabled: bool,
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.mouse_enabled {
            let _ = execute!(io::stdout(), DisableMouseCapture);
        }
        ratatui::restore();
    }
}

/// Entrypoint for `smartkey tui` / `smartkey ui`.
pub(crate) fn cmd_tui(args: &[String]) -> CliResult {
    let mut dir: Option<PathBuf> = None;
    let mut log_dir: Option<PathBuf> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => {
                print_tui_help();
                return Ok(());
            }
            "--dir" => {
                idx += 1;
                dir = Some(crate::parse_non_empty_path_arg("--dir", args.get(idx))?);
            }
            "--log-dir" => {
                idx += 1;
                log_dir = Some(crate::parse_non_empty_path_arg("--log-dir", args.get(idx))?);
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unknown argument for tui: {other:?} (see `smartkey tui --help`)"
                )));
            }
        }
        idx += 1;
    }

    if !io::stdout().is_terminal() {
        return Err(CliError::Runtime(
            "smartkey tui requires an interactive terminal (stdout is not a TTY)".to_string(),
        ));
    }

    let cfg_dir = dir.unwrap_or_else(default_config_dir);
    let resolved_log_dir = log_dir.unwrap_or_else(smartkey_core::default_state_log_dir);
    let mut app = app::App::new(cfg_dir, resolved_log_dir, crate::notify_fcitx5_reload);

    let mut terminal = ratatui::init();
    let mouse_enabled = execute!(io::stdout(), EnableMouseCapture).is_ok();
    let _guard = TerminalGuard { mouse_enabled };

    let mut last_refresh = Instant::now();
    loop {
        app.expire_toast();
        terminal
            .draw(|f| app.render(f))
            .map_err(|e| CliError::Runtime(format!("terminal draw failed: {e}")))?;

        if event::poll(Duration::from_millis(250))
            .map_err(|e| CliError::Runtime(format!("event poll failed: {e}")))?
        {
            match event::read().map_err(|e| CliError::Runtime(format!("event read failed: {e}")))? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if app.handle_key(key) {
                        break;
                    }
                }
                Event::Mouse(mouse) => app.handle_mouse(mouse),
                Event::Resize(w, h) => app.set_terminal_size(w, h),
                _ => {}
            }
        } else if last_refresh.elapsed() >= AUTO_REFRESH && app.is_idle() {
            app.refresh();
            last_refresh = Instant::now();
        }
    }

    Ok(())
}

fn print_tui_help() {
    println!(
        "\
SmartKey settings and activity (`smartkey tui`)

USAGE:
  smartkey tui [--dir <PATH>] [--log-dir <PATH>]

OPTIONS:
  --dir <PATH>       Config directory (default: ~/.config/smartkey)
  --log-dir <PATH>   Activity log directory (default: ~/.local/state/smartkey/logs)
  -h, --help         Show this help text

SCREENS:
  1 Activity     Recent fixes; press Enter on one to block it, keep it, or explain it
  2 Review       Learned rules and almost-learned fixes, plus session Recent changes
  3 Dictionary   Your words, fixes, snippets, blocked fixes, and Telex exceptions
  4 Settings     Correction, undo, Vietnamese, per-app, and logging options

KEYS:
  1-4 / Tab      Switch screen
  m              Toggle Activity list ↔ 2×2 split view
  gg / G / C-d u Vim navigation; v visual range select (Review / Dictionary)
  < > + - = z    Resize panes, adjust Inspect split, reset layout, or zoom
  u / Ctrl+r     Undo / Redo change
  ?              Keys for the current screen
  q / Ctrl+C     Quit"
    );
}

#[cfg(test)]
mod tests {
    use super::types::{
        ActivityFilter, ActivityLayout, ActivityPane, DictSection, Modal, ReviewTab, Screen,
        SettingsRow, SIDEBAR_WIDTH_DEFAULT, SPLIT_PCT_DEFAULT,
    };
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use smartkey_core::event_log::{current_epoch_ms, DiagnosticsConfig};
    use smartkey_core::{
        AppProfile, ConfidenceTier, DiagnosticEvent, EventLog, LangId, MatchKind, Preset,
        RuleOrigin, RuleStat, RuleStore,
    };

    use crate::load_rule_store_mut;
    use crate::load_rule_store_readonly;

    static NONCE: AtomicU64 = AtomicU64::new(1);
    static RELOADS: AtomicUsize = AtomicUsize::new(0);

    fn test_reload() -> bool {
        RELOADS.fetch_add(1, Ordering::SeqCst);
        true
    }

    struct Dirs {
        base: PathBuf,
        cfg: PathBuf,
        logs: PathBuf,
    }

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn dirs(name: &str) -> Dirs {
        let base = std::env::temp_dir().join(format!(
            "smartkey_tui_{name}_{}_{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let cfg = base.join("config");
        let logs = base.join("logs");
        fs::create_dir_all(&cfg).unwrap();
        fs::create_dir_all(&logs).unwrap();
        RuleStore::load_or_init(
            cfg.join("rules.toml"),
            cfg.join("learner_state.json"),
            Preset::Balanced,
        )
        .unwrap();
        Dirs { base, cfg, logs }
    }

    fn log_event_lang(logs: &Path, app: &str, lang: &str, ev: DiagnosticEvent) {
        let mut w = EventLog::new();
        w.set_dir(Some(logs.to_path_buf()));
        w.set_app(Some(app));
        w.record(&DiagnosticsConfig::default(), lang, &ev);
    }

    fn log_event(logs: &Path, app: &str, ev: DiagnosticEvent) {
        log_event_lang(logs, app, "en", ev);
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn press(app: &mut App, c: char) {
        app.handle_key(key(KeyCode::Char(c)));
    }

    fn type_text(app: &mut App, s: &str) {
        for c in s.chars() {
            press(app, c);
        }
    }

    fn store(d: &Dirs) -> RuleStore {
        load_rule_store_readonly(&d.cfg, Preset::Balanced)
            .unwrap()
            .0
    }

    fn screen_text(app: &App, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn tab_bar_is_visible_and_every_screen_renders_at_any_size() {
        let d = dirs("render");
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::AutocorrectApplied {
                typed: "teh".into(),
                applied: "the".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        let top = screen_text(&app, 110, 32);
        for label in [
            "1 Activity",
            "2 Review",
            "3 Dictionary",
            "4 Settings",
            "Updated",
            "Watching",
            "Mode",
        ] {
            assert!(top.contains(label), "sidebar missing {label}:\n{top}");
        }
        assert!(top.contains("╭"), "panels should be drawn as boxes:\n{top}");
        assert!(top.contains("Details"), "detail box missing:\n{top}");
        assert!(top.contains("teh → the"), "activity row missing:\n{top}");

        let compact = screen_text(&app, 60, 16);
        let first_line = compact.lines().next().unwrap();
        for label in ["1 Act", "2 Rev", "3 Dict", "4 Set"] {
            assert!(
                first_line.contains(label),
                "compact tab strip missing {label}: {first_line}"
            );
        }

        for (w, h) in [
            (110u16, 32u16),
            (80, 24),
            (60, 16),
            (40, 12),
            (24, 8),
            (10, 4),
        ] {
            for c in ['1', '2', '3', '4'] {
                press(&mut app, c);
                screen_text(&app, w, h);
                press(&mut app, '?');
                screen_text(&app, w, h);
                app.handle_key(key(KeyCode::Esc));
            }
        }
    }

    #[test]
    fn activity_row_actions_block_a_fix_and_undo_restores_it() {
        let d = dirs("activity");
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::AutocorrectApplied {
                typed: "coule".into(),
                applied: "could".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        let before = RELOADS.load(Ordering::SeqCst);
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        assert_eq!(app.activity.len(), 1);

        app.handle_key(key(KeyCode::Enter));
        let Some(Modal::Actions { items, .. }) = &app.modal else {
            panic!("expected action menu");
        };
        let keys: Vec<char> = items.iter().map(|i| i.key).collect();
        assert_eq!(keys, vec!['b', 'a', 'w', 'x', 'p']);

        press(&mut app, 'b');
        assert!(app.modal.is_none());
        assert!(store(&d)
            .compiled()
            .blocklist
            .contains(&("coule".to_string(), "could".to_string())));
        assert!(RELOADS.load(Ordering::SeqCst) > before);
        assert!(!app.undo_stack.is_empty());

        press(&mut app, 'u');
        assert!(!store(&d)
            .compiled()
            .blocklist
            .contains(&("coule".to_string(), "could".to_string())));
        assert!(app.undo_stack.is_empty());

        app.handle_key(key(KeyCode::Enter));
        press(&mut app, 'w');
        assert!(store(&d).compiled().personal_dict.contains("coule"));
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn activity_explain_toggle_search_and_filter() {
        let d = dirs("explain");
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::ManualBackspaceFix {
                orig: "mt".into(),
                fixed: "me".into(),
                outcome: "staged (1x)".into(),
                attempt_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        assert_eq!(app.activity[0].why, "you fixed it");
        assert_eq!(app.activity[0].note, "learning");

        press(&mut app, 'x');
        let Some(Modal::ExplainInput { input }) = &app.modal else {
            panic!("expected explain input");
        };
        assert_eq!(input, "mt");
        for _ in 0..2 {
            app.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut app, "teh");
        app.handle_key(key(KeyCode::Enter));
        let Some(Modal::Info { lines, .. }) = &app.modal else {
            panic!("expected explain result");
        };
        assert!(lines[0].contains("“the”"), "explain: {lines:?}");
        app.handle_key(key(KeyCode::Esc));

        press(&mut app, 'f');
        assert_eq!(app.activity_filter, ActivityFilter::Fixes);
        assert!(app.activity_view.is_empty());
        press(&mut app, 'f');
        assert_eq!(app.activity_view.len(), 1);

        press(&mut app, '/');
        type_text(&mut app, "zzz");
        assert!(app.activity_view.is_empty());
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.activity_view.len(), 1);

        press(&mut app, 'e');
        assert!(!store(&d).compiled().enabled);
        press(&mut app, 'u');
        assert!(store(&d).compiled().enabled);
    }

    #[test]
    fn review_split_inspect_actions_and_watching_moved_to_status() {
        let d = dirs("review");
        {
            let mut s = load_rule_store_mut(&d.cfg, Preset::Balanced).unwrap();
            s.add_user_personal_word(&LangId::en(), "zorblax").unwrap();
            s.set_user_correction(&LangId::en(), "dont", "don't")
                .unwrap();
            s.state_mut().rule_stats.insert(
                RuleStore::stat_key_word("en", "zorblax"),
                RuleStat {
                    origin: RuleOrigin::Untouched3x,
                    created_epoch_ms: current_epoch_ms(),
                    last_hit_epoch_ms: None,
                    hits: 0,
                },
            );
            let st = s.state_mut();
            st.staged_corrections.insert("en:al->all".into(), 2);
            st.staged_corrections.insert("en:abl->sable".into(), 1);
            st.staged_corrections.insert("en:dont->don't".into(), 3);
            st.untouched_unknowns.insert("en:hyprland".into(), 2);
            st.staged_personal_canonical
                .insert("en:hyprland".into(), "Hyprland".into());
            s.flush_state().unwrap();
        }
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        let titles: Vec<&str> = app.review.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["zorblax", "al → all", "Hyprland"]);
        assert_eq!(app.review_hidden, 1);
        assert!(app.review[0].detail.contains("never used since"));

        press(&mut app, '2');
        let rev_screen = screen_text(&app, 110, 32);
        assert!(rev_screen.contains("Inspect · Word (en)"), "{rev_screen}");
        assert!(rev_screen.contains("Actions"), "{rev_screen}");
        assert!(
            rev_screen.contains("Stays in en dictionary"),
            "{rev_screen}"
        );
        assert!(rev_screen.contains("Watching 1 staged"), "{rev_screen}");
        assert!(
            !rev_screen.contains("one-off typos are being"),
            "Watching note should live in Status, not Review:\n{rev_screen}"
        );

        press(&mut app, 'a');
        let s = store(&d);
        let (tier, ..) = s.classify_rule_confidence(&RuleStore::stat_key_word("en", "zorblax"));
        assert_eq!(tier, ConfidenceTier::Manual);
        assert_eq!(app.review.len(), 2);

        press(&mut app, 'a');
        assert_eq!(
            store(&d)
                .compiled()
                .corrections
                .get("al")
                .map(String::as_str),
            Some("all")
        );
        assert!(!store(&d)
            .state()
            .staged_corrections
            .contains_key("en:al->all"));

        press(&mut app, ' ');
        press(&mut app, 'D');
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        press(&mut app, 'y');
        assert!(!store(&d)
            .state()
            .untouched_unknowns
            .contains_key("en:hyprland"));
        assert!(app.review.is_empty());
    }

    #[test]
    fn recent_changes_history_and_multi_step_undo_redo() {
        let d = dirs("history");
        {
            let mut s = load_rule_store_mut(&d.cfg, Preset::Balanced).unwrap();
            s.add_user_personal_word(&LangId::en(), "zorblax").unwrap();
            s.state_mut().rule_stats.insert(
                RuleStore::stat_key_word("en", "zorblax"),
                RuleStat {
                    origin: RuleOrigin::Untouched3x,
                    created_epoch_ms: current_epoch_ms(),
                    last_hit_epoch_ms: None,
                    hits: 0,
                },
            );
            s.flush_state().unwrap();
        }
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);

        // 1. Add a word in Dictionary
        press(&mut app, '3');
        press(&mut app, 'n');
        type_text(&mut app, "Hyprland");
        app.handle_key(key(KeyCode::Enter));
        assert!(store(&d).compiled().personal_dict.contains("hyprland"));

        // 2. Keep a learned word in Review
        press(&mut app, '2');
        press(&mut app, 'a');
        let s = store(&d);
        let (tier, ..) = s.classify_rule_confidence(&RuleStore::stat_key_word("en", "zorblax"));
        assert_eq!(tier, ConfidenceTier::Manual);
        assert_eq!(app.history.len(), 2);

        // Switch to Recent changes tab and verify newest-first display + revert
        press(&mut app, 'l');
        assert_eq!(app.review_tab, ReviewTab::Changes);
        let changes_screen = screen_text(&app, 110, 32);
        assert!(changes_screen.contains("Kept"), "{changes_screen}");
        assert!(changes_screen.contains("Hyprland"), "{changes_screen}");

        // Revert Keep via Enter inside Recent changes
        app.handle_key(key(KeyCode::Enter));
        let (tier_after, ..) =
            store(&d).classify_rule_confidence(&RuleStore::stat_key_word("en", "zorblax"));
        assert_eq!(tier_after, ConfidenceTier::Suspect);

        // Reapply Keep via Ctrl+r
        app.handle_key(ctrl('r'));
        let (tier_redone, ..) =
            store(&d).classify_rule_confidence(&RuleStore::stat_key_word("en", "zorblax"));
        assert_eq!(tier_redone, ConfidenceTier::Manual);

        // Global undo twice restores initial state
        press(&mut app, 'h');
        assert_eq!(app.review_tab, ReviewTab::Queue);
        press(&mut app, 'u');
        press(&mut app, 'u');
        assert!(!store(&d).compiled().personal_dict.contains("hyprland"));
    }

    #[test]
    fn vim_motions_and_visual_mass_select_work_cleanly() {
        let d = dirs("vim_visual");
        {
            let mut s = load_rule_store_mut(&d.cfg, Preset::Balanced).unwrap();
            for word in ["alpha", "bravo", "charlie"] {
                s.add_user_personal_word(&LangId::en(), word).unwrap();
                s.state_mut().rule_stats.insert(
                    RuleStore::stat_key_word("en", word),
                    RuleStat {
                        origin: RuleOrigin::Untouched3x,
                        created_epoch_ms: current_epoch_ms(),
                        last_hit_epoch_ms: None,
                        hits: 0,
                    },
                );
            }
            s.flush_state().unwrap();
        }
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '2');
        assert_eq!(app.review.len(), 3);

        // Visual select first two rows and mark with Space
        press(&mut app, 'v');
        assert_eq!(app.visual_anchor, Some(0));
        press(&mut app, 'j');
        let vis_text = screen_text(&app, 110, 32);
        assert!(vis_text.contains("VISUAL · 2 selected"), "{vis_text}");
        press(&mut app, ' ');
        assert!(app.visual_anchor.is_none());
        assert_eq!(app.review_marked.len(), 2);

        // gg -> top, v + G -> batch remove all 3, u -> restore all 3
        press(&mut app, 'g');
        press(&mut app, 'g');
        assert_eq!(app.review_idx, 0);
        press(&mut app, 'v');
        press(&mut app, 'G');
        assert_eq!(app.review_idx, 2);
        press(&mut app, 'd');
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        press(&mut app, 'y');
        assert!(app.review.is_empty());

        // Safe no-op on empty list
        press(&mut app, 'v');
        assert!(app.visual_anchor.is_none());

        press(&mut app, 'u');
        assert_eq!(app.review.len(), 3);

        // Ctrl+h focuses sidebar, Ctrl+l returns to main
        app.handle_key(ctrl('h'));
        assert!(app.focus_sidebar);
        app.handle_key(ctrl('l'));
        assert!(!app.focus_sidebar);
    }

    #[test]
    fn keyboard_and_mouse_resize_and_clicks_work() {
        let d = dirs("resize_mouse");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        let initial_split = app.layout.split_pct;
        press(&mut app, '>');
        assert!(app.layout.split_pct > initial_split);
        press(&mut app, '2');
        press(&mut app, '+');
        assert!(app.layout.review_inspect_pct > 62);
        press(&mut app, '1');
        press(&mut app, '=');
        assert_eq!(app.layout.split_pct, SPLIT_PCT_DEFAULT);

        press(&mut app, 'z');
        let zoomed = screen_text(&app, 110, 32);
        assert!(zoomed.contains("[zoom]"), "{zoomed}");
        press(&mut app, 'z');

        let _ = screen_text(&app, 110, 32);
        let r = app.rects.get();
        // Mouse click on 3rd row in sidebar nav (Dictionary)
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.nav_inner.x + 2,
            row: r.nav_inner.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.screen, Screen::Dictionary);

        // Drag sidebar border wider
        let border_x = r.sidebar.right().saturating_sub(1);
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: border_x,
            row: r.sidebar.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: border_x + 6,
            row: r.sidebar.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: border_x + 6,
            row: r.sidebar.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.layout.sidebar_width, SIDEBAR_WIDTH_DEFAULT + 6);
    }

    #[test]
    fn dictionary_form_adds_fix_and_delete_can_be_undone() {
        let d = dirs("dict");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '3');
        app.handle_key(key(KeyCode::Right));
        assert_eq!(app.dict_section, DictSection::Fixes);

        press(&mut app, 'n');
        type_text(&mut app, "recieve");
        app.handle_key(key(KeyCode::Enter));
        let Some(Modal::Form(form)) = &app.modal else {
            panic!("form should stay open while Becomes is empty");
        };
        assert_eq!(form.focus, 1);
        type_text(&mut app, "receive");
        app.handle_key(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(
            store(&d)
                .compiled()
                .corrections
                .get("recieve")
                .map(String::as_str),
            Some("receive")
        );
        assert_eq!(app.dict_view.len(), 1);

        press(&mut app, 'd');
        assert!(!store(&d).compiled().corrections.contains_key("recieve"));
        press(&mut app, 'u');
        assert_eq!(
            store(&d)
                .compiled()
                .corrections
                .get("recieve")
                .map(String::as_str),
            Some("receive")
        );

        app.handle_key(key(KeyCode::Left));
        press(&mut app, 'n');
        type_text(&mut app, "Hyprland");
        app.handle_key(key(KeyCode::Enter));
        assert!(store(&d).compiled().personal_dict.contains("hyprland"));
        press(&mut app, '/');
        type_text(&mut app, "nomatch");
        assert!(app.dict_view.is_empty());
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.dict_view.len(), 1);
    }

    #[test]
    fn settings_change_values_and_app_modes() {
        let d = dirs("settings");
        log_event(
            &d.logs,
            "obsidian",
            DiagnosticEvent::AutocorrectApplied {
                typed: "teh".into(),
                applied: "the".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '4');
        let find = |app: &App, pred: &dyn Fn(&SettingsRow) -> bool| {
            app.settings_rows.iter().position(pred).unwrap()
        };

        app.settings_idx = find(
            &app,
            &|r| matches!(r, SettingsRow::Setting(s) if s.key == "settings.aggressiveness"),
        );
        app.handle_key(key(KeyCode::Right));
        assert_eq!(
            store(&d).get_setting("settings.aggressiveness").as_deref(),
            Some("aggressive")
        );

        app.settings_idx = find(
            &app,
            &|r| matches!(r, SettingsRow::Setting(s) if s.key == "settings.undo_window_ms"),
        );
        let before: u64 = store(&d)
            .get_setting("settings.undo_window_ms")
            .unwrap()
            .parse()
            .unwrap();
        app.handle_key(key(KeyCode::Right));
        let after: u64 = store(&d)
            .get_setting("settings.undo_window_ms")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(after, before + 500);
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "3000");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            store(&d).get_setting("settings.undo_window_ms").as_deref(),
            Some("3000")
        );

        app.settings_idx = find(
            &app,
            &|r| matches!(r, SettingsRow::App { app, .. } if app == "obsidian"),
        );
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        assert!(store(&d)
            .compiled()
            .app_profiles
            .bypass
            .contains("obsidian"));
        press(&mut app, 'u');
        assert!(!store(&d)
            .compiled()
            .app_profiles
            .bypass
            .contains("obsidian"));

        app.settings_idx = 0;
        app.handle_key(key(KeyCode::Up));
        assert!(!matches!(
            app.settings_rows[app.settings_idx],
            SettingsRow::Header(_)
        ));
    }

    #[test]
    fn sidebar_focus_switches_screens_and_letters_act_without_a_menu() {
        let d = dirs("sidebar");
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::AutocorrectApplied {
                typed: "coule".into(),
                applied: "could".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        assert!(!app.focus_sidebar);

        press(&mut app, 'w');
        assert!(app.modal.is_none());
        assert!(store(&d).compiled().personal_dict.contains("coule"));

        app.handle_key(key(KeyCode::Esc));
        assert!(app.focus_sidebar);
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.screen, Screen::Review);
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.screen, Screen::Settings);
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.screen, Screen::Activity);

        press(&mut app, 'e');
        assert!(
            store(&d).compiled().enabled,
            "main keys must be ignored while the sidebar has focus"
        );
        let side = screen_text(&app, 110, 32);
        assert!(side.contains("SmartKey"), "{side}");

        app.handle_key(key(KeyCode::Enter));
        assert!(!app.focus_sidebar);
        press(&mut app, '/');
        type_text(&mut app, "zzz");
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Esc));
        assert!(
            !app.focus_sidebar,
            "esc clears a pending search before it leaves the window"
        );
        assert!(app.activity_search.is_empty());
        app.handle_key(key(KeyCode::Esc));
        assert!(app.focus_sidebar);
    }

    #[test]
    fn broken_rules_toml_shows_banner_and_blocks_changes() {
        let d = dirs("parse_lock");
        let corrupt = "enabled = [broken toml\n";
        fs::write(d.cfg.join("rules.toml"), corrupt).unwrap();
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        assert!(app.parse_locked);
        let screen = screen_text(&app, 110, 32);
        assert!(
            screen.contains("changes are blocked"),
            "banner missing:\n{screen}"
        );

        press(&mut app, 'e');
        assert!(app.toast.as_ref().is_some_and(|t| t.error));
        assert_eq!(
            fs::read_to_string(d.cfg.join("rules.toml")).unwrap(),
            corrupt
        );
    }

    #[test]
    fn warnings_render_at_bottom_not_top() {
        let d = dirs("bottom_warn");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        app.fcitx5_running = true;
        app.ibus_running = false;
        app.lotus_installed = true;
        app.env_warnings = vec!["XMODIFIERS test warn".into()];

        let act = screen_text(&app, 110, 32);
        let act_lines: Vec<&str> = act.lines().collect();
        assert!(
            act_lines[0].starts_with('╭'),
            "top row should be flat box border:\n{act}"
        );
        assert!(
            act_lines[act_lines.len() - 2].contains("XMODIFIERS test warn"),
            "env warning should render on bottom idle row:\n{act}"
        );

        press(&mut app, '2');
        let rev = screen_text(&app, 110, 32);
        let rev_lines: Vec<&str> = rev.lines().collect();
        assert_eq!(
            rev_lines[0].chars().next(),
            Some('╭'),
            "Review top border should match Activity"
        );
        assert!(
            rev_lines[rev_lines.len() - 2].contains("XMODIFIERS test warn"),
            "env warning should stay visible on Review:\n{rev}"
        );

        app.set_status("Transient status toast");
        let toasted = screen_text(&app, 110, 32);
        assert!(toasted.contains("Transient status toast"), "{toasted}");

        let d_bad = dirs("bottom_crit");
        fs::write(d_bad.cfg.join("rules.toml"), "enabled = [broken toml\n").unwrap();
        let mut bad_app = App::new(d_bad.cfg.clone(), d_bad.logs.clone(), test_reload);
        bad_app.fcitx5_running = true;
        bad_app.ibus_running = false;
        bad_app.lotus_installed = true;
        bad_app.env_warnings.clear();
        let bad_screen = screen_text(&bad_app, 110, 32);
        let bad_lines: Vec<&str> = bad_screen.lines().collect();
        assert!(
            bad_lines[0].starts_with('╭'),
            "critical banner must sit at bottom, not top:\n{bad_screen}"
        );
        assert!(
            bad_lines[bad_lines.len() - 3..]
                .join("\n")
                .contains("changes are blocked"),
            "critical banner missing near bottom:\n{bad_screen}"
        );

        // Headless/clean host with neither Fcitx5 nor IBus running emits two bottom banners
        // while keeping the top border intact.
        bad_app.fcitx5_running = false;
        bad_app.ibus_running = false;
        let headless_screen = screen_text(&bad_app, 110, 32);
        let headless_lines: Vec<&str> = headless_screen.lines().collect();
        assert!(
            headless_lines[0].starts_with('╭'),
            "critical banner must sit at bottom on headless hosts too:\n{headless_screen}"
        );
        let bottom_four = headless_lines[headless_lines.len() - 4..].join("\n");
        assert!(
            bottom_four.contains("changes are blocked")
                && bottom_four.contains("Fcitx5 is not running"),
            "both banners missing near bottom on headless host:\n{headless_screen}"
        );
    }

    #[test]
    fn activity_hides_app_bypass_by_default_and_exposes_apps_filter() {
        let d = dirs("app_bypass_filter");
        log_event(
            &d.logs,
            "antigravity",
            DiagnosticEvent::AutocorrectApplied {
                typed: "teh".into(),
                applied: "the".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        log_event(
            &d.logs,
            "com.mitchellh.ghostty",
            DiagnosticEvent::AppBypass {
                app: "com.mitchellh.ghostty".into(),
                profile: AppProfile::Bypass,
                reason: "capability:terminal".into(),
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        assert_eq!(app.activity_filter, ActivityFilter::All);
        assert_eq!(app.activity_view.len(), 1);
        assert!(app
            .selected_activity()
            .unwrap()
            .change
            .contains("teh → the"));

        let default_screen = screen_text(&app, 110, 32);
        assert!(
            !default_screen.contains("SmartKey off here"),
            "default view should hide AppBypass rows:\n{default_screen}"
        );

        // Cycle: Fixes -> ByHand -> Missed -> Apps
        for _ in 0..4 {
            press(&mut app, 'f');
        }
        assert_eq!(app.activity_filter, ActivityFilter::Apps);
        assert_eq!(app.activity_view.len(), 1);
        assert_eq!(
            app.selected_activity().unwrap().change,
            "com.mitchellh.ghostty"
        );
    }

    #[test]
    fn activity_split_mode_buckets_navigates_actions_and_zooms() {
        let d = dirs("activity_split");
        log_event(
            &d.logs,
            "antigravity",
            DiagnosticEvent::AutocorrectApplied {
                typed: "teh".into(),
                applied: "the".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        log_event_lang(
            &d.logs,
            "antigravity",
            "vi",
            DiagnosticEvent::AutocorrectApplied {
                typed: "hocj".into(),
                applied: "học".into(),
                kind: MatchKind::VietnameseTelexRescue,
                total_count: 1,
            },
        );
        log_event(
            &d.logs,
            "antigravity",
            DiagnosticEvent::ManualBackspaceFix {
                orig: "wrng".into(),
                fixed: "wrong".into(),
                outcome: "staged".into(),
                attempt_count: 1,
            },
        );
        log_event(
            &d.logs,
            "antigravity",
            DiagnosticEvent::RuleLearned {
                rule: "en:teh->the".into(),
                stage: "graduated_2x".into(),
                previous: None,
            },
        );
        log_event(
            &d.logs,
            "com.mitchellh.ghostty",
            DiagnosticEvent::AppBypass {
                app: "com.mitchellh.ghostty".into(),
                profile: AppProfile::Bypass,
                reason: "capability:terminal".into(),
            },
        );

        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, 'm');
        assert_eq!(app.activity_layout, ActivityLayout::Split);
        assert_eq!(app.split_views.each_ref().map(|v| v.len()), [1, 1, 1, 1]);

        let grid = screen_text(&app, 110, 32);
        for title in [
            "Auto-fixes (1)",
            "Telex / VI (1)",
            "Edits & undos (1)",
            "Learning & missed (1)",
        ] {
            assert!(grid.contains(title), "missing {title}:\n{grid}");
        }

        // Navigate quadrants with l (Telex), J (Learning), ] (wrap to AutoFixes)
        press(&mut app, 'l');
        assert_eq!(app.activity_pane, ActivityPane::Telex);
        assert_eq!(app.selected_activity().unwrap().change, "hocj → học");

        app.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(app.modal, Some(Modal::Actions { ref title, .. }) if title == "hocj → học")
        );
        app.handle_key(key(KeyCode::Esc));

        press(&mut app, 'J');
        assert_eq!(app.activity_pane, ActivityPane::Learning);

        // Zoom focused quadrant cleanly and test narrow single-pane fallback
        press(&mut app, 'z');
        let zoomed = screen_text(&app, 110, 32);
        assert!(zoomed.contains("[zoom]"), "{zoomed}");
        press(&mut app, 'z');

        let narrow = screen_text(&app, 62, 18);
        assert!(narrow.contains("4/4"), "{narrow}");

        // Mouse click inside top-left box switches back to AutoFixes
        let _ = screen_text(&app, 110, 32);
        let r = app.rects.get();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.split_boxes[0].x + 2,
            row: r.split_boxes[0].y + 1,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.activity_pane, ActivityPane::AutoFixes);
    }

    #[test]
    fn cmd_args_help_and_unknown_flag() {
        assert!(cmd_tui(&["--help".to_string()]).is_ok());
        assert!(matches!(
            cmd_tui(&["--bogus".to_string()]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            cmd_tui(&["--dir".to_string()]),
            Err(CliError::Usage(_))
        ));
    }

    fn click_at(app: &mut App, col: u16, row: u16) {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    fn buffer_slice(app: &App, w: u16, h: u16, rect: ratatui::layout::Rect) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer();
        let mut s = String::new();
        for x in rect.x..rect.right() {
            s.push_str(buf[(x, rect.y)].symbol());
        }
        s
    }

    #[test]
    fn undersized_window_blocks_mutating_keys_and_modals() {
        let d = dirs("undersized");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        let small = screen_text(&app, 20, 6);
        assert!(small.contains("Window too small"), "{small}");
        assert!(app.undersized.get());

        // Mutating keys and modal openers are ignored while undersized.
        press(&mut app, '1');
        press(&mut app, 'e');
        press(&mut app, '?');
        press(&mut app, '4');
        assert!(store(&d).compiled().enabled);
        assert!(app.modal.is_none());
        assert_eq!(app.screen, Screen::Activity);

        // Even an already-open Confirm modal cannot be accepted while invisible.
        app.modal = Some(Modal::Confirm {
            prompt: "Disable?".into(),
            kind: crate::tui::types::ChangeKind::Changed,
            ops: vec![crate::tui::types::StoreOp::SetSetting {
                key: "settings.enabled".into(),
                value: "false".into(),
            }],
            msg: "off".into(),
            clear_marks: false,
        });
        assert!(!app.handle_key(key(KeyCode::Char('y'))));
        assert!(!app.handle_key(key(KeyCode::Enter)));
        assert!(store(&d).compiled().enabled);

        // Only q / Ctrl+C exit.
        assert!(app.handle_key(key(KeyCode::Char('q'))));
        assert!(app.handle_key(ctrl('c')));

        // Enlarging restores normal key handling.
        app.modal = None;
        let _ = screen_text(&app, 80, 24);
        assert!(!app.undersized.get());
        press(&mut app, 'e');
        assert!(!store(&d).compiled().enabled);
    }

    #[test]
    fn refresh_preserves_selected_row_identity_and_pauses_in_visual_mode() {
        let d = dirs("anchor");
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::AutocorrectApplied {
                typed: "alpha".into(),
                applied: "beta".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::AutocorrectApplied {
                typed: "gamma".into(),
                applied: "delta".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 2,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, 'j');
        assert_eq!(app.selected_activity().unwrap().change, "alpha → beta");

        // Append a newer event and refresh: selection must stay on alpha -> beta.
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::AutocorrectApplied {
                typed: "eps".into(),
                applied: "zeta".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 3,
            },
        );
        app.refresh();
        assert_eq!(app.activity_idx, 2);
        assert_eq!(app.selected_activity().unwrap().change, "alpha → beta");

        // Review selection anchoring & visual-mode idle pause.
        {
            let mut s = load_rule_store_mut(&d.cfg, Preset::Balanced).unwrap();
            s.state_mut().staged_corrections.insert("en:brav->bravo".into(), 2);
            s.flush_state().unwrap();
        }
        app.refresh();
        press(&mut app, '2');
        let selected_id = app.review[0].id.clone();

        {
            let mut s = load_rule_store_mut(&d.cfg, Preset::Balanced).unwrap();
            s.add_user_personal_word(&LangId::en(), "aardvark").unwrap();
            s.state_mut().rule_stats.insert(
                RuleStore::stat_key_word("en", "aardvark"),
                RuleStat {
                    origin: RuleOrigin::Untouched3x,
                    created_epoch_ms: current_epoch_ms(),
                    last_hit_epoch_ms: None,
                    hits: 0,
                },
            );
            s.flush_state().unwrap();
        }
        app.refresh();
        assert_eq!(app.review_idx, 1);
        assert_eq!(app.review[app.review_idx].id, selected_id);

        press(&mut app, 'v');
        assert!(!app.is_idle(), "visual selection must pause auto-refresh");
    }

    #[test]
    fn toast_expires_after_ttl_and_clears_on_screen_switch() {
        let d = dirs("toast_ttl");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        app.env_warnings = vec!["XMODIFIERS test warn".into()];

        app.set_status("Reloaded from disk");
        let s1 = screen_text(&app, 110, 32);
        assert!(s1.contains("Reloaded from disk"));
        assert!(!s1.contains("XMODIFIERS test warn"));

        // Non-error status clears on screen switch, exposing env warning again.
        press(&mut app, '2');
        let s2 = screen_text(&app, 110, 32);
        assert!(!s2.contains("Reloaded from disk"));
        assert!(s2.contains("XMODIFIERS test warn"));

        // Status expires after TTL.
        app.set_status("Transient notice");
        app.expire_toast_at(std::time::Instant::now() + std::time::Duration::from_secs(5));
        assert!(app.toast.is_none());
        let s3 = screen_text(&app, 110, 32);
        assert!(s3.contains("XMODIFIERS test warn"));

        // Error toast survives screen switch until its longer TTL expires.
        app.set_error("Write failed");
        press(&mut app, '3');
        assert!(app.toast.is_some());
        app.expire_toast_at(std::time::Instant::now() + std::time::Duration::from_secs(9));
        assert!(app.toast.is_none());
    }

    #[test]
    fn mouse_tab_clicks_match_rendered_labels_across_layouts() {
        let d = dirs("mouse_tabs");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);

        // 1. Compact header at 60x16: click "3 Dict" -> Dictionary.
        let _ = screen_text(&app, 60, 16);
        let r = app.rects.get();
        assert_eq!(buffer_slice(&app, 60, 16, r.header_tabs[2]), " 3 Dict");
        click_at(&mut app, r.header_tabs[2].x + 2, r.header_tabs[2].y);
        assert_eq!(app.screen, Screen::Dictionary);

        // 2. Zoomed header at 110x32: click "3 Dictionary" / "4 Settings".
        press(&mut app, '1');
        press(&mut app, 'z');
        let _ = screen_text(&app, 110, 32);
        let rz = app.rects.get();
        assert_eq!(
            buffer_slice(&app, 110, 32, rz.header_tabs[2]),
            " 3 Dictionary"
        );
        click_at(&mut app, rz.header_tabs[2].x + 3, rz.header_tabs[2].y);
        assert_eq!(app.screen, Screen::Dictionary);
        click_at(&mut app, rz.header_tabs[3].x + 3, rz.header_tabs[3].y);
        assert_eq!(app.screen, Screen::Settings);
        press(&mut app, 'z');

        // 3. Ultra-compact 24x8 header shows all 4 tabs and clicks accurately.
        let u = screen_text(&app, 24, 8);
        let first = u.lines().next().unwrap();
        for tok in ["1Act", "2Rev", "3Dic", "4Set"] {
            assert!(first.contains(tok), "missing {tok} in 24-col header: {first}");
        }
        let ru = app.rects.get();
        click_at(&mut app, ru.header_tabs[1].x + 1, ru.header_tabs[1].y);
        assert_eq!(app.screen, Screen::Review);

        // 4. Review tabs at 110x32.
        let _ = screen_text(&app, 110, 32);
        let rr = app.rects.get();
        assert!(buffer_slice(&app, 110, 32, rr.review_tabs[0]).starts_with("Queue ("));
        assert!(buffer_slice(&app, 110, 32, rr.review_tabs[1]).starts_with("Recent changes ("));
        click_at(&mut app, rr.review_tabs[1].x + 2, rr.review_tabs[1].y);
        assert_eq!(app.review_tab, ReviewTab::Changes);
        click_at(&mut app, rr.review_tabs[0].x + 2, rr.review_tabs[0].y);
        assert_eq!(app.review_tab, ReviewTab::Queue);

        // 5. All 5 Dictionary tabs at 110x32.
        press(&mut app, '3');
        let _ = screen_text(&app, 110, 32);
        let rd = app.rects.get();
        for (i, sec) in DictSection::ALL.iter().enumerate() {
            let label = buffer_slice(&app, 110, 32, rd.dict_tabs[i]);
            assert!(
                label.starts_with(sec.label()),
                "dict tab {i} rect rendered {label:?}, expected {}",
                sec.label()
            );
            click_at(&mut app, rd.dict_tabs[i].x + 1, rd.dict_tabs[i].y);
            assert_eq!(app.dict_section, *sec);
        }
    }

    #[test]
    fn help_modal_scrolls_at_24x8_via_keys_and_wheel() {
        let d = dirs("help_scroll");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '?');

        let page1 = screen_text(&app, 24, 8);
        assert!(page1.contains("scroll"), "expected scroll indicator:\n{page1}");
        assert!(app.rects.get().modal_max_scroll > 0);

        app.handle_key(key(KeyCode::PageDown));
        let page2 = screen_text(&app, 24, 8);
        assert_ne!(page1, page2);

        app.handle_key(key(KeyCode::End));
        let end_page = screen_text(&app, 24, 8);
        assert!(end_page.contains("search") || end_page.contains("explain"), "{end_page}");

        // Mouse wheel scrolls up while clicks are ignored.
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 5,
            row: 4,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(app.modal, Some(Modal::Help { scroll }) if scroll < app.rects.get().modal_max_scroll));
    }

    #[test]
    fn compact_height_70x8_and_width_aware_hints() {
        let d = dirs("compact_height");
        let app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);

        // 70x8 switches to compact top header instead of dropping Status to height 0.
        let short = screen_text(&app, 70, 8);
        let first = short.lines().next().unwrap();
        assert!(first.contains("1 Act") && first.contains("4 Set"), "{short}");

        // 80x24 preserves ? help and q quit at the end of hints without chopping mid-word.
        let s80 = screen_text(&app, 80, 24);
        let hints80 = s80.lines().last().unwrap();
        assert!(hints80.contains("? help") && hints80.contains("q quit"), "{hints80}");

        // 24x8 preserves compact ? and q in hints.
        let s24 = screen_text(&app, 24, 8);
        let hints24 = s24.lines().last().unwrap();
        assert!(hints24.contains('?') && hints24.contains('q'), "{hints24}");
    }

    #[test]
    fn explain_shortcut_carries_language_prefix_and_explains_vi_telex() {
        let d = dirs("explain_vi");
        log_event_lang(
            &d.logs,
            "kitty",
            "vi",
            DiagnosticEvent::AutocorrectApplied {
                typed: "nuowcss".into(),
                applied: "nước".into(),
                kind: MatchKind::VietnameseTelexRescue,
                total_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);

        press(&mut app, 'x');
        let Some(Modal::ExplainInput { ref input }) = app.modal else {
            panic!("expected explain input");
        };
        assert_eq!(input, "vi:nuowcss");

        app.handle_key(key(KeyCode::Enter));
        let Some(Modal::Info { ref lines, .. }) = app.modal else {
            panic!("expected explain info");
        };
        let joined = lines.join("\n");
        assert!(joined.contains("Telex rescue"), "{joined}");
        assert!(!joined.contains("needs 0."), "{joined}");

        let valid_vi = smartkey_ui::backend::explain_token_lines(&d.cfg, &LangId::vi(), None, "hocj");
        assert!(valid_vi.join("\n").contains("valid Vietnamese/English syllable"));
    }

    #[test]
    fn activity_split_preserves_filter_and_notifies_user() {
        let d = dirs("split_filter");
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::ManualBackspaceFix {
                orig: "wrng".into(),
                fixed: "wrong".into(),
                outcome: "staged".into(),
                attempt_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, 'f'); // ActivityFilter::Fixes
        assert!(app.activity_view.is_empty());

        press(&mut app, 'm');
        assert_eq!(app.activity_layout, ActivityLayout::Split);
        assert_eq!(app.split_views[ActivityPane::ByHand.index()].len(), 1);
        assert!(app
            .toast
            .as_ref()
            .is_some_and(|t| t.text.contains("filter kept for list")));
    }

    #[test]
    fn settings_app_rows_render_inline_choices_and_cycle_cleanly() {
        let d = dirs("app_inline");
        log_event(
            &d.logs,
            "obsidian",
            DiagnosticEvent::AutocorrectApplied {
                typed: "teh".into(),
                applied: "the".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '4');
        app.settings_idx = app
            .settings_rows
            .iter()
            .position(|r| matches!(r, SettingsRow::App { app, .. } if app == "obsidian"))
            .unwrap();

        let wide = screen_text(&app, 140, 36);
        assert!(
            wide.contains("‹ [built-in] off browser chat prose ›"),
            "{wide}"
        );
        press(&mut app, 'z');
        let zoomed = screen_text(&app, 140, 36);
        assert!(zoomed.contains("[built-in (prose)]"), "{zoomed}");
        press(&mut app, 'z');

        app.handle_key(key(KeyCode::Right));
        assert!(store(&d).compiled().app_profiles.bypass.contains("obsidian"));
        app.handle_key(key(KeyCode::Left));
        assert!(!store(&d).compiled().app_profiles.bypass.contains("obsidian"));
    }

    #[test]
    fn review_visual_space_toggles_mark_and_unmark() {
        let d = dirs("visual_toggle");
        {
            let mut s = load_rule_store_mut(&d.cfg, Preset::Balanced).unwrap();
            for word in ["alpha", "bravo"] {
                s.add_user_personal_word(&LangId::en(), word).unwrap();
                s.state_mut().rule_stats.insert(
                    RuleStore::stat_key_word("en", word),
                    RuleStat {
                        origin: RuleOrigin::Untouched3x,
                        created_epoch_ms: current_epoch_ms(),
                        last_hit_epoch_ms: None,
                        hits: 0,
                    },
                );
            }
            s.flush_state().unwrap();
        }
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '2');

        press(&mut app, 'v');
        press(&mut app, 'j');
        press(&mut app, ' ');
        assert_eq!(app.review_marked.len(), 2);
        assert!(app.toast.as_ref().is_some_and(|t| t.text.contains("Marked 2")));

        // Repeating on an already-marked range unmarks cleanly.
        press(&mut app, 'v');
        press(&mut app, 'k');
        press(&mut app, ' ');
        assert!(app.review_marked.is_empty());
        assert!(app.toast.as_ref().is_some_and(|t| t.text.contains("Unmarked 2")));
    }

    #[test]
    fn recent_changes_marks_superseded_and_prevents_stale_revert() {
        let d = dirs("superseded");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '4');
        app.settings_idx = app
            .settings_rows
            .iter()
            .position(|r| matches!(r, SettingsRow::Setting(s) if s.key == "settings.aggressiveness"))
            .unwrap();
        app.handle_key(key(KeyCode::Right)); // balanced -> aggressive
        app.handle_key(key(KeyCode::Right)); // aggressive -> conservative
        assert_eq!(app.history.len(), 2);
        assert_eq!(app.active_change_count(), 1);

        press(&mut app, '2');
        press(&mut app, 'l'); // Recent changes
        press(&mut app, 'j'); // Older entry (aggressive)
        let screen = screen_text(&app, 110, 32);
        assert!(screen.contains("superseded"), "{screen}");
        assert!(!screen.contains("Revert this change"), "{screen}");

        app.handle_key(key(KeyCode::Enter));
        assert!(app
            .toast
            .as_ref()
            .is_some_and(|t| t.text.contains("Superseded")));
        assert_eq!(
            store(&d).get_setting("settings.aggressiveness").as_deref(),
            Some("conservative")
        );
    }

    #[test]
    fn edit_number_validates_inline_and_keeps_input_on_error() {
        let d = dirs("edit_number");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, '4');
        app.settings_idx = app
            .settings_rows
            .iter()
            .position(|r| matches!(r, SettingsRow::Setting(s) if s.key == "settings.undo_window_ms"))
            .unwrap();
        app.handle_key(key(KeyCode::Enter));

        // Decimal point ignored on integer field; out-of-range keeps modal open with input.
        type_text(&mut app, "999.999");
        app.handle_key(key(KeyCode::Enter));
        let Some(Modal::EditNumber { ref input, ref error, .. }) = app.modal else {
            panic!("EditNumber should stay open on invalid input");
        };
        assert_eq!(input, "999999");
        assert!(error.as_deref().is_some_and(|e| e.contains("100 to 60000")));

        let rendered = screen_text(&app, 80, 24);
        assert!(rendered.contains("100–60000"), "{rendered}");
        assert!(rendered.contains("100 to 60000"), "{rendered}");

        for _ in 0..6 {
            app.handle_key(key(KeyCode::Backspace));
        }
        type_text(&mut app, "100");
        app.handle_key(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(
            store(&d).get_setting("settings.undo_window_ms").as_deref(),
            Some("100")
        );
    }

    #[test]
    fn vertical_resize_scoped_and_noop_mutate_honest() {
        static LOCAL_RELOADS: AtomicUsize = AtomicUsize::new(0);
        fn local_reload() -> bool {
            LOCAL_RELOADS.fetch_add(1, Ordering::SeqCst);
            true
        }

        let d = dirs("scoped_noop");
        log_event(
            &d.logs,
            "kitty",
            DiagnosticEvent::AutocorrectApplied {
                typed: "teh".into(),
                applied: "the".into(),
                kind: MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), local_reload);
        let before_pct = app.layout.review_inspect_pct;
        press(&mut app, '+');
        assert_eq!(app.layout.review_inspect_pct, before_pct);

        // Choosing Built-in for an already-default app is a clean no-op.
        press(&mut app, '4');
        app.settings_idx = app
            .settings_rows
            .iter()
            .position(|r| matches!(r, SettingsRow::App { app, .. } if app == "kitty"))
            .unwrap();
        let reloads_before = LOCAL_RELOADS.load(Ordering::SeqCst);
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Enter)); // Built-in (index 0)
        assert_eq!(LOCAL_RELOADS.load(Ordering::SeqCst), reloads_before);
        assert!(app.history.is_empty());
        assert!(app.toast.as_ref().is_some_and(|t| t.text.contains("Already set")));
    }

    #[test]
    fn failed_undo_retains_undo_stack_entry() {
        let d = dirs("undo_fail_retain");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        press(&mut app, 'e');
        assert_eq!(app.undo_stack.len(), 1);

        // Lock rules.toml with invalid TOML so undo fails transiently.
        fs::write(d.cfg.join("rules.toml"), "[settings\nenabled = false\n").unwrap();
        app.refresh();
        assert!(app.parse_locked);
        press(&mut app, 'u');
        assert_eq!(
            app.undo_stack.len(),
            1,
            "failed undo must keep entry on undo_stack"
        );
        assert!(app.toast.as_ref().is_some_and(|t| t.error));
    }

    #[cfg(feature = "bundled-en")]
    #[test]
    fn explain_modal_extracts_immediate_prev_word_and_form_rejects_invalid_lang() {
        let d = dirs("explain_prev_and_lang_val");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);

        // 1. 3+ word explain input uses only the immediate predecessor ("out"), not "fill out".
        app.modal = Some(Modal::ExplainInput {
            input: "fill out teh".to_string(),
        });
        app.handle_key(key(KeyCode::Enter));
        let rendered = match &app.modal {
            Some(Modal::Info { lines, .. }) => lines.join("\n"),
            other => panic!("expected Info modal, got {:?}", other.is_some()),
        };
        assert!(
            rendered.contains("“teh”") && rendered.contains("“the”"),
            "unexpected explain output: {rendered}"
        );
        app.handle_key(key(KeyCode::Esc));

        // 2. Modal::Form rejects invalid language code and keeps rules.toml untouched.
        let mut form = smartkey_ui::types::Form::new(DictSection::Words);
        form.fields[0].value = "hyprland".to_string();
        form.fields[1].value = "english foo".to_string();
        app.modal = Some(Modal::Form(form));
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Form(ref f)) if f.focus == 1));
        assert!(app
            .toast
            .as_ref()
            .is_some_and(|t| t.text.contains("Invalid language code")));
        let rules_after = fs::read_to_string(d.cfg.join("rules.toml")).unwrap_or_default();
        assert!(!rules_after.contains("hyprland"));
    }

    #[test]
    fn settings_page_up_and_page_down_clamp_to_first_and_last_selectable_rows() {
        let d = dirs("settings_page_clamp");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        app.switch_screen(Screen::Settings);

        let first_sel = app
            .settings_rows
            .iter()
            .position(|r| !matches!(r, SettingsRow::Header(_)))
            .unwrap();
        let last_sel = app
            .settings_rows
            .iter()
            .rposition(|r| !matches!(r, SettingsRow::Header(_)))
            .unwrap();

        for _ in 0..10 {
            app.handle_key(key(KeyCode::PageDown));
        }
        assert_eq!(app.settings_idx, last_sel);

        // Move to row 3 (within 20 rows of top), then PageUp must clamp to first non-Header row.
        app.settings_idx = first_sel + 2;
        app.handle_key(key(KeyCode::PageUp));
        assert_eq!(app.settings_idx, first_sel);
    }

    #[test]
    fn cycle11_tui_guards_marks_drag_visual_anchor_and_dict_selection() {
        use crate::tui::types::DragTarget;
        let d = dirs("cycle11_tui_guards");
        std::fs::write(
            d.cfg.join("rules.toml"),
            "personal_dict = [\"alpha\", \"beta\"]\n[settings]\nenabled = true\n",
        )
        .unwrap();
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        app.switch_screen(Screen::Dictionary);
        app.dict_idx = 1;
        app.visual_anchor = Some(1);
        app.handle_key(key(KeyCode::Char('r')));
        assert_eq!(app.visual_anchor, None);

        // Simulate hit count change on selected dictionary word across refresh.
        let mut store = RuleStore::load_or_init(
            d.cfg.join("rules.toml"),
            d.cfg.join("learner_state.json"),
            Preset::Balanced,
        )
        .unwrap();
        let sk = RuleStore::stat_key_word("en", "beta");
        store.state_mut().rule_stats.insert(
            sk,
            smartkey_core::RuleStat {
                origin: smartkey_core::RuleOrigin::Manual,
                created_epoch_ms: 1000,
                last_hit_epoch_ms: Some(2000),
                hits: 9,
            },
        );
        store
            .state_mut()
            .untouched_unknowns
            .insert("en:domixi".to_string(), 2);
        store.flush_state().unwrap();
        app.refresh();
        assert_eq!(app.dict_idx, 1);

        // MouseEventKind::Up while modal open clears dragging.
        app.dragging = Some(DragTarget::Sidebar);
        app.modal = Some(Modal::Help { scroll: 0 });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::empty(),
        });
        assert!(app.dragging.is_none());
        app.modal = None;

        // parse_locked keeps review_marked on A and D+y.
        std::fs::write(d.cfg.join("rules.toml"), "[settings\nbroken = true\n").unwrap();
        app.refresh();
        assert!(app.parse_locked);
        app.switch_screen(Screen::Review);
        let staged_id = "staged:untouched_word:en:domixi";
        assert!(app.review.iter().any(|i| i.id == staged_id));
        app.review_marked.insert(staged_id.to_string());
        app.handle_key(key(KeyCode::Char('A')));
        assert!(app.review_marked.contains(staged_id));
        app.handle_key(key(KeyCode::Char('D')));
        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.review_marked.contains(staged_id));
    }

    #[test]
    fn tui_rejects_empty_dir_and_log_dir_flags() {
        assert!(matches!(
            cmd_tui(&["--dir".to_string(), "".to_string()]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            cmd_tui(&["--log-dir".to_string(), "   ".to_string()]),
            Err(CliError::Usage(_))
        ));
    }

    #[test]
    fn tui_redo_last_blocks_superseded_entry_until_newer_fix_reverted() {
        use smartkey_ui::types::{ChangeKind, StoreOp};
        let d = dirs("superseded_redo");
        let mut app = App::new(d.cfg.clone(), d.logs.clone(), test_reload);
        let en = LangId::en();
        assert!(app.mutate(
            ChangeKind::Added,
            vec![StoreOp::SetFix {
                lang: en.clone(),
                typed: "teh".to_string(),
                fixed: "the".to_string(),
            }],
            "fix teh -> the".to_string(),
        ));
        assert!(app.mutate(
            ChangeKind::Added,
            vec![StoreOp::SetFix {
                lang: en,
                typed: "teh".to_string(),
                fixed: "tea".to_string(),
            }],
            "fix teh -> tea".to_string(),
        ));
        // Revert newer (index 0 newest-first), revert older (index 1), reapply newer (index 0).
        app.switch_screen(Screen::Review);
        app.review_tab = ReviewTab::Changes;
        app.changes_idx = 0;
        app.toggle_selected_change();
        app.changes_idx = 1;
        app.toggle_selected_change();
        app.changes_idx = 0;
        app.toggle_selected_change();

        assert!(!app.has_actionable_redo());
        app.redo_last();
        assert_eq!(
            store(&d).compiled().corrections.get("teh").map(String::as_str),
            Some("tea")
        );

        // Once newer change is undone, older reverted fix unlocks cleanly.
        app.undo_last();
        assert!(app.has_actionable_redo());
        app.redo_last();
        assert_eq!(
            store(&d).compiled().corrections.get("teh").map(String::as_str),
            Some("tea")
        );
    }
}
