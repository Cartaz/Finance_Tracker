//! Finance Tracker Dark Neumorphism UI building blocks matching `ui/qml/*.qml` pixel-for-pixel.

use iced::widget::text::{LineHeight, Wrapping};
use iced::widget::{
    Column, Row, Space, button, checkbox, column, container, pick_list, scrollable, text,
    text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Pixels, Shadow};
use suite_ui::{ThemeTokens, styles};

use crate::neu::{neu_inset_sdf, neu_raised_soft, neu_raised_strong};

pub const DANGER: Color = Color::from_rgb(1.0, 107.0 / 255.0, 107.0 / 255.0);
pub const LINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.05);
pub const GAP: f32 = 22.0;
pub const CARD_PAD: f32 = 18.0;

pub const FONT_BOLD: Font = Font {
    weight: iced::font::Weight::Bold,
    ..Font::with_name("DejaVu Sans")
};

pub const FONT_EXTRA_BOLD: Font = Font {
    weight: iced::font::Weight::ExtraBold,
    ..Font::with_name("DejaVu Sans")
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
}

impl ChoiceOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

impl std::fmt::Display for ChoiceOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// Raised card panel matching `Card.qml`.
pub fn card<'a, Message: 'a>(
    kicker: &'a str,
    title: &'a str,
    warning: bool,
    body: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let mut col = Column::new().spacing(10).width(Length::Fill);
    if !kicker.is_empty() {
        col = col.push(
            text(kicker)
                .size(10)
                .font(FONT_EXTRA_BOLD)
                .color(ThemeTokens::ACCENT),
        );
    }
    if !title.is_empty() {
        col = col.push(
            text(title)
                .size(18)
                .font(FONT_BOLD)
                .color(ThemeTokens::TEXT),
        );
    }
    col = col.push(body);

    let mut surf = neu_raised_strong(col)
        .radius(ThemeTokens::CARD_RADIUS)
        .padding(Padding::new(CARD_PAD))
        .width(Length::Fill)
        .borderless(!warning);
    if warning {
        surf = surf.selected(true).focused(true);
    }
    surf.into()
}

/// Metric card matching `MetricCard.qml`.
pub fn metric_card<'a, Message: 'a>(label: &'a str, value: String) -> Element<'a, Message> {
    let col = column![
        field_label(label),
        text(value)
            .size(20)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT),
    ]
    .spacing(10)
    .width(Length::Fill);

    neu_raised_strong(col)
        .radius(ThemeTokens::CARD_RADIUS)
        .padding(Padding::new(CARD_PAD))
        .width(Length::FillPortion(1))
        .borderless(true)
        .into()
}

pub fn field_label<'a, Message: 'a>(label: &'a str) -> Element<'a, Message> {
    text(label).size(12).color(ThemeTokens::MUTED).into()
}

pub fn note<'a, Message: 'a>(msg: impl Into<String>) -> Element<'a, Message> {
    text(msg.into()).size(12).color(ThemeTokens::MUTED).into()
}

pub fn accent_note<'a, Message: 'a>(msg: impl Into<String>) -> Element<'a, Message> {
    text(msg.into()).size(12).color(ThemeTokens::ACCENT).into()
}

/// Neumorphic button matching `ActionButton.qml` (primary/selected = orange inset with glow;
/// secondary = raised soft surface with grey text).
pub fn action_btn<'a, Message: Clone + 'a>(
    label: impl Into<String>,
    on_press: Option<Message>,
    primary: bool,
    selected: bool,
    compact: bool,
    align_left: bool,
    fill_width: bool,
) -> Element<'a, Message> {
    let enabled = on_press.is_some();
    let accented = (primary || selected) && enabled;
    let height = if compact {
        COMPACT_ACTION_HEIGHT
    } else {
        ACTION_HEIGHT
    };
    let h_pad = if compact { 12.0 } else { 16.0 };
    let font_size = if compact { 13 } else { 14 };

    let lbl = text(label.into()).size(font_size);
    let content = container(lbl)
        .width(if fill_width {
            Length::Fill
        } else {
            Length::Shrink
        })
        .height(Length::Fill)
        .align_x(if align_left {
            Alignment::Start
        } else {
            Alignment::Center
        })
        .align_y(Alignment::Center);

    let inner_btn = button(content)
        .padding(Padding::from([0.0, h_pad]))
        .height(Length::Fixed(height))
        .width(if fill_width {
            Length::Fill
        } else {
            Length::Shrink
        })
        .style(move |_theme, status| {
            let mut color = if accented {
                ThemeTokens::ACCENT
            } else if matches!(status, button::Status::Hovered) {
                ThemeTokens::TEXT
            } else {
                ThemeTokens::MUTED
            };
            if !enabled {
                color.a *= 0.42;
            }
            button::Style {
                background: None,
                text_color: color,
                border: Border::default(),
                shadow: Shadow::default(),
                snap: false,
            }
        });
    let inner_btn = match on_press {
        Some(msg) => inner_btn.on_press(msg),
        None => inner_btn,
    };

    let width = if fill_width {
        Length::Fill
    } else {
        Length::Shrink
    };
    if accented {
        neu_inset_sdf(inner_btn)
            .radius(ThemeTokens::CONTROL_RADIUS)
            .depth(3.5)
            .selected(true)
            .focused(true)
            .width(width)
            .height(Length::Fixed(height))
            .opacity(if enabled { 1.0 } else { 0.42 })
            .into()
    } else {
        neu_raised_soft(inner_btn)
            .radius(ThemeTokens::CONTROL_RADIUS)
            .borderless(true)
            .width(width)
            .height(Length::Fixed(height))
            .opacity(if enabled { 1.0 } else { 0.42 })
            .into()
    }
}

/// Tab strip matching `SectionTabs.qml`.
pub fn section_tabs<'a, Message: Clone + 'a>(
    labels: &[&'a str],
    current: usize,
    on_select: impl Fn(usize) -> Message,
) -> Element<'a, Message> {
    let mut r = Row::new().spacing(10).width(Length::Fill);
    for (idx, &lbl) in labels.iter().enumerate() {
        let active = idx == current;
        r = r.push(action_btn(
            lbl,
            Some(on_select(idx)),
            false,
            active,
            true,
            false,
            false,
        ));
    }
    r.into()
}

/// Opaque `ThemeTokens::SURFACE` style for `text_input` inside an `overlay_bevel` inset wrapper:
/// triggers `tiny-skia`'s `memset2d` fast path instead of blending `Color::TRANSPARENT` over
/// every pixel with `SourceOver`.
fn fast_neu_text_input(theme: &iced::Theme, status: text_input::Status) -> text_input::Style {
    let mut s = styles::neu_text_input(theme, status);
    s.background = Background::Color(ThemeTokens::SURFACE);
    s
}

/// Opaque `ThemeTokens::SURFACE` style for `pick_list` inside an `overlay_bevel` inset wrapper:
/// triggers `tiny-skia`'s `memset2d` fast path and avoids cubic-Bezier tessellation when closed.
fn fast_neu_pick_list(
    theme: &iced::Theme,
    status: iced::widget::pick_list::Status,
) -> iced::widget::pick_list::Style {
    let mut s = styles::neu_pick_list(theme, status);
    s.background = Background::Color(ThemeTokens::SURFACE);
    if !matches!(status, iced::widget::pick_list::Status::Opened { .. }) {
        s.border.radius = 0.0.into();
    }
    s
}

/// Labeled inset text field matching `InputField.qml` / `DateField.qml` / `TimeField.qml`.
pub fn input_field<'a, Message: Clone + 'a>(
    label: &'a str,
    value: &'a str,
    placeholder: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    let inp = text_input(placeholder, value)
        .on_input(on_input)
        .size(14)
        .padding(Padding::from([8.0, 12.0]))
        .width(Length::Fill)
        .style(fast_neu_text_input);

    let boxed = neu_inset_sdf(inp)
        .radius(ThemeTokens::SMALL_RADIUS)
        .depth(3.0)
        .overlay_bevel(true)
        .width(Length::Fill)
        .height(Length::Fixed(38.0));

    let mut col = Column::new().spacing(6).width(Length::Fill);
    if !label.is_empty() {
        col = col.push(field_label(label));
    }
    col.push(boxed).into()
}

/// Labeled inset combo box matching `ChoiceField.qml`.
pub fn choice_field<'a, Message: Clone + 'a>(
    label: &'a str,
    options: &'a [ChoiceOption],
    selected_value: &str,
    on_select: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    let selected = options.iter().find(|o| o.value == selected_value).cloned();
    let pl = pick_list(options, selected, move |opt: ChoiceOption| {
        on_select(opt.value)
    })
    .placeholder("—")
    .text_size(14)
    .padding(Padding::from([8.0, 12.0]))
    .width(Length::Fill)
    .style(fast_neu_pick_list)
    .menu_style(styles::neu_pick_list_menu);

    let boxed = neu_inset_sdf(pl)
        .radius(ThemeTokens::SMALL_RADIUS)
        .depth(3.0)
        .overlay_bevel(true)
        .width(Length::Fill)
        .height(Length::Fixed(CHOICE_FIELD_HEIGHT));

    let mut col = Column::new().spacing(6).width(Length::Fill);
    if !label.is_empty() {
        col = col.push(field_label(label));
    }
    col.push(boxed).into()
}

pub fn check_field<'a, Message: Clone + 'a>(
    label: &'a str,
    checked: bool,
    on_toggle: impl Fn(bool) -> Message + 'a,
) -> Element<'a, Message> {
    checkbox(checked)
        .label(label)
        .on_toggle(on_toggle)
        .size(18)
        .text_size(13)
        .style(|_theme, status| {
            let is_checked = matches!(
                status,
                checkbox::Status::Active { is_checked: true }
                    | checkbox::Status::Hovered { is_checked: true }
                    | checkbox::Status::Disabled { is_checked: true }
            );
            checkbox::Style {
                background: Background::Color(if is_checked {
                    ThemeTokens::ACCENT
                } else {
                    ThemeTokens::INSET_DARK
                }),
                icon_color: ThemeTokens::SURFACE,
                border: Border {
                    color: if is_checked {
                        ThemeTokens::ACCENT
                    } else {
                        ThemeTokens::POPUP_BORDER
                    },
                    width: 1.0,
                    radius: 5.0.into(),
                },
                text_color: Some(ThemeTokens::MUTED),
            }
        })
        .into()
}

/// Empty state inset box matching `EmptyState.qml` / `BoundedList.qml` (exact match to screenshot!).
pub fn empty_box<'a, Message: 'a>(msg: &'a str) -> Element<'a, Message> {
    let content = container(text(msg).size(13).color(ThemeTokens::TEXT_MUTED))
        .padding(Padding::from([12.0, 14.0]))
        .width(Length::Fill);
    neu_inset_sdf(content)
        .radius(ThemeTokens::SMALL_RADIUS)
        .depth(3.0)
        .width(Length::Fill)
        .into()
}

/// Height of a compact [`action_btn`].
pub const COMPACT_ACTION_HEIGHT: f32 = 32.0;
const ACTION_HEIGHT: f32 = 38.0;
/// Height of the control of an unlabeled [`choice_field`].
pub const CHOICE_FIELD_HEIGHT: f32 = 38.0;

const DATA_ROW_PAD_Y: f32 = 8.0;
const DATA_ROW_TITLE_SIZE: f32 = 14.0;
const DATA_ROW_SUBTITLE_SIZE: f32 = 12.0;
const DATA_ROW_TEXT_GAP: f32 = 3.0;
const DATA_ROW_ACTIONS_GAP: f32 = 8.0;
const DATA_ROW_DIVIDER: f32 = 1.0;

/// Laid-out height of a [`data_row`] (its texts never wrap). `actions_height` is the
/// tallest action widget (`None` without actions). Lets windowed lists size their spacers
/// from the real row geometry instead of a guessed average.
pub fn data_row_height(has_subtitle: bool, actions_height: Option<f32>) -> f32 {
    let line = |size: f32| LineHeight::default().to_absolute(Pixels(size)).0;
    let mut height = 2.0 * DATA_ROW_PAD_Y + line(DATA_ROW_TITLE_SIZE) + DATA_ROW_DIVIDER;
    if has_subtitle {
        height += DATA_ROW_TEXT_GAP + line(DATA_ROW_SUBTITLE_SIZE);
    }
    if let Some(actions) = actions_height {
        height += DATA_ROW_ACTIONS_GAP + actions;
    }
    height
}

/// Clips its content to its own horizontal extent only, inheriting the parent's vertical
/// clip. A `container(..).clip(true)` clips on all sides, so single-line texts whose bottom
/// edge coincides with the container's would fail tiny-skia's exact containment test and pay a
/// full-window clip-mask refill each; here only texts that really overflow sideways do.
struct ClipX<'a, Message> {
    content: Element<'a, Message>,
}

impl<Message> iced::advanced::Widget<Message, iced::Theme, iced::Renderer> for ClipX<'_, Message> {
    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        vec![iced::advanced::widget::Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> iced::Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> iced::Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        event: &iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &iced::Rectangle,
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
        tree: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
        renderer: &iced::Renderer,
    ) -> iced::mouse::Interaction {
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
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
    ) {
        let bounds = layout.bounds();
        let sides = iced::Rectangle {
            x: bounds.x,
            width: bounds.width,
            ..*viewport
        };
        if let Some(clip) = sides.intersection(viewport) {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                layout,
                cursor,
                &clip,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &iced::Rectangle,
        translation: iced::Vector,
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

impl<'a, Message: 'a> From<ClipX<'a, Message>> for Element<'a, Message> {
    fn from(clip: ClipX<'a, Message>) -> Self {
        Element::new(clip)
    }
}

/// Single list line matching `DataRow.qml`.
pub fn data_row<'a, Message: 'a>(
    title: impl Into<String>,
    subtitle: impl Into<String>,
    detail: impl Into<String>,
    value: impl Into<String>,
    value_color: Color,
    actions: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    let title_s = title.into();
    let sub_s = subtitle.into();
    let det_s = detail.into();
    let val_s = value.into();

    // Single-line texts clipped at the column's side edges (QML `elide`): a row's height
    // never depends on text length, which keeps `data_row_height` exact for windowed lists.
    let mut left = Column::new().spacing(DATA_ROW_TEXT_GAP).width(Length::Fill);
    left = left.push(
        text(title_s)
            .size(DATA_ROW_TITLE_SIZE)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT)
            .wrapping(Wrapping::None),
    );
    if !sub_s.is_empty() {
        left = left.push(
            text(sub_s)
                .size(DATA_ROW_SUBTITLE_SIZE)
                .color(ThemeTokens::MUTED)
                .wrapping(Wrapping::None),
        );
    }
    let left = ClipX {
        content: left.into(),
    };

    let mut top = Row::new()
        .spacing(14)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .push(left);
    if !det_s.is_empty() {
        top = top.push(
            text(det_s)
                .size(DATA_ROW_SUBTITLE_SIZE)
                .color(ThemeTokens::TEXT_MUTED)
                .wrapping(Wrapping::None),
        );
    }
    if !val_s.is_empty() {
        top = top.push(
            text(val_s)
                .size(DATA_ROW_TITLE_SIZE)
                .font(FONT_BOLD)
                .color(value_color)
                .wrapping(Wrapping::None),
        );
    }

    let mut body = Column::new()
        .spacing(DATA_ROW_ACTIONS_GAP)
        .width(Length::Fill)
        .padding(Padding::from([DATA_ROW_PAD_Y, 4.0]))
        .push(top);

    if !actions.is_empty() {
        let mut act_row = Row::new().spacing(8).align_y(Alignment::Center);
        for a in actions {
            act_row = act_row.push(a);
        }
        body = body.push(act_row);
    }

    let divider = container(
        Space::new()
            .width(Length::Fill)
            .height(Length::Fixed(DATA_ROW_DIVIDER)),
    )
    .style(|_| container::Style {
        background: Some(Background::Color(LINE)),
        ..Default::default()
    });

    column![body, divider].width(Length::Fill).into()
}

/// Bounded scrollable list matching `BoundedList.qml`.
pub fn bounded_list<'a, Message: 'a>(
    max_height: f32,
    empty_text: &'a str,
    items: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    if items.is_empty() {
        return empty_box(empty_text);
    }
    let col = Column::with_children(items).width(Length::Fill);
    scrollable(col)
        .height(Length::Shrink)
        .style(styles::neu_scrollbar)
        .into_element_bounded(max_height)
}

/// Default chunk quantization step (rows) for [`windowed_list`].
pub const DEFAULT_WINDOW_STEP: usize = 8;

/// Geometry, identity and chunking configuration for [`windowed_list`].
#[derive(Debug, Clone)]
pub struct WindowedListConfig<'a> {
    /// Stable `scrollable` id; lets the app snap iced's own scroll state whenever it resets
    /// `scroll_y`, so the rendered window and the real viewport never diverge.
    pub scroll_id: iced::widget::Id,
    pub max_height: f32,
    pub empty_text: &'a str,
    pub total_count: usize,
    pub scroll_y: f32,
    pub window_step: usize,
}

/// Rows `start..end` to render plus the heights of the spacers that stand in for the rest.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RowWindow {
    start: usize,
    end: usize,
    before: f32,
    after: f32,
}

/// Window of rows covering the viewport `[scroll_y, scroll_y + max_height]` plus a
/// `window_step` overscan on each side; lists up to `VIRTUALIZE_THRESHOLD` rows are whole.
fn row_window(
    total: usize,
    row_height: impl Fn(usize) -> f32,
    scroll_y: f32,
    max_height: f32,
    window_step: usize,
) -> RowWindow {
    const VIRTUALIZE_THRESHOLD: usize = 24;
    if total <= VIRTUALIZE_THRESHOLD {
        return RowWindow {
            start: 0,
            end: total,
            before: 0.0,
            after: 0.0,
        };
    }
    // tops[i] is the y of row i; tops[total] is the content height.
    let mut tops = Vec::with_capacity(total + 1);
    let mut y = 0.0_f32;
    tops.push(y);
    for idx in 0..total {
        y += row_height(idx).max(1.0);
        tops.push(y);
    }
    // Clamp like iced does, so a stale offset after the data shrank still shows the tail.
    let top = scroll_y.clamp(0.0, (y - max_height).max(0.0));
    let first_visible = tops[1..].partition_point(|&row_end| row_end <= top);
    // Quantize the rendered slice to `step`-row chunks: both ends depend only on the chunk
    // anchor, so scrolling within a chunk keeps the same children (stable widget Tree, no
    // text re-shaping) and the slice covers the viewport for any offset inside the chunk.
    let step = window_step.max(1);
    let anchor = first_visible / step * step;
    let start = anchor.saturating_sub(step);
    let chunk_bottom = tops[(anchor + step).min(total)] + max_height;
    let end = tops[..total].partition_point(|&row_start| row_start < chunk_bottom);
    RowWindow {
        start,
        end,
        before: tops[start],
        after: y - tops[end],
    }
}

/// Viewport-windowed bounded scrollable list for long tables (e.g. 100-row transactions,
/// 100-row reconciliation batches, 200+ loan installments, forecast occurrences).
/// Renders only the rows intersecting the viewport plus a `window_step` overscan, with
/// spacers sized from `row_height` (the laid-out height of each row, e.g. via
/// [`data_row_height`]) so the content height, scroll mapping and window coverage are exact
/// for mixed-height rows. Short lists render every row.
pub fn windowed_list<'a, Message: 'a>(
    cfg: WindowedListConfig<'a>,
    row_height: impl Fn(usize) -> f32,
    on_scroll: impl Fn(f32) -> Message + 'a,
    mut render_item: impl FnMut(usize) -> Element<'a, Message>,
) -> Element<'a, Message> {
    let total = cfg.total_count;
    if total == 0 {
        return empty_box(cfg.empty_text);
    }
    let RowWindow {
        start,
        end,
        before,
        after,
    } = row_window(
        total,
        row_height,
        cfg.scroll_y,
        cfg.max_height,
        cfg.window_step,
    );

    let mut keys = Vec::with_capacity(end - start + 2);
    let mut children: Vec<Element<'a, Message>> = Vec::with_capacity(end - start + 2);
    if start > 0 {
        keys.push(KeyedRows::<Message>::BEFORE);
        children.push(
            Space::new()
                .width(Length::Fill)
                .height(Length::Fixed(before))
                .into(),
        );
    }
    for idx in start..end {
        keys.push(idx);
        children.push(render_item(idx));
    }
    if end < total {
        keys.push(KeyedRows::<Message>::AFTER);
        children.push(
            Space::new()
                .width(Length::Fill)
                .height(Length::Fixed(after))
                .into(),
        );
    }

    let col = KeyedRows {
        keys,
        column: Column::with_children(children).width(Length::Fill).into(),
    };
    scrollable(Element::new(col))
        .id(cfg.scroll_id)
        .height(Length::Shrink)
        .on_scroll(move |vp| on_scroll(vp.absolute_offset().y))
        .style(styles::neu_scrollbar)
        .into_element_bounded(cfg.max_height)
}

/// Column whose children keep their widget state by row key instead of by position.
///
/// iced matches child state positionally (`keyed_column` only handles a single insertion or
/// removal), so when a window slides every row would inherit its neighbour's state, e.g. an
/// open pick_list menu jumping to another import row. Before the positional diff, the child
/// trees are reordered to follow their keys; rows that stay in the window also keep their
/// shaped text.
struct KeyedRows<'a, Message> {
    keys: Vec<usize>,
    column: Element<'a, Message>,
}

impl<Message> KeyedRows<'_, Message> {
    const BEFORE: usize = usize::MAX - 1;
    const AFTER: usize = usize::MAX;
}

struct RowKeys(Vec<usize>);

impl<Message> iced::advanced::Widget<Message, iced::Theme, iced::Renderer>
    for KeyedRows<'_, Message>
{
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        iced::advanced::widget::tree::Tag::of::<RowKeys>()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        iced::advanced::widget::tree::State::new(RowKeys(self.keys.clone()))
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        vec![iced::advanced::widget::Tree::new(&self.column)]
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        use iced::advanced::widget::Tree;
        let RowKeys(old_keys) = tree.state.downcast_mut::<RowKeys>();
        if *old_keys != self.keys {
            if let Some(column_tree) = tree.children.first_mut() {
                let mut old: Vec<Option<Tree>> = std::mem::take(&mut column_tree.children)
                    .into_iter()
                    .map(Some)
                    .collect();
                column_tree.children = self
                    .keys
                    .iter()
                    .map(|key| {
                        old_keys
                            .iter()
                            .position(|old_key| old_key == key)
                            .and_then(|i| old.get_mut(i).and_then(Option::take))
                            .unwrap_or_else(Tree::empty)
                    })
                    .collect();
            }
            old_keys.clone_from(&self.keys);
        }
        tree.diff_children(std::slice::from_ref(&self.column));
    }

    fn size(&self) -> iced::Size<Length> {
        self.column.as_widget().size()
    }

    fn size_hint(&self) -> iced::Size<Length> {
        self.column.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        self.column
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.column
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        event: &iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &iced::Rectangle,
    ) {
        self.column.as_widget_mut().update(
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
        tree: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
        renderer: &iced::Renderer,
    ) -> iced::mouse::Interaction {
        self.column.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
    ) {
        self.column.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &iced::Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.column.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

trait BoundedExt<'a, Message> {
    fn into_element_bounded(self, max_height: f32) -> Element<'a, Message>;
}

impl<'a, Message: 'a> BoundedExt<'a, Message> for scrollable::Scrollable<'a, Message> {
    fn into_element_bounded(self, max_height: f32) -> Element<'a, Message> {
        container(self)
            .max_height(max_height)
            .width(Length::Fill)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Size;
    use iced::advanced::layout::Limits;
    use iced::advanced::widget::Tree;

    fn laid_out_height(element: Element<'_, ()>) -> f32 {
        let renderer = iced::Renderer::new(Font::with_name("DejaVu Sans"), Pixels(16.0));
        let mut element = element;
        let mut tree = Tree::new(&element);
        element
            .as_widget_mut()
            .layout(
                &mut tree,
                &renderer,
                &Limits::new(Size::ZERO, Size::new(800.0, f32::INFINITY)),
            )
            .size()
            .height
    }

    #[test]
    fn data_row_height_matches_layout() {
        let options: Vec<ChoiceOption> = Vec::new();
        let btn = || action_btn("Storna", Some(()), false, false, true, false, false);
        let cases: Vec<(Element<'_, ()>, f32)> = vec![
            (
                data_row("Titolo", "", "dettaglio", "1,00 €", Color::WHITE, vec![]),
                data_row_height(false, None),
            ),
            (
                data_row(
                    "Titolo",
                    "sotto",
                    "dettaglio",
                    "1,00 €",
                    Color::WHITE,
                    vec![],
                ),
                data_row_height(true, None),
            ),
            (
                // Texts far wider than the row stay on one line.
                data_row(
                    "Bonifico SEPA ".repeat(40),
                    "descrizione molto lunga · Conto → Spese ".repeat(30),
                    "2026-01-01 · Spesa",
                    "1.234,56 €",
                    Color::WHITE,
                    vec![],
                ),
                data_row_height(true, None),
            ),
            (
                data_row("Titolo", "sotto", "", "1,00 €", Color::WHITE, vec![btn()]),
                data_row_height(true, Some(COMPACT_ACTION_HEIGHT)),
            ),
            (
                data_row(
                    "Titolo",
                    "sotto",
                    "",
                    "",
                    Color::WHITE,
                    vec![choice_field("", &options, "", |_| ()), btn()],
                ),
                data_row_height(true, Some(CHOICE_FIELD_HEIGHT)),
            ),
        ];
        for (idx, (element, expected)) in cases.into_iter().enumerate() {
            let actual = laid_out_height(element);
            assert!(
                (actual - expected).abs() < 0.01,
                "case {idx}: laid out {actual}, predicted {expected}"
            );
        }
    }

    #[test]
    fn row_window_covers_viewport_for_mixed_heights() {
        let height = |idx: usize| if idx.is_multiple_of(3) { 93.8 } else { 53.8 };
        let total = 100;
        let content: f32 = (0..total).map(height).sum();
        let (max_height, step) = (560.0, 3);
        let mut scroll_y = 0.0;
        while scroll_y <= content {
            let w = row_window(total, height, scroll_y, max_height, step);
            let rendered: f32 = (w.start..w.end).map(height).sum();
            assert!(
                (w.before + rendered + w.after - content).abs() < 0.5,
                "content height preserved at {scroll_y}"
            );
            let top = scroll_y.min(content - max_height);
            assert!(
                w.before <= top + 0.01,
                "window starts above viewport at {scroll_y}"
            );
            assert!(
                w.end == total || w.before + rendered >= top + max_height - 0.01,
                "window reaches viewport bottom at {scroll_y}"
            );
            scroll_y += 17.0;
        }
        // Within one chunk the rendered slice never changes (no Tree churn while scrolling).
        let first = row_window(total, height, 0.0, max_height, step);
        let same_chunk = row_window(total, height, 3.0 * 53.8 - 1.0, max_height, step);
        assert_eq!((first.start, first.end), (same_chunk.start, same_chunk.end));
        // A stale offset far past the end (data shrank) clamps and still renders the tail.
        let w = row_window(total, height, content * 4.0, max_height, step);
        assert_eq!(w.end, total);
        assert!(w.start < total);
        // Short lists render whole.
        let w = row_window(10, height, 500.0, max_height, step);
        assert_eq!((w.start, w.end, w.before, w.after), (0, 10, 0.0, 0.0));
    }

    fn keyed_rows(start: usize, end: usize) -> Element<'static, ()> {
        let mut keys = Vec::new();
        let mut column = Column::new();
        if start > 0 {
            keys.push(KeyedRows::<()>::BEFORE);
            column = column.push(Space::new().height(Length::Fixed(10.0)));
        }
        for idx in start..end {
            keys.push(idx);
            column = column.push(text_input("", "").on_input(|_| ()));
        }
        Element::new(KeyedRows {
            keys,
            column: column.into(),
        })
    }

    type InputState = iced::widget::text_input::State<
        <iced::Renderer as iced::advanced::text::Renderer>::Paragraph,
    >;

    fn input_state(tree: &mut Tree, position: usize) -> &mut InputState {
        tree.children[0].children[position]
            .state
            .downcast_mut::<InputState>()
    }

    #[test]
    fn keyed_rows_keep_widget_state_with_their_row_when_the_window_slides() {
        // Rows 0..12 rendered; focus row 10 (stands in for an open pick_list menu).
        let first = keyed_rows(0, 12);
        let mut tree = Tree::new(&first);
        input_state(&mut tree, 10).focus();

        // Window slides by 3 rows and gains the leading spacer: same child count shift.
        let slid = keyed_rows(3, 15);
        tree.diff(&slid);
        // keys: [BEFORE, 3, 4, ..., 14] -> row 10 sits at position 1 + (10 - 3) = 8.
        for position in 1..13 {
            let focused = input_state(&mut tree, position).is_focused();
            assert_eq!(focused, position == 8, "position {position}");
        }

        // Row 10 leaves the window: its state is dropped, nobody inherits the focus.
        let gone = keyed_rows(12, 24);
        tree.diff(&gone);
        for position in 1..13 {
            assert!(!input_state(&mut tree, position).is_focused());
        }
    }
}
