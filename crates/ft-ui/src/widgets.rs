//! Finance Tracker Dark Neumorphism UI building blocks matching `ui/qml/*.qml` pixel-for-pixel.

use iced::widget::{
    Column, Row, Space, button, checkbox, column, container, pick_list, scrollable, text,
    text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Shadow};
use suite_ui::{ThemeTokens, neu_inset_sdf, neu_raised_soft, neu_raised_strong, styles};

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
    let height = if compact { 32.0 } else { 38.0 };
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
        .style(styles::neu_text_input);

    let boxed = neu_inset_sdf(inp)
        .radius(ThemeTokens::SMALL_RADIUS)
        .depth(3.0)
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
    .style(styles::neu_pick_list)
    .menu_style(styles::neu_pick_list_menu);

    let boxed = neu_inset_sdf(pl)
        .radius(ThemeTokens::SMALL_RADIUS)
        .depth(3.0)
        .width(Length::Fill)
        .height(Length::Fixed(38.0));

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

    let mut left = Column::new().spacing(3).width(Length::Fill);
    left = left.push(
        text(title_s)
            .size(14)
            .font(FONT_BOLD)
            .color(ThemeTokens::TEXT),
    );
    if !sub_s.is_empty() {
        left = left.push(text(sub_s).size(12).color(ThemeTokens::MUTED));
    }

    let mut top = Row::new()
        .spacing(14)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .push(left);
    if !det_s.is_empty() {
        top = top.push(text(det_s).size(12).color(ThemeTokens::TEXT_MUTED));
    }
    if !val_s.is_empty() {
        top = top.push(text(val_s).size(14).font(FONT_BOLD).color(value_color));
    }

    let mut body = Column::new()
        .spacing(8)
        .width(Length::Fill)
        .padding(Padding::from([8.0, 4.0]))
        .push(top);

    if !actions.is_empty() {
        let mut act_row = Row::new().spacing(8).align_y(Alignment::Center);
        for a in actions {
            act_row = act_row.push(a);
        }
        body = body.push(act_row);
    }

    let divider =
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0))).style(|_| {
            container::Style {
                background: Some(Background::Color(LINE)),
                ..Default::default()
            }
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
