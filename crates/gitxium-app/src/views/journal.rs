//! Operation journal: what happened, who did it, and going back.

use std::sync::Arc;

use gitxium_core::{
    journal::next_undo,
    model::{Actor, JournalEntry},
};
use gitxium_i18n::t;
use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString, Styled as _, TestSupportExt as _,
    UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, ShowContextMenu},
        scroll::Scrollbar,
        tab::{Tab, TabBar},
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};
use serde::{Deserialize, Serialize};

use super::{
    common,
    find::{self, FindBar, FindEvent, Finder},
    glide::Glide,
    handover::HandoverView,
    list::RowAnchor,
    period::{self, Period},
};
use crate::{
    actions::{
        LIST_CONTEXT, SelectFirst, SelectLast, SelectNext, SelectPrevious, ShowRescue, items, perform,
        registry,
        target::{Object, Target},
    },
    format,
    icons::IconName,
    state::RepoState,
};

/// Which entries are listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Filter {
    #[default]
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
    glide: Glide,
    /// The entry a notice led to.
    marked: Option<String>,
    /// It still has to be scrolled to, because the list may not contain it yet.
    seek: bool,
    filter: Filter,
    period: Period,
    /// Fixed when the period was chosen, so that no row disappears on its own.
    since: i64,
    tasks: Entity<HandoverView>,
    shows_tasks: bool,
    /// The page is on screen.
    active: bool,
    anchor: RowAnchor,
    find: Finder,
}

/// What is listed on both tabs, and which of them is open.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JournalLook {
    filter: Filter,
    period: Period,
    tasks: bool,
    task: Option<String>,
    tasks_period: Period,
}

/// The tab, and the task selected there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalPlace {
    /// `None` for the list of operations.
    task: Option<Option<String>>,
}

pub enum JournalEvent {
    /// The other tab was opened; this was on screen before.
    Moved(JournalPlace),
}

impl EventEmitter<JournalEvent> for JournalView {}

impl JournalView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        let tasks = cx.new(|cx| HandoverView::new(repo.clone(), cx));
        // Whoever remembers what is selected there only follows this view
        cx.observe(&tasks, |_, _, cx| cx.notify()).detach();
        Self {
            tasks,
            filter: Filter::All,
            period: Period::Any,
            since: Period::Any.start(),
            shows_tasks: false,
            active: false,
            repo,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            marked: None,
            seek: false,
            anchor: RowAnchor::default(),
            find: None,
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

    pub fn look(&self, cx: &App) -> JournalLook {
        let tasks = self.tasks.read(cx);
        JournalLook {
            filter: self.filter,
            period: self.period,
            tasks: self.shows_tasks,
            task: tasks.selected(),
            tasks_period: tasks.period(),
        }
    }

    /// Before the page is first shown, which is when the tasks are read.
    pub fn unpack(&mut self, look: &JournalLook, cx: &mut Context<Self>) {
        self.filter = look.filter;
        self.period = look.period;
        self.since = look.period.start();
        self.shows_tasks = look.tasks;
        self.tasks.update(cx, |tasks, _| {
            tasks.unpack(look.task.clone(), look.tasks_period);
        });
    }

    /// What is on screen, to come back to it.
    pub fn place(&self, cx: &App) -> JournalPlace {
        JournalPlace {
            task: self.shows_tasks.then(|| self.tasks.read(cx).selected()),
        }
    }

    pub fn restore(&mut self, place: JournalPlace, cx: &mut Context<Self>) {
        self.show_tasks(place.task.is_some(), cx);
        if let Some(Some(id)) = place.task {
            self.tasks.update(cx, |tasks, cx| tasks.select(Some(id), cx));
        }
    }

    /// The listed entries, which row numbers refer to.
    fn entries(&self, cx: &App) -> Option<Arc<Vec<JournalEntry>>> {
        let entries = self.repo.read(cx).journal.value.as_ref()?;
        let (filter, since) = (self.filter, self.since);
        if filter == Filter::All && self.period == Period::Any {
            return Some(entries.clone());
        }
        let listed = entries
            .iter()
            .filter(|entry| filter.has(entry) && entry.time >= since);
        Some(Arc::new(listed.cloned().collect()))
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("journal-tabs")
            .segmented()
            .min_w_0()
            .small()
            .selected_index(usize::from(self.shows_tasks))
            .child(Tab::new().label(t!("app.handover.tab_steps")))
            .child(Tab::new().label(t!("app.handover.tab_tasks")))
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                if this.shows_tasks != (*ix == 1) {
                    cx.emit(JournalEvent::Moved(this.place(cx)));
                    this.show_tasks(*ix == 1, cx);
                }
            }))
    }

    fn render_filter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("journal-filter")
            .segmented()
            .min_w_0()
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

    fn render_period(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        period::picker("journal-period", self.period, move |period, _, cx| {
            let _ = owner.update(cx, |this, cx| this.set_period(period, cx));
        })
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.relist(cx);
    }

    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        self.period = period;
        self.since = period.start();
        self.relist(cx);
    }

    fn relist(&mut self, cx: &mut Context<Self>) {
        // The matches are row numbers of the list that was shown
        if let Some((bar, _)) = &self.find {
            bar.update(cx, |bar, cx| bar.refresh(cx));
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn show_only(&mut self, actor: Actor, cx: &mut Context<Self>) {
        self.set_filter(Filter::By(actor), cx);
    }

    /// Marks an entry and brings it into view.
    pub fn reveal(&mut self, id: &str, cx: &mut Context<Self>) {
        self.show_tasks(false, cx);
        self.set_filter(Filter::All, cx);
        self.set_period(Period::Any, cx);
        self.marked = Some(id.to_owned());
        self.seek = true;
        cx.notify();
    }

    fn current(&self, cx: &App) -> Option<usize> {
        let marked = self.marked.as_ref()?;
        self.entries(cx)?.iter().position(|entry| entry.id == *marked)
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let entries = self.entries(cx);
        if let Some(entry) = entries.as_ref().and_then(|entries| entries.get(ix)) {
            self.marked = Some(entry.id.clone());
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let ix = match (self.current(cx), forward) {
            (Some(ix), true) => ix + 1,
            (Some(ix), false) => ix.saturating_sub(1),
            (None, _) => 0,
        };
        self.select(ix, cx);
    }

    /// Goes to the first or last row.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.entries(cx).map_or(0, |entries| entries.len());
        if count > 0 {
            self.select(if last { count - 1 } else { 0 }, cx);
        }
    }

    /// Returns whether there is something to search. Of the tasks, only an open diff can be searched.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.shows_tasks {
            return self.tasks.update(cx, |tasks, cx| tasks.search(window, cx));
        }
        find::show(|this: &mut Self| &mut this.find, self, Self::on_find, window, cx);
        true
    }

    fn on_find(
        &mut self,
        bar: Entity<FindBar>,
        event: &FindEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FindEvent::Query(query) => {
                let Some(entries) = self.entries(cx) else {
                    return;
                };
                let (query, from) = (query.clone(), self.current(cx).unwrap_or(0));
                let simple = crate::settings::settings(cx).simple;
                let work = move || {
                    let text = |entry: &JournalEntry| crate::impact::entry_name_in(entry, simple);
                    let hits = entries.iter().enumerate();
                    hits.filter(|(_, entry)| find::contains(&text(entry), &query))
                        .map(|(ix, _)| ix)
                        .collect()
                };
                bar.update(cx, |bar, cx| bar.search(from, work, cx));
            }
            FindEvent::Go(ix) => self.select(*ix, cx),
            FindEvent::Close => self.focus.focus(window, cx),
        }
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
        let entries = self.entries(cx).unwrap_or(entries);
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
        let (view, anchor) = (cx.entity().downgrade(), self.anchor.clone());
        let glide = self.glide.clone();
        let list = uniform_list("journal", entries.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let id = entries[ix].id.clone();
                    let (view, target) = (view.clone(), Target::new(&repo, Object::Entry(id.clone())));
                    let title = entry_title(&entries[ix], cx);
                    let is_marked = marked.as_ref() == Some(&id);
                    render_entry(&entries, ix, next_undo.as_deref(), marked.as_deref(), &repo, cx)
                        .when(is_marked, |this| this.child(anchor.mark()))
                        .relative()
                        .when(!is_marked, |this| {
                            this.child(glide.row(SharedString::from(id.clone()).into()))
                        })
                        .capture_any_mouse_down(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.marked = Some(id.clone());
                                cx.notify();
                            });
                        })
                        .context_menu(move |menu, _, cx| {
                            let menu = items(
                                menu.label(title.clone()),
                                &[&registry::UNDO_ENTRY, &registry::RESTORE_ENTRY],
                                &target,
                                cx,
                            );
                            items(menu.separator(), &[&registry::COPY_ENTRY], &target, cx)
                        })
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll);
        self.glide.behind(list, px(0.), cx).into_any_element()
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
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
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
        .aria_label(entry_title(entry, cx))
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
                        .children(as_planned(entry, cx))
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
}

/// Says that an operation went through a plan or a named request, so that it can be found in the log of an agent.
pub fn as_planned(entry: &JournalEntry, cx: &App) -> Option<AnyElement> {
    /// Enough to recognize a plan; the rest are hashes of what it depended on.
    const PLAN: usize = 40;
    let mut lines = vec![];
    let label = match (&entry.plan_id, &entry.request_id) {
        (Some(_), _) => t!("app.journal.planned"),
        (None, Some(_)) => t!("app.journal.requested"),
        (None, None) => return None,
    };
    if let Some(plan) = &entry.plan_id {
        let start: String = plan.chars().take(PLAN).collect();
        lines.push(t!("app.journal.plan_id", id = start));
    }
    if let Some(request) = &entry.request_id {
        lines.push(t!("app.journal.request_id", id = request));
    }
    let details: SharedString = lines.join("\n").into();
    Some(
        div()
            .id(SharedString::from(format!("planned:{}", entry.id)))
            .test_support()
            .aria_label(format!("{label}\n{details}"))
            .flex_none()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(label)
            .tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx))
            .into_any_element(),
    )
}

fn entry_title(entry: &JournalEntry, cx: &App) -> String {
    format!("{} {}", format::action(&entry.action, cx), target(entry, cx))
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
        self.anchor.clear();
        let tabs = self.render_tabs(cx).into_any_element();
        let page = v_flex().id("journal-view").test_support().size_full();
        if self.shows_tasks {
            let bar = h_flex()
                .flex_none()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(tabs);
            return page.child(bar).child(
                div()
                    .id("journal-tasks")
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.focus)
                    .child(self.tasks.clone()),
            );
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
                        .id("journal-intro")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("app.journal.intro"))
                        .tooltip(|window, cx| Tooltip::new(t!("app.journal.intro")).build(window, cx)),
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
        .child(
            h_flex()
                .flex_none()
                .px_4()
                .py_2()
                .gap_2()
                .child(self.render_filter(cx))
                .child(self.render_period(cx)),
        )
        .children(self.find.as_ref().map(|(bar, _)| bar.clone()))
        .child(
            div()
                .id("journal-list")
                .test_support()
                .relative()
                .flex_1()
                .min_h_0()
                .key_context(LIST_CONTEXT)
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                    // Away from a button in some row, which would keep Space and Enter
                    this.focus.focus(window, cx);
                    this.step(true, cx);
                }))
                .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                    this.focus.focus(window, cx);
                    this.jump(false, cx);
                }))
                .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                    this.focus.focus(window, cx);
                    this.jump(true, cx);
                }))
                .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                    // Away from a button in some row, which would keep Space and Enter
                    this.focus.focus(window, cx);
                    this.step(false, cx);
                }))
                .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                    if let Some(ix) = this.current(cx) {
                        this.focus.focus(window, cx);
                        this.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                        this.anchor.open_menu(window, cx);
                    }
                }))
                .child(self.render_list(window, cx))
                .child(Scrollbar::vertical(&self.scroll)),
        )
    }
}
