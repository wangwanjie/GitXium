//! A form for commands with several options: text, one of a few, switches, and lists to tick. The labels say what each
//! option does, because none of them should need a look into Git's manual.

use std::{ops::Range, rc::Rc};

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, KeyDownEvent, ListSizingBehavior, ParentElement as _, Rems, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        radio::Radio,
        scroll::{ScrollableElement as _, Scrollbar},
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::common;
use crate::{actions::keymap::list_end, settings::settings};

/// An entry of a list to tick.
#[derive(Debug, Clone, Default)]
pub struct Check {
    pub label: String,
    /// Smaller, below the label.
    pub detail: String,
    /// What to think about before ticking it, set off from the detail.
    pub warning: Option<String>,
    pub checked: bool,
    /// Why it cannot be ticked.
    pub blocked: Option<String>,
}

pub enum Part {
    /// Explains what follows.
    Note(String),
    /// A remark with a way to do something about it first. That closes the form.
    Offer { text: String, action: String, run: Run },
    /// A list to read, without anything to tick.
    Rows { label: String, items: Vec<Check> },
    Text {
        label: String,
        value: String,
        placeholder: String,
        required: bool,
    },
    /// Exactly one of these, each with what it does.
    Choice {
        label: String,
        options: Vec<(String, String)>,
        selected: usize,
    },
    Toggle {
        label: String,
        hint: String,
        checked: bool,
    },
    Checks {
        label: String,
        items: Vec<Check>,
        /// Nothing can be submitted without at least one tick.
        required: bool,
    },
    /// Says what the entries lead to, or what is wrong with them. Nothing can be submitted then.
    Verdict(Judge),
}

impl Part {
    pub fn text(label: String, value: impl Into<String>, placeholder: impl Into<String>) -> Self {
        Self::Text {
            label,
            value: value.into(),
            placeholder: placeholder.into(),
            required: true,
        }
    }

    pub fn optional_text(label: String, value: impl Into<String>, placeholder: impl Into<String>) -> Self {
        Self::Text {
            label,
            value: value.into(),
            placeholder: placeholder.into(),
            required: false,
        }
    }

    pub fn toggle(label: String, hint: String, checked: bool) -> Self {
        Self::Toggle { label, hint, checked }
    }
}

pub struct Sheet {
    pub title: String,
    pub parts: Vec<Part>,
    pub submit: String,
    /// Styled as something that takes away.
    pub danger: bool,
}

/// What was entered, by the position of the part.
#[derive(Debug, Clone, Default)]
pub struct Entered(Vec<Value>);

#[derive(Debug, Clone)]
enum Value {
    Nothing,
    Text(String),
    Choice(usize),
    Toggle(bool),
    Checks(Vec<usize>),
}

impl Entered {
    pub fn text(&self, ix: usize) -> &str {
        match self.0.get(ix) {
            Some(Value::Text(text)) => text,
            _ => "",
        }
    }

    /// `None` when it was left empty.
    pub fn given(&self, ix: usize) -> Option<String> {
        Some(self.text(ix).to_owned()).filter(|text| !text.is_empty())
    }

    pub fn choice(&self, ix: usize) -> usize {
        match self.0.get(ix) {
            Some(Value::Choice(choice)) => *choice,
            _ => 0,
        }
    }

    pub fn toggle(&self, ix: usize) -> bool {
        matches!(self.0.get(ix), Some(Value::Toggle(true)))
    }

    /// Positions of the ticked entries.
    pub fn checks(&self, ix: usize) -> &[usize] {
        match self.0.get(ix) {
            Some(Value::Checks(checks)) => checks,
            _ => &[],
        }
    }
}

/// Looks at the entries after every key, so it must be quick. An empty text shows nothing.
pub type Judge = Rc<dyn Fn(&Entered) -> Result<String, String>>;
type Submit = Rc<dyn Fn(Entered, &mut Window, &mut App)>;
pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// Where the user is in a list. Only its visible rows exist, so the keyboard belongs to the list and not to them.
struct Place {
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    row: usize,
}

struct Form {
    parts: Vec<Part>,
    inputs: Vec<Option<Entity<InputState>>>,
    /// For the parts that are lists.
    places: Vec<Option<Place>>,
    submit_label: SharedString,
    danger: bool,
    /// `None` for a form that only tells something.
    submit: Option<Submit>,
    _subscriptions: Vec<Subscription>,
}

impl Form {
    fn is_complete(&self, cx: &App) -> bool {
        let entered = self.entered(cx);
        self.parts
            .iter()
            .zip(&self.inputs)
            .all(|(part, input)| match part {
                Part::Text { required: true, .. } => input
                    .as_ref()
                    .is_some_and(|input| !input.read(cx).value().trim().is_empty()),
                Part::Checks {
                    items,
                    required: true,
                    ..
                } => items.iter().any(|item| item.checked),
                Part::Verdict(judge) => judge(&entered).is_ok(),
                _ => true,
            })
    }

    fn entered(&self, cx: &App) -> Entered {
        let values = self
            .parts
            .iter()
            .zip(&self.inputs)
            .map(|(part, input)| match part {
                Part::Note(_) | Part::Offer { .. } | Part::Rows { .. } | Part::Verdict(_) => Value::Nothing,
                Part::Text { .. } => Value::Text(
                    input
                        .as_ref()
                        .map_or_else(String::new, |input| input.read(cx).value().trim().to_owned()),
                ),
                Part::Choice { selected, .. } => Value::Choice(*selected),
                Part::Toggle { checked, .. } => Value::Toggle(*checked),
                Part::Checks { items, .. } => {
                    let ticked = items.iter().enumerate().filter(|(_, item)| item.checked);
                    Value::Checks(ticked.map(|(ix, _)| ix).collect())
                }
            });
        Entered(values.collect())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_complete(cx) {
            return;
        }
        let (entered, submit) = (self.entered(cx), self.submit.clone());
        // Closing first lets the handler open a follow-up dialog on top
        window.defer(cx, move |window, cx| {
            window.close_dialog(cx);
            if let Some(submit) = submit {
                submit(entered, window, cx);
            }
        });
    }

    fn render_part(&self, ix: usize, part: &Part, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let hint = |text: &str| div().text_xs().text_color(muted).child(text.to_owned());
        match part {
            Part::Note(text) => div()
                .text_sm()
                .text_color(muted)
                .child(text.clone())
                .into_any_element(),
            Part::Offer { text, action, run } => {
                let run = run.clone();
                h_flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(hint(text)))
                    .child(
                        Button::new(("sheet-offer", ix))
                            .small()
                            .label(action.clone())
                            .on_click(move |_, window, cx| {
                                let run = run.clone();
                                window.defer(cx, move |window, cx| {
                                    window.close_dialog(cx);
                                    run(window, cx);
                                });
                            }),
                    )
                    .into_any_element()
            }
            Part::Rows { label, items } => v_flex()
                .gap_1()
                .child(div().text_sm().child(label.clone()))
                .child(self.render_list(ix, items, cx))
                .into_any_element(),
            Part::Text { label, .. } => v_flex()
                .gap_1()
                .child(div().text_sm().child(label.clone()))
                .children(
                    self.inputs[ix]
                        .as_ref()
                        .map(|input| Input::new(input).id(("sheet-text", ix)).aria_label(label.clone())),
                )
                .into_any_element(),
            Part::Choice {
                label,
                options,
                selected,
            } => v_flex()
                .gap_1()
                .child(div().text_sm().child(label.clone()))
                .children(options.iter().enumerate().map(|(option, (name, text))| {
                    v_flex()
                        .child(
                            Radio::new(SharedString::from(format!("sheet-choice:{ix}:{option}")))
                                .label(name.clone())
                                .checked(option == *selected)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(Part::Choice { selected, .. }) = this.parts.get_mut(ix) {
                                        *selected = option;
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(!text.is_empty(), |this| {
                            this.child(div().pl_6().child(hint(text)))
                        })
                }))
                .into_any_element(),
            Part::Toggle {
                label,
                hint: text,
                checked,
            } => v_flex()
                .child(
                    Checkbox::new(("sheet-toggle", ix))
                        .label(label.clone())
                        .checked(*checked)
                        .on_click(cx.listener(move |this, now: &bool, _, cx| {
                            if let Some(Part::Toggle { checked, .. }) = this.parts.get_mut(ix) {
                                *checked = *now;
                                cx.notify();
                            }
                        })),
                )
                .when(!text.is_empty(), |this| {
                    this.child(div().pl_6().child(hint(text)))
                })
                .into_any_element(),
            Part::Checks { label, items, .. } => self.render_checks(ix, label, items, cx),
            Part::Verdict(judge) => {
                let (text, color) = match judge(&self.entered(cx)) {
                    Ok(text) => (text, muted),
                    Err(text) => (text, cx.theme().danger),
                };
                div()
                    .id("sheet-verdict")
                    .test_support()
                    .role(gpui_kit::Role::Status)
                    .aria_label(text.clone())
                    .min_h(rems(1.))
                    .text_xs()
                    .text_color(color)
                    .child(text)
                    .into_any_element()
            }
        }
    }

    fn render_checks(&self, ix: usize, label: &str, items: &[Check], cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let free = items.iter().filter(|item| item.blocked.is_none());
        let all = free.clone().all(|item| item.checked);
        let count = items.iter().filter(|item| item.checked).count();
        let several = free.count() > 1;
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().text_sm().child(label.to_owned()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{count} / {}", items.len())),
                    )
                    .when(several, |this| {
                        this.child(
                            Button::new(("sheet-all", ix))
                                .xsmall()
                                .ghost()
                                .label(if all {
                                    t!("repo.sheet.none")
                                } else {
                                    t!("repo.sheet.all")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.tick(ix, |_, item| item.checked = !all);
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(self.render_list(ix, items, cx))
            .into_any_element()
    }

    /// The entries in a box. Only the visible ones are laid out, which takes rows of the same height.
    fn render_list(&self, ix: usize, items: &[Check], cx: &mut Context<Self>) -> AnyElement {
        let Some(place) = &self.places[ix] else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let lines = usize::from(items.iter().any(|item| item.warning.is_some()))
            + usize::from(items.iter().any(|item| !detail(item).is_empty()));
        let height = rems(1.75 + lines as f32);
        div()
            .id(("sheet-list", ix))
            .test_support()
            .role(gpui_kit::Role::List)
            .track_focus(&place.focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.press(ix, event, window, cx);
            }))
            .relative()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .child(
                uniform_list(
                    ("sheet-rows", ix),
                    items.len(),
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        range
                            .filter_map(|row| this.render_row(ix, row, height, window, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .with_sizing_behavior(ListSizingBehavior::Infer)
                .track_scroll(&place.scroll)
                .w_full()
                .max_h(rems(18.)),
            )
            .child(Scrollbar::vertical(&place.scroll))
            .into_any_element()
    }

    /// An entry of a list: its name or check box, and below it what there is to know.
    fn render_row(
        &self,
        ix: usize,
        row: usize,
        height: Rems,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (items, ticks) = match self.parts.get(ix)? {
            Part::Rows { items, .. } => (items, false),
            Part::Checks { items, .. } => (items, true),
            _ => return None,
        };
        let (item, place) = (items.get(row)?, self.places[ix].as_ref()?);
        let current = place.row == row && place.focus.is_focused(window);
        let name = if ticks {
            Checkbox::new(SharedString::from(format!("sheet-check:{}", item.label)))
                .label(item.label.clone())
                .checked(item.checked)
                .disabled(item.blocked.is_some())
                .tab_stop(false)
                .on_click(cx.listener(move |this, now: &bool, window, cx| {
                    this.tick_one(ix, row, *now, window, cx);
                }))
                .into_any_element()
        } else {
            div().truncate().child(item.label.clone()).into_any_element()
        };
        let theme = cx.theme();
        let below = |text: &str, color| {
            div()
                .when(ticks, |this| this.pl_6())
                .truncate()
                .text_xs()
                .text_color(color)
                .child(text.to_owned())
        };
        let detail = detail(item);
        let all: SharedString = facts(item).into();
        let element = v_flex()
            .id(SharedString::from(format!("sheet-row:{}", item.label)))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(format!("{} {all}", item.label))
            .h(height)
            .w_full()
            .px_2()
            .justify_center()
            .text_sm()
            .when(current, |this| this.bg(common::selection(cx)))
            .child(name)
            .children(item.warning.as_ref().map(|text| below(text, theme.warning)))
            .when(!detail.is_empty(), |this| {
                this.child(below(detail, theme.muted_foreground))
            })
            // A line may be cut off
            .when(!all.is_empty(), |this| {
                this.tooltip(move |window, cx| Tooltip::new(all.clone()).build(window, cx))
            });
        Some(element.into_any_element())
    }

    /// Moves through a list, and ticks with the space bar.
    fn press(&mut self, ix: usize, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Part::Rows { items, .. } | Part::Checks { items, .. }), Some(Some(place))) =
            (self.parts.get(ix), self.places.get_mut(ix))
        else {
            return;
        };
        let end = list_end(&event.keystroke, settings(cx));
        if end.is_none() && event.keystroke.modifiers.modified() {
            return;
        }
        let last = items.len().saturating_sub(1);
        let row = place.row.min(last);
        let next = match event.keystroke.key.as_str() {
            _ if end == Some(true) => last,
            _ if end == Some(false) => 0,
            "down" => (row + 1).min(last),
            "up" => row.saturating_sub(1),
            "space" => {
                let now = items.get(row).is_some_and(|item| !item.checked);
                cx.stop_propagation();
                self.tick_one(ix, row, now, window, cx);
                return;
            }
            _ => return,
        };
        place.row = next;
        place.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        place.focus.focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn tick_one(&mut self, ix: usize, row: usize, now: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Some(place)) = self.places.get_mut(ix) {
            place.row = row;
            // From here the arrow keys go on
            place.focus.focus(window, cx);
        }
        self.tick(ix, |place, item| {
            if place == row {
                item.checked = now;
            }
        });
        cx.notify();
    }

    /// Changes entries of a list, except those that cannot be ticked.
    fn tick(&mut self, ix: usize, mut change: impl FnMut(usize, &mut Check)) {
        if let Some(Part::Checks { items, .. }) = self.parts.get_mut(ix) {
            for (place, item) in items.iter_mut().enumerate() {
                if item.blocked.is_none() {
                    change(place, item);
                }
            }
        }
    }
}

/// Why an entry cannot be ticked, or else what there is to know about it.
fn detail(item: &Check) -> &str {
    item.blocked.as_ref().unwrap_or(&item.detail)
}

/// Everything that is said below the name of an entry.
fn facts(item: &Check) -> String {
    let parts = item.warning.as_deref().into_iter().chain([detail(item)]);
    let parts: Vec<&str> = parts.filter(|part| !part.is_empty()).collect();
    parts.join(" · ")
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let complete = self.is_complete(cx);
        let parts: Vec<_> = self
            .parts
            .iter()
            .enumerate()
            .map(|(ix, part)| self.render_part(ix, part, cx))
            .collect();
        let submit = Button::new("sheet-submit")
            .label(self.submit_label.clone())
            .disabled(!complete)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .id("sheet")
            .test_support()
            .gap_3()
            .child(
                div()
                    .max_h(rems(34.))
                    .overflow_y_scrollbar()
                    .child(v_flex().gap_3().children(parts)),
            )
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .justify_end()
                    .when(self.submit.is_some(), |this| {
                        this.child(
                            Button::new("sheet-cancel")
                                .label(t!("app.common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                    })
                    .child(if self.danger {
                        submit.danger()
                    } else {
                        submit.primary()
                    }),
            )
    }
}

/// The dots of a command promise a dialog; on the dialog itself they mean nothing.
pub fn without_dots(text: String) -> String {
    text.trim_end_matches('…').to_owned()
}

/// Opens the form; `on_submit` runs after it has closed.
pub fn open(
    sheet: Sheet,
    window: &mut Window,
    cx: &mut App,
    on_submit: impl Fn(Entered, &mut Window, &mut App) + 'static,
) {
    show(sheet, Some(Rc::new(on_submit)), window, cx);
}

/// Shows parts that only tell something, with nothing to decide.
pub fn tell(title: String, parts: Vec<Part>, window: &mut Window, cx: &mut App) {
    let sheet = Sheet {
        title,
        parts,
        submit: t!("app.common.close"),
        danger: false,
    };
    show(sheet, None, window, cx);
}

fn show(sheet: Sheet, submit: Option<Submit>, window: &mut Window, cx: &mut App) {
    let title: SharedString = crate::windows::question_title(without_dots(sheet.title), window, cx).into();
    let form = cx.new(|cx| {
        let mut subscriptions = vec![];
        let inputs = sheet
            .parts
            .iter()
            .map(|part| {
                let Part::Text {
                    value, placeholder, ..
                } = part
                else {
                    return None;
                };
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder.clone())
                        .default_value(value.clone())
                });
                subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    |this: &mut Form, _, event: &InputEvent, window, cx| match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    },
                ));
                Some(input)
            })
            .collect();
        let places = sheet
            .parts
            .iter()
            .map(|part| {
                matches!(part, Part::Rows { .. } | Part::Checks { .. }).then(|| Place {
                    focus: cx.focus_handle().tab_stop(true),
                    scroll: UniformListScrollHandle::new(),
                    row: 0,
                })
            })
            .collect();
        Form {
            parts: sheet.parts,
            inputs,
            places,
            submit_label: without_dots(sheet.submit).into(),
            danger: sheet.danger,
            submit,
            _subscriptions: subscriptions,
        }
    });
    let first = form.read(cx).inputs.iter().flatten().next().cloned();
    let focus_once = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false)
            && let Some(input) = &first
        {
            input.focus_handle(cx).focus(window, cx);
        }
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(34.).to_pixels(window.rem_size()))
            .title(title.clone())
            // The form closes it once it is complete. By itself, Enter would close it with everything entered so far
            .on_ok(|_, _, _| false)
            .child(form.clone())
    });
}
