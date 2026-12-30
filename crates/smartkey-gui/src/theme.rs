use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use iced::theme::palette::{self, Extended, Pair, Palette};
use iced::widget::{
    button, checkbox, container, pick_list, rule, scrollable, text_input, toggler,
};
use iced::{Background, Border, Color, Shadow, Theme};

pub const SCALE_MIN: f32 = 0.80;
pub const SCALE_MAX: f32 = 1.75;

pub const HEADER_H: f32 = 48.0;
pub const SIDEBAR_W: f32 = 196.0;
pub const PANE_PAD: [u16; 2] = [16, 20];
pub const SEARCH_W: f32 = 180.0;
pub const TOGGLER_SIZE: f32 = 18.0;

pub const R_CONTROL: f32 = 6.0;
pub const R_TRACK: f32 = 7.0;
pub const R_GROUP: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "Auto",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPalette {
    pub bg: Color,
    pub surface: Color,
    pub elevated: Color,
    pub track_bg: Color,
    pub surface_alt: Color,
    pub sidebar: Color,
    pub border: Color,
    pub hairline: Color,
    pub hover_bg: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_fg: Color,
    pub selection_bg: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub is_dark: bool,
    pub source_label: String,
    pub watched_paths: Vec<(PathBuf, Option<SystemTime>)>,
}

impl AppPalette {
    fn from_base(
        bg: Color,
        text: Color,
        accent: Color,
        accent_fg: Color,
        danger: Color,
        source_label: impl Into<String>,
        watched_paths: Vec<(PathBuf, Option<SystemTime>)>,
    ) -> Self {
        let is_dark = luminance(bg) < 0.45;
        let (sidebar, surface, elevated, track_bg, surface_alt, selection_bg, hover_bg, border, hairline, muted, success, warning) =
            if is_dark {
                (
                    blend(bg, Color::BLACK, 0.14),
                    blend(bg, Color::WHITE, 0.045),
                    blend(bg, Color::WHITE, 0.10),
                    blend(bg, Color::BLACK, 0.22),
                    blend(bg, Color::BLACK, 0.10),
                    blend(bg, Color::WHITE, 0.08),
                    blend(bg, Color::WHITE, 0.04),
                    blend(bg, text, 0.13),
                    blend(bg, text, 0.075),
                    blend(text, bg, 0.36),
                    hex(0x5CC88B),
                    hex(0xE6B450),
                )
            } else {
                // Only a near-pure-white canvas cannot lift surfaces above bg;
                // #F6F7F9 (luminance ~0.968) still needs a lighter surface.
                let (surface, elevated) = if luminance(bg) > 0.99 {
                    (blend(bg, text, 0.022), blend(bg, text, 0.045))
                } else {
                    (blend(bg, Color::WHITE, 0.60), Color::WHITE)
                };
                (
                    blend(bg, text, 0.045),
                    surface,
                    elevated,
                    blend(bg, text, 0.075),
                    blend(bg, text, 0.035),
                    blend(bg, text, 0.075),
                    blend(bg, text, 0.04),
                    blend(bg, text, 0.13),
                    blend(bg, text, 0.08),
                    hex(0x5E6775),
                    hex(0x18794E),
                    hex(0xAD6800),
                )
            };

        Self {
            bg,
            surface,
            elevated,
            track_bg,
            surface_alt,
            sidebar,
            border,
            hairline,
            hover_bg,
            text,
            muted,
            accent,
            accent_fg,
            selection_bg,
            success,
            warning,
            danger,
            is_dark,
            source_label: source_label.into(),
            watched_paths,
        }
    }

    pub fn neutral_light(source_label: impl Into<String>) -> Self {
        let bg = hex(0xF6F7F9);
        let text = hex(0x161A20);
        let accent = hex(0x2F6FEB);
        Self::from_base(
            bg,
            text,
            accent,
            Color::WHITE,
            hex(0xC9372C),
            source_label,
            Vec::new(),
        )
    }

    pub fn neutral_dark(source_label: impl Into<String>) -> Self {
        let bg = hex(0x14171C);
        let text = hex(0xF1F4F9);
        let accent = hex(0x7CB9F4);
        Self::from_base(
            bg,
            text,
            accent,
            hex(0x0B253A),
            hex(0xF2736D),
            source_label,
            Vec::new(),
        )
    }

    pub fn resolve(choice: ThemeChoice, system_mode: iced::theme::Mode) -> Self {
        match choice {
            ThemeChoice::Light => Self::neutral_light("Light"),
            ThemeChoice::Dark => Self::neutral_dark("Dark"),
            ThemeChoice::System => {
                #[cfg(not(windows))]
                {
                    if let Some(p) = detect_linux_system_palette() {
                        return p;
                    }
                }
                match system_mode {
                    iced::theme::Mode::Dark => Self::neutral_dark("OS Dark"),
                    iced::theme::Mode::Light | iced::theme::Mode::None => {
                        Self::neutral_light("OS Light")
                    }
                }
            }
        }
    }

    pub fn has_watched_changes(&self) -> bool {
        self.watched_paths
            .iter()
            .any(|(path, prev)| file_mtime(path) != *prev)
    }

    pub fn to_iced_theme(&self) -> Theme {
        let palette = Palette {
            background: self.bg,
            text: self.text,
            primary: self.accent,
            success: self.success,
            warning: self.warning,
            danger: self.danger,
        };
        let is_dark = self.is_dark;
        let bg = self.bg;
        let surface = self.surface;
        let surface_alt = self.surface_alt;
        let text = self.text;
        let border = self.border;
        let accent = self.accent;
        let accent_fg = self.accent_fg;
        let selection_bg = self.selection_bg;
        let danger = self.danger;
        let warning = self.warning;
        let success = self.success;

        Theme::custom_with_fn("SmartKeySystem", palette, move |p| {
            let mut ext = Extended::generate(p);
            ext.is_dark = is_dark;
            ext.background = palette::Background {
                base: Pair::new(bg, text),
                weakest: Pair::new(surface, text),
                weaker: Pair::new(surface, text),
                weak: Pair::new(surface_alt, text),
                neutral: Pair::new(surface, text),
                strong: Pair::new(border, text),
                stronger: Pair::new(border, text),
                strongest: Pair::new(border, text),
            };
            ext.primary = palette::Primary {
                base: Pair::new(accent, accent_fg),
                weak: Pair::new(selection_bg, text),
                strong: Pair::new(accent, accent_fg),
            };
            ext.success = palette::Success {
                base: Pair::new(success, Color::WHITE),
                weak: Pair::new(blend(surface, success, 0.16), text),
                strong: Pair::new(success, Color::WHITE),
            };
            ext.warning = palette::Warning {
                base: Pair::new(warning, Color::BLACK),
                weak: Pair::new(blend(surface, warning, 0.16), text),
                strong: Pair::new(warning, Color::BLACK),
            };
            ext.danger = palette::Danger {
                base: Pair::new(danger, Color::WHITE),
                weak: Pair::new(blend(surface, danger, 0.18), text),
                strong: Pair::new(danger, Color::WHITE),
            };
            ext
        })
    }
}

pub fn format_hex(c: Color) -> String {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

const fn hex(rgb: u32) -> Color {
    Color::from_rgb(
        ((rgb >> 16) & 0xff) as f32 / 255.0,
        ((rgb >> 8) & 0xff) as f32 / 255.0,
        (rgb & 0xff) as f32 / 255.0,
    )
}

fn luminance(c: Color) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

pub fn blend(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::from_rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

fn contrast_fg(bg: Color, dark_text: Color, light_text: Color) -> Color {
    if luminance(bg) > 0.48 {
        light_text
    } else {
        dark_text
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

// -- Widget styles (Ruled T-frame: flat surfaces, 1px dividers/hairlines) -----

pub fn hairline_rule_style(p: &AppPalette) -> impl Fn(&Theme) -> rule::Style {
    let color = p.hairline;
    move |_| rule::Style {
        color,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

pub fn divider_rule_style(p: &AppPalette) -> impl Fn(&Theme) -> rule::Style {
    let color = p.border;
    move |_| rule::Style {
        color,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

pub fn sidebar_surface_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.sidebar)),
        border: Border::default(),
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn pane_surface_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.bg)),
        border: Border::default(),
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn footer_bar_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.sidebar)),
        border: Border::default(),
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn banner_strip_style(p: &AppPalette, error: bool) -> container::Style {
    let tone = if error { p.danger } else { p.warning };
    container::Style {
        background: Some(Background::Color(blend(p.bg, tone, 0.12))),
        border: Border::default(),
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn pref_group_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        border: Border {
            color: p.hairline,
            width: 1.0,
            radius: R_GROUP.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn search_box_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: R_CONTROL.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn segmented_track_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.track_bg)),
        border: Border {
            color: p.hairline,
            width: 1.0,
            radius: R_TRACK.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn mono_box_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface_alt)),
        border: Border {
            color: p.hairline,
            width: 1.0,
            radius: R_CONTROL.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn batch_bar_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: R_CONTROL.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn kbd_chip_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 4.0.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn tooltip_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.elevated)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: R_CONTROL.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn overlay_backdrop_style() -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.50))),
        border: Border::default(),
        text_color: None,
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn modal_card_style(p: &AppPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.bg)),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 10.0.into(),
        },
        text_color: Some(p.text),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn dot_circle_style(color: Color) -> container::Style {
    container::Style {
        background: Some(Background::Color(color)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 999.0.into(),
        },
        text_color: None,
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn tab_indicator_style(p: &AppPalette, active: bool) -> container::Style {
    container::Style {
        background: active.then_some(Background::Color(p.text)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 1.0.into(),
        },
        text_color: None,
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn tab_button_style(
    p: &AppPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let text = p.text;
    let muted = p.muted;
    move |_, status| {
        let is_hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: None,
            text_color: if active || is_hover { text } else { muted },
            border: Border::default(),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn row_container_style(p: &AppPalette, selected: bool) -> container::Style {
    if selected {
        container::Style {
            background: Some(Background::Color(p.selection_bg)),
            border: Border {
                color: p.hairline,
                width: 1.0,
                radius: R_CONTROL.into(),
            },
            text_color: Some(p.text),
            shadow: Shadow::default(),
            snap: true,
        }
    } else {
        container::Style {
            background: None,
            border: Border::default(),
            text_color: Some(p.text),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn row_inner_button_style(
    p: &AppPalette,
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let hover = p.hover_bg;
    let text = p.text;
    move |_, status| {
        let is_hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: (!selected && is_hover).then_some(Background::Color(hover)),
            text_color: text,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: R_CONTROL.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn filter_chip_style(
    p: &AppPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let active_bg = p.selection_bg;
    let active_border = p.border;
    let idle_border = p.hairline;
    let hover = p.hover_bg;
    let text = p.text;
    let muted = p.muted;
    move |_, status| {
        let is_hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        if active {
            button::Style {
                background: Some(Background::Color(active_bg)),
                text_color: text,
                border: Border {
                    color: active_border,
                    width: 1.0,
                    radius: R_CONTROL.into(),
                },
                shadow: Shadow::default(),
                snap: true,
            }
        } else {
            button::Style {
                background: is_hover.then_some(Background::Color(hover)),
                text_color: if is_hover { text } else { muted },
                border: Border {
                    color: idle_border,
                    width: 1.0,
                    radius: R_CONTROL.into(),
                },
                shadow: Shadow::default(),
                snap: true,
            }
        }
    }
}

pub fn checkbox_style(
    p: &AppPalette,
) -> impl Fn(&Theme, checkbox::Status) -> checkbox::Style {
    let accent = p.accent;
    let accent_fg = p.accent_fg;
    let surface = p.surface;
    let surface_alt = p.surface_alt;
    let border = p.border;
    let hover_border = blend(p.border, p.text, 0.30);
    let hairline = p.hairline;
    let muted = p.muted;
    move |_, status| match status {
        checkbox::Status::Active { is_checked } => checkbox::Style {
            background: Background::Color(if is_checked { accent } else { surface }),
            icon_color: accent_fg,
            border: Border {
                color: if is_checked { accent } else { border },
                width: 1.0,
                radius: 4.0.into(),
            },
            text_color: None,
        },
        checkbox::Status::Hovered { is_checked } => checkbox::Style {
            background: Background::Color(if is_checked {
                blend(accent, accent_fg, 0.08)
            } else {
                surface_alt
            }),
            icon_color: accent_fg,
            border: Border {
                color: if is_checked { accent } else { hover_border },
                width: 1.0,
                radius: 4.0.into(),
            },
            text_color: None,
        },
        checkbox::Status::Disabled { is_checked } => checkbox::Style {
            background: Background::Color(if is_checked { hairline } else { surface_alt }),
            icon_color: muted,
            border: Border {
                color: hairline,
                width: 1.0,
                radius: 4.0.into(),
            },
            text_color: None,
        },
    }
}

pub fn segment_button_style(
    p: &AppPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let active_bg = p.elevated;
    let active_border = if p.is_dark {
        Color::TRANSPARENT
    } else {
        p.hairline
    };
    let active_border_w = if p.is_dark { 0.0 } else { 1.0 };
    let hover = p.hover_bg;
    let text = p.text;
    let muted = p.muted;
    move |_, status| {
        if active {
            button::Style {
                background: Some(Background::Color(active_bg)),
                text_color: text,
                border: Border {
                    color: active_border,
                    width: active_border_w,
                    radius: R_CONTROL.into(),
                },
                shadow: Shadow::default(),
                snap: true,
            }
        } else {
            let is_hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: is_hover.then_some(Background::Color(hover)),
                text_color: if is_hover { text } else { muted },
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: R_CONTROL.into(),
                },
                shadow: Shadow::default(),
                snap: true,
            }
        }
    }
}

pub fn nav_item_style(
    p: &AppPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let active_bg = p.selection_bg;
    let hover = p.hover_bg;
    let text = p.text;
    let muted = p.muted;
    move |_, status| {
        let is_hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let bg = if active {
            Some(Background::Color(active_bg))
        } else if is_hover {
            Some(Background::Color(hover))
        } else {
            None
        };
        button::Style {
            background: bg,
            text_color: if active || is_hover { text } else { muted },
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: R_CONTROL.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn list_row_style(
    p: &AppPalette,
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let selection = p.selection_bg;
    let border_sel = p.hairline;
    let hover = p.hover_bg;
    let text = p.text;
    move |_, status| {
        let is_hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let (bg, border) = if selected {
            (
                Some(Background::Color(selection)),
                Border {
                    color: border_sel,
                    width: 1.0,
                    radius: R_CONTROL.into(),
                },
            )
        } else if is_hover {
            (
                Some(Background::Color(hover)),
                Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: R_CONTROL.into(),
                },
            )
        } else {
            (
                None,
                Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: R_CONTROL.into(),
                },
            )
        };
        button::Style {
            background: bg,
            text_color: text,
            border,
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn sidebar_status_btn_style(
    p: &AppPalette,
    warn: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let hover_bg = p.hover_bg;
    let text = if warn { p.warning } else { p.text };
    move |_, status| {
        let is_hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: is_hover.then_some(Background::Color(hover_bg)),
            text_color: text,
            border: Border::default(),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn action_row_style(p: &AppPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    let hover = p.hover_bg;
    let text = p.text;
    let muted = blend(p.muted, p.bg, 0.45);
    move |_, status| match status {
        button::Status::Disabled => button::Style {
            background: None,
            text_color: muted,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Hovered | button::Status::Pressed => button::Style {
            background: Some(Background::Color(hover)),
            text_color: text,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Active => button::Style {
            background: None,
            text_color: text,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
    }
}

pub fn ghost_button_style(p: &AppPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    let hover = p.hover_bg;
    let text = p.text;
    let muted = p.muted;
    let dim = blend(muted, p.bg, 0.50);
    move |_, status| match status {
        button::Status::Disabled => button::Style {
            background: None,
            text_color: dim,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Hovered | button::Status::Pressed => button::Style {
            background: Some(Background::Color(hover)),
            text_color: text,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Active => button::Style {
            background: None,
            text_color: muted,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
    }
}

pub fn ghost_icon_danger_style(
    p: &AppPalette,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let danger = p.danger;
    let hover_tint = blend(p.bg, danger, 0.16);
    let hover_border = blend(p.surface, danger, 0.40);
    let muted = p.muted;
    let dim = blend(muted, p.bg, 0.50);
    move |_, status| match status {
        button::Status::Disabled => button::Style {
            background: None,
            text_color: dim,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Hovered | button::Status::Pressed => button::Style {
            background: Some(Background::Color(hover_tint)),
            text_color: danger,
            border: Border {
                color: hover_border,
                width: 1.0,
                radius: R_CONTROL.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Active => button::Style {
            background: None,
            text_color: muted,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
    }
}

pub fn primary_button_style(p: &AppPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    let accent = p.accent;
    let accent_fg = p.accent_fg;
    let dim = blend(p.muted, p.bg, 0.35);
    let surface_alt = p.surface_alt;
    move |_, status| match status {
        button::Status::Disabled => button::Style {
            background: Some(Background::Color(surface_alt)),
            text_color: dim,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Hovered | button::Status::Pressed => button::Style {
            background: Some(Background::Color(blend(accent, accent_fg, 0.10))),
            text_color: accent_fg,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Active => button::Style {
            background: Some(Background::Color(accent)),
            text_color: accent_fg,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
    }
}

pub fn danger_button_style(p: &AppPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    let danger = p.danger;
    let surface = p.surface;
    let surface_alt = p.surface_alt;
    let text = p.text;
    let dim = blend(p.muted, p.bg, 0.35);
    move |_, status| match status {
        button::Status::Disabled => button::Style {
            background: Some(Background::Color(surface_alt)),
            text_color: dim,
            border: Border {
                radius: R_CONTROL.into(),
                ..Default::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Hovered | button::Status::Pressed => button::Style {
            background: Some(Background::Color(blend(surface, danger, 0.22))),
            text_color: text,
            border: Border {
                color: blend(surface, danger, 0.55),
                width: 1.0,
                radius: R_CONTROL.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Active => button::Style {
            background: Some(Background::Color(blend(surface, danger, 0.12))),
            text_color: danger,
            border: Border {
                color: blend(surface, danger, 0.42),
                width: 1.0,
                radius: R_CONTROL.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        },
    }
}

pub fn borderless_input_style(
    p: &AppPalette,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    let text = p.text;
    let muted = p.muted;
    let selection = p.selection_bg;
    move |_, status| text_input::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: Border::default(),
        icon: muted,
        placeholder: muted,
        value: if matches!(status, text_input::Status::Disabled) {
            muted
        } else {
            text
        },
        selection,
    }
}

pub fn text_input_style(
    p: &AppPalette,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    let surface = p.surface;
    let surface_alt = p.surface_alt;
    let hairline = p.hairline;
    let border = p.border;
    let text = p.text;
    let muted = p.muted;
    let accent = p.accent;
    let selection = p.selection_bg;
    move |_, status| {
        let (background, border_color, val_color) = match status {
            text_input::Status::Active => (Background::Color(surface), border, text),
            text_input::Status::Hovered => (
                Background::Color(surface),
                blend(border, text, 0.25),
                text,
            ),
            text_input::Status::Focused { .. } => (Background::Color(surface), accent, text),
            text_input::Status::Disabled => (Background::Color(surface_alt), hairline, muted),
        };
        text_input::Style {
            background,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: R_CONTROL.into(),
            },
            icon: muted,
            placeholder: muted,
            value: val_color,
            selection,
        }
    }
}

pub fn input_error_style(
    p: &AppPalette,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    let surface = p.surface;
    let surface_alt = p.surface_alt;
    let text = p.text;
    let muted = p.muted;
    let selection = p.selection_bg;
    let danger = p.danger;
    move |_, status| {
        let disabled = matches!(status, text_input::Status::Disabled);
        text_input::Style {
            background: Background::Color(if disabled { surface_alt } else { surface }),
            border: Border {
                color: danger,
                width: 1.25,
                radius: R_CONTROL.into(),
            },
            icon: muted,
            placeholder: muted,
            value: if disabled { muted } else { text },
            selection,
        }
    }
}

pub fn toggler_style(p: &AppPalette) -> impl Fn(&Theme, toggler::Status) -> toggler::Style {
    let accent = p.accent;
    let accent_fg = p.accent_fg;
    let off_track = blend(p.bg, p.text, 0.22);
    let off_hover = blend(p.bg, p.text, 0.30);
    let knob_off = if p.is_dark { p.text } else { Color::WHITE };
    let disabled_bg = p.hairline;
    let disabled_knob = p.muted;
    move |_, status| match status {
        toggler::Status::Active { is_toggled } => toggler::Style {
            background: Background::Color(if is_toggled { accent } else { off_track }),
            background_border_width: 0.0,
            background_border_color: Color::TRANSPARENT,
            foreground: Background::Color(if is_toggled { accent_fg } else { knob_off }),
            foreground_border_width: 0.0,
            foreground_border_color: Color::TRANSPARENT,
            text_color: None,
            border_radius: None,
            padding_ratio: 0.14,
        },
        toggler::Status::Hovered { is_toggled } => toggler::Style {
            background: Background::Color(if is_toggled {
                blend(accent, accent_fg, 0.08)
            } else {
                off_hover
            }),
            background_border_width: 0.0,
            background_border_color: Color::TRANSPARENT,
            foreground: Background::Color(if is_toggled { accent_fg } else { knob_off }),
            foreground_border_width: 0.0,
            foreground_border_color: Color::TRANSPARENT,
            text_color: None,
            border_radius: None,
            padding_ratio: 0.14,
        },
        toggler::Status::Disabled { .. } => toggler::Style {
            background: Background::Color(disabled_bg),
            background_border_width: 0.0,
            background_border_color: Color::TRANSPARENT,
            foreground: Background::Color(disabled_knob),
            foreground_border_width: 0.0,
            foreground_border_color: Color::TRANSPARENT,
            text_color: None,
            border_radius: None,
            padding_ratio: 0.14,
        },
    }
}

pub fn pick_list_style(p: &AppPalette) -> impl Fn(&Theme, pick_list::Status) -> pick_list::Style {
    let surface = p.surface;
    let surface_alt = p.surface_alt;
    let text = p.text;
    let muted = p.muted;
    let border = p.border;
    let accent = p.accent;
    move |_, status| {
        let (bg, border_color) = match status {
            pick_list::Status::Active => (surface, border),
            pick_list::Status::Hovered => (surface_alt, blend(border, text, 0.25)),
            pick_list::Status::Opened { .. } => (surface, accent),
        };
        pick_list::Style {
            text_color: text,
            placeholder_color: muted,
            handle_color: muted,
            background: Background::Color(bg),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: R_CONTROL.into(),
            },
        }
    }
}

pub fn scrollable_style(
    p: &AppPalette,
) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    let idle = blend(p.bg, p.text, 0.18);
    let active_hover = blend(p.bg, p.text, 0.24);
    let bar_hover = blend(p.bg, p.text, 0.36);
    let accent = p.accent;
    move |theme, status| {
        let mut base = scrollable::default(theme, status);
        let mk_rail = |color: Color| scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller {
                background: Background::Color(color),
                border: Border {
                    radius: 3.0.into(),
                    ..Default::default()
                },
            },
        };
        let (v_color, h_color) = match status {
            scrollable::Status::Active { .. } => (idle, idle),
            scrollable::Status::Hovered {
                is_horizontal_scrollbar_hovered,
                is_vertical_scrollbar_hovered,
                ..
            } => (
                if is_vertical_scrollbar_hovered {
                    bar_hover
                } else {
                    active_hover
                },
                if is_horizontal_scrollbar_hovered {
                    bar_hover
                } else {
                    active_hover
                },
            ),
            scrollable::Status::Dragged {
                is_horizontal_scrollbar_dragged,
                is_vertical_scrollbar_dragged,
                ..
            } => (
                if is_vertical_scrollbar_dragged {
                    accent
                } else {
                    bar_hover
                },
                if is_horizontal_scrollbar_dragged {
                    accent
                } else {
                    bar_hover
                },
            ),
        };
        base.vertical_rail = mk_rail(v_color);
        base.horizontal_rail = mk_rail(h_color);
        base.gap = None;
        base
    }
}

// -- Linux Desktop Theme File Parsers (zero GTK/Qt library links) ------------

#[cfg(not(windows))]
fn xdg_config_home() -> Option<PathBuf> {
    if let Some(v) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    smartkey_core::resolve_home_dir().map(|h| h.join(".config"))
}

#[cfg(not(windows))]
fn detect_linux_system_palette() -> Option<AppPalette> {
    let cfg = xdg_config_home()?;
    for (label, rel) in [("GTK4", "gtk-4.0/gtk.css"), ("GTK3", "gtk-3.0/gtk.css")] {
        let p = cfg.join(rel);
        if p.exists() {
            if let Some(pal) = parse_gtk_css_palette(&p, label) {
                return Some(pal);
            }
        }
    }
    let kde = cfg.join("kdeglobals");
    if kde.exists() {
        if let Some(pal) = parse_kdeglobals_palette(&kde) {
            return Some(pal);
        }
    }
    let qt6ct = cfg.join("qt6ct/qt6ct.conf");
    if qt6ct.exists() {
        if let Some(pal) = parse_qt6ct_palette(&qt6ct) {
            return Some(pal);
        }
    }
    None
}

pub fn parse_gtk_css_palette(entry: &Path, source_label: &str) -> Option<AppPalette> {
    let mut raw_tokens: BTreeMap<String, String> = BTreeMap::new();
    let mut visited = HashSet::new();
    let mut watched = Vec::new();
    collect_gtk_tokens(entry, 0, &mut visited, &mut watched, &mut raw_tokens);
    if raw_tokens.is_empty() {
        return None;
    }

    let bg = resolve_gtk_token(&raw_tokens, &["window_bg_color", "theme_bg_color"], 0)?;
    let text = resolve_gtk_token(&raw_tokens, &["window_fg_color", "theme_fg_color"], 0)?;
    let is_dark = luminance(bg) < 0.45;

    let accent = resolve_gtk_token(
        &raw_tokens,
        &["accent_bg_color", "accent_color", "theme_selected_bg_color"],
        0,
    )
    .unwrap_or_else(|| {
        if is_dark {
            hex(0x7CB9F4)
        } else {
            hex(0x2F6FEB)
        }
    });
    let accent_fg = resolve_gtk_token(
        &raw_tokens,
        &["accent_fg_color", "theme_selected_fg_color"],
        0,
    )
    .unwrap_or_else(|| contrast_fg(accent, hex(0xF8FAFC), hex(0x0D1520)));

    let danger = resolve_gtk_token(&raw_tokens, &["destructive_bg_color", "error_bg_color"], 0)
        .unwrap_or_else(|| {
            if is_dark {
                hex(0xF2736D)
            } else {
                hex(0xC9372C)
            }
        });

    Some(AppPalette::from_base(
        bg,
        text,
        accent,
        accent_fg,
        danger,
        source_label,
        watched,
    ))
}

fn collect_gtk_tokens(
    path: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    watched: &mut Vec<(PathBuf, Option<SystemTime>)>,
    tokens: &mut BTreeMap<String, String>,
) {
    if depth > 3 {
        return;
    }
    let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(key) {
        return;
    }
    watched.push((path.to_path_buf(), file_mtime(path)));
    let Ok(contents) = fs::read_to_string(path) else {
        return;
    };
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut in_comment = false;
    for raw_line in contents.lines() {
        let stripped = strip_css_comments_line(raw_line, &mut in_comment);
        let line = stripped.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(import_target) = parse_css_import(line) {
            let child = Path::new(&import_target);
            let resolved = if child.is_absolute() {
                child.to_path_buf()
            } else {
                parent.join(child)
            };
            collect_gtk_tokens(&resolved, depth + 1, visited, watched, tokens);
            continue;
        }
        if let Some(rest) = line.strip_prefix("@define-color ") {
            let rest = rest.trim().trim_end_matches(';').trim();
            if let Some((name, val)) = rest.split_once(char::is_whitespace) {
                let name = name.trim();
                let val = val.trim();
                if !name.is_empty() && !val.is_empty() {
                    tokens.insert(name.to_string(), val.to_string());
                }
            }
        }
    }
}

fn strip_css_comments_line<'a>(raw: &'a str, in_comment: &mut bool) -> std::borrow::Cow<'a, str> {
    if !*in_comment && !raw.contains("/*") {
        return std::borrow::Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        if *in_comment {
            if let Some(end) = rest.find("*/") {
                *in_comment = false;
                rest = &rest[end + 2..];
            } else {
                break;
            }
        } else if let Some(start) = rest.find("/*") {
            out.push_str(&rest[..start]);
            rest = &rest[start + 2..];
            *in_comment = true;
        } else {
            out.push_str(rest);
            break;
        }
    }
    std::borrow::Cow::Owned(out)
}

fn parse_css_import(line: &str) -> Option<String> {
    let rest = line.strip_prefix("@import")?.trim().trim_end_matches(';').trim();
    let inner = if let Some(u) = rest.strip_prefix("url(").and_then(|s| s.strip_suffix(')')) {
        u.trim()
    } else {
        rest
    };
    let unquoted = inner.trim_matches('"').trim_matches('\'').trim();
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted.to_string())
    }
}

fn resolve_gtk_token(
    tokens: &BTreeMap<String, String>,
    candidates: &[&str],
    depth: usize,
) -> Option<Color> {
    if depth > 6 {
        return None;
    }
    for name in candidates {
        let Some(raw) = tokens.get(*name) else {
            continue;
        };
        let raw = raw.trim();
        if let Some(target) = raw.strip_prefix('@') {
            if let Some(c) = resolve_gtk_token(tokens, &[target.trim()], depth + 1) {
                return Some(c);
            }
        } else if let Some(c) = parse_color_literal(raw) {
            return Some(c);
        }
    }
    None
}

fn parse_color_literal(raw: &str) -> Option<Color> {
    let s = raw.trim();
    if let Some(h) = s.strip_prefix('#') {
        if !h.is_ascii() {
            return None;
        }
        if h.len() == 6 {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            return Some(Color::from_rgb8(r, g, b));
        }
        if h.len() == 8 {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            let a = u8::from_str_radix(&h[6..8], 16).ok()?;
            return Some(Color::from_rgba8(r, g, b, f32::from(a) / 255.0));
        }
        return None;
    }
    if let Some(inner) = s
        .strip_prefix("rgb(")
        .or_else(|| s.strip_prefix("rgba("))
        .and_then(|v| v.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            let r: u8 = parts[0].parse().ok()?;
            let g: u8 = parts[1].parse().ok()?;
            let b: u8 = parts[2].parse().ok()?;
            let a = parts
                .get(3)
                .and_then(|x| x.parse::<f32>().ok())
                .unwrap_or(1.0);
            return Some(Color::from_rgba8(r, g, b, a.clamp(0.0, 1.0)));
        }
    }
    None
}

pub fn parse_kdeglobals_palette(path: &Path) -> Option<AppPalette> {
    let contents = fs::read_to_string(path).ok()?;
    let mut section = String::new();
    let mut window_bg = None;
    let mut window_fg = None;
    let mut view_bg = None;
    let mut selection_bg = None;
    let mut selection_fg = None;

    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match (section.as_str(), key) {
            ("Colors:Window", "BackgroundNormal") => window_bg = parse_rgb_triplet(val),
            ("Colors:Window", "ForegroundNormal") => window_fg = parse_rgb_triplet(val),
            ("Colors:View", "BackgroundNormal") => view_bg = parse_rgb_triplet(val),
            ("Colors:Selection", "BackgroundNormal") => selection_bg = parse_rgb_triplet(val),
            ("Colors:Selection", "ForegroundNormal") => selection_fg = parse_rgb_triplet(val),
            _ => {}
        }
    }

    let bg = window_bg?;
    let text = window_fg?;
    let is_dark = luminance(bg) < 0.45;
    let _ = view_bg;
    let accent =
        selection_bg.unwrap_or_else(|| if is_dark { hex(0x7CB9F4) } else { hex(0x2F6FEB) });
    let accent_fg =
        selection_fg.unwrap_or_else(|| contrast_fg(accent, hex(0xF8FAFC), hex(0x0D1520)));
    let danger = if is_dark { hex(0xF2736D) } else { hex(0xC9372C) };

    Some(AppPalette::from_base(
        bg,
        text,
        accent,
        accent_fg,
        danger,
        "KDE",
        vec![(path.to_path_buf(), file_mtime(path))],
    ))
}

fn parse_rgb_triplet(raw: &str) -> Option<Color> {
    let mut it = raw.split(',').map(|s| s.trim().parse::<u8>().ok());
    let r = it.next()??;
    let g = it.next()??;
    let b = it.next()??;
    Some(Color::from_rgb8(r, g, b))
}

pub fn parse_qt6ct_palette(conf_path: &Path) -> Option<AppPalette> {
    let conf = fs::read_to_string(conf_path).ok()?;
    let mut scheme_path = None;
    let mut custom_palette = false;
    for raw in conf.lines() {
        let line = raw.trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() == "custom_palette" {
            custom_palette = v.trim().eq_ignore_ascii_case("true");
        } else if k.trim() == "color_scheme_path" {
            let p = v.trim();
            if !p.is_empty() && p != "@Invalid()" {
                scheme_path = Some(PathBuf::from(p));
            }
        }
    }
    if !custom_palette {
        return None;
    }
    let scheme = scheme_path?;
    let scheme_raw = fs::read_to_string(&scheme).ok()?;
    for raw in scheme_raw.lines() {
        let line = raw.trim();
        if let Some(list) = line.strip_prefix("active_colors=") {
            let colors: Vec<Option<Color>> = list.split(',').map(parse_qt_argb).collect();
            let text = (*colors.first()?)?;
            let _surface = (*colors.get(9)?)?;
            let bg = (*colors.get(10)?)?;
            let accent = (*colors.get(12)?)?;
            let accent_fg = (*colors.get(13)?)?;
            let is_dark = luminance(bg) < 0.45;
            let danger = if is_dark { hex(0xF2736D) } else { hex(0xC9372C) };
            return Some(AppPalette::from_base(
                bg,
                text,
                accent,
                accent_fg,
                danger,
                "qt6ct",
                vec![
                    (conf_path.to_path_buf(), file_mtime(conf_path)),
                    (scheme.clone(), file_mtime(&scheme)),
                ],
            ));
        }
    }
    None
}

fn parse_qt_argb(raw: &str) -> Option<Color> {
    let s = raw.trim().strip_prefix('#')?;
    if !s.is_ascii() {
        return None;
    }
    if s.len() == 8 {
        let r = u8::from_str_radix(&s[2..4], 16).ok()?;
        let g = u8::from_str_radix(&s[4..6], 16).ok()?;
        let b = u8::from_str_radix(&s[6..8], 16).ok()?;
        Some(Color::from_rgb8(r, g, b))
    } else if s.len() == 6 {
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Color::from_rgb8(r, g, b))
    } else {
        None
    }
}

// -- Desktop Font Family & Scale Detection (KDE / qt6ct / GTK) ---------------

#[derive(Debug, Clone)]
pub struct DesktopFontInfo {
    pub family: Option<String>,
    pub factor: f32,
    pub source: String,
}

pub fn detect_desktop_scale() -> DesktopFontInfo {
    #[cfg(not(windows))]
    {
        if let Some(cfg) = xdg_config_home() {
            if let Some(info) = detect_desktop_scale_from_dir(&cfg) {
                return info;
            }
        }
        if let Some((family, pt)) = detect_gsettings_font() {
            return DesktopFontInfo {
                family: Some(family),
                factor: font_pt_to_scale(pt),
                source: format!("GNOME {}pt", format_pt(pt)),
            };
        }
        if let Some(cfg) = xdg_config_home() {
            if let Some(info) = detect_qt_font_from_dir(&cfg) {
                return info;
            }
        }
    }
    DesktopFontInfo {
        family: None,
        factor: 1.0,
        source: "Default".to_string(),
    }
}

#[cfg(not(windows))]
fn detect_gsettings_font() -> Option<(String, f32)> {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "font-name"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    parse_gtk_font_spec(&s)
}

#[cfg(any(not(windows), test))]
fn detect_desktop_scale_from_dir(cfg: &Path) -> Option<DesktopFontInfo> {
    for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
        if let Some((family, pt)) = parse_gtk_ini_font(&cfg.join(rel)) {
            return Some(DesktopFontInfo {
                family: Some(family),
                factor: font_pt_to_scale(pt),
                source: format!("GTK {}pt", format_pt(pt)),
            });
        }
    }
    None
}

#[cfg(any(not(windows), test))]
fn detect_qt_font_from_dir(cfg: &Path) -> Option<DesktopFontInfo> {
    if let Some((family, pt)) = parse_kdeglobals_font(&cfg.join("kdeglobals")) {
        return Some(DesktopFontInfo {
            family: Some(family),
            factor: font_pt_to_scale(pt),
            source: format!("KDE {}pt", format_pt(pt)),
        });
    }
    if let Some((family, pt)) = parse_qt6ct_font(&cfg.join("qt6ct/qt6ct.conf")) {
        return Some(DesktopFontInfo {
            family: Some(family),
            factor: font_pt_to_scale(pt),
            source: format!("qt6ct {}pt", format_pt(pt)),
        });
    }
    None
}

fn format_pt(pt: f32) -> String {
    if (pt - pt.round()).abs() < 0.05 {
        format!("{:.0}", pt.round())
    } else {
        format!("{pt:.1}")
    }
}

pub fn font_pt_to_scale(pt: f32) -> f32 {
    let target_px = pt * (96.0 / 72.0);
    let raw = (target_px / 13.5).clamp(1.0, 1.50);
    (raw * 20.0).round() / 20.0
}

pub fn parse_qt_font_spec(raw: &str) -> Option<(String, f32)> {
    let cleaned = raw.trim().trim_matches('"').trim_matches('\'');
    let mut parts = cleaned.split(',');
    let family = parts.next()?.trim();
    let pt_str = parts.next()?.trim();
    let pt: f32 = pt_str.parse().ok()?;
    (!family.is_empty() && pt > 4.0 && pt < 48.0).then(|| (family.to_string(), pt))
}

pub fn parse_gtk_font_spec(raw: &str) -> Option<(String, f32)> {
    let cleaned = raw.trim().trim_matches('"').trim_matches('\'');
    let (family_part, size_part) = cleaned.rsplit_once(char::is_whitespace)?;
    let pt: f32 = size_part.trim().parse().ok()?;
    let family = family_part.trim();
    (!family.is_empty() && pt > 4.0 && pt < 48.0).then(|| (family.to_string(), pt))
}

#[cfg(any(not(windows), test))]
fn parse_kdeglobals_font(path: &Path) -> Option<(String, f32)> {
    let contents = fs::read_to_string(path).ok()?;
    let mut section = String::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_string();
            continue;
        }
        if section == "General" {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "font" {
                    return parse_qt_font_spec(v);
                }
            }
        }
    }
    None
}

#[cfg(any(not(windows), test))]
fn parse_qt6ct_font(path: &Path) -> Option<(String, f32)> {
    let contents = fs::read_to_string(path).ok()?;
    let mut section = String::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_string();
            continue;
        }
        if section == "Fonts" {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "general" {
                    return parse_qt_font_spec(v);
                }
            }
        }
    }
    None
}

#[cfg(any(not(windows), test))]
fn parse_gtk_ini_font(path: &Path) -> Option<(String, f32)> {
    let contents = fs::read_to_string(path).ok()?;
    for raw in contents.lines() {
        let line = raw.trim();
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == "gtk-font-name" {
                return parse_gtk_font_spec(v);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "smartkey_gui_theme_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_gtk4_import_and_define_color_refs() {
        let dir = temp_dir("gtk4");
        let imported = dir.join("dank-colors.css");
        let entry = dir.join("gtk.css");
        fs::write(
            &imported,
            r#"
@define-color destructive_bg_color #ff716c;
@define-color accent_color #89cbfb;
@define-color accent_fg_color #00405f;
@define-color accent_bg_color #89cbfb;
/* multi-line
@define-color window_bg_color #ff0000;
*/
@define-color window_bg_color #161a1d; /* trailing */
@define-color window_fg_color #f8f9fd;
@define-color view_bg_color #101417;
@define-color sidebar_bg_color #1c2024;
@define-color card_bg_color #1c2024;
@define-color headerbar_backdrop_color @window_bg_color;
"#,
        )
        .unwrap();
        fs::write(&entry, "@import url(\"dank-colors.css\");\n").unwrap();

        let pal = parse_gtk_css_palette(&entry, "GTK4").unwrap();
        assert!(pal.is_dark);
        assert_eq!(pal.source_label, "GTK4");
        assert_eq!(format_hex(pal.bg), "#161a1d");
        assert!(luminance(pal.sidebar) <= luminance(pal.bg));
        assert!(luminance(pal.bg) < luminance(pal.surface));
        assert!(luminance(pal.surface) < luminance(pal.elevated));
        assert!(luminance(pal.track_bg) < luminance(pal.elevated));
        assert_eq!(format_hex(pal.accent), "#89cbfb");
        assert_eq!(format_hex(pal.danger), "#ff716c");
        assert_eq!(pal.watched_paths.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dark_palette_is_monotonic() {
        let pal = AppPalette::neutral_dark("Dark");
        assert!(luminance(pal.sidebar) <= luminance(pal.bg));
        assert!(luminance(pal.bg) < luminance(pal.surface));
        assert!(luminance(pal.surface) < luminance(pal.elevated));
        assert!(luminance(pal.track_bg) < luminance(pal.elevated));
    }

    #[test]
    fn light_palette_is_monotonic() {
        let pal = AppPalette::neutral_light("Light");
        assert!(luminance(pal.sidebar) < luminance(pal.bg));
        assert!(luminance(pal.bg) < luminance(pal.surface));
        assert!(luminance(pal.surface) < luminance(pal.elevated));
        assert!(luminance(pal.track_bg) < luminance(pal.elevated));
    }

    #[test]
    fn parses_kdeglobals_palette() {
        let dir = temp_dir("kde");
        let kde = dir.join("kdeglobals");
        fs::write(
            &kde,
            "[Colors:Window]\nBackgroundNormal=239,240,241\nForegroundNormal=35,38,41\n\
             [Colors:View]\nBackgroundNormal=252,252,252\n\
             [Colors:Selection]\nBackgroundNormal=61,174,233\nForegroundNormal=255,255,255\n",
        )
        .unwrap();

        let pal = parse_kdeglobals_palette(&kde).unwrap();
        assert!(!pal.is_dark);
        assert_eq!(format_hex(pal.bg), "#eff0f1");
        assert_eq!(format_hex(pal.accent), "#3daee9");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_qt6ct_active_colors() {
        let dir = temp_dir("qt6ct");
        let scheme = dir.join("matugen.conf");
        let conf = dir.join("qt6ct.conf");
        let mut cols = vec!["#ff000000"; 21];
        cols[0] = "#fff8f9fd"; // WindowText
        cols[9] = "#ff101417"; // Base
        cols[10] = "#ff161a1d"; // Window
        cols[12] = "#ff89cbfb"; // Highlight
        cols[13] = "#ff00405f"; // HighlightedText
        fs::write(
            &scheme,
            format!("[ColorScheme]\nactive_colors={}\n", cols.join(",")),
        )
        .unwrap();
        fs::write(
            &conf,
            format!(
                "[Appearance]\ncolor_scheme_path={}\ncustom_palette=true\n",
                scheme.display()
            ),
        )
        .unwrap();

        let pal = parse_qt6ct_palette(&conf).unwrap();
        assert!(pal.is_dark);
        assert_eq!(format_hex(pal.bg), "#161a1d");
        assert_eq!(format_hex(pal.accent), "#89cbfb");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_qt_and_gtk_font_specs() {
        assert_eq!(
            parse_qt_font_spec("\"Noto Sans,12,-1,5,400,0,0,0,0,0\""),
            Some(("Noto Sans".to_string(), 12.0))
        );
        assert_eq!(
            parse_gtk_font_spec("'Adwaita Sans 11'"),
            Some(("Adwaita Sans".to_string(), 11.0))
        );
        assert_eq!(font_pt_to_scale(10.0), 1.0);
        assert_eq!(font_pt_to_scale(11.0), 1.10);
        assert_eq!(font_pt_to_scale(12.0), 1.20);
    }

    #[test]
    fn detects_desktop_scale_and_family_from_qt6ct_dir() {
        let dir = temp_dir("scale_qt6ct");
        let qt_dir = dir.join("qt6ct");
        fs::create_dir_all(&qt_dir).unwrap();
        fs::write(
            qt_dir.join("qt6ct.conf"),
            "[Fonts]\ngeneral=\"Noto Sans,12,-1,5,400,0,0,0,0,0\"\n",
        )
        .unwrap();

        let info = detect_qt_font_from_dir(&dir).unwrap();
        assert_eq!(info.family.as_deref(), Some("Noto Sans"));
        assert_eq!(info.factor, 1.20);
        assert_eq!(info.source, "qt6ct 12pt");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_gtk_settings_ini_font() {
        let dir = temp_dir("scale_gtk");
        let gtk4 = dir.join("gtk-4.0");
        fs::create_dir_all(&gtk4).unwrap();
        fs::write(
            gtk4.join("settings.ini"),
            "[Settings]\ngtk-font-name=Adwaita Sans 11\n",
        )
        .unwrap();

        let info = detect_desktop_scale_from_dir(&dir).unwrap();
        assert_eq!(info.family.as_deref(), Some("Adwaita Sans"));
        assert_eq!(info.factor, 1.10);
        assert_eq!(info.source, "GTK 11pt");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn color_parsers_reject_non_ascii_utf8_hash_literals_without_panic() {
        assert_eq!(parse_color_literal("#ấấ"), None);
        assert_eq!(parse_color_literal("#ấấab"), None);
        assert_eq!(parse_qt_argb("#ấấ"), None);
        assert_eq!(parse_qt_argb("#ấấab"), None);
        assert!(parse_color_literal("#112233").is_some());
        assert!(parse_qt_argb("#ff112233").is_some());
    }
}
