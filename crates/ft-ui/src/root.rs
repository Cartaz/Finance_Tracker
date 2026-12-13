//! Explicit double-buffer redraw-coalescing wrapper around `suite_ui::window_root`.
//!
//! `suite_ui::window_root` inspects only the immediately preceding frame (`t-1`). When a
//! temporary banner toggles across `t-2 -> t-1 -> t` (such as background CSV import), the
//! back-buffer diff (`t-2` vs `t`) can see dozens of scattered changed cells while both
//! single-step diffs (`t-2 -> t-1` and `t-1 -> t`) stayed below `window_root`'s threshold.
//! Advancing `epoch` on bulk content replacements emits an empty origin-centred marker layer
//! whose bounds change across the double-buffer ring (`% 8`), instructing `iced_tiny_skia`'s
//! `damage::group` to coalesce the frame into a single window pass.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::{Element, Event, Length, Point, Rectangle, Size, Vector, mouse};
use suite_ui::window_root;

pub struct CoalescedRoot<'a, Message> {
    content: Element<'a, Message>,
    epoch: u32,
}

pub fn app_window_root<'a, Message: 'a>(
    epoch: u32,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(CoalescedRoot {
        content: window_root(content).into(),
        epoch,
    })
}

fn epoch_marker(window: Rectangle, epoch: u32) -> Rectangle {
    Rectangle::new(Point::ORIGIN, Size::ZERO)
        .expand([window.height, window.width])
        .expand((1 + epoch % 8) as f32)
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for CoalescedRoot<'_, Message> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        renderer.with_layer(epoch_marker(*viewport, self.epoch), |_| {});
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_marker_distinct_across_ring_and_covers_window() {
        let win = Rectangle::with_size(Size::new(1920.0, 1052.0));
        for e in 0..8u32 {
            let m0 = epoch_marker(win, e);
            let m1 = epoch_marker(win, e + 1);
            assert_ne!(m0, m1);
            assert_eq!(m0.intersection(&win), Some(win));
        }
    }
}
