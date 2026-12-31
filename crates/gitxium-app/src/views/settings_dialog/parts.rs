//! What the pages of the settings are made of: rows with a control, the groups they are in, and small pictures of
//! themes.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        slider::{Slider, SliderState},
        switch::Switch,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use crate::{
    settings::{Settings, update_settings},
    surface,
    themes::Swatch,
    views::mark::{Look, Mark},
};

/// One option of a setting: text, whether it is chosen, and how to choose it.
pub struct Choice {
    pub label: SharedString,
    pub selected: bool,
    pub apply: Box<dyn Fn(&mut Settings)>,
}

impl Choice {
    pub fn new(
        label: impl Into<SharedString>,
        selected: bool,
        apply: impl Fn(&mut Settings) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            selected,
            apply: Box::new(apply),
        }
    }
}

type Open = Rc<dyn Fn(&mut Window, &mut App)>;

/// Where a setting can have values that nobody can list: the entry that asks for one.
pub struct Other {
    pub label: String,
    pub open: Open,
}

pub struct Row {
    title: String,
    hint: String,
    control: AnyElement,
    /// The control has a line of its own below the texts.
    below: bool,
}

impl Row {
    pub fn new(title: String, hint: String, control: impl IntoElement) -> Self {
        Self {
            title,
            hint,
            control: control.into_any_element(),
            below: false,
        }
    }

    pub fn below(mut self) -> Self {
        self.below = true;
        self
    }

    fn render(self, first: bool, cx: &App) -> impl IntoElement {
        let texts = v_flex()
            .min_w_0()
            .gap_0p5()
            .child(div().text_sm().child(self.title))
            .when(!self.hint.is_empty(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(self.hint),
                )
            });
        let line = if self.below {
            v_flex().gap_3().child(texts).child(self.control)
        } else {
            h_flex()
                .gap_4()
                .child(texts.flex_1())
                .child(div().flex_none().child(self.control))
        };
        line.px_4().py_3().when(!first, |this| {
            this.border_t_1().border_color(cx.theme().border.opacity(0.6))
        })
    }
}

/// Rows that belong together, in one frame.
pub struct Group {
    title: String,
    rows: Vec<Row>,
    note: Option<String>,
}

impl Group {
    pub fn new(title: String, rows: Vec<Row>) -> Self {
        Self {
            title,
            rows,
            note: None,
        }
    }

    pub fn push(&mut self, row: Row) {
        self.rows.push(row);
    }

    pub fn note(mut self, note: String) -> Self {
        self.note = Some(note);
        self
    }

    /// Leaves the rows that contain all words, in themselves or in what they are under. `None` when there are none.
    pub fn matching(mut self, words: &[String], page: &str) -> Option<Self> {
        let above = format!("{page} {}", self.title).to_lowercase();
        self.rows.retain(|row| {
            let text = format!("{} {}", row.title, row.hint).to_lowercase();
            words
                .iter()
                .all(|word| text.contains(word.as_str()) || above.contains(word.as_str()))
        });
        (!self.rows.is_empty()).then_some(self)
    }

    pub fn render(self, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let quiet = |text: String| {
            div()
                .px_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        v_flex()
            .gap_2()
            .child(quiet(self.title).font_semibold())
            .child(
                v_flex()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .children(
                        self.rows
                            .into_iter()
                            .enumerate()
                            .map(|(ix, row)| row.render(ix == 0, cx)),
                    ),
            )
            .children(self.note.map(quiet))
    }
}

pub fn small(id: &'static str, label: String) -> Button {
    Button::new(id).small().outline().label(label)
}

pub fn switch(
    id: &'static str,
    title: String,
    hint: String,
    on: bool,
    apply: fn(&mut Settings, bool),
) -> Row {
    let control = Switch::new(id)
        .checked(on)
        .accessibility_label(title.clone())
        .on_click(move |on: &bool, _, cx| {
            let on = *on;
            update_settings(cx, |settings| apply(settings, on));
        });
    Row::new(title, hint, control)
}

/// A percentage that applies while it is dragged.
pub fn slider(
    id: &'static str,
    title: String,
    hint: String,
    state: &Entity<SliderState>,
    enabled: bool,
    cx: &App,
) -> Row {
    let percent = state.read(cx).value().end().round();
    let control = h_flex()
        .id(id)
        .test_support()
        .gap_3()
        .child(
            div().w(rems(10.)).child(
                Slider::new(state)
                    .disabled(!enabled)
                    .accessibility_label(title.clone()),
            ),
        )
        .child(
            div()
                .w(rems(2.5))
                .text_right()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{percent}%")),
        );
    Row::new(title, hint, control)
}

/// A few options with short names, all of them in view.
pub fn segments(id: &'static str, title: String, hint: String, choices: Vec<Choice>, _: &App) -> Row {
    let control = Segments {
        id,
        title: title.clone().into(),
        choices,
    };
    Row::new(title, hint, control)
}

/// The fill of the chosen option slides to the next one.
#[derive(IntoElement)]
struct Segments {
    id: &'static str,
    title: SharedString,
    choices: Vec<Choice>,
}

impl RenderOnce for Segments {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mark = window.use_keyed_state(self.id, cx, |_, _| Mark::default());
        let mark = mark.read(cx).clone();
        render_segments(self.id, self.title, self.choices, &mark, cx)
    }
}

fn render_segments(
    id: &'static str,
    title: SharedString,
    choices: Vec<Choice>,
    mark: &Mark,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let options = choices.into_iter().enumerate().map(|(ix, choice)| {
        let Choice {
            label,
            selected,
            apply,
        } = choice;
        div()
            .id((id, ix))
            .test_support()
            .role(gpui_kit::Role::RadioButton)
            .aria_label(label.clone())
            .aria_selected(selected)
            .tab_index(0)
            .relative()
            .px_2p5()
            .py_0p5()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.transparent)
            .focus_visible(|this| this.border_color(theme.ring))
            .text_sm()
            .cursor_pointer()
            .when(selected, |this| this.font_medium().child(mark.spot(ix)))
            .when(!selected, |this| {
                this.text_color(theme.muted_foreground)
                    .hover(|this| this.text_color(theme.foreground))
            })
            .on_click(move |_, _, cx| update_settings(cx, |settings| apply(settings)))
            .child(label)
    });
    h_flex()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::RadioGroup)
        .aria_label(title)
        .relative()
        .p_0p5()
        .gap_0p5()
        .rounded(theme.radius_lg)
        .bg(theme.muted)
        .child(mark.layer(Look {
            fill: theme.background,
            border: Some(theme.border),
            shadows: Vec::new(),
            radius: theme.radius,
        }))
        .children(options)
}

/// Any number of options in a menu.
pub fn select(id: &'static str, title: String, hint: String, choices: Vec<Choice>) -> Row {
    select_or(id, title, hint, choices, None)
}

pub fn select_or(
    id: &'static str,
    title: String,
    hint: String,
    choices: Vec<Choice>,
    other: Option<Other>,
) -> Row {
    let current = choices
        .iter()
        .find(|choice| choice.selected)
        .map_or_else(SharedString::default, |choice| choice.label.clone());
    let choices = Rc::new(choices);
    let control = small(id, current.to_string())
        .dropdown_caret(true)
        .accessibility_label(title.clone())
        .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
            let menu = (0..choices.len()).fold(menu, |menu, ix| {
                let choices = choices.clone();
                menu.item(
                    PopupMenuItem::new(choices[ix].label.clone())
                        .checked(choices[ix].selected)
                        .on_click(move |_, _, cx| {
                            update_settings(cx, |settings| (choices[ix].apply)(settings));
                        }),
                )
            });
            match &other {
                Some(other) => {
                    let open = other.open.clone();
                    menu.separator().item(
                        PopupMenuItem::new(other.label.clone())
                            .on_click(move |_, window, cx| open(window, cx)),
                    )
                }
                None => menu,
            }
        });
    Row::new(title, hint, control)
}

/// Leads to something that has a window of its own.
pub fn button(
    id: &'static str,
    title: String,
    hint: String,
    label: String,
    open: impl Fn(&mut Window, &mut App) + 'static,
) -> Row {
    let control = small(id, label)
        .accessibility_label(title.clone())
        .on_click(move |_, window, cx| open(window, cx));
    Row::new(title, hint, control)
}

// ---- Pictures of themes ----

/// What a window looks like in a theme: branches at the side, a history with its graph, a button. `first` and `last`
/// tell which ends of the picture are at the ends of its frame, whose corners it has to follow.
fn picture(colors: Swatch, first: bool, last: bool, radius: Pixels) -> impl IntoElement {
    let line = |color: Hsla, width: f32| div().h(rems(0.2)).w(rems(width)).rounded_full().bg(color);
    let commit = |lane: Hsla, width: f32| {
        h_flex()
            .gap_1()
            .child(div().size(rems(0.3)).flex_none().rounded_full().bg(lane))
            .child(line(colors.text.opacity(0.75), width))
    };
    let [one, two, three] = colors.lanes;
    h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_stretch()
        .overflow_hidden()
        .when(first, |this| this.rounded_l(radius))
        .when(last, |this| this.rounded_r(radius))
        .bg(surface::wash(colors.title_bar, colors.sidebar))
        .child(
            v_flex()
                .flex_none()
                .w(rems(1.8))
                .p_1()
                .pt_1p5()
                .gap_1()
                .child(div().h(rems(0.5)).w_full().rounded_sm().bg(colors.selection))
                .child(line(colors.quiet.opacity(0.7), 1.1))
                .child(line(colors.quiet.opacity(0.7), 0.8)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .mt_1p5()
                .mr_1()
                .mb_1()
                .rounded_sm()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .p_1()
                .gap_1p5()
                .child(commit(one, 3.2))
                .child(commit(two, 2.2))
                .child(commit(three, 2.8))
                .child(
                    h_flex()
                        .flex_1()
                        .items_end()
                        .justify_end()
                        .child(div().h(rems(0.55)).w(rems(1.4)).rounded_sm().bg(colors.primary)),
                ),
        )
}

/// A picture to choose something by. With two themes it shows one half of each.
pub struct Card {
    pub id: SharedString,
    pub choice: Choice,
    pub left: Swatch,
    pub right: Option<Swatch>,
}

impl Card {
    fn render(self, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let Self {
            id,
            choice,
            left,
            right,
        } = self;
        let Choice {
            label,
            selected,
            apply,
        } = choice;
        // Within the border of the frame
        let radius = theme.radius - px(1.);
        v_flex()
            .id(id)
            .test_support()
            .role(gpui_kit::Role::RadioButton)
            .aria_label(label.clone())
            .aria_selected(selected)
            .tab_index(0)
            .w(rems(8.6))
            .gap_1p5()
            .cursor_pointer()
            .on_click(move |_, _, cx| update_settings(cx, |settings| apply(settings)))
            .focus_visible(|this| this.opacity(0.8))
            .child(
                // The frame is always as wide, so that nothing moves when another one is chosen
                div()
                    .p_0p5()
                    .rounded(theme.radius_lg)
                    .border_2()
                    .border_color(if selected {
                        theme.primary
                    } else {
                        theme.transparent
                    })
                    .child(
                        h_flex()
                            .h(rems(4.4))
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .child(picture(left, true, right.is_none(), radius))
                            .children(right.map(|right| picture(right, false, true, radius))),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_xs()
                    .truncate()
                    .when(selected, |this| this.font_medium())
                    .when(!selected, |this| this.text_color(theme.muted_foreground))
                    .child(label),
            )
    }
}

pub fn cards(id: &'static str, title: String, hint: String, cards: Vec<Card>, cx: &App) -> Row {
    let control = h_flex()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::RadioGroup)
        .aria_label(title.clone())
        .flex_wrap()
        .items_start()
        .gap_3()
        .children(cards.into_iter().map(|card| card.render(cx)));
    Row::new(title, hint, control).below()
}
