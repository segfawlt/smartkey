use iced::advanced::input_method::{InputMethod, Purpose};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::text;
use iced::advanced::widget::{self, tree, Operation, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::widget::text_input;
use iced::widget::TextInput;
use iced::{Element, Event, Length, Padding, Pixels, Rectangle, Size, Vector};

/// Wraps `iced::widget::TextInput` and rewrites `Purpose::Normal` to `Purpose::Terminal`
/// on Wayland IME updates so SmartKey autocorrect pauses automatically in raw dictionary/rule
/// boxes while Vietnamese input (`fcitx5-lotus`) stays active.
pub struct BypassTextInput<'a, Message, Theme = iced::Theme, Renderer = iced::Renderer>
where
    Theme: text_input::Catalog,
    Renderer: text::Renderer,
{
    inner: TextInput<'a, Message, Theme, Renderer>,
}

pub fn bypass_text_input<'a, Message, Theme, Renderer>(
    placeholder: &str,
    value: &str,
) -> BypassTextInput<'a, Message, Theme, Renderer>
where
    Message: Clone,
    Theme: text_input::Catalog,
    Renderer: text::Renderer,
{
    BypassTextInput {
        inner: TextInput::new(placeholder, value),
    }
}

impl<'a, Message, Theme, Renderer> BypassTextInput<'a, Message, Theme, Renderer>
where
    Message: Clone,
    Theme: text_input::Catalog,
    Renderer: text::Renderer,
{
    pub fn id(mut self, id: impl Into<widget::Id>) -> Self {
        self.inner = self.inner.id(id);
        self
    }

    pub fn on_input(mut self, on_input: impl Fn(String) -> Message + 'a) -> Self {
        self.inner = self.inner.on_input(on_input);
        self
    }

    pub fn on_submit(mut self, message: Message) -> Self {
        self.inner = self.inner.on_submit(message);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.inner = self.inner.padding(padding);
        self
    }

    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.inner = self.inner.size(size);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.inner = self.inner.width(width);
        self
    }

    pub fn style(
        mut self,
        style: impl Fn(&Theme, text_input::Status) -> text_input::Style + 'a,
    ) -> Self
    where
        Theme::Class<'a>: From<text_input::StyleFn<'a, Theme>>,
    {
        self.inner = self.inner.style(style);
        self
    }
}

pub fn rewrite_ime_purpose(ime: &mut InputMethod) {
    if let InputMethod::Enabled { purpose, .. } = ime {
        if *purpose == Purpose::Normal {
            *purpose = Purpose::Terminal;
        }
    }
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer>
    for BypassTextInput<'_, Message, Theme, Renderer>
where
    Message: Clone,
    Theme: text_input::Catalog,
    Renderer: text::Renderer,
{
    fn tag(&self) -> tree::Tag {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::tag(
            &self.inner,
        )
    }

    fn state(&self) -> tree::State {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::state(
            &self.inner,
        )
    }

    fn diff(&self, tree: &mut Tree) {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::diff(
            &self.inner,
            tree,
        );
    }

    fn size(&self) -> Size<Length> {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::size(
            &self.inner,
        )
    }

    fn size_hint(&self) -> Size<Length> {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::size_hint(
            &self.inner,
        )
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::layout(
            &mut self.inner,
            tree,
            renderer,
            limits,
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::operate(
            &mut self.inner,
            tree,
            layout,
            renderer,
            operation,
        );
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let mut local_messages = Vec::new();
        let mut local_shell = Shell::new(&mut local_messages);
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::update(
            &mut self.inner,
            tree,
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            &mut local_shell,
            viewport,
        );
        rewrite_ime_purpose(local_shell.input_method_mut());
        shell.merge(local_shell, |m| m);
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::draw(
            &self.inner,
            tree,
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::mouse_interaction(
            &self.inner,
            tree,
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        <TextInput<'_, Message, Theme, Renderer> as Widget<Message, Theme, Renderer>>::overlay(
            &mut self.inner,
            tree,
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message, Theme, Renderer> From<BypassTextInput<'a, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: Clone + 'a,
    Theme: text_input::Catalog + 'a,
    Renderer: text::Renderer + 'a,
{
    fn from(input: BypassTextInput<'a, Message, Theme, Renderer>) -> Self {
        Element::new(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::{Point, Size};

    #[test]
    fn rewrites_normal_ime_purpose_to_terminal_and_preserves_other_states() {
        let mut normal = InputMethod::Enabled {
            cursor: Rectangle::new(Point::ORIGIN, Size::UNIT),
            purpose: Purpose::Normal,
            preedit: None,
        };
        rewrite_ime_purpose(&mut normal);
        assert!(matches!(
            normal,
            InputMethod::Enabled {
                purpose: Purpose::Terminal,
                ..
            }
        ));

        let mut secure = InputMethod::Enabled {
            cursor: Rectangle::new(Point::ORIGIN, Size::UNIT),
            purpose: Purpose::Secure,
            preedit: None,
        };
        rewrite_ime_purpose(&mut secure);
        assert!(matches!(
            secure,
            InputMethod::Enabled {
                purpose: Purpose::Secure,
                ..
            }
        ));

        let mut disabled = InputMethod::Disabled;
        rewrite_ime_purpose(&mut disabled);
        assert_eq!(disabled, InputMethod::Disabled);
    }
}
