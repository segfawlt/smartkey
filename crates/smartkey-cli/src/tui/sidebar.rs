use std::time::Instant;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use ratatui::Frame;
use smartkey_core::event_log::current_epoch_ms;

use crate::format_age_ago;

use super::app::App;
use super::theme::{panel, selected_style, truncate, warn_line, ACCENT, MUTED};
use super::types::{ActivityLayout, LayoutRects, Modal, ReviewTab, Screen};

impl App {
    pub(super) fn banner_lines(&self, width: u16) -> Vec<Line<'static>> {
        let tight = width < 60;
        let mut out = Vec::new();
        if self.parse_locked {
            let detail = self
                .parse_error
                .as_deref()
                .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
                .unwrap_or("syntax error");
            let msg = if tight {
                format!(" rules.toml error (read-only): {detail}")
            } else {
                format!(" rules.toml can't be read, so changes are blocked: {detail}")
            };
            out.push(Line::from(Span::styled(
                msg,
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
        }
        let ibus_primary = self.ibus_running && !self.fcitx5_running;
        if !self.fcitx5_running && !self.ibus_running {
            out.push(warn_line(if tight {
                "Fcitx5 stopped — not fixing"
            } else {
                "Fcitx5 is not running, so SmartKey is not fixing anything right now"
            }));
        } else if !ibus_primary && self.vi_lotus && !self.lotus_installed {
            out.push(warn_line(if tight {
                "fcitx5-lotus missing"
            } else {
                "Vietnamese support is on, but fcitx5-lotus is not installed"
            }));
        }
        out.truncate(2);
        out
    }

    pub(super) fn banner_height(
        &self,
        banners: &[Line<'static>],
        width: u16,
        term_height: u16,
    ) -> u16 {
        if banners.is_empty() {
            return 0;
        }
        let max_rows = if term_height >= 12 { 2 } else { 1 };
        let wrapped = super::theme::wrapped_line_count(banners, width);
        wrapped.clamp(1, max_rows)
    }

    /// One-row screen switcher used when zoomed or too narrow/short for the sidebar.
    pub(super) fn render_header(&self, frame: &mut Frame, area: Rect, rects: &mut LayoutRects) {
        let ultra_compact = area.width < 44;
        let short = area.width < 72;
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut col = area.x;
        let push = |spans: &mut Vec<Span<'static>>, col: &mut u16, span: Span<'static>| {
            *col = col.saturating_add(span.width() as u16);
            spans.push(span);
        };

        if ultra_compact {
            push(
                &mut spans,
                &mut col,
                if self.enabled {
                    Span::styled("● ", Style::default().fg(Color::Green))
                } else {
                    Span::styled("● ", Style::default().fg(Color::Red))
                },
            );
        } else {
            push(
                &mut spans,
                &mut col,
                Span::styled(
                    if short { " SK " } else { " SmartKey " },
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            );
            push(
                &mut spans,
                &mut col,
                if self.enabled {
                    Span::styled("● on ", Style::default().fg(Color::Green))
                } else {
                    Span::styled("● off ", Style::default().fg(Color::Red))
                },
            );
            push(&mut spans, &mut col, Span::raw("  "));
        }

        for s in Screen::ALL {
            let selected = s == self.screen;
            let style = if selected {
                Style::default()
                    .fg(ACCENT)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default().fg(MUTED)
            };
            let start = col;
            if ultra_compact {
                let tag = format!("{}{}", s.index() + 1, &s.label(true)[..3]);
                push(&mut spans, &mut col, Span::styled(tag, style));
            } else {
                push(
                    &mut spans,
                    &mut col,
                    Span::styled(format!(" {} {}", s.index() + 1, s.label(short)), style),
                );
                if s == Screen::Review && !self.review.is_empty() {
                    push(
                        &mut spans,
                        &mut col,
                        Span::styled(
                            format!(" {}", self.review.len()),
                            Style::default().fg(Color::Yellow),
                        ),
                    );
                }
            }
            let end = col.min(area.right());
            if end > start && start < area.right() {
                rects.header_tabs[s.index()] = Rect::new(start, area.y, end - start, 1);
            }
            if !ultra_compact || s.index() < 3 {
                push(&mut spans, &mut col, Span::raw(" "));
            }
        }
        if self.layout.zoomed && col + 7 <= area.right() {
            push(
                &mut spans,
                &mut col,
                Span::styled(" [zoom]", Style::default().fg(ACCENT)),
            );
        } else if !short {
            let pill = if !self.fcitx5_running && !self.ibus_running {
                Some((" · Fcitx5 off", Style::default().fg(Color::Yellow)))
            } else if self.day_fixes > 0 {
                None
            } else {
                None
            };
            if let Some((text, style)) = pill {
                if col + text.len() as u16 <= area.right() {
                    push(&mut spans, &mut col, Span::styled(text, style));
                }
            } else if self.day_fixes > 0 {
                let text = format!(" · {} fixes", self.day_fixes);
                if col + text.len() as u16 <= area.right() {
                    push(
                        &mut spans,
                        &mut col,
                        Span::styled(text, Style::default().fg(MUTED)),
                    );
                }
            }
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    /// Renders the left navigation box + rich Status box, returning nav's inner `Rect`.
    pub(super) fn render_sidebar(&self, frame: &mut Frame, area: Rect) -> Rect {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(6), Constraint::Min(0)])
            .split(area);

        let items: Vec<ListItem> = Screen::ALL
            .iter()
            .map(|&s| {
                let mut spans = vec![Span::raw(format!(" {} {}", s.index() + 1, s.label(false)))];
                if s == Screen::Review && !self.review.is_empty() {
                    spans.push(Span::styled(
                        format!(" {}", self.review.len()),
                        Style::default().fg(Color::Yellow),
                    ));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        let nav_style = if self.focus_sidebar {
            selected_style()
        } else {
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
        };
        let nav_block = panel(
            Line::from(vec![
                Span::raw(" SmartKey "),
                if self.enabled {
                    Span::styled("●", Style::default().fg(Color::Green))
                } else {
                    Span::styled("○", Style::default().fg(Color::Red))
                },
                Span::raw(" "),
            ]),
            self.focus_sidebar,
        );
        let nav_inner = nav_block.inner(rows[0]);
        let nav = List::new(items).highlight_style(nav_style).block(nav_block);
        let mut state = ListState::default();
        state.select(Some(self.screen.index()));
        frame.render_stateful_widget(nav, rows[0], &mut state);

        if rows[1].height >= 3 {
            let block = panel(Line::from(" Status "), false);
            let inner_area = block.inner(rows[1]);
            let inner_w = inner_area.width as usize;
            let inner_h = inner_area.height as usize;
            let muted = Style::default().fg(MUTED);
            let kv = |k: &str, v: String, color: Option<Color>| {
                let val_w = inner_w.saturating_sub(10).max(4);
                let val_style = match color {
                    Some(c) => Style::default().fg(c),
                    None => Style::default(),
                };
                Line::from(vec![
                    Span::styled(format!(" {k:<8} "), muted),
                    Span::styled(truncate(&v, val_w), val_style),
                ])
            };

            let updated = {
                let now = current_epoch_ms();
                let secs = now.saturating_sub(self.last_refresh_ms) / 1000;
                if secs < 2 {
                    "just now".to_string()
                } else {
                    format!("{} ago", format_age_ago(now, self.last_refresh_ms))
                }
            };
            let lotus = if !self.vi_lotus {
                ("vi off".to_string(), Some(MUTED))
            } else if self.lotus_installed {
                ("vi on".to_string(), None)
            } else {
                ("vi missing".to_string(), Some(Color::Yellow))
            };
            let last_app = self.last_app.as_deref().unwrap_or("none yet").to_string();
            let total_outcomes = self.day_fixes + self.day_undone;
            let ok_pct = (self.day_fixes * 100)
                .checked_div(total_outcomes)
                .unwrap_or(100);
            let rate_color = if total_outcomes > 0 && ok_pct < 90 {
                Color::Yellow
            } else {
                Color::Green
            };
            let active_changes = self.active_change_count();

            let ibus_primary = self.ibus_running && !self.fcitx5_running;
            let lines = if inner_h < 15 {
                let im_label = if ibus_primary { " IBus " } else { " Fcitx5 " };
                let im_active = self.fcitx5_running || self.ibus_running;
                let im_short = if im_active { "on" } else { "off" };
                let im_color = if im_active {
                    Color::Green
                } else {
                    Color::Yellow
                };
                let mut status_spans = vec![
                    Span::styled(im_label, muted),
                    Span::styled(im_short, Style::default().fg(im_color)),
                ];
                if !ibus_primary {
                    status_spans.push(Span::styled(" · ", muted));
                    status_spans.push(Span::styled(
                        lotus.0,
                        Style::default().fg(lotus.1.unwrap_or(Color::Reset)),
                    ));
                }
                let mut compact_lines = vec![
                    Line::from(status_spans),
                    Line::from(Span::styled(
                        truncate(&format!(" {} · {}", self.mode_summary, self.undo_summary), inner_w),
                        Style::default(),
                    )),
                    Line::from(vec![
                        Span::styled(format!(" {}f", self.day_fixes), Style::default().add_modifier(Modifier::BOLD)),
                        if total_outcomes > 0 {
                            Span::styled(format!(" {ok_pct}%"), Style::default().fg(rate_color))
                        } else {
                            Span::raw("")
                        },
                        Span::styled(
                            format!(" · {}u {}h", self.day_undone, self.day_by_hand),
                            muted,
                        ),
                    ]),
                    Line::from(Span::styled(
                        truncate(
                            &format!(
                                " {}w {}f {}b · {} stg",
                                self.brain_words, self.brain_fixes, self.brain_blocks, self.review_hidden
                            ),
                            inner_w,
                        ),
                        muted,
                    )),
                    Line::from(Span::styled(
                        truncate(&format!(" {updated} · {last_app}"), inner_w),
                        muted,
                    )),
                ];
                if active_changes > 0 {
                    compact_lines.push(Line::from(Span::styled(
                        format!(" {active_changes} saved"),
                        Style::default().fg(ACCENT),
                    )));
                }
                compact_lines
            } else {
                let im_key = if ibus_primary { "IBus" } else { "Fcitx5" };
                let im_active = self.fcitx5_running || self.ibus_running;
                let mut full = vec![kv(
                    im_key,
                    if im_active {
                        "running".to_string()
                    } else {
                        "stopped".to_string()
                    },
                    Some(if im_active {
                        Color::Green
                    } else {
                        Color::Yellow
                    }),
                )];
                if !ibus_primary {
                    full.push(kv("Lotus", lotus.0, lotus.1));
                }
                full.extend([
                    kv("Updated", updated, Some(MUTED)),
                    Line::from(""),
                    kv("Mode", self.mode_summary.clone(), None),
                    kv("Undo", self.undo_summary.clone(), Some(MUTED)),
                    kv("Last app", last_app, Some(MUTED)),
                    Line::from(""),
                    Line::from(Span::styled(" Last 24 hours", muted)),
                    Line::from(vec![
                        Span::styled(
                            format!(" {} fixes", self.day_fixes),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        if total_outcomes > 0 {
                            Span::styled(format!(" · {ok_pct}% ok"), Style::default().fg(rate_color))
                        } else {
                            Span::raw("")
                        },
                    ]),
                    Line::from(Span::styled(
                        format!(" {} undone · {} you", self.day_undone, self.day_by_hand),
                        muted,
                    )),
                    Line::from(""),
                    kv(
                        "Brain",
                        format!(
                            "{}w {}f {}b",
                            self.brain_words, self.brain_fixes, self.brain_blocks
                        ),
                        Some(MUTED),
                    ),
                    kv(
                        "Watching",
                        format!("{} staged", self.review_hidden),
                        Some(MUTED),
                    ),
                ]);
                if active_changes > 0 {
                    full.push(kv(
                        "Changes",
                        format!("{active_changes} saved"),
                        Some(ACCENT),
                    ));
                }
                full
            };
            frame.render_widget(Paragraph::new(lines).block(block), rows[1]);
        }
        nav_inner
    }

    pub(super) fn render_toast(&self, frame: &mut Frame, area: Rect) {
        let now = Instant::now();
        let line = match self.toast.as_ref().filter(|t| now < t.expires_at) {
            Some(t) if t.error => Line::from(Span::styled(
                format!(" {}", t.text),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )),
            Some(t) => Line::from(Span::styled(
                format!(" {}", t.text),
                Style::default().fg(ACCENT),
            )),
            None => match self.env_warnings.first() {
                Some(w) => warn_line(w),
                None => Line::default(),
            },
        };
        frame.render_widget(Paragraph::new(line), area);
    }

    pub(super) fn hint_pairs(&self) -> Vec<(&'static str, &'static str)> {
        if let Some(modal) = &self.modal {
            return match modal {
                Modal::Help { .. } | Modal::Info { .. } => {
                    vec![("↑↓", "scroll"), ("esc", "close")]
                }
                Modal::Actions { .. } => {
                    vec![("letter/⏎", "choose"), ("↑↓", "move"), ("esc", "close")]
                }
                Modal::ExplainInput { .. } => vec![("⏎", "explain"), ("esc", "cancel")],
                Modal::EditNumber { .. } => vec![("⏎", "save"), ("esc", "cancel")],
                Modal::AppPicker { .. } => vec![("↑↓", "choose"), ("⏎", "save"), ("esc", "cancel")],
                Modal::Form(_) => vec![("tab", "next field"), ("⏎", "save"), ("esc", "cancel")],
                Modal::Confirm { .. } => vec![("y", "yes"), ("n/esc", "no")],
            };
        }
        if self.filter_editing {
            return vec![("type", "to filter"), ("⏎", "done"), ("esc", "clear")];
        }
        if self.focus_sidebar {
            return vec![
                ("↑↓", "switch screen"),
                ("⏎", "open"),
                ("<>", "resize"),
                ("?", "help"),
                ("q", "quit"),
            ];
        }
        if self.visual_anchor.is_some() {
            return match self.screen {
                Screen::Review => vec![
                    ("j k", "extend"),
                    ("a", "keep"),
                    ("d", "remove"),
                    ("space", "mark"),
                    ("esc", "cancel"),
                ],
                _ => vec![("j k", "extend"), ("d", "delete"), ("esc", "cancel")],
            };
        }
        let mut pairs = match self.screen {
            Screen::Activity => match self.activity_layout {
                ActivityLayout::List => vec![
                    ("j k", "move"),
                    ("⏎", "actions"),
                    ("m", "split"),
                    ("/", "search"),
                    ("f", "filter"),
                    ("z", "zoom"),
                ],
                ActivityLayout::Split => vec![
                    ("j k", "move"),
                    ("h l J K", "pane"),
                    ("⏎", "actions"),
                    ("m", "list"),
                    ("/", "search"),
                    ("z", "zoom"),
                ],
            },
            Screen::Review => match self.review_tab {
                ReviewTab::Queue => vec![
                    ("h l", "tab"),
                    ("v", "visual"),
                    ("a", "keep"),
                    ("d", "remove"),
                    ("space", "mark"),
                ],
                ReviewTab::Changes => vec![("h l", "tab"), ("j k", "move"), ("u / ⏎", "revert")],
            },
            Screen::Dictionary => vec![
                ("←→", "section"),
                ("v", "visual"),
                ("n", "new"),
                ("d", "delete"),
                ("/", "filter"),
            ],
            Screen::Settings => vec![("j k", "move"), ("←→", "change"), ("{}", "section")],
        };
        if !self.undo_stack.is_empty()
            && !(self.screen == Screen::Review && self.review_tab == ReviewTab::Changes)
        {
            pairs.push(("u", "undo"));
        }
        if !self.redo_stack.is_empty() {
            pairs.push(("C-r", "redo"));
        }
        pairs.extend([
            ("<>", "resize"),
            ("esc", "sidebar"),
            ("?", "help"),
            ("q", "quit"),
        ]);
        pairs
    }

    pub(super) fn render_hints(&self, frame: &mut Frame, area: Rect) {
        let pairs = self.hint_pairs();
        let avail = area.width as usize;
        if avail <= 1 {
            return;
        }
        let item_width = |k: &str, l: &str| {
            k.chars().count() + if l.is_empty() { 0 } else { 1 + l.chars().count() }
        };
        let (head, tail): (&[(&str, &str)], Vec<(&str, &str)>) =
            if pairs.ends_with(&[("?", "help"), ("q", "quit")]) {
                let compact_tail = area.width < 32;
                let t = if compact_tail {
                    vec![("?", ""), ("q", "")]
                } else {
                    vec![("?", "help"), ("q", "quit")]
                };
                (&pairs[..pairs.len() - 2], t)
            } else {
                (&pairs[..], Vec::new())
            };

        let tail_w: usize = tail
            .iter()
            .enumerate()
            .map(|(i, (k, l))| item_width(k, l) + if i > 0 { 3 } else { 0 })
            .sum();

        let mut chosen: Vec<(&str, &str)> = Vec::new();
        let mut used = 1usize; // leading space
        for &(k, l) in head {
            let gap = if chosen.is_empty() { 0 } else { 3 };
            let w = gap + item_width(k, l);
            let reserve = if tail.is_empty() { 0 } else { 3 + tail_w };
            if used + w + reserve <= avail {
                used += w;
                chosen.push((k, l));
            }
        }
        for (k, l) in tail {
            let gap = if chosen.is_empty() { 0 } else { 3 };
            let w = gap + item_width(k, l);
            if used + w <= avail {
                used += w;
                chosen.push((k, l));
            }
        }

        let mut spans = vec![Span::raw(" ")];
        for (i, (k, label)) in chosen.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("   "));
            }
            spans.push(Span::styled(
                k,
                Style::default().add_modifier(Modifier::BOLD),
            ));
            if !label.is_empty() {
                spans.push(Span::styled(
                    format!(" {label}"),
                    Style::default().fg(MUTED),
                ));
            }
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }
}
