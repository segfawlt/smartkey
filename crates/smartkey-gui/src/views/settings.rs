use iced::widget::{button, column, container, pick_list, row, space, toggler};
use iced::{Alignment, Element, Fill, Padding};
use smartkey_core::AppProfile;
use smartkey_ui::labels::{format_number, profile_label, reason_label};
use smartkey_ui::types::{Control, SettingSpec, SettingsRow};

use crate::app::{
    h_hairline, maybe_locked_tooltip, page_header, pref_group_fn, segmented_track_fn,
    status_inline, styled_scroll, underline_tab_dot, App, Message, SettingsTab,
};
use crate::icons;
use crate::raw_input::bypass_text_input;
use crate::theme::{
    ghost_button_style, input_error_style, pick_list_style, segment_button_style,
    text_input_style, toggler_style, ThemeChoice, SCALE_MAX, SCALE_MIN, TOGGLER_SIZE,
};
use crate::typo;

#[derive(Debug, Clone, PartialEq, Eq)]
struct AppOption {
    profile: Option<AppProfile>,
    label: String,
}

impl std::fmt::Display for AppOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

fn title_case_option(label: &str) -> String {
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if first.is_ascii_lowercase() {
        let mut out = String::with_capacity(label.len());
        out.push(first.to_ascii_uppercase());
        out.push_str(chars.as_str());
        out
    } else {
        label.to_string()
    }
}

fn concise_setting_help(spec: SettingSpec) -> &'static str {
    match spec.key {
        "settings.aggressiveness" => "How confident SmartKey must be before changing a word.",
        "settings.dialect" => "Leave both spellings alone, or normalise to US or UK.",
        "settings.enable_missed_space_split" => "Splits joined words like \"ofthe\" into \"of the\".",
        "settings.enable_contractions" => "Adds missing apostrophes in contractions like don't.",
        "settings.fix_shift_slips" => "Fixes accidental double capitals like THe → The.",
        "settings.auto_capitalize_sentence" => "Capitalises the first word after sentence punctuation.",
        "settings.undo_mode" => "How Backspace undoes a fix: two presses, one press, or off.",
        "learning.mode" => "Full learns everything, Fixes only skips passive words, Off keeps shields in memory.",
        "learning.unknown_words_scope" => "Where untouched unknown words can graduate into your personal dictionary.",
        "learning.fix_threshold" => "Manual fixes needed before saving a new rule (1–5).",
        "learning.unknown_threshold" => "Untouched uses needed before saving a new word (0 = off).",
        "learning.block_threshold" => "Confirmed undos needed before permanently blocking a guess (1–5).",
        "learning.staged_ttl_days" => "Days before unfinished staged counts expire (0 = never).",
        _ => spec.help,
    }
}

fn push_group<'a>(
    p: &crate::theme::AppPalette,
    sections: &mut Vec<Element<'a, Message>>,
    title: &'static str,
    rows: Vec<Element<'a, Message>>,
) {
    if rows.is_empty() {
        return;
    }
    let mut inner = column![];
    for (pos, r) in rows.into_iter().enumerate() {
        if pos > 0 {
            inner = inner.push(h_hairline(p));
        }
        inner = inner.push(r);
    }
    sections.push(
        column![
            typo::heading_14(title).color(p.text),
            container(inner).width(Fill).style(pref_group_fn(p)),
        ]
        .spacing(8)
        .into(),
    );
}

pub fn view(app: &App) -> Element<'_, Message> {
    let p = &app.palette;
    let s = &app.snapshot;
    let locked = s.parse_locked;

    let tabs = SettingsTab::ALL.into_iter().fold(row![].spacing(4), |r, tab| {
        let dot = (tab == SettingsTab::System && !s.env_warnings.is_empty()).then_some(p.warning);
        r.push(underline_tab_dot(
            p,
            tab.label().to_string(),
            app.settings_tab == tab,
            dot,
            Message::SelectSettingsTab(tab),
        ))
    });

    let header = page_header(p, "Settings", Some(tabs.into()));

    let mut sections: Vec<Element<'_, Message>> = Vec::new();

    match app.settings_tab {
        SettingsTab::Typing => build_typing_sections(app, locked, &mut sections),
        SettingsTab::Apps => build_apps_sections(app, &mut sections),
        SettingsTab::Appearance => build_appearance_sections(app, &mut sections),
        SettingsTab::System => build_system_sections(app, locked, &mut sections),
    }

    let groups_col = container(
        container(column(sections).spacing(18).max_width(640)).center_x(Fill),
    )
    .width(Fill)
    .padding(Padding {
        top: 18.0,
        right: 20.0,
        bottom: 24.0,
        left: 20.0,
    });

    column![header, styled_scroll(p, groups_col)]
        .height(Fill)
        .into()
}

fn setting_val(app: &App, key: &str) -> String {
    app.snapshot
        .settings_values
        .get(key)
        .cloned()
        .unwrap_or_default()
}

fn is_capitalisation_spec(key: &str) -> bool {
    matches!(
        key,
        "settings.fix_proper_nouns"
            | "settings.expand_shorthand"
            | "settings.auto_capitalize_i"
            | "settings.auto_capitalize_sentence"
    )
}

fn build_typing_sections<'a>(
    app: &'a App,
    locked: bool,
    sections: &mut Vec<Element<'a, Message>>,
) {
    let p = &app.palette;
    let mut section_name = "";
    let mut core_rows = Vec::new();
    let mut cap_rows = Vec::new();
    let mut undo_rows = Vec::new();
    let mut learning_rows = Vec::new();
    let mut vi_rows = Vec::new();

    for item in &app.snapshot.settings_rows {
        match item {
            SettingsRow::Header(title) => section_name = *title,
            SettingsRow::Setting(spec) => {
                let val = setting_val(app, spec.key);
                match section_name {
                    "Correction" => {
                        let row_el = render_setting_row(app, *spec, &val, locked);
                        if is_capitalisation_spec(spec.key) {
                            cap_rows.push(row_el);
                        } else {
                            core_rows.push(row_el);
                        }
                    }
                    "Undo" => undo_rows.push(render_setting_row(app, *spec, &val, locked)),
                    "Learning" => learning_rows.push(render_setting_row(app, *spec, &val, locked)),
                    "Vietnamese" => vi_rows.push(render_setting_row(app, *spec, &val, locked)),
                    _ => {}
                }
            }
            SettingsRow::App { .. } => {}
        }
    }

    push_group(p, sections, "Core correction", core_rows);
    push_group(p, sections, "Capitalisation & shorthand", cap_rows);
    push_group(p, sections, "Undo", undo_rows);
    push_group(p, sections, "Learning", learning_rows);
    push_group(p, sections, "Vietnamese", vi_rows);
}

fn build_apps_sections<'a>(app: &'a App, sections: &mut Vec<Element<'a, Message>>) {
    let p = &app.palette;
    let locked = app.snapshot.parse_locked;
    let mut section_name = "";
    let mut app_rows = Vec::new();
    let mut default_rows = Vec::new();

    for item in &app.snapshot.settings_rows {
        match item {
            SettingsRow::Header(title) => section_name = *title,
            SettingsRow::App {
                app: app_name,
                profile,
                reason,
                chosen,
            } => {
                let source = if chosen.is_some() {
                    "your choice"
                } else {
                    reason_label(reason)
                };
                let opts = vec![
                    AppOption {
                        profile: None,
                        label: "Built-in".to_string(),
                    },
                    AppOption {
                        profile: Some(AppProfile::Bypass),
                        label: "Off".to_string(),
                    },
                    AppOption {
                        profile: Some(AppProfile::Browser),
                        label: "Browser".to_string(),
                    },
                    AppOption {
                        profile: Some(AppProfile::Chat),
                        label: "Chat".to_string(),
                    },
                    AppOption {
                        profile: Some(AppProfile::Prose),
                        label: "Prose".to_string(),
                    },
                ];
                let selected = opts.iter().find(|o| o.profile == *chosen).cloned();
                let name_owned = app_name.clone();
                let picker: Element<'_, Message> = if locked {
                    let current_label = selected
                        .as_ref()
                        .map(|o| o.label.clone())
                        .unwrap_or_else(|| "Built-in".to_string());
                    let locked_box = container(typo::body_13(current_label).color(p.muted))
                        .padding([6, 10])
                        .width(140)
                        .style(segmented_track_fn(p))
                        .into();
                    maybe_locked_tooltip(
                        p,
                        locked_box,
                        true,
                        "Fix rules.toml syntax error to unlock edits",
                    )
                } else {
                    pick_list(opts, selected, move |opt| Message::SetAppProfile {
                        app: name_owned.clone(),
                        profile: opt.profile,
                    })
                    .padding([6, 10])
                    .text_size(typo::INPUT_SIZE)
                    .width(140)
                    .style(pick_list_style(p))
                    .into()
                };

                let app_row = container(
                    row![
                        column![
                            typo::body_14_strong(app_name),
                            typo::meta_12(format!(
                                "Effective: {} ({source})",
                                profile_label(*profile)
                            ))
                            .color(p.muted),
                        ]
                        .spacing(2)
                        .width(Fill),
                        picker,
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding([10, 14]);

                app_rows.push(app_row.into());
            }
            SettingsRow::Setting(spec) => {
                if section_name == "Apps you typed in recently" {
                    let val = setting_val(app, spec.key);
                    default_rows.push(render_setting_row(app, *spec, &val, locked));
                }
            }
        }
    }

    if app_rows.is_empty() {
        app_rows.push(
            container(
                typo::meta_12("Apps you type in will appear here for per-app overrides.")
                    .color(p.muted),
            )
            .width(Fill)
            .padding([10, 14])
            .into(),
        );
    }

    push_group(p, sections, "Recent apps", app_rows);
    push_group(p, sections, "Default behaviour", default_rows);
}

fn build_appearance_sections<'a>(app: &'a App, sections: &mut Vec<Element<'a, Message>>) {
    let p = &app.palette;

    let theme_subtitle = if app.theme_choice == ThemeChoice::System {
        format!("Following {} desktop colors.", p.source_label)
    } else {
        "Override desktop color scheme.".to_string()
    };

    let theme_opts = ThemeChoice::ALL
        .into_iter()
        .fold(row![].spacing(2), |r, choice| {
            let active = app.theme_choice == choice;
            let ic = match choice {
                ThemeChoice::System => icons::MONITOR,
                ThemeChoice::Light => icons::SUN,
                ThemeChoice::Dark => icons::MOON,
            };
            r.push(
                button(
                    row![
                        icons::icon(ic, 12.0, if active { p.text } else { p.muted }),
                        typo::button_12(choice.label()),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .padding([5, 10])
                .style(segment_button_style(p, active))
                .on_press(Message::SetTheme(choice)),
            )
        });

    let theme_row = container(
        row![
            column![
                typo::body_14_strong("Theme"),
                typo::meta_12(theme_subtitle).color(p.muted),
            ]
            .spacing(2)
            .width(Fill),
            container(theme_opts)
                .padding(3)
                .style(segmented_track_fn(p)),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([10, 14]);

    let scale = app.scale_factor();
    let pct = (scale * 100.0).round() as u32;
    let can_zoom_out = scale > SCALE_MIN + 0.001;
    let can_zoom_in = scale < SCALE_MAX - 0.001;

    let mut scale_controls = row![].spacing(8).align_y(Alignment::Center);
    if app.zoom_offset.abs() > 0.001 {
        scale_controls = scale_controls.push(
            button(typo::button_12("Reset"))
                .padding([5, 9])
                .style(ghost_button_style(p))
                .on_press(Message::ZoomReset),
        );
    }
    scale_controls = scale_controls.push(
        container(
            row![
                button(icons::icon(
                    icons::MINUS,
                    12.0,
                    if can_zoom_out { p.text } else { p.muted },
                ))
                .padding([5, 9])
                .style(ghost_button_style(p))
                .on_press_maybe(can_zoom_out.then_some(Message::ZoomOut)),
                container(typo::body_13_strong(format!("{pct}%")))
                    .width(56)
                    .center_x(56),
                button(icons::icon(
                    icons::PLUS,
                    12.0,
                    if can_zoom_in { p.text } else { p.muted },
                ))
                .padding([5, 9])
                .style(ghost_button_style(p))
                .on_press_maybe(can_zoom_in.then_some(Message::ZoomIn)),
            ]
            .spacing(2)
            .align_y(Alignment::Center),
        )
        .padding(3)
        .style(segmented_track_fn(p)),
    );

    let scale_row = container(
        row![
            column![
                typo::body_14_strong("Interface scale"),
                typo::meta_12("Adjust UI zoom with Ctrl +, -, or 0.").color(p.muted),
            ]
            .spacing(2)
            .width(Fill),
            scale_controls,
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([10, 14]);

    push_group(
        p,
        sections,
        "Interface",
        vec![theme_row.into(), scale_row.into()],
    );
}

fn build_system_sections<'a>(
    app: &'a App,
    locked: bool,
    sections: &mut Vec<Element<'a, Message>>,
) {
    let p = &app.palette;
    let s = &app.snapshot;

    if !s.env_warnings.is_empty() {
        let env_rows: Vec<Element<'_, Message>> = s
            .env_warnings
            .iter()
            .map(|w| {
                container(
                    row![
                        icons::icon(icons::ALERT, 14.0, p.warning),
                        typo::body_13(w.as_str()).color(p.text).width(Fill),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding([10, 14])
                .into()
            })
            .collect();
        push_group(p, sections, "Environment", env_rows);
    }

    let (dot_color, engine_label) = if !s.fcitx5_running && !s.ibus_running {
        (p.warning, "Input daemon stopped")
    } else if !s.enabled {
        if s.ibus_running && !s.fcitx5_running {
            (p.muted, "IBus · Paused")
        } else {
            (p.muted, "Fcitx5 · Paused")
        }
    } else if s.ibus_running && !s.fcitx5_running {
        (p.success, "IBus · Active")
    } else if !s.lotus_installed {
        (p.success, "Fcitx5 · English")
    } else if s.vi_lotus {
        (p.success, "Fcitx5 · Vietnamese (Lotus)")
    } else {
        (p.success, "Fcitx5 · Lotus off")
    };

    let engine_row = container(
        row![
            column![
                typo::body_14_strong("Engine"),
                typo::meta_12("Live background input service.").color(p.muted),
            ]
            .spacing(2)
            .width(Fill),
            status_inline(dot_color, engine_label, p.text),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([10, 14]);

    let config_row = container(
        row![
            column![
                typo::body_14_strong("Config file"),
                typo::meta_12("Changes sync automatically.").color(p.muted),
            ]
            .spacing(2)
            .width(Fill),
            typo::mono_13(app.display_rules_path()).color(p.text),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([10, 14]);

    push_group(
        p,
        sections,
        "Engine & config",
        vec![engine_row.into(), config_row.into()],
    );

    let mut section_name = "";
    let mut diag_rows = Vec::new();
    for item in &s.settings_rows {
        match item {
            SettingsRow::Header(title) => section_name = *title,
            SettingsRow::Setting(spec) => {
                if section_name == "Logs and diagnostics" {
                    let val = setting_val(app, spec.key);
                    diag_rows.push(render_setting_row(app, *spec, &val, locked));
                }
            }
            SettingsRow::App { .. } => {}
        }
    }
    push_group(p, sections, "Logs and diagnostics", diag_rows);
}

fn render_setting_row<'a>(
    app: &'a App,
    spec: SettingSpec,
    value: &str,
    locked: bool,
) -> Element<'a, Message> {
    let p = &app.palette;
    let key = spec.key.to_string();
    let label = spec.label;
    let lock_reason = "Fix rules.toml syntax error to unlock edits";

    let control: Element<'a, Message> = match spec.control {
        Control::Toggle => {
            let checked = value == "true";
            let k = key.clone();
            let toggle = toggler(checked).size(TOGGLER_SIZE).style(toggler_style(p));
            let el: Element<'a, Message> = if locked {
                toggle.into()
            } else {
                toggle
                    .on_toggle(move |next| Message::SetSetting {
                        key: k.clone(),
                        value: next.to_string(),
                        msg: format!("{label}: {}", if next { "on" } else { "off" }),
                    })
                    .into()
            };
            maybe_locked_tooltip(p, el, locked, lock_reason)
        }
        Control::Choice(opts) => {
            let mut choices = row![].spacing(2);
            for &(opt_val, opt_label) in opts {
                let active = value == opt_val;
                let k = key.clone();
                let display_label = title_case_option(opt_label);
                choices = choices.push(
                    button(typo::button_12(display_label.clone()))
                        .padding([5, 11])
                        .style(segment_button_style(p, active))
                        .on_press_maybe((!locked).then(|| Message::SetSetting {
                            key: k,
                            value: opt_val.to_string(),
                            msg: format!("{label}: {display_label}"),
                        })),
                );
            }
            let track = container(choices)
                .padding(3)
                .style(segmented_track_fn(p))
                .into();
            maybe_locked_tooltip(p, track, locked, lock_reason)
        }
        Control::Number {
            step,
            min,
            max,
            decimals,
            unit,
        } => {
            let saved_cur = value.parse::<f64>().unwrap_or(min);
            let step_base = app
                .num_drafts
                .get(spec.key)
                .and_then(|d| d.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(min, max))
                .unwrap_or(saved_cur);
            let dec = (step_base - step).clamp(min, max);
            let inc = (step_base + step).clamp(min, max);
            let dec_s = format_number(dec, decimals);
            let inc_s = format_number(inc, decimals);
            let saved_s = format_number(saved_cur, decimals);
            let draft_val = app.num_drafts.get(spec.key).cloned();
            let dirty = draft_val.as_deref().is_some_and(|d| d.trim() != saved_s);
            let shown_num = draft_val.unwrap_or_else(|| saved_s.clone());
            let has_err = app.num_errors.contains_key(spec.key);
            let k_dec = key.clone();
            let k_inc = key.clone();
            let k_input = key.clone();
            let k_submit = key;
            let can_dec = !locked && step_base > min;
            let can_inc = !locked && step_base < max;

            let mut num_input = bypass_text_input("", &shown_num)
                .padding([5, 7])
                .size(typo::INPUT_SIZE)
                .width(74);
            num_input = if has_err {
                num_input.style(input_error_style(p))
            } else {
                num_input.style(text_input_style(p))
            };
            if !locked {
                num_input = num_input
                    .on_input(move |val| Message::NumberDraftChanged(k_input.clone(), val))
                    .on_submit(Message::NumberDraftCommit {
                        key: k_submit.clone(),
                        min,
                        max,
                        decimals,
                        unit,
                        label,
                    });
            }

            let mut row_items = row![
                button(icons::icon(
                    icons::MINUS,
                    12.0,
                    if can_dec { p.text } else { p.muted }
                ))
                .padding([5, 8])
                .style(ghost_button_style(p))
                .on_press_maybe(can_dec.then(|| Message::SetSetting {
                    key: k_dec,
                    value: dec_s.clone(),
                    msg: format!("{label}: {dec_s}"),
                })),
                num_input,
                button(icons::icon(
                    icons::PLUS,
                    12.0,
                    if can_inc { p.text } else { p.muted }
                ))
                .padding([5, 8])
                .style(ghost_button_style(p))
                .on_press_maybe(can_inc.then(|| Message::SetSetting {
                    key: k_inc,
                    value: inc_s.clone(),
                    msg: format!("{label}: {inc_s}"),
                })),
            ]
            .spacing(4)
            .align_y(Alignment::Center);

            if !unit.is_empty() {
                row_items = row_items.push(
                    container(typo::meta_12(unit).color(p.muted)).padding([0, 4]),
                );
            }
            if dirty && !locked {
                row_items = row_items.push(
                    button(icons::icon(icons::CHECK, 12.0, p.accent))
                        .padding([5, 7])
                        .style(ghost_button_style(p))
                        .on_press(Message::NumberDraftCommit {
                            key: spec.key.to_string(),
                            min,
                            max,
                            decimals,
                            unit,
                            label,
                        }),
                );
            }

            let box_el = container(row_items)
                .padding(3)
                .style(segmented_track_fn(p))
                .into();
            maybe_locked_tooltip(p, box_el, locked, lock_reason)
        }
    };

    let mut left_col = column![
        typo::body_14_strong(spec.label),
        typo::meta_12(concise_setting_help(spec)).color(p.muted),
    ]
    .spacing(2)
    .width(Fill);

    if let Some(err) = app.num_errors.get(spec.key) {
        left_col = left_col.push(typo::meta_12(err.as_str()).color(p.danger));
    }

    container(
        row![left_col, space::horizontal().width(16), control].align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([10, 14])
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::LaunchConfig;
    use smartkey_ui::types::Screen;
    use std::path::PathBuf;

    fn mk_settings_app(parse_locked: bool) -> App {
        let dir = std::env::temp_dir().join(format!(
            "smartkey_gui_settings_test_{}_{}",
            std::process::id(),
            if parse_locked { "locked" } else { "unlocked" }
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut app, _) = App::new(LaunchConfig {
            config_dir: PathBuf::from(&dir),
            log_dir: dir.join("logs"),
            scale_override: Some(1.0),
            initial_screen: Screen::Settings,
        });
        app.settings_tab = SettingsTab::Apps;
        app.snapshot.parse_locked = parse_locked;
        app.snapshot.settings_rows = vec![
            SettingsRow::Header("Apps you typed in recently"),
            SettingsRow::App {
                app: "firefox".to_string(),
                profile: AppProfile::Browser,
                reason: "browser",
                chosen: None,
            },
        ];
        let _ = std::fs::remove_dir_all(&dir);
        app
    }

    #[test]
    fn apps_settings_renders_both_locked_and_unlocked_states() {
        let locked_app = mk_settings_app(true);
        let _ = view(&locked_app);

        let unlocked_app = mk_settings_app(false);
        let _ = view(&unlocked_app);
    }
}
