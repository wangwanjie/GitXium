//! The search row of the history: field, status, filter form and the filters kept for later.

use std::rc::Rc;

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, WeakEntity, Window,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
        spinner::Spinner,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{
    super::{common, workspace::sidebar_button},
    HistoryView,
    search::Progress,
};
use crate::{
    commands,
    dialogs::{self, Field, Prompt},
    icons::IconName,
    state::filter::{FilterForm, SavedFilter, filters, remember_filter, remove_filter, save_filter},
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

    /// Puts back a search that was kept, whatever is being searched for now.
    pub fn open_saved(&mut self, saved: &SavedFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.close_diff(cx);
        self.search.in_content = false;
        self.input
            .update(cx, |input, cx| input.set_value(saved.text.clone(), window, cx));
        self.search.form = saved.form.clone();
        self.run_search(true, cx);
    }

    /// The search as it would be saved; `None` when there is none.
    fn current(&self, cx: &Context<Self>) -> Option<SavedFilter> {
        let saved = SavedFilter {
            name: String::new(),
            text: self.typed(cx),
            form: self.form(cx),
        };
        (!saved.text.is_empty() || !saved.form.is_empty()).then_some(saved)
    }

    /// Copies the search as a command, and says where Git would answer differently.
    pub fn copy_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = match self.whole_query(cx) {
            Ok(query) => query,
            Err(problem) => {
                window.push_notification(Notification::warning(problem), cx);
                return;
            }
        };
        let state = self.repo.read(cx);
        let (repo, scope, of_file) = (state.repo.clone(), state.scope().clone(), self.path.clone());
        cx.spawn_in(window, async move |_, cx| {
            let command = cx
                .background_spawn(async move {
                    let mut query = query;
                    let scope = if let Some(path) = of_file {
                        if query.filter.paths.is_empty() {
                            query.filter.paths.push(path);
                        }
                        vec!["HEAD".to_owned()]
                    } else {
                        scope.revisions(&repo)?
                    };
                    repo.search_command(&query, &scope)
                })
                .await;
            let _ = cx.update(|window, cx| match command {
                Ok(command) => {
                    let mut text = t!("app.search.command_copied");
                    for (differs, note) in [
                        (command.dates_differ, "app.search.dates_differ"),
                        (command.words_differ, "app.search.words_differ"),
                    ] {
                        if differs {
                            text = format!("{text} {}", t!(note));
                        }
                    }
                    cx.write_to_clipboard(ClipboardItem::new_string(command.text));
                    window.push_notification(Notification::info(text), cx);
                }
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
    }

    pub(in crate::views) fn edit_filter(this: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let form = this.update(cx, |this, cx| this.form(cx));
        filter_dialog(this.clone(), form, None, window, cx);
    }

    fn status(&self, cx: &App) -> Option<SharedString> {
        if let Some(problem) = &self.search.problem {
            return Some(problem.clone().into());
        }
        if self.search.waiting {
            return Some(t!("app.search.press_enter").into());
        }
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

    pub(super) fn render_search(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let running = self.matches.is_some() && matches!(self.progress(), Progress::Running);
        let failure = match self.progress() {
            Progress::Failed(error) if self.matches.is_some() => Some(error.clone()),
            _ => None,
        };
        let stopped =
            self.matches.is_some() && matches!(self.progress(), Progress::Cancelled | Progress::Failed(_));
        let filtered = !self.search.form.is_empty();
        let owner = cx.entity();
        let is_page = self.path.is_none();
        let room = self.room(window);
        let bar = h_flex()
            .h_10()
            .flex_none()
            .px_3()
            .gap_2()
            .when(is_page, |this| {
                this.child(sidebar_button())
                    .child(self.render_title(room, cx))
                    .child(self.render_scope(room, window, cx))
            })
            .child(
                div()
                    .flex_1()
                    .min_w(rems(6.))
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
                        .flex_shrink(1000.)
                        .min_w_0()
                        .truncate()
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
            .when(self.search.in_content, |this| {
                this.child(
                    Button::new("search-regex")
                        .small()
                        .ghost()
                        .label(".*")
                        .accessibility_label(t!("app.search.regex"))
                        .tooltip(t!("app.search.regex"))
                        .selected(self.search.regex)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.search.regex ^= true;
                            this.run_search(false, cx);
                        })),
                )
            })
            .child(
                common::icon_button("filter", IconName::Funnel, t!("app.filter.title"))
                    .selected(filtered)
                    .dropdown_menu(move |menu, window, cx| filter_menu(menu, &owner, window, cx)),
            )
            .when(!is_page || room.has_extras(), |this| {
                this.child(self.render_layout_button(cx))
            })
            .when_some(self.path.clone(), |this, path| {
                let repo = self.repo.clone();
                this.child(
                    Button::new("line-history")
                        .small()
                        .ghost()
                        .label(t!("app.lines.button"))
                        .tooltip(t!("app.lines.button_hint"))
                        .on_click(move |_, window, cx| {
                            commands::ask_lines(&repo, path.clone(), None, None, window, cx);
                        }),
                )
                .child(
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
            })
            .when(is_page, |this| this.child(self.render_operations(room, cx)))
            .child(self.render_places(window, cx));
        let jump_status = self.jump_status();
        div()
            .relative()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.measured.mark())
            .child(bar)
            .when(is_page, |this| {
                this.child(self.render_second_row(room, window, cx))
            })
            .when_some(jump_status, |this, status| {
                this.child(
                    div()
                        .id("jump-status")
                        .test_support()
                        .aria_label(status.clone())
                        .px_3()
                        .pb_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                )
            })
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
    let typed = view.input.read(cx).value().trim().to_owned();
    let searching = active || !typed.is_empty();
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
        .item(on(t!("app.filter.edit"), HistoryView::edit_filter))
        .item(on(t!("app.search.mine"), |owner, window, cx| {
            owner.update(cx, |this, cx| {
                let mut form = this.search.form.clone();
                form.author = "me".into();
                this.apply_filter(form, window, cx);
            });
        }));
    if active {
        menu = menu.item(on(t!("app.filter.clear"), |owner, window, cx| {
            owner.update(cx, |this, cx| {
                this.apply_filter(FilterForm::default(), window, cx);
            });
        }));
    }
    if searching {
        menu = menu.item(on(t!("app.filter.save"), save_dialog));
    }
    menu = menu.item(on(t!("app.command.copy_search"), |owner, window, cx| {
        owner.update(cx, |this, cx| this.copy_command(window, cx));
    }));
    if !known.saved.is_empty() {
        menu = menu.separator().label(t!("app.filter.saved"));
        for saved in &known.saved {
            let (kept, owner) = (saved.clone(), owner.clone());
            let checked = saved.form == form && saved.text == typed;
            menu = menu.item(PopupMenuItem::new(saved.name.clone()).checked(checked).on_click(
                move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| this.open_saved(&kept, window, cx));
                },
            ));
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
        field(t!("app.filter.author"), &form.author).placeholder(t!("app.search.author_hint")),
        field(t!("app.filter.from"), &form.from).placeholder(t!("app.filter.date_hint")),
        field(t!("app.filter.to"), &form.to).placeholder(t!("app.filter.date_hint")),
        field(t!("app.filter.branch"), &form.branch).placeholder(t!("app.search.branch_hint")),
        field(t!("app.filter.content"), &form.content).placeholder(t!("app.filter.content_hint")),
    ];
    if !of_file {
        fields.push(field(t!("app.filter.path"), &form.path).placeholder(t!("app.search.path_hint")));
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
                (t!("app.search.regex"), form.regex),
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
                regex: answers.toggle(3),
            };
            match form.conditions() {
                Ok(_) => owner.update(cx, |this, cx| this.apply_filter(form, window, cx)),
                Err(problem) => filter_dialog(owner.clone(), form, Some(problem), window, cx),
            }
        },
    );
}

fn save_dialog(owner: &Entity<HistoryView>, window: &mut Window, cx: &mut App) {
    let Some(search) = owner.update(cx, |this, cx| this.current(cx)) else {
        return;
    };
    let repo = owner.read(cx).repo.read(cx).path();
    let note = [search.text.clone(), search.form.summary()];
    let note: Vec<String> = note.into_iter().filter(|part| !part.is_empty()).collect();
    dialogs::prompt(
        Prompt {
            title: t!("app.filter.save"),
            note: Some(note.join(" · ")),
            fields: vec![Field::new(t!("app.filter.name"))],
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let saved = SavedFilter {
                name: answers.text(0).to_owned(),
                ..search.clone()
            };
            save_filter(&repo, saved, cx);
        },
    );
}
