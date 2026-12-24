//! Operation journal: what happened, who did it, and going back.

use std::sync::Arc;

use gitxium_core::{
    journal::next_undo,
    model::{Actor, JournalEntry},
};
use gitxium_i18n::t;
use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollStrategy, SharedString, Styled as _, TestSupportExt as _,
    UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::Scrollbar,
        tab::{Tab, TabBar},
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{common, handover::HandoverView};
use crate::{
    actions::{
        ShowRescue, perform, registry,
        target::{Object, Target},
    },
    format,
    icons::IconName,
    state::RepoState,
};

/// Which entries are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    By(Actor),
    /// Failed or interrupted.
    Problems,
}

impl Filter {
    const ALL: [Self; 5] = [
        Self::All,
        Self::By(Actor::User),
        Self::By(Actor::Agent),
        Self::By(Actor::Cli),
        Self::Problems,
    ];

    fn title(self) -> String {
        match self {
            Self::All => t!("app.journal.filter.all"),
            Self::By(actor) => actor_name(actor),
            Self::Problems => t!("app.journal.filter.problems"),
        }
    }

    fn has(self, entry: &JournalEntry) -> bool {
        match self {
            Self::All => true,
            Self::By(actor) => entry.actor == actor,
            Self::Problems => !entry.success,
        }
    }
}

pub struct JournalView {
    repo: Entity<RepoState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The entry a notice led to.
    marked: Option<String>,
    /// It still has to be scrolled to, because the list may not contain it yet.
    seek: bool,
    filter: Filter,
    tasks: Entity<HandoverView>,
    shows_tasks: bool,
    /// The page is on screen.
    active: bool,
}

impl JournalView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        Self {
            tasks: cx.new(|cx| HandoverView::new(repo.clone(), cx)),
            filter: Filter::All,
            shows_tasks: false,
            active: false,
            repo,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            marked: None,
            seek: false,
        }
    }

    /// The tasks take many reads, so they are only kept current while they are on screen.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        let shown = active && self.shows_tasks;
        self.tasks.update(cx, |tasks, cx| tasks.set_active(shown, cx));
    }

    pub fn show_tasks(&mut self, show: bool, cx: &mut Context<Self>) {
        self.shows_tasks = show;
        self.set_active(self.active, cx);
        cx.notify();
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("journal-tabs")
            .segmented()
            .small()
            .selected_index(usize::from(self.shows_tasks))
            .child(Tab::new().label(t!("app.handover.tab_steps")))
            .child(Tab::new().label(t!("app.handover.tab_tasks")))
            .on_click(cx.listener(|this, ix: &usize, _, cx| this.show_tasks(*ix == 1, cx)))
    }

    fn render_filter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("journal-filter")
            .segmented()
            .small()
            .selected_index(
                Filter::ALL
                    .iter()
                    .position(|filter| *filter == self.filter)
                    .unwrap_or(0),
            )
            .children(Filter::ALL.map(|filter| Tab::new().label(filter.title())))
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                if let Some(filter) = Filter::ALL.get(*ix) {
                    this.set_filter(*filter, cx);
                }
            }))
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    #[cfg(test)]
    pub fn show_only(&mut self, actor: Actor, cx: &mut Context<Self>) {
        self.set_filter(Filter::By(actor), cx);
    }

    /// Marks an entry and brings it into view.
    pub fn reveal(&mut self, id: &str, cx: &mut Context<Self>) {
        self.show_tasks(false, cx);
        self.filter = Filter::All;
        self.marked = Some(id.to_owned());
        self.seek = true;
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn render_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let journal = &self.repo.read(cx).journal;
        let Some(entries) = journal.value.clone() else {
            if let Some(error) = journal.error.clone() {
                let repo = self.repo.clone();
                return common::error(
                    "journal-error",
                    &error,
                    move |_, cx| repo.update(cx, |repo, cx| repo.refresh_all(cx)),
                    window,
                    cx,
                );
            }
            return if journal.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        if entries.is_empty() {
            return common::empty(
                IconName::Clock,
                t!("app.journal.empty_title"),
                t!("app.journal.empty_hint"),
                cx,
            );
        }
        // Looked for in all of them: undo does not follow the filter
        let next_undo = next_undo(entries.iter())
            .filter(|entry| entry.undoable)
            .map(|entry| entry.id.clone());
        let filter = self.filter;
        let entries = if filter == Filter::All {
            entries
        } else {
            Arc::new(
                entries
                    .iter()
                    .filter(|entry| filter.has(entry))
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        };
        if entries.is_empty() {
            return common::empty(
                IconName::Clock,
                t!("app.journal.filter.none_title"),
                t!("app.journal.filter.none_hint"),
                cx,
            );
        }
        if self.seek
            && let Some(ix) = entries
                .iter()
                .position(|entry| Some(&entry.id) == self.marked.as_ref())
        {
            self.seek = false;
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        let marked = self.marked.clone();
        let repo = self.repo.clone();
        uniform_list("journal", entries.len(), move |range, _, cx| {
            range
                .map(|ix| render_entry(&entries, ix, next_undo.as_deref(), marked.as_deref(), &repo, cx))
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

pub fn actor_name(actor: Actor) -> String {
    match actor {
        Actor::User => t!("app.actor.user"),
        Actor::Cli => t!("app.actor.cli"),
        Actor::Agent => t!("app.actor.agent"),
    }
}

pub fn actor_icon(actor: Actor) -> IconName {
    match actor {
        Actor::User => IconName::User,
        Actor::Cli => IconName::SquareTerminal,
        Actor::Agent => IconName::Bot,
    }
}

fn render_entry(
    entries: &Arc<Vec<JournalEntry>>,
    ix: usize,
    next_undo: Option<&str>,
    marked: Option<&str>,
    repo: &Entity<RepoState>,
    cx: &App,
) -> AnyElement {
    let entry = &entries[ix];
    let theme = cx.theme();
    let checkpoint = entry.action == "checkpoint";
    let undone = entry.undone_by.is_some();
    let undone_step = Target::new(repo, Object::Entry(entry.id.clone()));
    let restored = undone_step.clone();
    let exact_time: SharedString = format::date_time(entry.time).into();
    let note = if undone {
        Some(t!("app.journal.undone"))
    } else if !entry.success {
        Some(t!("app.journal.failed"))
    } else {
        None
    };
    h_flex()
        .id(SharedString::from(format!("journal:{}", entry.id)))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(format!(
            "{} {}",
            format::action(&entry.action, cx),
            target(entry, cx)
        ))
        .h(rems(3.4))
        .w_full()
        .px_4()
        .gap_3()
        .border_b_1()
        .border_color(theme.border.opacity(0.6))
        .aria_selected(marked == Some(entry.id.as_str()))
        .when(marked == Some(entry.id.as_str()), |this| {
            this.bg(common::selection(cx))
        })
        .hover(|this| this.bg(theme.list_hover))
        .child(
            h_flex()
                .size_8()
                .flex_none()
                .justify_center()
                .rounded_full()
                .bg(theme.muted)
                .text_color(if checkpoint {
                    theme.primary
                } else {
                    theme.muted_foreground
                })
                .child(Icon::new(if checkpoint {
                    IconName::Save
                } else {
                    actor_icon(entry.actor)
                })),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .flex_none()
                                .font_medium()
                                .when(undone, |this| {
                                    this.line_through().text_color(theme.muted_foreground)
                                })
                                .child(format::action(&entry.action, cx)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.muted_foreground)
                                .child(target(entry, cx)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(actor_name(entry.actor))
                        .child("·")
                        .child(
                            div().id("time").child(format::relative(entry.time)).tooltip(
                                move |window, cx| Tooltip::new(exact_time.clone()).build(window, cx),
                            ),
                        )
                        .when_some(note, |this, note| {
                            this.child("·").child(
                                div()
                                    .when(!entry.success, |this| this.text_color(theme.danger))
                                    .child(note),
                            )
                        }),
                ),
        )
        .when(next_undo == Some(entry.id.as_str()), |this| {
            this.child(
                Button::new("journal-undo")
                    .small()
                    .icon(IconName::Undo2)
                    .label(t!("app.journal.undo_step"))
                    .on_click(move |_, window, cx| {
                        perform(&registry::UNDO_ENTRY, Some(undone_step.clone()), window, cx);
                    }),
            )
        })
        .when(entry.undoable || checkpoint, |this| {
            this.child(
                Button::new("journal-restore")
                    .small()
                    .ghost()
                    .label(if checkpoint {
                        t!("app.journal.restore_checkpoint")
                    } else {
                        t!("app.journal.restore_before")
                    })
                    .on_click(move |_, window, cx| {
                        perform(&registry::RESTORE_ENTRY, Some(restored.clone()), window, cx);
                    }),
            )
        })
        .into_any_element()
}

/// Undo and redo name the action they reversed; everything else names a branch, file or message.
fn target(entry: &JournalEntry, cx: &App) -> String {
    if matches!(entry.action.as_str(), "undo" | "redo") {
        format::action(&entry.target, cx)
    } else {
        entry.target.clone()
    }
}

impl Render for JournalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.render_tabs(cx).into_any_element();
        let page = v_flex()
            .id("journal-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .bg(cx.theme().background);
        if self.shows_tasks {
            let bar = h_flex()
                .flex_none()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(tabs);
            return page
                .child(bar)
                .child(div().flex_1().min_h_0().child(self.tasks.clone()));
        }
        page.child(
            h_flex()
                .flex_none()
                .px_4()
                .py_3()
                .gap_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(tabs)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("app.journal.intro")),
                )
                .child(
                    Button::new("open-rescue")
                        .small()
                        .ghost()
                        .icon(IconName::ArchiveRestore)
                        .label(t!("app.command.rescue"))
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowRescue), cx)),
                )
                .child(
                    Button::new("checkpoint")
                        .small()
                        .icon(IconName::Save)
                        .label(t!("app.command.checkpoint"))
                        .on_click(|_, window, cx| {
                            perform(&registry::CHECKPOINT, None, window, cx);
                        }),
                ),
        )
        .child(h_flex().flex_none().px_4().py_2().child(self.render_filter(cx)))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(self.render_list(window, cx))
                .child(Scrollbar::vertical(&self.scroll)),
        )
    }
}
