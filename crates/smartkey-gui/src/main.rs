mod app;
mod icons;
mod raw_input;
mod theme;
mod typo;
mod views;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use iced::window;
use smartkey_ui::platform::{default_config_dir, default_log_dir};
use smartkey_ui::types::Screen;

use app::{App, LaunchConfig};
use theme::{detect_desktop_scale, format_hex, AppPalette, ThemeChoice, SCALE_MAX, SCALE_MIN};

fn print_help() {
    println!(
        "smartkey-gui — Desktop manager for SmartKey\n\
         \n\
         USAGE:\n\
         \tsmartkey-gui [--dir <PATH>] [--log-dir <PATH>] [--scale <FACTOR>] [--screen <TAB>] [--print-theme]\n\
         \n\
         OPTIONS:\n\
         \t--dir <PATH>      Directory containing rules.toml and learner_state.json\n\
         \t--log-dir <PATH>  Directory containing events-*.jsonl logs\n\
         \t--scale <FACTOR>  Override UI scale factor ({SCALE_MIN:.2}..={SCALE_MAX:.2}, e.g. 1.15)\n\
         \t--screen <TAB>    Initial screen: activity, review, dictionary, settings\n\
         \t--print-theme     Print detected system theme, font, scale & colors, then exit\n\
         \t-h, --help        Show this help\n"
    );
}

fn parse_screen(raw: &str) -> Result<Screen, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "activity" | "act" => Ok(Screen::Activity),
        "review" | "rev" => Ok(Screen::Review),
        "dictionary" | "dict" => Ok(Screen::Dictionary),
        "settings" | "set" => Ok(Screen::Settings),
        other => Err(format!(
            "unknown --screen value '{other}' (expected activity, review, dictionary, settings)"
        )),
    }
}

fn parse_args_from(args: &[String]) -> Result<(LaunchConfig, bool), String> {
    let mut config_dir: Option<PathBuf> = None;
    let mut log_dir: Option<PathBuf> = None;
    let mut scale_override: Option<f32> = None;
    let mut initial_screen = Screen::Activity;
    let mut print_theme = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "--dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--dir requires a path".to_string());
                };
                if val.trim().is_empty() {
                    return Err("--dir path cannot be empty".to_string());
                }
                config_dir = Some(PathBuf::from(val));
            }
            "--log-dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--log-dir requires a path".to_string());
                };
                if val.trim().is_empty() {
                    return Err("--log-dir path cannot be empty".to_string());
                }
                log_dir = Some(PathBuf::from(val));
            }
            "--scale" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--scale requires a number".to_string());
                };
                let parsed: f32 = val
                    .parse()
                    .map_err(|_| format!("invalid --scale value: {val}"))?;
                if !parsed.is_finite() || !(SCALE_MIN..=SCALE_MAX).contains(&parsed) {
                    return Err(format!(
                        "--scale must be between {SCALE_MIN:.2} and {SCALE_MAX:.2}"
                    ));
                }
                scale_override = Some(parsed);
            }
            "--screen" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--screen requires a tab name".to_string());
                };
                initial_screen = parse_screen(val)?;
            }
            "--print-theme" => print_theme = true,
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }

    Ok((
        LaunchConfig {
            config_dir: config_dir.unwrap_or_else(default_config_dir),
            log_dir: log_dir.unwrap_or_else(default_log_dir),
            scale_override,
            initial_screen,
        },
        print_theme,
    ))
}

fn parse_args() -> Result<(LaunchConfig, bool), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    parse_args_from(&args)
}

fn run_print_theme(scale_override: Option<f32>) {
    let pal = AppPalette::resolve(ThemeChoice::System, iced::theme::Mode::Light);
    let font_info = detect_desktop_scale();
    println!("source: {}", pal.source_label);
    println!("mode: {}", if pal.is_dark { "dark" } else { "light" });
    println!(
        "font: {}",
        font_info.family.as_deref().unwrap_or("system sans-serif")
    );
    if let Some(ov) = scale_override {
        println!(
            "scale: {:.2}x (--scale override, detected {:.2}x {})",
            ov, font_info.factor, font_info.source
        );
    } else {
        println!("scale: {:.2}x ({})", font_info.factor, font_info.source);
    }
    println!("bg: {}", format_hex(pal.bg));
    println!("surface: {}", format_hex(pal.surface));
    println!("sidebar: {}", format_hex(pal.sidebar));
    println!("text: {}", format_hex(pal.text));
    println!("accent: {}", format_hex(pal.accent));
    println!("danger: {}", format_hex(pal.danger));
    for (p, _) in &pal.watched_paths {
        println!("watched: {}", p.display());
    }
}

pub fn main() -> ExitCode {
    let (launch, print_theme) = match parse_args() {
        Ok(v) => v,
        Err(err) => {
            eprintln!("smartkey-gui: {err}");
            return ExitCode::from(2);
        }
    };

    if print_theme {
        run_print_theme(launch.scale_override);
        return ExitCode::SUCCESS;
    }

    let font_info = detect_desktop_scale();
    typo::init_ui_font(font_info.family.as_deref());

    let mut win_settings = window::Settings {
        size: iced::Size::new(920.0, 660.0),
        min_size: Some(iced::Size::new(820.0, 560.0)),
        ..window::Settings::default()
    };
    #[cfg(target_os = "linux")]
    {
        win_settings.platform_specific.application_id = "smartkey-gui".to_string();
    }

    let res = iced::application(move || App::new(launch.clone()), App::update, App::view)
        .title("SmartKey")
        .theme(App::theme)
        .default_font(typo::default_font())
        .scale_factor(App::scale_factor)
        .subscription(App::subscription)
        .window(win_settings)
        .run();

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("smartkey-gui failed: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_args_rejects_empty_dirs_and_preserves_scale_for_print_theme() {
        assert!(parse_args_from(&args(&["--dir", ""])).is_err());
        assert!(parse_args_from(&args(&["--log-dir", "   "])).is_err());
        assert!(parse_args_from(&args(&["--scale", "9.9"])).is_err());
        let (cfg, print_theme) =
            parse_args_from(&args(&["--scale", "1.25", "--print-theme"])).unwrap();
        assert!(print_theme);
        assert_eq!(cfg.scale_override, Some(1.25));
    }
}
