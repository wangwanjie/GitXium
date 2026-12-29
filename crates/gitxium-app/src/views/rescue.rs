//! Getting back lost work. Everything here only reads until a button says otherwise.

mod bisect;
mod commits;
mod storage;
mod worktrees;

use std::path::PathBuf;

use gitxium_core::{Repository, Result};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};
use serde::{Deserialize, Serialize};

use self::{
    bisect::BisectView,
    commits::{CommitsLook, CommitsView},
    storage::StorageView,
    worktrees::WorktreesView,
};
use super::common;
use crate::{
    actions::ShowJournal,
    icons::IconName,
    settings::settings,
    state::{Load, RepoEvent, RepoState},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    #[default]
    Commits,
    Bisect,
    Worktrees,
    Storage,
}

impl Section {
    const ALL: [Self; 4] = [Self::Commits, Self::Bisect, Self::Worktrees, Self::Storage];

    fn title(self) -> String {
        match self {
            Self::Commits => t!("app.rescue.commits"),
            Self::Bisect => t!("app.bisect.title"),
            Self::Worktrees => t!("app.sidebar.worktrees"),
            Self::Storage => t!("app.storage.title"),
        }
    }
}

/// The open section and what is listed among the lost commits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RescueLook {
    section: Section,
    commits: CommitsLook,
}

pub enum RescueEvent {
    /// Open another worktree in its own tab.
    OpenPath(PathBuf),
    /// Show a commit in the history.
    Reveal(String),
}

pub struct RescueView {
    focus: FocusHandle,
    /// Reading all this is not free, so it is only kept current while it is on screen.
    active: bool,
    section: Section,
    commits: Entity<CommitsView>,
    bisect: Entity<BisectView>,
    worktrees: Entity<WorktreesView>,
    storage: Entity<StorageView>,
}

impl EventEmitter<RescueEvent> for RescueView {}

impl RescueView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
            if this.active && matches!(event, RepoEvent::Refs | RepoEvent::Journal) {
                this.reload(cx);
            }
        })
        .detach();
        let bisect = cx.new(|cx| BisectView::new(repo.clone(), cx));
        cx.subscribe(&bisect, Self::forward).detach();
        let worktrees = cx.new(|cx| WorktreesView::new(repo.clone(), cx));
        cx.subscribe(&worktrees, Self::forward).detach();
        let commits = cx.new(|cx| CommitsView::new(repo.clone(), cx));
        cx.observe(&commits, |_, _, cx| cx.notify()).detach();
        Self {
            focus: cx.focus_handle(),
            active: false,
            section: Section::Commits,
            commits,
            bisect,
            worktrees,
            storage: cx.new(|cx| StorageView::new(repo, cx)),
        }
    }

    fn forward<V>(&mut self, _: Entity<V>, event: &RescueEvent, cx: &mut Context<Self>) {
        cx.emit(match event {
            RescueEvent::OpenPath(path) => RescueEvent::OpenPath(path.clone()),
            RescueEvent::Reveal(id) => RescueEvent::Reveal(id.clone()),
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn look(&self, cx: &App) -> RescueLook {
        RescueLook {
            section: self.section,
            commits: self.commits.read(cx).look(),
        }
    }

    pub fn unpack(&mut self, look: &RescueLook, cx: &mut Context<Self>) {
        self.section = look.section;
        self.commits
            .update(cx, |commits, cx| commits.unpack(&look.commits, cx));
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        if active {
            self.reload(cx);
        }
    }

    pub fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        if self.active {
            self.reload(cx);
        }
        cx.notify();
    }

    /// Reads the shown section again; the others are read when they are opened.
    fn reload(&mut self, cx: &mut Context<Self>) {
        match self.section {
            Section::Commits => self.commits.update(cx, |view, cx| view.reload(cx)),
            Section::Bisect => self.bisect.update(cx, |view, cx| view.reload(cx)),
            Section::Worktrees => self.worktrees.update(cx, |view, cx| view.reload(cx)),
            Section::Storage => self.storage.update(cx, |view, cx| view.reload(cx)),
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("rescue-sections")
            .segmented()
            .small()
            .selected_index(
                Section::ALL
                    .iter()
                    .position(|section| *section == self.section)
                    .unwrap_or(0),
            )
            .children(Section::ALL.map(|section| Tab::new().label(section.title())))
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                if let Some(section) = Section::ALL.get(*ix) {
                    this.set_section(*section, cx);
                }
            }))
    }
}

/// Reads one section's data in the background. Requests made meanwhile are answered by one more read afterwards.
fn load<V: 'static, T: Send + 'static>(
    view: &mut V,
    slot: fn(&mut V) -> &mut Load<T>,
    repo: Repository,
    read: fn(&Repository) -> Result<T>,
    done: fn(&mut V, &mut Context<V>),
    cx: &mut Context<V>,
) {
    let Some(generation) = slot(view).begin_or_queue() else {
        return;
    };
    cx.spawn(async move |this, cx| {
        let work = repo.clone();
        let result = cx.background_spawn(async move { read(&work) }).await;
        let _ = this.update(cx, |this, cx| {
            if !slot(this).finish(generation, result) {
                return;
            }
            done(this, cx);
            cx.notify();
            if slot(this).take_again() {
                load(this, slot, repo, read, done, cx);
            }
        });
    })
    .detach();
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(crate::state::repo::SLOW_AFTER)
            .await;
        let _ = this.update(cx, |this, cx| {
            if slot(this).mark_slow(generation) {
                cx.notify();
            }
        });
    })
    .detach();
}

/// What to show while there is no data: nothing at first, then a placeholder, or the error.
fn pending<T>(
    id: &'static str,
    load: &Load<T>,
    retry: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    match &load.error {
        Some(error) => common::error(id, error, retry, window, cx),
        None if load.is_slow() => common::loading_rows(cx),
        None => div().into_any_element(),
    }
}

impl Render for RescueView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let simple = settings(cx).simple;
        let title = match self.section {
            _ if !simple => t!("app.rescue.title"),
            Section::Commits => t!("app.rescue.title_simple"),
            section => section.title(),
        };
        let body = match self.section {
            Section::Commits => self.commits.clone().into_any_element(),
            Section::Bisect => self.bisect.clone().into_any_element(),
            Section::Worktrees => self.worktrees.clone().into_any_element(),
            Section::Storage => self.storage.clone().into_any_element(),
        };
        v_flex()
            .id("rescue-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .px_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("rescue-back")
                            .small()
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label(t!("app.nav.journal"))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowJournal), cx)),
                    )
                    .child(div().text_sm().font_medium().child(title))
                    // Simple mode only offers lost versions; the rest is still reachable by name
                    .when(!simple, |this| this.child(self.render_tabs(cx))),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
