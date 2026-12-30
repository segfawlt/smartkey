use iced::widget::{button, checkbox, column, container, pick_list, row, space};
use iced::{Alignment, Element, Fill, FillPortion, Padding};
use smartkey_core::event_log::current_epoch_ms;
use smartkey_ui::labels::truncate;
use smartkey_ui::ops::is_change_superseded;
use smartkey_ui::platform::format_age_ago;
use smartkey_ui::types::{ReviewItem, ReviewSection, ReviewTab, Screen};

use crate::app::{
    batch_bar_fn, clearable_filter_input, danger_btn, diff_inline, empty_state, h_hairline,
    kv_row, maybe_locked_tooltip, page_header, pane_surface_fn, primary_btn, row_container_fn,
    row_inner_button_fn, segmented_track_fn, status_inline, styled_scroll, styled_scroll_with_id,
    underline_tab, v_divider, App, Message, ReviewFilter, ReviewSort, SCROLL_REVIEW,
};
use crate::icons;
use crate::theme::{
    checkbox_style, filter_chip_style, ghost_button_style, pick_list_style, segment_button_style,
    PANE_PAD,
};
use crate::typo;

pub fn compact_review_detail(item: &ReviewItem) -> String {
    let lower = item.source.to_lowercase();
    let detail_lower = item.detail.to_lowercase();
    let source = if item.section == ReviewSection::Almost || lower.contains("almost") {
        "Almost".to_string()
    } else if lower.contains("without fixing") || detail_lower.contains("unfixed") {
        "Typed 3×".to_string()
    } else if lower.contains("from your edits") || detail_lower.contains("from your edits") {
        "From edits".to_string()
    } else if lower.contains("undid") || detail_lower.contains("undid") {
        "From undo".to_string()
    } else {
        truncate(&item.source, 18)
    };

    let usage = if item.hits == 0 {
        "unused".to_string()
    } else {
        format!("{}×", item.hits)
    };

    format!("{source} · {usage}")
}

pub fn view(app: &App) -> Element<'_, Message> {
    let p = &app.palette;

    let tabs = container(
        row![
            tab_btn(p, "Queue", app.review_tab == ReviewTab::Queue, ReviewTab::Queue),
            tab_btn(
                p,
                "Changes",
                app.review_tab == ReviewTab::Changes,
                ReviewTab::Changes,
            ),
        ]
        .spacing(2),
    )
    .padding(3)
    .style(segmented_track_fn(p));

    let mut trailing = row![].spacing(8).align_y(Alignment::Center);
    if app.review_tab == ReviewTab::Queue {
        trailing = trailing.push(clearable_filter_input(
            p,
            "Search rules…",
            &app.review_search,
            Message::ReviewSearchChanged,
            Message::ClearReviewSearch,
            168.0.into(),
        ));
    }
    trailing = trailing.push(tabs);

    let header = page_header(p, "Review", Some(trailing.into()));

    let body = match app.review_tab {
        ReviewTab::Queue => view_queue(app),
        ReviewTab::Changes => view_changes(app),
    };

    column![header, body].height(Fill).into()
}

fn tab_btn<'a>(
    p: &crate::theme::AppPalette,
    label: &'static str,
    active: bool,
    tab: ReviewTab,
) -> Element<'a, Message> {
    button(typo::button_12(label))
        .padding([4, 11])
        .style(segment_button_style(p, active))
        .on_press(Message::ReviewTabChanged(tab))
        .into()
}

fn view_queue(app: &App) -> Element<'_, Message> {
    let p = &app.palette;
    let s = &app.snapshot;

    let filter_tabs = ReviewFilter::ALL.into_iter().fold(row![].spacing(4), |r, f| {
        r.push(underline_tab(
            p,
            f.label().to_string(),
            app.review_filter == f,
            Message::ReviewFilterChanged(f),
        ))
    });

    let toolbar = container(
        row![
            filter_tabs,
            space::horizontal(),
            button(typo::button_12("Unused"))
                .padding([5, 10])
                .style(filter_chip_style(p, app.review_unused_only))
                .on_press(Message::ReviewToggleUnused),
            pick_list(
                &ReviewSort::ALL[..],
                Some(app.review_sort),
                Message::ReviewSortChanged,
            )
            .padding([4, 8])
            .text_size(typo::INPUT_SIZE)
            .width(134)
            .style(pick_list_style(p)),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .padding([0, 14]);

    let all_visible_checked = !app.review_view.is_empty()
        && app
            .review_view
            .iter()
            .all(|&i| app.review_checked.contains(&s.review[i].id));

    let visible_checked_count = app
        .review_view
        .iter()
        .filter(|&&i| app.review_checked.contains(&s.review[i].id))
        .count();

    let mut left_col = column![].width(FillPortion(11)).height(Fill);

    if visible_checked_count > 0 {
        let can_mutate = !s.parse_locked;
        let keep_btn = maybe_locked_tooltip(
            p,
            button(
                row![
                    icons::icon(icons::CHECK, 12.0, p.accent_fg),
                    typo::button_12("Keep"),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(primary_btn(p))
            .on_press_maybe(can_mutate.then_some(Message::ReviewBatchKeep))
            .into(),
            s.parse_locked,
            "Fix rules.toml syntax error to unlock edits",
        );
        let remove_btn = maybe_locked_tooltip(
            p,
            button(
                row![
                    icons::icon(icons::TRASH, 12.0, p.danger),
                    typo::button_12("Remove"),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .style(danger_btn(p))
            .on_press_maybe(can_mutate.then_some(Message::ReviewBatchRemove))
            .into(),
            s.parse_locked,
            "Fix rules.toml syntax error to unlock edits",
        );
        let batch_bar = container(
            container(
                row![
                    typo::meta_12_strong(format!("{visible_checked_count} selected")).color(p.text),
                    space::horizontal(),
                    keep_btn,
                    remove_btn,
                    button(icons::icon(icons::CLOSE, 12.0, p.muted))
                        .padding([4, 6])
                        .style(ghost_button_style(p))
                        .on_press(Message::ReviewClearChecked),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([6, 10])
            .style(batch_bar_fn(p)),
        )
        .width(Fill)
        .padding(Padding {
            top: 8.0,
            right: 12.0,
            bottom: 4.0,
            left: 12.0,
        });

        left_col = left_col.push(batch_bar);
    } else if !app.review_view.is_empty() {
        let select_all_cb = checkbox(all_visible_checked)
            .size(15.0)
            .style(checkbox_style(p))
            .on_toggle(|_| Message::ReviewToggleSelectAllVisible);
        let count_noun = if app.review_view.len() == 1 {
            "rule"
        } else {
            "rules"
        };
        left_col = left_col.push(
            container(
                row![
                    select_all_cb,
                    typo::meta_12(format!("{} {count_noun}", app.review_view.len())).color(p.muted),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding(Padding {
                top: 8.0,
                right: 18.0,
                bottom: 2.0,
                left: 18.0,
            }),
        );
    }

    let list_inner: Element<'_, Message> = if app.review_view.is_empty() {
        let (title, hint) = if s.review.is_empty() {
            (
                "Nothing waiting for review",
                "Learned words, fixes, and undone rules appear here when ready.",
            )
        } else {
            (
                "No matching rules",
                "Try switching category tabs, clearing search, or toggling Unused.",
            )
        };
        empty_state(p, title, hint)
    } else {
        let show_sections =
            app.review_filter == ReviewFilter::All && app.review_sort == ReviewSort::Attention;
        let mut list_col = column![].spacing(2);
        let mut last_section: Option<ReviewSection> = None;

        for &idx in &app.review_view {
            let item = &s.review[idx];
            if show_sections && last_section != Some(item.section) {
                let sec = item.section;
                let top_pad = if last_section.is_none() { 4.0 } else { 12.0 };
                let sec_keep = maybe_locked_tooltip(
                    p,
                    button(typo::meta_12("Keep all"))
                        .padding([2, 7])
                        .style(ghost_button_style(p))
                        .on_press_maybe((!s.parse_locked).then_some(Message::ReviewSectionTriage {
                            section: sec,
                            keep: true,
                        }))
                        .into(),
                    s.parse_locked,
                    "Fix rules.toml syntax error to unlock edits",
                );
                let sec_remove = maybe_locked_tooltip(
                    p,
                    button(typo::meta_12("Remove all"))
                        .padding([2, 7])
                        .style(ghost_button_style(p))
                        .on_press_maybe((!s.parse_locked).then_some(Message::ReviewSectionTriage {
                            section: sec,
                            keep: false,
                        }))
                        .into(),
                    s.parse_locked,
                    "Fix rules.toml syntax error to unlock edits",
                );
                list_col = list_col.push(
                    container(
                        row![
                            typo::meta_12_strong(sec.title()).color(p.muted),
                            space::horizontal(),
                            sec_keep,
                            sec_remove,
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    )
                    .padding(Padding {
                        top: top_pad,
                        right: 10.0,
                        bottom: 4.0,
                        left: 10.0,
                    }),
                );
                last_section = Some(sec);
            }

            let selected = app.review_selected == Some(idx);
            let is_checked = app.review_checked.contains(&item.id);
            let item_id = item.id.clone();

            let badge_text = item.warning.unwrap_or(item.kind_noun);
            let badge_color = if item.warning.is_some() || item.kind_noun == "Block" {
                p.warning
            } else {
                p.muted
            };

            let row_btn = button(
                row![
                    column![
                        diff_inline(p, &item.title, p.text, false),
                        typo::meta_12(compact_review_detail(item)).color(p.muted),
                    ]
                    .spacing(2)
                    .width(Fill),
                    typo::meta_12(badge_text).color(badge_color),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([7, 10])
            .style(row_inner_button_fn(p, selected))
            .on_press(Message::ReviewSelect(idx));

            let cb = checkbox(is_checked)
                .size(15.0)
                .style(checkbox_style(p))
                .on_toggle(move |_| Message::ReviewToggleCheck(item_id.clone()));

            list_col = list_col.push(
                container(
                    row![cb, row_btn]
                        .spacing(10)
                        .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding(Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 10.0,
                })
                .style(row_container_fn(p, selected)),
            );
        }

        styled_scroll_with_id(
            p,
            SCROLL_REVIEW,
            container(list_col).width(Fill).padding([4, 8]),
        )
    };

    left_col = left_col.push(list_inner);

    let now = current_epoch_ms();
    let inspect: Element<'_, Message> =
        if let Some(item) = app.review_selected.and_then(|i| s.review.get(i)) {
            let usage_text = if item.hits == 0 {
                "Never used (0×)".to_string()
            } else {
                format!("Used {}×", item.hits)
            };
            let mut meta = column![
                kv_row(p, "Language", &item.lang_label),
                kv_row(p, "Source", &item.source),
                kv_row(p, "Usage", &usage_text),
            ]
            .spacing(5);

            if let Some(last_ms) = item.last_hit_ms {
                meta = meta.push(kv_row(
                    p,
                    "Last used",
                    &format!("{} ago", format_age_ago(now, last_ms)),
                ));
            }
            if !item.seen_apps.is_empty() {
                meta = meta.push(kv_row(p, "Seen in", &item.seen_apps.join(", ")));
            }

            let subtitle = if item.problem.is_empty() {
                item.type_badge.clone()
            } else {
                format!("{} · {}", item.type_badge, item.problem)
            };
            let subtitle_color = if item.warning.is_some() {
                p.warning
            } else {
                p.muted
            };

            let mut detail_col = column![
                column![
                    diff_inline(p, &item.title, p.text, true),
                    typo::meta_12(subtitle).color(subtitle_color),
                ]
                .spacing(4),
                space::vertical().height(6),
                h_hairline(p),
                space::vertical().height(6),
                meta,
                space::vertical().height(6),
                h_hairline(p),
                space::vertical().height(6),
                row![
                    maybe_locked_tooltip(
                        p,
                        button(
                            row![
                                icons::icon(icons::CHECK, 14.0, p.accent_fg),
                                typo::button_13("Keep"),
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                        )
                        .padding([7, 16])
                        .style(primary_btn(p))
                        .on_press_maybe((!s.parse_locked).then_some(Message::ReviewKeepSelected))
                        .into(),
                        s.parse_locked,
                        "Fix rules.toml syntax error to unlock edits",
                    ),
                    maybe_locked_tooltip(
                        p,
                        button(
                            row![
                                icons::icon(icons::TRASH, 14.0, p.danger),
                                typo::button_13("Remove"),
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                        )
                        .padding([7, 16])
                        .style(danger_btn(p))
                        .on_press_maybe((!s.parse_locked).then_some(Message::ReviewRemoveSelected))
                        .into(),
                        s.parse_locked,
                        "Fix rules.toml syntax error to unlock edits",
                    ),
                ]
                .spacing(8),
                column![
                    typo::meta_12(format!("Keep: {}", item.keep_effect)).color(p.muted),
                    typo::meta_12(format!("Remove: {}", item.remove_effect)).color(p.muted),
                ]
                .spacing(3),
                typo::meta_12("↑/↓ select · Space/Shift+Click check · K keep · D remove")
                    .color(p.muted),
            ]
            .spacing(6);

            if s.review_hidden > 0 {
                detail_col = detail_col.push(
                    typo::meta_12(format!(
                        "{} single-use rules waiting to repeat.",
                        s.review_hidden
                    ))
                    .color(p.muted),
                );
            }

            styled_scroll(p, detail_col)
        } else {
            empty_state(
                p,
                "Nothing selected",
                "Choose a review item on the left to inspect.",
            )
        };

    column![
        toolbar,
        h_hairline(p),
        row![
            left_col,
            v_divider(p),
            container(inspect)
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

fn view_changes(app: &App) -> Element<'_, Message> {
    let p = &app.palette;
    let s = &app.snapshot;
    let now = current_epoch_ms();

    if app.history.is_empty() {
        return empty_state(
            p,
            "No edits in this session",
            "Rules you add, revert, or edit in this window will appear here.",
        );
    }

    let mut filter_bar = row![
        button(typo::button_12("All"))
            .padding([4, 10])
            .style(filter_chip_style(p, app.changes_screen_filter.is_none()))
            .on_press(Message::ChangesFilterChanged(None)),
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    for scr in Screen::ALL {
        let active = app.changes_screen_filter == Some(scr);
        filter_bar = filter_bar.push(
            button(typo::button_12(scr.label(false)))
                .padding([4, 10])
                .style(filter_chip_style(p, active))
                .on_press(Message::ChangesFilterChanged(Some(scr))),
        );
    }

    let mut list = column![];
    let mut shown_count = 0;
    for (hist_idx, e) in app.history.iter().enumerate().rev() {
        if app.changes_screen_filter.is_some_and(|f| e.screen != f) {
            continue;
        }
        if shown_count > 0 {
            list = list.push(h_hairline(p));
        }
        shown_count += 1;
        let age = format_age_ago(now, e.ts_ms);
        let superseded = is_change_superseded(&app.history, hist_idx);
        let (status_color, status_text) = if superseded {
            (p.muted, "Superseded")
        } else if e.reverted {
            (p.warning, "Reverted")
        } else {
            (p.success, "Applied")
        };
        let btn_label = if e.reverted { "Reapply" } else { "Revert" };
        let btn_icon = if e.reverted { icons::REDO } else { icons::UNDO };
        let can_toggle = !s.parse_locked
            && !superseded
            && if e.reverted {
                !e.forward_ops.is_empty()
            } else {
                !e.inverse_ops.is_empty()
            };

        let lock_tooltip_active = s.parse_locked || superseded;
        let lock_tooltip_msg = if s.parse_locked {
            "Fix rules.toml syntax error to unlock edits"
        } else {
            "Superseded by a newer change"
        };
        let toggle_btn = maybe_locked_tooltip(
            p,
            button(
                row![
                    icons::icon(btn_icon, 13.0, if can_toggle { p.text } else { p.muted }),
                    typo::button_13(btn_label),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([6, 12])
            .style(ghost_button_style(p))
            .on_press_maybe(can_toggle.then_some(Message::ToggleHistoryEntry(e.id)))
            .into(),
            lock_tooltip_active,
            lock_tooltip_msg,
        );

        let jump_summary = button(
            column![
                row![
                    typo::body_14_strong(&e.summary),
                    typo::meta_12(format!("[{}]", e.screen.label(false))).color(p.muted),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                status_inline(status_color, &format!("{status_text} · {age} ago"), p.muted),
            ]
            .spacing(2)
            .width(Fill),
        )
        .width(Fill)
        .padding([4, 6])
        .style(ghost_button_style(p))
        .on_press(Message::JumpToChangeScreen(e.screen));

        list = list.push(
            container(
                row![jump_summary, toggle_btn]
                    .spacing(12)
                    .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([8, 16]),
        );
    }

    let body: Element<'_, Message> = if shown_count == 0 {
        empty_state(
            p,
            "No edits on this screen",
            "Select All above to view every change from this session.",
        )
    } else {
        styled_scroll(p, list)
    };

    column![
        container(filter_bar).width(Fill).padding([10, 20]),
        h_hairline(p),
        body,
    ]
    .height(Fill)
    .into()
}
