use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use super::app::App;
use super::theme::{
    display_setting, format_number, input_line, selected_style, split_lang_prefix, step,
    unit_hint, ACCENT, MUTED,
};
use super::types::{
    ChangeKind, Control, DictSection, Modal, RowAction, Screen, StoreOp, APP_CHOICES,
};

impl App {
    pub(super) fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let max_scroll = self.rects.get().modal_max_scroll;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match modal {
            Modal::Help { mut scroll } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1).min(max_scroll);
                    self.modal = Some(Modal::Help { scroll });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.modal = Some(Modal::Help { scroll });
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    scroll = scroll.saturating_add(5).min(max_scroll);
                    self.modal = Some(Modal::Help { scroll });
                }
                KeyCode::Char('d') if ctrl => {
                    scroll = scroll.saturating_add(5).min(max_scroll);
                    self.modal = Some(Modal::Help { scroll });
                }
                KeyCode::PageUp => {
                    scroll = scroll.saturating_sub(5);
                    self.modal = Some(Modal::Help { scroll });
                }
                KeyCode::Char('u') if ctrl => {
                    scroll = scroll.saturating_sub(5);
                    self.modal = Some(Modal::Help { scroll });
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    self.modal = Some(Modal::Help { scroll: 0 });
                }
                KeyCode::End | KeyCode::Char('G') => {
                    self.modal = Some(Modal::Help { scroll: max_scroll });
                }
                _ => {
                    self.modal = Some(Modal::Help { scroll });
                }
            },
            Modal::Info {
                title,
                lines,
                mut scroll,
            } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1).min(max_scroll);
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll,
                    });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll,
                    });
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    scroll = scroll.saturating_add(5).min(max_scroll);
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll,
                    });
                }
                KeyCode::Char('d') if ctrl => {
                    scroll = scroll.saturating_add(5).min(max_scroll);
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll,
                    });
                }
                KeyCode::PageUp => {
                    scroll = scroll.saturating_sub(5);
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll,
                    });
                }
                KeyCode::Char('u') if ctrl => {
                    scroll = scroll.saturating_sub(5);
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll,
                    });
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll: 0,
                    });
                }
                KeyCode::End | KeyCode::Char('G') => {
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll: max_scroll,
                    });
                }
                _ => {
                    self.modal = Some(Modal::Info {
                        title,
                        lines,
                        scroll,
                    });
                }
            },
            Modal::Actions {
                title,
                items,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    step(&mut selected, 1, items.len());
                    self.modal = Some(Modal::Actions {
                        title,
                        items,
                        selected,
                    });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    step(&mut selected, -1, items.len());
                    self.modal = Some(Modal::Actions {
                        title,
                        items,
                        selected,
                    });
                }
                KeyCode::Enter => {
                    if let Some(item) = items.get(selected).cloned() {
                        self.run_action(item.action);
                    }
                }
                KeyCode::Char(c) => {
                    if let Some(item) = items.iter().find(|i| i.key == c).cloned() {
                        self.run_action(item.action);
                    } else {
                        self.modal = Some(Modal::Actions {
                            title,
                            items,
                            selected,
                        });
                    }
                }
                _ => {
                    self.modal = Some(Modal::Actions {
                        title,
                        items,
                        selected,
                    })
                }
            },
            Modal::ExplainInput { mut input } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let (lang, rest) = split_lang_prefix(input.trim());
                    let words: Vec<&str> = rest.split_whitespace().collect();
                    match words.as_slice() {
                        [] => self.modal = Some(Modal::ExplainInput { input }),
                        [w] => self.run_action(RowAction::Explain {
                            lang,
                            prev: None,
                            token: (*w).to_string(),
                        }),
                        [.., p, w] => self.run_action(RowAction::Explain {
                            lang,
                            prev: Some((*p).to_string()),
                            token: (*w).to_string(),
                        }),
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                    self.modal = Some(Modal::ExplainInput { input });
                }
                KeyCode::Char(c) => {
                    input.push(c);
                    self.modal = Some(Modal::ExplainInput { input });
                }
                _ => self.modal = Some(Modal::ExplainInput { input }),
            },
            Modal::EditNumber {
                spec,
                current,
                mut input,
                mut error,
            } => {
                let (min, max, decimals, unit) = match spec.control {
                    Control::Number {
                        min,
                        max,
                        decimals,
                        unit,
                        ..
                    } => (min, max, decimals, unit),
                    _ => (0.0, 0.0, 0, ""),
                };
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        let raw = input.trim();
                        let range_msg = format!(
                            "Enter a value from {} to {}{}.",
                            format_number(min, decimals),
                            format_number(max, decimals),
                            if unit.is_empty() {
                                String::new()
                            } else {
                                format!(" {unit}")
                            }
                        );
                        let valid_value = if raw.is_empty() {
                            None
                        } else if decimals == 0 {
                            raw.parse::<i64>()
                                .ok()
                                .filter(|&v| v >= min as i64 && v <= max as i64)
                                .map(|v| v.to_string())
                        } else {
                            raw.parse::<f64>()
                                .ok()
                                .filter(|v| v.is_finite() && *v >= min && *v <= max)
                                .map(|_| raw.to_string())
                        };
                        if let Some(value) = valid_value {
                            let shown = display_setting(&spec, &value);
                            self.mutate(
                                ChangeKind::Changed,
                                vec![StoreOp::SetSetting {
                                    key: spec.key.to_string(),
                                    value,
                                }],
                                format!("{}: {shown}", spec.label),
                            );
                        } else {
                            self.modal = Some(Modal::EditNumber {
                                spec,
                                current,
                                input,
                                error: Some(range_msg),
                            });
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        error = None;
                        self.modal = Some(Modal::EditNumber {
                            spec,
                            current,
                            input,
                            error,
                        });
                    }
                    KeyCode::Char(c)
                        if c.is_ascii_digit()
                            || (c == '.' && decimals > 0 && !input.contains('.')) =>
                    {
                        input.push(c);
                        error = None;
                        self.modal = Some(Modal::EditNumber {
                            spec,
                            current,
                            input,
                            error,
                        });
                    }
                    _ => {
                        self.modal = Some(Modal::EditNumber {
                            spec,
                            current,
                            input,
                            error,
                        });
                    }
                }
            }
            Modal::AppPicker { app, mut selected } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    step(&mut selected, 1, APP_CHOICES.len());
                    self.modal = Some(Modal::AppPicker { app, selected });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    step(&mut selected, -1, APP_CHOICES.len());
                    self.modal = Some(Modal::AppPicker { app, selected });
                }
                KeyCode::Enter => {
                    let (profile, label, _) = APP_CHOICES[selected];
                    self.mutate(
                        ChangeKind::Changed,
                        vec![StoreOp::SetAppProfile {
                            app: app.clone(),
                            profile,
                        }],
                        format!("{app}: {}", label.to_lowercase()),
                    );
                }
                _ => self.modal = Some(Modal::AppPicker { app, selected }),
            },
            Modal::Form(mut form) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Tab | KeyCode::Down => {
                    form.focus = (form.focus + 1) % form.fields.len();
                    self.modal = Some(Modal::Form(form));
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.focus = (form.focus + form.fields.len() - 1) % form.fields.len();
                    self.modal = Some(Modal::Form(form));
                }
                KeyCode::Enter => match form.first_missing() {
                    Some(i) => {
                        form.focus = i;
                        self.modal = Some(Modal::Form(form));
                    }
                    None => {
                        let lang_idx = match form.section {
                            DictSection::Words => Some(1),
                            DictSection::Fixes => Some(3),
                            _ => None,
                        };
                        if let Some(i) = lang_idx {
                            let raw_lang = form.value(i).to_string();
                            if !smartkey_ui::is_valid_lang_code(&raw_lang) {
                                form.focus = i;
                                self.set_status(format!(
                                    "Invalid language code \"{raw_lang}\" — use an ISO code like en, vi, de, or zh-Hans"
                                ));
                                self.modal = Some(Modal::Form(form));
                                return;
                            }
                        }
                        let (kind, ops, msg) = form.to_ops();
                        self.mutate(kind, ops, msg);
                    }
                },
                KeyCode::Backspace => {
                    let f = form.focus;
                    form.fields[f].value.pop();
                    self.modal = Some(Modal::Form(form));
                }
                KeyCode::Char(c) => {
                    let f = form.focus;
                    form.fields[f].value.push(c);
                    self.modal = Some(Modal::Form(form));
                }
                _ => self.modal = Some(Modal::Form(form)),
            },
            Modal::Confirm {
                prompt,
                kind,
                ops,
                msg,
                clear_marks,
            } => match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    if self.mutate(kind, ops, msg) && clear_marks {
                        self.review_marked.clear();
                    }
                }
                KeyCode::Char('n') | KeyCode::Esc => self.set_status("Cancelled"),
                _ => {
                    self.modal = Some(Modal::Confirm {
                        prompt,
                        kind,
                        ops,
                        msg,
                        clear_marks,
                    })
                }
            },
        }
    }

    pub(super) fn render_modal(
        &self,
        frame: &mut Frame,
        area: Rect,
        modal: &Modal,
        rects: &mut super::types::LayoutRects,
    ) {
        let mut focus_line: Option<usize> = None;
        let mut requested_scroll: Option<u16> = None;
        let (title, lines): (String, Vec<Line>) = match modal {
            Modal::Help { scroll } => {
                requested_scroll = Some(*scroll);
                ("Keys".to_string(), self.help_lines())
            }
            Modal::Info {
                title,
                lines,
                scroll,
            } => {
                requested_scroll = Some(*scroll);
                (
                    title.clone(),
                    lines.iter().map(|l| Line::from(l.clone())).collect(),
                )
            }
            Modal::Actions {
                title,
                items,
                selected,
            } => {
                if !items.is_empty() {
                    focus_line = Some(*selected);
                }
                let mut out: Vec<Line> = Vec::new();
                if items.is_empty() {
                    out.push(Line::from(Span::styled(
                        "Nothing to do for this event.",
                        Style::default().fg(MUTED),
                    )));
                }
                let label_w = items
                    .iter()
                    .map(|i| i.label.chars().count())
                    .max()
                    .unwrap_or(0);
                for (i, item) in items.iter().enumerate() {
                    let style = if i == *selected {
                        selected_style()
                    } else {
                        Style::default()
                    };
                    out.push(Line::from(vec![
                        Span::styled(format!(" {} ", item.key), style.add_modifier(Modifier::BOLD)),
                        Span::styled(format!(" {:<label_w$}", item.label), style),
                        Span::styled(format!("   {}", item.hint), Style::default().fg(MUTED)),
                    ]));
                }
                (title.clone(), out)
            }
            Modal::ExplainInput { input } => (
                "Explain a word".to_string(),
                vec![
                    Line::from(Span::styled(
                        "Type a word, or two words for context (\"over ther\"). Prefix vi: for Vietnamese.",
                        Style::default().fg(MUTED),
                    )),
                    Line::from(""),
                    input_line(input),
                ],
            ),
            Modal::EditNumber {
                spec,
                current,
                input,
                error,
            } => {
                let range_str = match spec.control {
                    Control::Number {
                        min,
                        max,
                        decimals,
                        ..
                    } => format!(
                        "Enter {}–{}{}.",
                        format_number(min, decimals),
                        format_number(max, decimals),
                        unit_hint(spec)
                    ),
                    _ => format!("Type a new value{}.", unit_hint(spec)),
                };
                let mut out = vec![
                    Line::from(Span::styled(
                        format!("Now {}. {range_str}", display_setting(spec, current)),
                        Style::default().fg(MUTED),
                    )),
                    Line::from(""),
                    input_line(input),
                ];
                if let Some(err) = error {
                    out.push(Line::from(Span::styled(
                        err.clone(),
                        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                    )));
                }
                (spec.label.to_string(), out)
            }
            Modal::AppPicker { app, selected } => {
                focus_line = Some(2 + *selected);
                let mut out = vec![Line::from(Span::styled(
                    format!("How should SmartKey treat {app}?"),
                    Style::default().fg(MUTED),
                ))];
                out.push(Line::from(""));
                for (i, (_, label, hint)) in APP_CHOICES.iter().enumerate() {
                    let style = if i == *selected {
                        selected_style()
                    } else {
                        Style::default()
                    };
                    out.push(Line::from(vec![
                        Span::styled(format!(" {label:<9}"), style),
                        Span::styled(format!(" {hint}"), Style::default().fg(MUTED)),
                    ]));
                }
                ("App".to_string(), out)
            }
            Modal::Form(form) => {
                focus_line = Some(form.focus);
                let mut out = Vec::new();
                for (i, f) in form.fields.iter().enumerate() {
                    let focused = i == form.focus;
                    let label_style = if focused {
                        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(MUTED)
                    };
                    let opt = if f.required { "" } else { " (optional)" };
                    out.push(Line::from(vec![
                        Span::styled(format!("{:<18}", format!("{}{opt}", f.label)), label_style),
                        Span::raw(f.value.clone()),
                        Span::styled(if focused { "▏" } else { "" }, Style::default().fg(ACCENT)),
                    ]));
                }
                (format!("New {}", form.section.label().to_lowercase()), out)
            }
            Modal::Confirm { prompt, .. } => (
                "Confirm".to_string(),
                vec![Line::from(Span::styled(
                    prompt.clone(),
                    Style::default().add_modifier(Modifier::BOLD),
                ))],
            ),
        };

        let h_margin = if area.width <= 30 { 0 } else { 4 };
        let v_margin = if area.height <= 12 { 0 } else { 2 };
        let min_w = 20u16.min(area.width);
        let width = area.width.saturating_sub(h_margin).clamp(min_w, 76);
        let inner_w = width.saturating_sub(2).max(1);
        let visual_lines = super::theme::wrapped_line_count(&lines, inner_w);
        let max_h = area.height.saturating_sub(v_margin).max(3.min(area.height));
        let height = (visual_lines + 2).min(max_h).max(3.min(area.height));
        let inner_h = height.saturating_sub(2);
        let max_scroll = visual_lines.saturating_sub(inner_h);
        rects.modal_max_scroll = max_scroll;

        let scroll_y = if let Some(s) = requested_scroll {
            s.min(max_scroll)
        } else if let Some(fl) = focus_line {
            let fl = fl as u16;
            if inner_h > 0 && fl >= inner_h {
                (fl + 1).saturating_sub(inner_h).min(max_scroll)
            } else {
                0
            }
        } else {
            0
        };

        let popup = Rect::new(
            area.x + (area.width.saturating_sub(width)) / 2,
            area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        );
        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(ACCENT))
            .title(Span::styled(
                format!(" {title} "),
                Style::default().add_modifier(Modifier::BOLD),
            ));
        if requested_scroll.is_some() && max_scroll > 0 {
            block = block.title_bottom(Line::from(Span::styled(
                format!(" ↑↓ scroll ({}/{}) ", scroll_y + 1, max_scroll + 1),
                Style::default().fg(MUTED),
            )));
        }
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll_y, 0))
                .block(block),
            popup,
        );
    }

    fn help_lines(&self) -> Vec<Line<'static>> {
        let row = |k: &str, v: &str| {
            Line::from(vec![
                Span::styled(
                    format!(" {k:<14}"),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(v.to_string(), Style::default().fg(MUTED)),
            ])
        };
        let mut out = vec![
            row("1-4, tab", "switch screen"),
            row("esc / C-h l", "focus sidebar / window"),
            row("j k gg G", "move, top, bottom"),
            row("C-d/u C-f/b", "half-page / full-page"),
            row("< > + - = z", "resize panes, inspect height, reset, zoom"),
            row("u / Ctrl+r", "undo / redo change"),
            row("r / q", "reload / quit"),
            Line::from(""),
        ];
        out.extend(match self.screen {
            Screen::Activity => vec![
                row("⏎ / b a w p", "act on fix, add word, set app mode"),
                row("m", "toggle list ↔ 2×2 split view"),
                row("h l J K / [ ]", "switch split pane (in split view)"),
                row("/  f  x  e", "search, filter, explain word, on/off"),
            ],
            Screen::Review => vec![
                row("h l / [ ]", "switch Queue ↔ Recent changes"),
                row("a  d  { }", "keep, remove, jump section"),
                row("v / space", "visual range select / mark (A/D for marked)"),
            ],
            Screen::Dictionary => vec![
                row("← → / [ ]", "switch section"),
                row("n  d  v  /", "new, delete, visual select, filter"),
            ],
            Screen::Settings => vec![
                row("← → / ⏎", "change value, edit number, pick app mode"),
                row("{ }", "jump between setting groups"),
            ],
        });
        out
    }
}
