use std::sync::OnceLock;

use iced::widget::text::{self, LineHeight};
use iced::widget::Text;
use iced::font::Family;
use iced::Font;

static UI_FONT_FAMILY: OnceLock<Family> = OnceLock::new();

pub const INPUT_SIZE: f32 = 13.0;
pub const PLAYGROUND_INPUT_SIZE: f32 = 14.0;

pub fn init_ui_font(family: Option<&str>) {
    let fam = family
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
            Family::Name(leaked)
        })
        .unwrap_or(Family::SansSerif);
    let _ = UI_FONT_FAMILY.set(fam);
}

fn ui_family() -> Family {
    *UI_FONT_FAMILY.get().unwrap_or(&Family::SansSerif)
}

pub fn default_font() -> Font {
    Font {
        family: ui_family(),
        ..Font::DEFAULT
    }
}

fn font_medium() -> Font {
    Font {
        family: ui_family(),
        weight: iced::font::Weight::Medium,
        ..Font::DEFAULT
    }
}

fn font_semibold() -> Font {
    Font {
        family: ui_family(),
        weight: iced::font::Weight::Semibold,
        ..Font::DEFAULT
    }
}

pub fn heading_18<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(18)
        .font(font_semibold())
        .line_height(LineHeight::Relative(1.2))
}

pub fn heading_16<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(16)
        .font(font_semibold())
        .line_height(LineHeight::Relative(1.25))
}

pub fn heading_14<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(14)
        .font(font_semibold())
        .line_height(LineHeight::Relative(1.3))
}

pub fn body_14<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(14)
        .font(default_font())
        .line_height(LineHeight::Relative(1.4))
}

pub fn body_14_strong<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(14)
        .font(font_medium())
        .line_height(LineHeight::Relative(1.4))
}

pub fn body_13<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(13)
        .font(default_font())
        .line_height(LineHeight::Relative(1.35))
}

pub fn body_13_strong<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(13)
        .font(font_medium())
        .line_height(LineHeight::Relative(1.35))
}

pub fn meta_12<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(12)
        .font(default_font())
        .line_height(LineHeight::Relative(1.3))
}

pub fn meta_12_strong<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(12)
        .font(font_medium())
        .line_height(LineHeight::Relative(1.3))
}

pub fn button_13<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(13)
        .font(font_medium())
        .line_height(LineHeight::Relative(1.2))
        .wrapping(text::Wrapping::None)
}

pub fn button_12<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(12)
        .font(font_medium())
        .line_height(LineHeight::Relative(1.2))
        .wrapping(text::Wrapping::None)
}

pub fn mono_13<'a>(content: impl text::IntoFragment<'a>) -> Text<'a> {
    iced::widget::text(content)
        .size(13)
        .font(Font::MONOSPACE)
        .line_height(LineHeight::Relative(1.4))
}
