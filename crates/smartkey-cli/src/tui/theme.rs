use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};

use crate::CliError;

pub(super) use smartkey_ui::labels::*;
use super::types::{Control, SettingSpec};

pub(super) const ACCENT: Color = Color::Cyan;
pub(super) const MUTED: Color = Color::Gray;
pub(super) const RULE: Color = Color::DarkGray;

pub(super) fn panel<'a>(title: Line<'a>, focused: bool) -> Block<'a> {
    let (border, title_style) = if focused {
        (
            Style::default().fg(ACCENT),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        )
    } else {
        (Style::default().fg(RULE), Style::default().fg(MUTED))
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(title)
        .title_style(title_style)
}

pub(super) fn selected_style() -> Style {
    Style::default()
        .fg(ACCENT)
        .add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

pub(super) fn visual_style() -> Style {
    Style::default().bg(Color::DarkGray).fg(Color::White)
}

pub(super) fn warn_line(text: &str) -> Line<'static> {
    Line::from(Span::styled(
        format!(" ⚠ {text}"),
        Style::default().fg(Color::Yellow),
    ))
}

pub(super) fn empty_state(text: &str) -> Paragraph<'static> {
    Paragraph::new(vec![
        Line::from(""),
        Line::from(Span::styled(
            format!("  {text}"),
            Style::default().fg(MUTED),
        )),
    ])
    .wrap(Wrap { trim: false })
}

pub(super) fn input_line(input: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled("> ", Style::default().fg(ACCENT)),
        Span::raw(input.to_string()),
        Span::styled("▏", Style::default().fg(ACCENT)),
    ])
}

pub(super) fn step(index: &mut usize, delta: isize, len: usize) {
    if len == 0 {
        *index = 0;
        return;
    }
    let cur = (*index).min(len - 1) as isize;
    *index = (cur + delta).clamp(0, len as isize - 1) as usize;
}

pub(super) fn clamp(index: &mut usize, len: usize) {
    if len == 0 {
        *index = 0;
    } else if *index >= len {
        *index = len - 1;
    }
}

pub(super) fn point_in(col: u16, row: u16, rect: Rect) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

pub(super) fn near_x(col: u16, target: u16) -> bool {
    col.abs_diff(target) <= 1
}

pub(super) fn near_y(row: u16, target: u16) -> bool {
    row.abs_diff(target) <= 1
}

pub(super) fn cli_error_text(err: &CliError) -> &str {
    match err {
        CliError::Usage(m) | CliError::Runtime(m) => m,
    }
}

pub(super) fn setting_value_spans(
    spec: &SettingSpec,
    value: &str,
    show_all: bool,
) -> Vec<Span<'static>> {
    match spec.control {
        Control::Toggle => {
            if value == "true" {
                vec![Span::styled("on", Style::default().fg(Color::Green))]
            } else {
                vec![Span::styled("off", Style::default().fg(MUTED))]
            }
        }
        Control::Choice(opts) if show_all => {
            let mut spans = vec![Span::styled("‹ ", Style::default().fg(MUTED))];
            let mut matched = false;
            for (v, label) in opts {
                if *v == value {
                    matched = true;
                    spans.push(Span::styled(
                        format!("[{label}]"),
                        Style::default().add_modifier(Modifier::BOLD),
                    ));
                } else {
                    spans.push(Span::styled(label.to_string(), Style::default().fg(MUTED)));
                }
                spans.push(Span::raw(" "));
            }
            if !matched {
                spans.push(Span::styled(
                    format!("[{value}]"),
                    Style::default().add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled("›", Style::default().fg(MUTED)));
            spans
        }
        Control::Choice(_) => vec![Span::raw(display_setting(spec, value))],
        Control::Number { .. } => vec![
            Span::raw(display_setting(spec, value)),
            Span::styled("   ←→ adjust", Style::default().fg(MUTED)),
        ],
    }
}

pub(super) fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> u16 {
    let max_w = width.max(1) as usize;
    let mut total = 0usize;
    for line in lines {
        let mut text = String::new();
        for s in &line.spans {
            text.push_str(s.content.as_ref());
        }
        if text.is_empty() {
            total += 1;
            continue;
        }
        let mut rows = 1usize;
        let mut col = 0usize;
        let mut chars = text.char_indices().peekable();
        while let Some(&(start, first)) = chars.peek() {
            let is_ws = first.is_whitespace();
            let mut end = text.len();
            while let Some(&(idx, c)) = chars.peek() {
                if c.is_whitespace() != is_ws {
                    end = idx;
                    break;
                }
                chars.next();
            }
            let seg = &text[start..end];
            let w = Span::raw(seg).width();
            if w == 0 {
                continue;
            }
            if is_ws {
                col += w;
                if col > max_w {
                    let extra = (col - 1) / max_w;
                    rows += extra;
                    col = ((col - 1) % max_w) + 1;
                }
            } else {
                if col > 0 && col + w > max_w {
                    rows += 1;
                    col = 0;
                }
                if col + w > max_w {
                    let extra = (w - 1) / max_w;
                    rows += extra;
                    col = ((w - 1) % max_w) + 1;
                } else {
                    col += w;
                }
            }
        }
        total += rows;
    }
    total.min(u16::MAX as usize) as u16
}
