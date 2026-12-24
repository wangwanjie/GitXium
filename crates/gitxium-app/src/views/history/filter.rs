//! The search row of the history: field, status, filter form and the filters kept for later.

use std::rc::Rc;

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, WeakEntity, Window,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        spinner::Spinner,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::{super::common, HistoryView, search::Progress};
use crate::{
    dialogs::{self, Field, Prompt},
    icons::IconName,
    state::filter::{FilterForm, filters, remember_filter, remove_filter, save_filter},
};

/// Menu entries stay readable even for filters with every condition.
const MENU_WIDTH: f32 = 420.;

impl HistoryView {
    pub(super) fn apply_filter(&mut self, form: FilterForm, window: &mut Window, cx: &mut Context<Self>) {
        // What the field says is now part of the form
        if self.search.in_content {
            self.input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.search.in_content = false;
        let repo = self.repo.read(cx).path();
        remember_filter(&repo, &form, cx);
        self.search.form = form;
        self.run_search(true, cx);
    }

    pub(in crate::views) fn edit_filter(this: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let form = this.update(cx, |this, cx| this.form(cx));
        filter_dialog(this.clone(), form, None, window, cx);
    }

    fn status(&self, cx: &App) -> Option<SharedString> {
        let matches = self.matches.as_ref()?;
        let count = matches.rows.len();
        let loading = self.list(cx).is_loading();
        let text = match self.progress() {
            Progress::Failed(_) => t!("app.history.search_failed", count = count),
            Progress::Cancelled => t!("app.history.search_stopped", count = count),
            _ if (self.is_searching() || loading) && count == 0 => t!("app.history.searching"),
            _ if self.is_searching() || loading => t!("app.history.matches_so_far", count = count),
            _ if matches.outside > 0 && self.path.is_none() => {
                t!(
                    "app.history.matches_outside",
                    count = count,
                    outside = matches.outside
                )
            }
            _ => t!("app.history.matches", count = count),
        };
        Some(text.into())
    }

    pub(super) fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.matches.is_some() && matches!(self.progress(), Progress::Running);
        let failure = match self.progress() {
            Progress::Failed(error) if self.matches.is_some() => Some(error.clone()),
            _ => None,
        };
        let stopped =
            self.matches.is_some() && matches!(self.progress(), Progress::Cancelled | Progress::Failed(_));
        let filtered = !self.search.form.is_empty();
        let owner = cx.entity();
        let bar = h_flex()
            .h_10()
            .flex_none()
            .px_3()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // One line has no other use for the key, and the results are right below
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        if key.key == "down" && !key.modifiers.modified() {
                            cx.stop_propagation();
                            this.enter_results(window, cx);
                        }
                    }))
                    .child(
                        Input::new(&self.input)
                            .id("history-search")
                            .small()
                            .cleanable(true)
                            .aria_label(t!("app.history.search"))
                            .prefix(
                                Icon::new(IconName::Search)
                                    .small()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    ),
            )
            .when(self.is_searching(), |this| this.child(Spinner::new().small()))
            .when_some(self.status(cx), |this, status| {
                this.child(
                    div()
                        .id("search-status")
                        .test_support()
                        .aria_label(status.clone())
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                )
            })
            .when(running, |this| {
                this.child(
                    common::icon_button("search-stop", IconName::Close, t!("app.history.search_stop"))
                        .on_click(cx.listener(|this, _, _, cx| this.stop_search(cx))),
                )
            })
            .when_some(failure, |this, error| {
                this.child(
                    common::icon_button(
                        "search-error",
                        IconName::CircleAlert,
                        t!("app.common.show_details"),
                    )
                    .on_click(move |_, window, cx| dialogs::show_error(error.clone(), window, cx)),
                )
            })
            .when(stopped, |this| {
                this.child(
                    common::icon_button("search-again", IconName::RefreshCw, t!("app.common.retry"))
                        .on_click(cx.listener(|this, _, _, cx| this.run_search(true, cx))),
                )
            })
            .child(
                common::icon_button(
                    "search-content",
                    IconName::FileDiff,
                    t!("app.history.search_content"),
                )
                .selected(self.search.in_content)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_content_search(cx))),
            )
            .child(
                common::icon_button("filter", IconName::Funnel, t!("app.filter.title"))
                    .selected(filtered)
                    .dropdown_menu(move |menu, window, cx| filter_menu(menu, &owner, window, cx)),
            )
            .when(self.path.is_some(), |this| {
                this.child(
                    Button::new("follow-renames")
                        .small()
                        .ghost()
                        .label(t!("app.history.follow_renames"))
                        .tooltip(t!("app.history.follow_renames_hint"))
                        .selected(self.follow)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.follow ^= true;
                            this.load_file_history(cx);
                            cx.notify();
                        })),
                )
            });
        div()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(bar)
            .when(filtered, |this| {
                let summary: SharedString = self.search.form.summary().into();
                this.child(
                    h_flex()
                        .px_3()
                        .pb_1()
                        .gap_1()
                        .text_xs()
                        .child(
                            div()
                                .id("filter-summary")
                                .test_support()
                                .aria_label(summary.clone())
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(summary),
                        )
                        .child(
                            common::icon_button("filter-clear", IconName::Close, t!("app.filter.clear"))
                                .xsmall()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply_filter(FilterForm::default(), window, cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    /// What to show instead of an empty list of matches.
    pub(super) fn render_no_match(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.is_searching() || self.list(cx).is_loading() {
            return common::empty(IconName::Search, t!("app.history.searching"), "", cx);
        }
        match self.progress().clone() {
            Progress::Failed(error) => {
                let owner = cx.entity().downgrade();
                common::error(
                    "search-failed",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| this.run_search(true, cx));
                    },
                    window,
                    cx,
                )
            }
            Progress::Cancelled => common::empty(
                IconName::Search,
                t!("app.history.stopped_title"),
                t!("app.history.stopped_hint"),
                cx,
            ),
            _ => common::empty(
                IconName::Search,
                t!("app.history.no_match_title"),
                if self.search.form.is_empty() {
                    t!("app.history.no_match_hint")
                } else {
                    t!("app.filter.no_match_hint")
                },
                cx,
            ),
        }
    }
}

fn filter_menu(
    menu: PopupMenu,
    owner: &Entity<HistoryView>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let view = owner.read(cx);
    let (repo, form) = (view.repo.read(cx).path(), view.search.form.clone());
    let known = filters(&repo, cx);
    let active = !form.is_empty();
    let owner = owner.downgrade();
    let on = |label: String, run: fn(&Entity<HistoryView>, &mut Window, &mut App)| {
        let owner = owner.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            if let Some(owner) = owner.upgrade() {
                run(&owner, window, cx);
            }
        })
    };
    let mut menu = menu
        .max_w(px(MENU_WIDTH))
        .item(on(t!("app.filter.edit"), HistoryView::edit_filter));
    if active {
        menu = menu
            .item(on(t!("app.filter.clear"), |owner, window, cx| {
                owner.update(cx, |this, cx| {
                    this.apply_filter(FilterForm::default(), window, cx);
                });
            }))
            .item(on(t!("app.filter.save"), save_dialog));
    }
    if !known.saved.is_empty() {
        menu = menu.separator().label(t!("app.filter.saved"));
        for saved in &known.saved {
            menu = menu.item(apply_item(saved.name.clone(), &saved.form, &form, &owner));
        }
        let names: Rc<[String]> = known.saved.iter().map(|saved| saved.name.clone()).collect();
        menu = menu.submenu(t!("app.filter.remove"), window, cx, move |menu, _, _| {
            names.iter().fold(menu, |menu, name| {
                let (repo, name) = (repo.clone(), name.clone());
                menu.item(
                    PopupMenuItem::new(name.clone())
                        .on_click(move |_, _, cx| remove_filter(&repo, &name, cx)),
                )
            })
        });
    }
    if !known.recent.is_empty() {
        menu = menu.separator().label(t!("app.filter.recent"));
        for recent in &known.recent {
            menu = menu.item(apply_item(recent.summary(), recent, &form, &owner));
        }
    }
    menu
}

fn apply_item(
    label: String,
    form: &FilterForm,
    active: &FilterForm,
    owner: &WeakEntity<HistoryView>,
) -> PopupMenuItem {
    let (checked, form, owner) = (form == active, form.clone(), owner.clone());
    PopupMenuItem::new(label)
        .checked(checked)
        .on_click(move |_, window, cx| {
            let form = form.clone();
            let _ = owner.update(cx, |this, cx| this.apply_filter(form, window, cx));
        })
}

/// `problem` explains why the last input was refused.
fn filter_dialog(
    owner: Entity<HistoryView>,
    form: FilterForm,
    problem: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let of_file = owner.read(cx).path.is_some();
    let field = |label: String, value: &str| Field::new(label).value(value).optional();
    let mut fields = vec![
        field(t!("app.filter.author"), &form.author).placeholder(t!("app.filter.author_hint")),
        field(t!("app.filter.from"), &form.from).placeholder(t!("app.filter.date_hint")),
        field(t!("app.filter.to"), &form.to).placeholder(t!("app.filter.date_hint")),
        field(t!("app.filter.branch"), &form.branch).placeholder(t!("app.filter.branch_hint")),
        field(t!("app.filter.content"), &form.content).placeholder(t!("app.filter.content_hint")),
    ];
    if !of_file {
        fields.push(field(t!("app.filter.path"), &form.path).placeholder(t!("app.filter.path_hint")));
    }
    dialogs::prompt(
        Prompt {
            title: t!("app.filter.title"),
            note: Some(problem.unwrap_or_else(|| t!("app.filter.note"))),
            fields,
            toggles: vec![
                (t!("app.filter.only_merges"), form.only_merges),
                (t!("app.filter.no_merges"), form.no_merges),
                (t!("app.filter.first_parent"), form.first_parent),
            ],
            submit: t!("app.filter.apply"),
        },
        window,
        cx,
        move |answers, window, cx| {
            let form = FilterForm {
                author: answers.text(0).into(),
                from: answers.text(1).into(),
                to: answers.text(2).into(),
                branch: answers.text(3).into(),
                content: answers.text(4).into(),
                path: answers.text(5).into(),
                only_merges: answers.toggle(0),
                no_merges: answers.toggle(1),
                first_parent: answers.toggle(2),
            };
            match form.conditions() {
                Ok(_) => owner.update(cx, |this, cx| this.apply_filter(form, window, cx)),
                Err(problem) => filter_dialog(owner.clone(), form, Some(problem), window, cx),
            }
        },
    );
}

fn save_dialog(owner: &Entity<HistoryView>, window: &mut Window, cx: &mut App) {
    let view = owner.read(cx);
    let (repo, form) = (view.repo.read(cx).path(), view.search.form.clone());
    dialogs::prompt(
        Prompt {
            title: t!("app.filter.save"),
            note: Some(form.summary()),
            fields: vec![Field::new(t!("app.filter.name"))],
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        },
        window,
        cx,
        move |answers, _, cx| save_filter(&repo, answers.text(0), form.clone(), cx),
    );
}
