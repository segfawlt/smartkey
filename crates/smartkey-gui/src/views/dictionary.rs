use iced::widget::{button, column, container, row, space, text, text_input};
use iced::{Alignment, Element, Fill, FillPortion};
use smartkey_ui::labels::truncate;
use smartkey_ui::types::DictSection;

use crate::app::{
    clearable_filter_input, dict_form_field_id, diff_inline, empty_state, h_hairline, list_row_fn,
    maybe_locked_tooltip, mono_box_fn, page_header, pane_surface_fn, pref_group_fn, primary_btn,
    segmented_track_fn, styled_scroll, styled_scroll_with_id, underline_tab, v_divider, App,
    DictToolTab, Message, SCROLL_DICT,
};
use crate::icons;
use crate::raw_input::bypass_text_input;
use crate::theme::{
    danger_button_style, filter_chip_style, ghost_button_style, ghost_icon_danger_style,
    segment_button_style, text_input_style, PANE_PAD,
};
use crate::typo;

fn compact_source(source: &str) -> String {
    match source {
        "learned: typed 3×" => "learned (3×)".to_string(),
        "learned: undo" => "from undo".to_string(),
        other => other.to_string(),
    }
}

fn dict_empty_title(sec: DictSection) -> &'static str {
    match sec {
        DictSection::Words => "No saved words",
        DictSection::Fixes => "No custom fixes",
        DictSection::Snippets => "No snippets",
        DictSection::NeverFix => "No blocked pairs",
        DictSection::TelexKeep => "No Telex exceptions",
    }
}

fn format_dict_row(section: DictSection, cols: &[String]) -> (String, String) {
    let get = |i: usize| cols.get(i).map(String::as_str).unwrap_or("");
    match section {
        DictSection::Words => {
            let word = get(0).to_string();
            let lang = get(1);
            let source = compact_source(get(2));
            let used = get(3);
            let last_used = get(4);
            let mut sec = format!("{lang} · {source} · {used}×");
            if !last_used.is_empty() && last_used != "never" {
                sec.push_str(&format!(" · {last_used}"));
            }
            (word, sec)
        }
        DictSection::Fixes => {
            let typed = get(0);
            let becomes = get(1);
            let after = get(2);
            let lang = get(3);
            let source = compact_source(get(4));
            let used = get(5);
            let primary = if !after.is_empty() && after != "-" {
                format!("{after} {typed} → {becomes}")
            } else {
                format!("{typed} → {becomes}")
            };
            (primary, format!("{lang} · {source} · {used}×"))
        }
        DictSection::Snippets => (get(0).to_string(), format!("→ {}", get(1))),
        DictSection::NeverFix => (format!("{} → {}", get(0), get(1)), get(2).to_string()),
        DictSection::TelexKeep => (get(0).to_string(), get(1).to_string()),
    }
}

pub fn view(app: &App) -> Element<'_, Message> {
    let p = &app.palette;
    let s = &app.snapshot;

    let add_btn = maybe_locked_tooltip(
        p,
        if app.dict_add_open {
            button(
                row![
                    icons::icon(icons::CLOSE, 13.0, p.text),
                    typo::button_13("Cancel"),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([6, 12])
            .style(ghost_button_style(p))
        } else {
            button(
                row![
                    icons::icon(icons::PLUS, 13.0, p.accent_fg),
                    typo::button_13("Add"),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([6, 14])
            .style(primary_btn(p))
        }
        .on_press_maybe((!s.parse_locked).then_some(Message::DictToggleAddForm))
        .into(),
        s.parse_locked,
        "Fix rules.toml syntax error to unlock edits",
    );

    let test_btn = button(typo::button_12("Test"))
        .padding([6, 11])
        .style(filter_chip_style(p, app.dict_tool_open))
        .on_press(Message::DictToggleToolPanel);

    let trailing = row![
        clearable_filter_input(
            p,
            "Filter…",
            &app.dict_filter,
            Message::DictFilterChanged,
            Message::ClearDictFilter,
            168.0.into(),
        ),
        test_btn,
        add_btn,
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let header = page_header(p, "Dictionary", Some(trailing.into()));

    let tabs = DictSection::ALL.into_iter().fold(row![].spacing(4), |r, sec| {
        r.push(underline_tab(
            p,
            sec.label().to_string(),
            app.dict_section == sec,
            Message::DictSectionChanged(sec),
        ))
    });

    let section_bar = container(tabs).width(Fill).padding([0, 14]);

    let mut left_col = column![].width(Fill).height(Fill);

    if app.dict_add_open {
        let form_title = if app.dict_edit_delete_op.is_some() {
            format!("Edit in {}", app.dict_section.label())
        } else {
            format!("Add to {}", app.dict_section.label())
        };
        let mut form_col = column![typo::heading_14(form_title)].spacing(8);

        let field_count = app.dict_form.fields.len();
        for (i, field) in app.dict_form.fields.iter().enumerate() {
            let prompt = if field.required {
                format!("{} (required)", field.label)
            } else {
                format!("{} (optional)", field.label)
            };
            let submit_msg = if i + 1 >= field_count {
                Message::DictFormSubmit
            } else {
                Message::DictFormFocusNext(i)
            };
            form_col = form_col.push(
                row![
                    typo::meta_12(field.label).color(p.muted).width(108),
                    bypass_text_input(&prompt, &field.value)
                        .id(dict_form_field_id(i))
                        .on_input(move |v| Message::DictFormFieldChanged(i, v))
                        .on_submit(submit_msg)
                        .padding([6, 10])
                        .size(typo::INPUT_SIZE)
                        .width(Fill)
                        .style(text_input_style(p)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }

        if let Some(err) = &app.dict_form_error {
            form_col = form_col.push(typo::meta_12(err.as_str()).color(p.danger));
        }

        form_col = form_col.push(
            row![
                space::horizontal(),
                button(typo::button_13("Cancel"))
                    .padding([7, 12])
                    .style(ghost_button_style(p))
                    .on_press(Message::DictToggleAddForm),
                button(
                    row![
                        icons::icon(icons::CHECK, 13.0, p.accent_fg),
                        typo::button_13("Save"),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .padding([7, 16])
                .style(primary_btn(p))
                .on_press(Message::DictFormSubmit),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );

        left_col = left_col
            .push(
                container(
                    container(form_col)
                        .width(Fill)
                        .padding([12, 16])
                        .style(pref_group_fn(p)),
                )
                .width(Fill)
                .padding([10, 16]),
            )
            .push(h_hairline(p));
    }

    let list_body: Element<'_, Message> = if app.dict_view.is_empty() {
        let (title, hint) = if app.dict_filter.trim().is_empty() {
            (
                dict_empty_title(app.dict_section),
                "Use + Add above to add one.",
            )
        } else {
            (
                "No matching entries",
                "Clear the filter or switch dictionary sections.",
            )
        };
        empty_state(p, title, hint)
    } else {
        let mut rows = column![].spacing(2);
        for &idx in &app.dict_view {
            let item = &s.dict[idx];
            let selected = app.dict_selected == Some(idx);
            let (primary, secondary) = format_dict_row(app.dict_section, &item.cols);

            let primary_el: Element<'_, Message> =
                if matches!(app.dict_section, DictSection::Fixes | DictSection::NeverFix) {
                    let tone = if app.dict_section == DictSection::NeverFix {
                        p.warning
                    } else {
                        p.text
                    };
                    diff_inline(p, &primary, tone, false)
                } else {
                    typo::body_14_strong(primary).color(p.text).into()
                };

            let action_slot: Element<'_, Message> = if app.dict_delete_confirm == Some(idx) {
                row![
                    button(typo::button_12("Delete"))
                        .padding([4, 8])
                        .style(danger_button_style(p))
                        .on_press_maybe((!s.parse_locked).then_some(Message::DictConfirmDelete(idx))),
                    button(typo::button_12("Cancel"))
                        .padding([4, 8])
                        .style(ghost_button_style(p))
                        .on_press(Message::DictCancelDelete),
                ]
                .spacing(4)
                .align_y(Alignment::Center)
                .into()
            } else if selected {
                let edit_btn = maybe_locked_tooltip(
                    p,
                    button(
                        container(icons::icon(icons::EDIT, 13.0, p.muted))
                            .center_x(Fill)
                            .center_y(Fill),
                    )
                    .width(26)
                    .height(26)
                    .padding(0)
                    .style(ghost_button_style(p))
                    .on_press_maybe((!s.parse_locked).then_some(Message::DictEditRow(idx)))
                    .into(),
                    s.parse_locked,
                    "Fix rules.toml syntax error to unlock edits",
                );
                let del_btn = maybe_locked_tooltip(
                    p,
                    button(
                        container(icons::icon(icons::TRASH, 13.0, p.muted))
                            .center_x(Fill)
                            .center_y(Fill),
                    )
                    .width(26)
                    .height(26)
                    .padding(0)
                    .style(ghost_icon_danger_style(p))
                    .on_press_maybe((!s.parse_locked).then_some(Message::DictAskDelete(idx)))
                    .into(),
                    s.parse_locked,
                    "Fix rules.toml syntax error to unlock edits",
                );
                row![edit_btn, del_btn]
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .into()
            } else {
                space::horizontal().width(56).height(26).into()
            };

            let row_content: Element<'_, Message> = if app.dict_tool_open {
                let sec = truncate(&secondary, 56);
                row![
                    column![
                        primary_el,
                        typo::meta_12(sec)
                            .color(p.muted)
                            .wrapping(text::Wrapping::None)
                    ]
                    .spacing(2)
                    .width(Fill),
                    action_slot,
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into()
            } else {
                let sec = truncate(&secondary, 44);
                row![
                    primary_el,
                    space::horizontal(),
                    typo::meta_12(sec)
                        .color(p.muted)
                        .wrapping(text::Wrapping::None),
                    action_slot,
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into()
            };

            rows = rows.push(
                button(row_content)
                    .width(Fill)
                    .padding([6, 10])
                    .style(list_row_fn(p, selected))
                    .on_press(Message::DictSelect(idx)),
            );
        }

        styled_scroll_with_id(p, SCROLL_DICT, container(rows).width(Fill).padding([8, 12]))
    };

    left_col = left_col.push(list_body);

    let body: Element<'_, Message> = if app.dict_tool_open {
        let tool_tabs = container(
            row![
                button(typo::button_12("Explain"))
                    .padding([4, 10])
                    .style(segment_button_style(
                        p,
                        app.dict_tool_tab == DictToolTab::Explain
                    ))
                    .on_press(Message::DictToolTabChanged(DictToolTab::Explain)),
                button(typo::button_12("Playground"))
                    .padding([4, 10])
                    .style(segment_button_style(
                        p,
                        app.dict_tool_tab == DictToolTab::Playground
                    ))
                    .on_press(Message::DictToolTabChanged(DictToolTab::Playground)),
            ]
            .spacing(2),
        )
        .padding(3)
        .style(segmented_track_fn(p));

        let tool_header = container(
            row![
                tool_tabs,
                space::horizontal(),
                button(icons::icon(icons::CLOSE, 13.0, p.muted))
                    .padding([5, 6])
                    .style(ghost_button_style(p))
                    .on_press(Message::DictToggleToolPanel),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([12, 16]);

        let tool_body: Element<'_, Message> = match app.dict_tool_tab {
            DictToolTab::Explain => {
                let explain_out = if app.explain_output.is_empty() {
                    column![typo::mono_13(
                        "Enter a word, phrase (\"over ther\"), or prefix (\"vi:nuowcss\").",
                    )
                    .color(p.muted)]
                } else {
                    app.explain_output
                        .iter()
                        .fold(column![].spacing(3), |c, line| c.push(typo::mono_13(line)))
                };

                styled_scroll(
                    p,
                    container(
                        column![
                            row![
                                bypass_text_input("e.g. teh, vi:tienf", &app.explain_input)
                                    .on_input(Message::ExplainInputChanged)
                                    .on_submit(Message::RunExplain)
                                    .padding([6, 10])
                                    .size(typo::INPUT_SIZE)
                                    .width(Fill)
                                    .style(text_input_style(p)),
                                button(typo::button_13("Explain"))
                                    .padding([7, 14])
                                    .style(primary_btn(p))
                                    .on_press(Message::RunExplain),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                            container(explain_out)
                                .width(Fill)
                                .padding([10, 12])
                                .style(mono_box_fn(p)),
                        ]
                        .spacing(12),
                    )
                    .width(Fill)
                    .padding(PANE_PAD),
                )
            }
            DictToolTab::Playground => container(
                column![
                    typo::meta_12("Type a word + Space to test live autocorrect.").color(p.muted),
                    text_input("Type here + Space to test…", &app.playground)
                        .on_input(Message::PlaygroundChanged)
                        .padding([8, 10])
                        .size(typo::PLAYGROUND_INPUT_SIZE)
                        .width(Fill)
                        .style(text_input_style(p)),
                ]
                .spacing(10),
            )
            .width(Fill)
            .padding(PANE_PAD)
            .into(),
        };

        let right_col = container(
            column![tool_header, h_hairline(p), tool_body]
                .width(Fill)
                .height(Fill),
        )
        .width(FillPortion(9))
        .height(Fill)
        .style(pane_surface_fn(p));

        row![
            container(left_col).width(FillPortion(11)).height(Fill),
            v_divider(p),
            right_col,
        ]
        .height(Fill)
        .into()
    } else {
        left_col.into()
    };

    column![header, section_bar, h_hairline(p), body]
        .height(Fill)
        .into()
}
