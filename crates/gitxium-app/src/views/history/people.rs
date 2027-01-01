//! Who wrote the commits that are listed, as buttons that filter by author. They only read and change the conditions of
//! the search, so what is typed or chosen elsewhere lights them up as well.

use crate::scrolling::ScrollGutter as _;
use std::{sync::Arc, time::Duration};

use gitxium_core::{
    people::{People, Person},
    query::without_conditions,
    search::{AuthorMatcher, is_me},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        popover::Popover,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::{super::common, HistoryView};
use crate::{state::CommitList, surface};

/// While the history is still being read, it is counted again this often.
const EVERY: Duration = Duration::from_millis(500);
/// Longer names are cut off, in rems.
const NAME: f32 = 9.;
/// What a button has besides its text, in rems: the circle, the gaps and the space at its ends.
const AROUND: f32 = 2.9;
/// A button that is only the circle.
const SMALL: f32 = 1.9;
const GAP: f32 = 0.375;

#[derive(Default)]
pub(super) struct Crowd {
    pub people: Arc<People>,
    /// The latest count, which takes the place of `people` once it is known who of them is lit.
    counted: Arc<People>,
    light_generation: u64,
    /// What was counted, even if that is nothing.
    list: Option<CommitList>,
    counting: bool,
    /// Those the conditions are about, by their place in `People::all`.
    lit: Vec<usize>,
    /// The list with everybody.
    open: bool,
    picker: Option<Entity<Picker>>,
}

impl Crowd {
    fn person(&self, ix: usize) -> Option<&Person> {
        self.people.all().nth(ix)
    }
}

/// Authors as they are written in a search, prepared for comparing them with many people.
struct Wanted {
    has_me: bool,
    others: Option<AuthorMatcher>,
}

impl Wanted {
    fn new(authors: &[String]) -> Self {
        let (own, others): (Vec<_>, Vec<_>) = authors.iter().cloned().partition(|author| is_me(author));
        Self {
            has_me: !own.is_empty(),
            others: (!others.is_empty()).then(|| AuthorMatcher::new(&others)),
        }
    }

    /// Whether one of them means the person.
    fn means(&self, person: &Person, is_user: bool) -> bool {
        if is_user && self.has_me {
            return true;
        }
        let mut written = person.written.iter();
        self.others
            .as_ref()
            .is_some_and(|matcher| written.any(|(name, email)| matcher.matches(&format!("{name}\t{email}"))))
    }
}

/// How many of the buttons fit, given their widths. Without `rest` nobody is left over, so its button is not needed.
fn fitting(widths: &[f32], rest: f32, space: f32) -> usize {
    let total: f32 = widths.iter().map(|width| width + GAP).sum();
    if total <= space {
        return widths.len();
    }
    let mut left = space - rest - GAP;
    let fits = |width: &&f32| {
        left -= **width + GAP;
        left >= 0.
    };
    widths.iter().take_while(fits).count()
}

impl HistoryView {
    /// Counts who wrote the commits of the list. Runs once at a time, and again when the list has changed meanwhile.
    pub(super) fn count_people(&mut self, cx: &mut Context<Self>) {
        if self.path.is_some() || self.crowd.counting {
            return;
        }
        let Some(list) = self.rows(cx).cloned() else {
            return;
        };
        let is_counted = self.crowd.list.as_ref().is_some_and(|counted| {
            counted.len() == list.len() && (list.is_empty() || counted.is_same_load(&list))
        });
        if is_counted {
            return;
        }
        self.crowd.counting = true;
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let counted = list.clone();
            let people = cx
                .background_spawn(async move { repo.people(&counted.authors()) })
                .await;
            let is_growing = this.update(cx, |this, cx| {
                // Those of another part of the history would be wrong
                let is_current = this
                    .rows(cx)
                    .is_some_and(|now| now.is_same_load(&list) || now.is_empty() && list.is_empty());
                if is_current {
                    // Without an answer the list is still there, and asking again would not help
                    this.crowd.counted = Arc::new(people.unwrap_or_default());
                    this.crowd.list = Some(list);
                    this.light_people(cx);
                }
                is_current && this.list(cx).is_loading()
            });
            if is_growing.is_ok_and(|is_growing| is_growing) {
                cx.background_executor().timer(EVERY).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.crowd.counting = false;
                this.count_people(cx);
            });
        })
        .detach();
    }

    /// Finds out whom the conditions are about, in the background, as there may be thousands of people.
    pub(super) fn light_people(&mut self, cx: &mut Context<Self>) {
        let chosen = self
            .search
            .form
            .conditions()
            .map(|filter| filter.authors)
            .unwrap_or_default();
        let typed = self.search.typed_authors();
        let sets: Vec<Wanted> = [chosen.as_slice(), typed]
            .into_iter()
            .filter(|authors| !authors.is_empty())
            .map(Wanted::new)
            .collect();
        self.crowd.light_generation += 1;
        let generation = self.crowd.light_generation;
        let people = self.crowd.counted.clone();
        if sets.is_empty() {
            self.set_people(people, Vec::new(), cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let everybody = people.clone();
            let lit = cx.background_spawn(async move {
                let has_me = everybody.me.is_some();
                let is_lit = |(ix, person): &(usize, &Person)| {
                    let is_user = has_me && *ix == 0;
                    sets.iter().all(|wanted| wanted.means(person, is_user))
                };
                let lit = everybody.all().enumerate().filter(is_lit);
                lit.map(|(ix, _)| ix).collect()
            });
            let lit = lit.await;
            let _ = this.update(cx, |this, cx| {
                if this.crowd.light_generation == generation {
                    this.set_people(people, lit, cx);
                }
            });
        })
        .detach();
    }

    /// Both at once, as the places only hold for these people.
    fn set_people(&mut self, people: Arc<People>, lit: Vec<usize>, cx: &mut Context<Self>) {
        self.crowd.lit = lit;
        if !Arc::ptr_eq(&self.crowd.people, &people) {
            self.crowd.people = people.clone();
            if let Some(picker) = &self.crowd.picker {
                picker.update(cx, |picker, cx| picker.set_people(people, cx));
            }
        }
        cx.notify();
    }

    fn has_author(&self) -> bool {
        !self.search.form.author.trim().is_empty() || !self.search.typed_authors().is_empty()
    }

    /// Filters by a person, or no longer if the search was about nobody else. With `add` the others stay.
    fn choose_person(&mut self, ix: usize, add: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut chosen = if add { self.crowd.lit.clone() } else { Vec::new() };
        if self.crowd.lit.contains(&ix) && (add || self.crowd.lit.len() == 1) {
            chosen.retain(|other| *other != ix);
        } else {
            chosen.push(ix);
        }
        let people = chosen.iter().filter_map(|ix| self.crowd.person(*ix));
        let conditions: Vec<String> = people.flat_map(|person| person.conditions.clone()).collect();
        self.set_authors(conditions.join("; "), window, cx);
        // At once, as the next click may come before the search has been compared with everybody
        chosen.sort_unstable();
        self.crowd.lit = chosen;
    }

    /// The one place for authors is the form, so those in the search field go.
    fn set_authors(&mut self, authors: String, window: &mut Window, cx: &mut Context<Self>) {
        self.search.form.author = authors;
        self.drop_typed(&["author"], window, cx);
        self.run_search(true, cx);
    }

    /// Takes conditions out of the search field, because they are set elsewhere now.
    pub(super) fn drop_typed(&mut self, kinds: &[&str], window: &mut Window, cx: &mut Context<Self>) {
        if self.search.in_content {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        let rest = without_conditions(&text, kinds);
        // Words are left exactly as they were typed
        if rest != without_conditions(&text, &[]) {
            self.input
                .update(cx, |input, cx| input.set_value(rest, window, cx));
        }
    }

    /// The buttons that fit into `space`, in rems, and one for everybody else.
    pub(super) fn render_people(
        &self,
        compact: bool,
        space: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let people = self.crowd.people.clone();
        let rem = f32::from(window.rem_size());
        let mut width = |text: &str| f32::from(text_width(text, window)) / rem;
        let all_label = t!("history_bar.people.all");
        let all_width = width(&all_label) + 1.3;
        let count = people.all().count();
        let rest = width(&t!("history_bar.people.more", count = count)) + 1.3;
        let has_me = people.me.is_some();
        // More never fit, whatever the size of the window
        let widths: Vec<f32> = people
            .all()
            .take(40)
            .enumerate()
            .map(|(ix, person)| {
                if compact {
                    return SMALL;
                }
                let name = if ix == 0 && has_me {
                    t!("history_bar.people.me")
                } else {
                    person_name(person)
                };
                let email = if person.shares_name {
                    width(&person.email).min(NAME) + GAP
                } else {
                    0.
                };
                width(&name).min(NAME) + email + width(&person.commits.to_string()) + AROUND
            })
            .collect();
        let known = fitting(&widths, rest, space - all_width - GAP);
        let shown = if known == 40 { 39 } else { known };
        let mut places: Vec<usize> = (0..shown).collect();
        // The one that is searched for has to be seen
        if let Some(hidden) = self.crowd.lit.first().filter(|ix| **ix >= shown)
            && self.crowd.lit.len() == 1
            && let Some(last) = places.last_mut()
        {
            *last = *hidden;
        }
        let buttons: Vec<AnyElement> = places
            .iter()
            .filter_map(|ix| {
                let person = people.all().nth(*ix)?;
                Some(self.render_person(*ix, person, has_me && *ix == 0, compact, cx))
            })
            .collect();
        let hidden = count - places.len();
        let is_everybody = !self.has_author();
        h_flex()
            .id("history-people")
            .role(gpui_kit::Role::Group)
            .aria_label(t!("app.filter.author"))
            .flex_1()
            .min_w_0()
            .gap(rems(GAP))
            .child(
                chip("author:all", all_label.into(), is_everybody, cx)
                    .child(t!("history_bar.people.all"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.has_author() {
                            this.set_authors(String::new(), window, cx);
                        }
                    })),
            )
            .children(buttons)
            .when(hidden > 0, |this| this.child(self.render_rest(hidden, cx)))
            .into_any_element()
    }

    fn render_person(
        &self,
        ix: usize,
        person: &Person,
        is_user: bool,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = if is_user {
            t!("history_bar.people.me")
        } else {
            person_name(person)
        };
        let label = t!("history_bar.people.person", name = name, count = person.commits);
        let whole: SharedString = format!("{}\n{label}", contact(person)).into();
        let is_lit = self.crowd.lit.contains(&ix);
        let muted = cx.theme().muted_foreground;
        let id = if is_user {
            "author:me".to_owned()
        } else {
            format!("author:{}", key(person))
        };
        chip(id, label.into(), is_lit, cx)
            .child(portrait(&person_name(person), cx))
            .when(compact, |this| this.px(rems(0.2)))
            .when(!compact, |this| {
                this.child(div().max_w(rems(NAME)).truncate().child(name))
                    .when(person.shares_name, |this| {
                        this.child(
                            div()
                                .max_w(rems(NAME))
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(person.email.clone()),
                        )
                    })
                    .child(div().text_color(muted).child(person.commits.to_string()))
            })
            .tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    let add = event.modifiers().secondary(cx);
                    this.choose_person(ix, add, window, cx);
                }),
            )
            .into_any_element()
    }

    fn render_rest(&self, hidden: usize, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let content = owner.clone();
        let picker = self.crowd.picker.clone();
        let popover = Popover::new("history-everybody")
            .trigger(
                Button::new("people-more")
                    .small()
                    .ghost()
                    .label(t!("history_bar.people.more", count = hidden)),
            )
            .open(self.crowd.open)
            .on_open_change(move |open, window, cx| {
                let _ = owner.update(cx, |this, cx| this.open_people(*open, window, cx));
            })
            .content(move |_, _, cx| {
                let picker = content.read_with(cx, |this, _| this.crowd.picker.clone());
                div().children(picker.ok().flatten())
            });
        let popover = match picker {
            Some(picker) => popover.track_focus(&picker.focus_handle(cx)),
            None => popover,
        };
        div().flex_none().child(popover).into_any_element()
    }

    fn open_people(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.crowd.open = open;
        self.crowd.picker = None;
        if open {
            let (people, owner) = (self.crowd.people.clone(), cx.entity().downgrade());
            let picker = cx.new(|cx| Picker::new(people, owner, window, cx));
            picker.focus_handle(cx).focus(window, cx);
            self.crowd.picker = Some(picker);
        }
        cx.notify();
    }
}

/// Without a name, the address says who it is.
fn person_name(person: &Person) -> String {
    if person.name.is_empty() {
        person.email.clone()
    } else {
        person.name.clone()
    }
}

fn contact(person: &Person) -> String {
    if person.email.is_empty() || person.name.is_empty() {
        person_name(person)
    } else {
        format!("{} <{}>", person.name, person.email)
    }
}

fn key(person: &Person) -> String {
    if person.email.is_empty() {
        person.name.clone()
    } else {
        person.email.to_lowercase()
    }
}

fn text_width(text: &str, window: &mut Window) -> Pixels {
    let size = rems(0.875).to_pixels(window.rem_size());
    let run = window.text_style().to_run(text.len());
    let text = SharedString::from(text.to_owned());
    window.text_system().shape_line(text, size, &[run], None).width
}

/// Like `common::avatar`, for a line of text.
fn portrait(name: &str, cx: &App) -> impl IntoElement + use<> {
    let initial = name.chars().next().map(|first| first.to_uppercase().to_string());
    h_flex()
        .size(rems(1.15))
        .flex_none()
        .justify_center()
        .rounded_full()
        .bg(surface::lit(common::name_color(name, cx), cx))
        .text_color(common::on_color(cx))
        .text_size(rems(0.65))
        .child(initial.unwrap_or_else(|| "?".into()))
}

type Chip = gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>>;

fn chip(id: impl Into<SharedString>, label: SharedString, is_lit: bool, cx: &App) -> Chip {
    let theme = cx.theme();
    h_flex()
        .id(id.into())
        .test_support()
        .role(gpui_kit::Role::Button)
        .aria_label(label)
        .aria_selected(is_lit)
        .tab_index(0)
        .flex_none()
        .h(rems(1.6))
        .px(rems(0.5))
        .gap(rems(GAP))
        .rounded_full()
        .border_1()
        .text_sm()
        .cursor_pointer()
        .focus_visible(|this| this.border_color(theme.ring))
        .map(|this| {
            if is_lit {
                this.bg(theme.primary.opacity(0.14))
                    .border_color(theme.primary.opacity(0.5))
            } else {
                this.border_color(theme.border)
                    .hover(|this| this.bg(theme.list_hover))
            }
        })
}

/// Everybody, with a filter for the names.
struct Picker {
    people: Arc<People>,
    owner: WeakEntity<HistoryView>,
    filter: Entity<InputState>,
    /// Places in `People::all` that match the filter.
    rows: Arc<Vec<usize>>,
    at: usize,
    generation: u64,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl Focusable for Picker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Picker {
    fn new(
        people: Arc<People>,
        owner: WeakEntity<HistoryView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("history_bar.people.find")));
        let subscription =
            cx.subscribe_in(
                &filter,
                window,
                |this: &mut Self, _, event, window, cx| match event {
                    InputEvent::Change => {
                        this.at = 0;
                        this.find(cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(ix) = this.rows.get(this.at).copied() {
                            this.choose(ix, window, cx);
                        }
                    }
                    _ => {}
                },
            );
        let rows = Arc::new((0..people.all().count()).collect());
        Self {
            people,
            owner,
            filter,
            rows,
            at: 0,
            generation: 0,
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        }
    }

    fn set_people(&mut self, people: Arc<People>, cx: &mut Context<Self>) {
        self.people = people;
        self.rows = Arc::default();
        self.find(cx);
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let (people, text) = (self.people.clone(), self.filter.read(cx).value().to_lowercase());
        cx.spawn(async move |this, cx| {
            let rows = cx.background_spawn(async move {
                let words: Vec<&str> = text.split_whitespace().collect();
                let everybody = people.all().enumerate();
                let found = everybody.filter(|(_, person)| {
                    let mut own = format!("{} {}", person.name, person.email);
                    for (name, email) in &person.written {
                        own.push_str(&format!(" {name} {email}"));
                    }
                    let own = own.to_lowercase();
                    words.iter().all(|word| own.contains(word))
                });
                found.map(|(ix, _)| ix).collect::<Vec<_>>()
            });
            let rows = rows.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.at = this.at.min(rows.len().saturating_sub(1));
                    this.rows = Arc::new(rows);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.owner.clone();
        // The owner closes this list
        window.defer(cx, move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.choose_person(ix, false, window, cx);
                this.open_people(false, window, cx);
                this.focus(window, cx);
            });
        });
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        self.at = if forward {
            (self.at + 1).min(last)
        } else {
            self.at.saturating_sub(1)
        };
        self.scroll
            .scroll_to_item(self.at, gpui_kit::ScrollStrategy::Nearest);
        cx.notify();
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (people, rows, view) = (self.people.clone(), self.rows.clone(), cx.entity());
        let at = self.at;
        let has_me = people.me.is_some();
        let lit = self.owner.read_with(cx, |owner, _| owner.crowd.lit.clone());
        let lit = lit.unwrap_or_default();
        // As high as its rows, up to a limit
        let height = rems(1.9 * (rows.len().clamp(1, 9)) as f32);
        v_flex()
            .id("people-list")
            .test_support()
            .w(rems(22.))
            .gap_2()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "down" => this.step(true, cx),
                    "up" => this.step(false, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                Input::new(&self.filter)
                    .id("people-filter")
                    .small()
                    .aria_label(t!("history_bar.people.find")),
            )
            .child(if rows.is_empty() {
                div()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("history_bar.people.nobody"))
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .h(height)
                    .child(
                        uniform_list("people-rows", rows.len(), move |range, _, cx| {
                            // One walk for all rows on screen, as they are in order
                            let wanted: Vec<usize> = rows[range.clone()].to_vec();
                            let mut everybody = people.all().enumerate();
                            let shown = wanted
                                .into_iter()
                                .filter_map(|ix| everybody.by_ref().find(|(other, _)| *other == ix));
                            shown
                                .zip(range)
                                .map(|((ix, person), row)| {
                                    let theme = cx.theme();
                                    let view = view.clone();
                                    let is_user = has_me && ix == 0;
                                    let name = if is_user {
                                        t!("history_bar.people.me")
                                    } else {
                                        person_name(person)
                                    };
                                    h_flex()
                                        .id(SharedString::from(format!("person:{}", key(person))))
                                        .test_support()
                                        .aria_label(contact(person))
                                        .aria_selected(lit.contains(&ix))
                                        .h(rems(1.9))
                                        .w_full()
                                        .px_2()
                                        .gap_2()
                                        .rounded(theme.radius)
                                        .text_sm()
                                        .cursor_pointer()
                                        .when(lit.contains(&ix), |this| this.bg(theme.primary.opacity(0.14)))
                                        .when(row == at, |this| this.bg(theme.list_hover))
                                        .hover(|this| this.bg(theme.list_hover))
                                        .child(portrait(&person_name(person), cx))
                                        .child(div().flex_none().max_w(rems(9.)).truncate().child(name))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(person.email.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(theme.muted_foreground)
                                                .child(person.commits.to_string()),
                                        )
                                        .on_click(move |_, window, cx| {
                                            view.update(cx, |this, cx| this.choose(ix, window, cx));
                                        })
                                })
                                .collect::<Vec<_>>()
                        })
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .scroll_gutter(&self.scroll)
                    .into_any_element()
            })
            .max_h(px(420.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_buttons_are_shown() {
        let widths = [4., 4., 4., 4.];
        assert_eq!(fitting(&widths, 3., 100.), 4);
        // All of them fit just so, without the button for the rest
        assert_eq!(fitting(&widths, 3., 4. * (4. + GAP)), 4);
        assert_eq!(fitting(&widths, 3., 4. * (4. + GAP) - 0.1), 3);
        assert_eq!(fitting(&widths, 3., 5.), 0);
        assert_eq!(fitting(&widths, 3., -5.), 0);
        assert_eq!(fitting(&[], 3., 0.), 0);
    }

    #[test]
    fn conditions_mean_people_however_they_are_written() {
        let person = Person {
            written: vec![
                ("Ada".into(), "ada@old.example".into()),
                ("Ada Lovelace".into(), "ada@x.org".into()),
            ],
            ..Person::default()
        };
        let means = |authors: &[&str], is_user| {
            let authors: Vec<String> = authors.iter().map(|author| (*author).into()).collect();
            Wanted::new(&authors).means(&person, is_user)
        };
        assert!(means(&["love"], false) && means(&["<ada@x.org>"], false));
        assert!(!means(&["<da@x.org>"], false) && !means(&["bob"], false));
        assert!(means(&["me"], true) && !means(&["me"], false));
        assert!(means(&["me", "ada"], false));
        assert!(!means(&[], true));
    }
}
