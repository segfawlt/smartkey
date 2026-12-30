use iced::widget::{button, column, container, row, space};
use iced::{Alignment, Element, Fill, FillPortion, Padding};
use smartkey_core::event_log::current_epoch_ms;
use smartkey_ui::labels::truncate;
use smartkey_ui::ops::activity_actions;
use smartkey_ui::platform::format_age_ago;
use smartkey_ui::types::{ActivityFilter, ActivityLayout, ActivityPane, Tone, APP_CHOICES};

use crate::app::{
    clearable_filter_input, diff_inline, empty_state, h_hairline, kv_row, list_row_fn,
    page_header, pane_surface_fn, pref_group_fn, segmented_track_fn, styled_scroll,
    styled_scroll_with_id, underline_tab, v_divider, App, Message, SCROLL_ACTIVITY,
};
use crate::icons;
use crate::theme::{
    action_row_style, ghost_button_style, kbd_chip_style, segment_button_style, PANE_PAD, SEARCH_W,
};
use crate::typo;

fn filter_label(f: ActivityFilter) -> &'static str {
    match f {
        ActivityFilter::All => "Typing",
        ActivityFilter::Fixes => "Fixes",
        ActivityFilter::ByHand => "By hand",
        ActivityFilter::Missed => "Missed",
        ActivityFilter::Apps => "Apps",
    }
}

pub fn view(app: &App) -> Element<'_, Message> {
    let p = &app.palette;
    let s = &app.snapshot;
    let now = current_epoch_ms();

    let layout_toggle = container(
        row![
            button(typo::button_12("List"))
                .padding([4, 9])
                .style(segment_button_style(p, app.activity_layout == ActivityLayout::List))
                .on_press(Message::ActivityLayoutChanged(ActivityLayout::List)),
            button(
                row![
                    icons::icon(
                        icons::LAYOUT_GRID,
                        12.0,
                        if app.activity_layout == ActivityLayout::Split {
                            p.text
                        } else {
                            p.muted
                        }
                    ),
                    typo::button_12("2×2"),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 9])
            .style(segment_button_style(p, app.activity_layout == ActivityLayout::Split))
            .on_press(Message::ActivityLayoutChanged(ActivityLayout::Split)),
        ]
        .spacing(2),
    )
    .padding(3)
    .style(segmented_track_fn(p));

    let trailing = row![
        clearable_filter_input(
            p,
            "Filter…",
            &app.activity_search,
            Message::ActivitySearchChanged,
            Message::ClearActivitySearch,
            SEARCH_W.into(),
        ),
        layout_toggle,
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let header = page_header(p, "Activity", Some(trailing.into()));

    let tabs = ActivityFilter::ALL.into_iter().fold(row![].spacing(4), |r, f| {
        r.push(underline_tab(
            p,
            filter_label(f).to_string(),
            app.activity_filter == f,
            Message::ActivityFilterChanged(f),
        ))
    });

    let tab_bar = container(tabs).width(Fill).padding([0, 14]);

    let left_col: Element<'_, Message> = if app.activity_layout == ActivityLayout::Split {
        view_split_grid(app, now)
    } else if app.activity_view.is_empty() {
        let (title, hint) = if s.activity.is_empty() {
            (
                "No activity logged yet",
                "Type in another app with SmartKey on and corrections will appear here.",
            )
        } else {
            (
                "No matching events",
                "Try another filter or clear the search text above.",
            )
        };
        empty_state(p, title, hint)
    } else {
        let mut items = column![].spacing(2);
        for &idx in &app.activity_view {
            let Some(r) = s.activity.get(idx) else {
                continue;
            };
            let selected = app.activity_selected == Some(idx);
            let age = if r.ts_ms == 0 {
                "—".to_string()
            } else {
                format!("{} ago", format_age_ago(now, r.ts_ms))
            };
            let change_color = match r.tone {
                Tone::Normal => p.text,
                Tone::Warn => p.warning,
                Tone::Muted => p.muted,
            };
            let mut meta = r.why.clone();
            if r.repeat > 1 {
                meta.push_str(&format!(" ×{}", r.repeat));
            }
            if let Some(app_name) = &r.app {
                if !app_name.is_empty() {
                    meta.push_str(&format!(" · {app_name}"));
                }
            }
            if r.lang != "en" && r.lang != "-" {
                meta.push_str(&format!(" [{}]", r.lang));
            }
            if !r.note.is_empty() {
                meta.push_str(&format!(" · {}", r.note));
            }

            let content = column![
                row![
                    diff_inline(p, &r.change, change_color, false),
                    space::horizontal(),
                    typo::meta_12(age).color(p.muted),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                typo::meta_12(truncate(&meta, 52)).color(p.muted),
            ]
            .spacing(2)
            .width(Fill);

            items = items.push(
                button(content)
                    .width(Fill)
                    .padding([7, 10])
                    .style(list_row_fn(p, selected))
                    .on_press(Message::ActivitySelect(idx)),
            );
        }

        styled_scroll_with_id(
            p,
            SCROLL_ACTIVITY,
            container(items).width(Fill).padding([8, 10]),
        )
    };

    let detail = view_detail(app, now);

    column![
        header,
        tab_bar,
        h_hairline(p),
        row![
            container(left_col).width(FillPortion(11)).height(Fill),
            v_divider(p),
            container(detail)
                .width(FillPortion(9))
                .height(Fill)
                .padding(PANE_PAD)
                .style(pane_surface_fn(p)),
        ]
        .height(Fill),
    ]
    .height(Fill)
    .into()
}

fn view_split_grid(app: &App, now: u64) -> Element<'_, Message> {
    let p = &app.palette;
    let s = &app.snapshot;

    let render_pane = |pane: ActivityPane| -> Element<'_, Message> {
        let active_pane = app.activity_pane == pane;
        let rows: Vec<usize> = app
            .activity_view
            .iter()
            .copied()
            .filter(|&i| s.activity.get(i).and_then(ActivityPane::classify) == Some(pane))
            .collect();

        let pane_header = button(
            row![
                if active_pane {
                    typo::meta_12_strong(pane.title()).color(p.accent)
                } else {
                    typo::meta_12_strong(pane.title()).color(p.muted)
                },
                space::horizontal(),
                typo::meta_12(rows.len().to_string()).color(p.muted),
            ]
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([6, 10])
        .style(list_row_fn(p, active_pane))
        .on_press(Message::ActivitySelectPane(pane));

        let body: Element<'_, Message> = if rows.is_empty() {
            container(typo::meta_12(pane.empty_msg()).color(p.muted))
                .width(Fill)
                .height(Fill)
                .padding([10, 12])
                .into()
        } else {
            let mut items = column![].spacing(2);
            for &idx in &rows {
                let Some(r) = s.activity.get(idx) else {
                    continue;
                };
                let selected = app.activity_selected == Some(idx);
                let age = if r.ts_ms == 0 {
                    "—".to_string()
                } else {
                    format_age_ago(now, r.ts_ms)
                };
                let tone_color = match r.tone {
                    Tone::Normal => p.text,
                    Tone::Warn => p.warning,
                    Tone::Muted => p.muted,
                };
                let content = row![
                    diff_inline(p, &r.change, tone_color, false),
                    space::horizontal(),
                    typo::meta_12(age).color(p.muted),
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                items = items.push(
                    button(content)
                        .width(Fill)
                        .padding([5, 8])
                        .style(list_row_fn(p, selected))
                        .on_press(Message::ActivitySelectInPane(pane, idx)),
                );
            }
            styled_scroll(p, container(items).width(Fill).padding([4, 6]))
        };

        container(column![pane_header, h_hairline(p), body].height(Fill))
            .width(Fill)
            .height(Fill)
            .style(pref_group_fn(p))
            .into()
    };

    let mut grid = column![
        row![
            render_pane(ActivityPane::AutoFixes),
            render_pane(ActivityPane::Telex),
        ]
        .spacing(8)
        .height(Fill),
        row![
            render_pane(ActivityPane::ByHand),
            render_pane(ActivityPane::Learning),
        ]
        .spacing(8)
        .height(Fill),
    ]
    .spacing(8)
    .width(Fill)
    .height(Fill);

    if app.activity_filter == ActivityFilter::Apps {
        grid = column![
            container(
                typo::meta_12(
                    "App-focus events are shown in List view; pick Typing or another tab for 2×2."
                )
                .color(p.warning),
            )
            .padding([4, 2]),
            grid,
        ]
        .spacing(6)
        .width(Fill)
        .height(Fill);
    }

    container(grid).width(Fill).height(Fill).padding(10).into()
}

fn view_detail(app: &App, now: u64) -> Element<'_, Message> {
    let p = &app.palette;
    let s = &app.snapshot;
    let Some(row_data) = app.activity_selected.and_then(|idx| s.activity.get(idx)) else {
        return empty_state(p, "Nothing selected", "Choose an event on the left to inspect.");
    };

    let mut hero_col = column![
        diff_inline(p, &row_data.change, p.text, true),
        typo::meta_12(&row_data.why).color(p.muted),
    ]
    .spacing(4);

    if !row_data.note.is_empty() {
        hero_col = hero_col.push(
            container(typo::meta_12(&row_data.note).color(p.text)).padding(Padding {
                top: 2.0,
                ..Default::default()
            }),
        );
    }

    let mut meta_rows = column![].spacing(5);
    if row_data.ts_ms > 0 {
        meta_rows = meta_rows.push(kv_row(
            p,
            "When",
            &format!("{} ago", format_age_ago(now, row_data.ts_ms)),
        ));
    }
    if let Some(app_name) = &row_data.app {
        if !app_name.is_empty() {
            meta_rows = meta_rows.push(kv_row(p, "App", app_name));
        }
    }
    if !row_data.lang.is_empty() && row_data.lang != "-" {
        meta_rows = meta_rows.push(kv_row(p, "Language", &row_data.lang));
    }
    if row_data.repeat > 1 {
        meta_rows = meta_rows.push(kv_row(p, "Count", &format!("×{}", row_data.repeat)));
    }

    let actions = activity_actions(row_data);

    let mut col = column![
        hero_col,
        space::vertical().height(6),
        h_hairline(p),
        space::vertical().height(6),
        meta_rows,
        space::vertical().height(6),
        h_hairline(p),
        space::vertical().height(6),
    ]
    .spacing(2);

    if actions.is_empty() {
        col = col.push(typo::meta_12("No actions available for this event.").color(p.muted));
    } else {
        col = col.push(typo::meta_12_strong("Actions").color(p.muted));
    }

    for act in actions {
        let locked_op = matches!(act.action, smartkey_ui::types::RowAction::Ops { .. })
            && s.parse_locked;
        col = col.push(
            button(
                row![
                    column![
                        typo::body_13_strong(act.label),
                        typo::meta_12(act.hint).color(p.muted),
                    ]
                    .spacing(1)
                    .width(Fill),
                    container(typo::meta_12_strong(act.key.to_string()).color(p.muted))
                        .padding([2, 6])
                        .style({
                            let st = kbd_chip_style(p);
                            move |_| st
                        }),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([8, 10])
            .style(action_row_style(p))
            .on_press_maybe((!locked_op).then_some(Message::RunRowAction(act.action))),
        );
    }

    if let Some(app_name) = &app.activity_app_picker {
        let mut picker = column![
            row![
                typo::heading_14(format!("Profile for {app_name}")),
                space::horizontal(),
                button(
                    row![
                        icons::icon(icons::CLOSE, 12.0, p.muted),
                        typo::button_12("Close"),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .style(ghost_button_style(p))
                .on_press(Message::ActivityCloseAppPicker),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(2);

        for (prof, title, desc) in APP_CHOICES {
            picker = picker.push(
                button(
                    column![
                        typo::body_13_strong(title),
                        typo::meta_12(desc).color(p.muted),
                    ]
                    .spacing(1)
                    .width(Fill),
                )
                .width(Fill)
                .padding([7, 10])
                .style(action_row_style(p))
                .on_press_maybe((!s.parse_locked).then(|| Message::SetAppProfile {
                    app: app_name.clone(),
                    profile: prof,
                })),
            );
        }

        col = col.push(space::vertical().height(6)).push(
            container(picker)
                .width(Fill)
                .padding([10, 12])
                .style(pref_group_fn(p)),
        );
    }

    styled_scroll(p, col)
}
