//! Timeline: saved versions grouped by day, with "view changes" and "back to this version".

mod days;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

use gitxium_core::model::DiffSource;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollStrategy, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, ShowContextMenu},
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};
use serde::{Deserialize, Serialize};

use self::days::{Days, Grouper, Row};
use super::compare::CompareView;
use crate::{
    actions::{
        Activate, Dismiss, LIST_CONTEXT, QuickPreview, SelectFirst, SelectLast, SelectNext, SelectPrevious,
        items, registry,
        target::{Object, Target},
    },
    commands, format,
    icons::IconName,
    state::{CommitList, RepoEvent, RepoState},
    views::{
        commit_detail::{CommitDetailEvent, CommitDetailView},
        common::{self, Split},
        diff_pane::{DiffPane, DiffPaneEvent, DiffTarget},
        find::{self, FindBar, FindEvent, Finder},
        list::{self, RowAnchor},
        luggage::TabView,
        preview::{Items, PreviewList},
    },
};

/// Rows loaded past the viewport before a refreshed list may replace the shown one.
const READ_AHEAD: usize = 200;
const ROW_HEIGHT: f32 = 4.4;

/// What is shown instead of the list of versions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenVersion {
    Changes {
        id: String,
        file: Option<String>,
    },
    /// Next to the files as they are now.
    Compared {
        id: String,
        subject: String,
    },
}

pub struct TimelineView {
    repo: Entity<RepoState>,
    days: Arc<Days>,
    /// Goes on with the rows as more history arrives; away while it works in the background.
    grouper: Grouper,
    top_version: Option<usize>,
    versions: CommitList,
    /// The rows are being put together, and once more after that.
    grouping: bool,
    group_again: bool,
    /// HEAD the rows were built for.
    head: Option<String>,
    /// Files per version, read when a card first becomes visible.
    file_counts: HashMap<String, usize>,
    requested: HashSet<String>,
    viewing: Option<String>,
    /// A version next to the files as they are now.
    comparing: Option<Entity<CompareView>>,
    /// The version the keyboard is on.
    current: Option<String>,
    anchor: RowAnchor,
    find: Finder,
    detail: Entity<CommitDetailView>,
    diff: Entity<DiffPane>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl TimelineView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        let detail = cx.new(|cx| CommitDetailView::new(repo.clone(), cx));
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly().fills());
        let subscriptions = vec![
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                let head = this.repo.read(cx).status().and_then(|status| status.head.clone());
                let moved = matches!(event, RepoEvent::Status) && head != this.head;
                if moved || matches!(event, RepoEvent::History) {
                    this.rebuild(cx);
                }
            }),
            cx.subscribe(&detail, |this, _, event: &CommitDetailEvent, cx| match event {
                CommitDetailEvent::OpenFile { commit, path } => {
                    this.open_file(commit.clone(), path.clone(), cx);
                }
                CommitDetailEvent::SelectCommit(id) => this.view(id.clone(), cx),
                CommitDetailEvent::EnterDiff => {}
            }),
            cx.subscribe(&diff, |_, _, event: &DiffPaneEvent, cx| {
                if matches!(event, DiffPaneEvent::Looked) {
                    cx.notify();
                }
            }),
            // The first file opens by itself, so "view changes" really shows changes
            cx.observe(&detail, |this, detail, cx| {
                if this.viewing.is_some()
                    && this.diff.read(cx).target().is_none()
                    && let Some((commit, path)) = detail.read(cx).first_file()
                    && this.viewing.as_ref() == Some(&commit)
                {
                    this.open_file(commit, path, cx);
                }
            }),
        ];
        let mut this = Self {
            repo,
            days: Arc::default(),
            grouper: Grouper::default(),
            top_version: None,
            versions: CommitList::default(),
            grouping: false,
            group_again: false,
            head: None,
            file_counts: HashMap::new(),
            requested: HashSet::new(),
            viewing: None,
            comparing: None,
            current: None,
            anchor: RowAnchor::default(),
            find: None,
            detail,
            diff,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this
    }

    pub fn describe(&self, view: &mut TabView, cx: &App) {
        let diff = self.diff.read(cx);
        view.history_diff = diff.look(cx);
        view.version = match (&self.comparing, &self.viewing) {
            (Some(compare), _) => Some(compare.read(cx).version()),
            (None, Some(id)) => Some(OpenVersion::Changes {
                id: id.clone(),
                file: diff.target().map(|target| target.path.clone()),
            }),
            (None, None) => None,
        };
    }

    pub fn unpack(&mut self, view: &TabView, cx: &mut Context<Self>) {
        self.diff
            .update(cx, |diff, cx| diff.unpack(&view.history_diff, cx));
        match view.version.clone() {
            Some(OpenVersion::Changes { id, file }) => {
                self.view(id.clone(), cx);
                if let Some(file) = file {
                    self.open_file(id, file, cx);
                }
            }
            Some(OpenVersion::Compared { id, subject }) => {
                self.comparing = Some(cx.new(|cx| CompareView::new(self.repo.clone(), id, subject, cx)));
            }
            None => {}
        }
    }

    /// Where the current version is among the versions, without the headings.
    fn current_place(&self) -> Option<usize> {
        self.days
            .place_of(self.versions.position(self.current.as_ref()?)?)
    }

    fn current_row(&self) -> Option<usize> {
        self.current_place().map(|place| self.days.row_of(place))
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(Row::Version(ix)) = self.days.row(row)
            && let Some(version) = self.versions.id(ix)
        {
            self.current = Some(version);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let next = match self.current_place() {
            Some(place) if forward => Some(place + 1),
            Some(place) => place.checked_sub(1),
            None => Some(0),
        };
        if let Some(place) = next.filter(|place| *place < self.days.versions()) {
            self.select_row(self.days.row_of(place), cx);
        }
    }

    /// Goes to the newest or oldest version.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.days.versions();
        if count > 0 {
            self.select_row(self.days.row_of(if last { count - 1 } else { 0 }), cx);
        }
    }

    pub fn selection(&self) -> Option<Object> {
        let id = self.comparing.is_none().then_some(self.current.clone())??;
        Some(Object::Commit(id))
    }

    fn is_open(&self) -> bool {
        self.viewing.is_some() || self.comparing.is_some()
    }

    /// Finds in the open version, otherwise among the versions.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(compare) = &self.comparing {
            compare.update(cx, |compare, cx| compare.search(window, cx));
        } else if self.viewing.is_some() {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        } else {
            find::show(|this: &mut Self| &mut this.find, self, Self::on_find, window, cx);
        }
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
                let (days, versions) = (self.days.clone(), self.versions.clone());
                let (query, from) = (query.clone(), self.current_row().unwrap_or(0));
                let work = move || {
                    let matches = |place: &usize| {
                        let row = days.version(*place).and_then(|ix| versions.row(ix));
                        row.is_some_and(|row| {
                            find::contains(row.subject(), &query) || find::contains(row.author(), &query)
                        })
                    };
                    let hits = (0..days.versions()).filter(matches);
                    hits.map(|place| days.row_of(place)).collect()
                };
                bar.update(cx, |bar, cx| bar.search(from, work, cx));
            }
            FindEvent::Go(row) => self.select_row(*row, cx),
            FindEvent::Close => self.focus.focus(window, cx),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// Groups by day in the background; history can be very long. One pass at a time: while the history is read it
    /// grows many times a second, and each pass goes on where the last one ended.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        if self.grouping {
            self.group_again = true;
            return;
        }
        let state = self.repo.read(cx);
        let Some(list) = state.history.value.clone() else {
            return;
        };
        let head = state.status().and_then(|status| status.head.clone());
        self.head = head.clone();
        self.grouping = true;
        let mut grouper = std::mem::take(&mut self.grouper);
        cx.spawn(async move |this, cx| {
            let grouped = list.clone();
            let (grouper, days) = cx
                .background_spawn(async move {
                    grouper.read(grouped, head);
                    let days = Arc::new(grouper.days().clone());
                    (grouper, days)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.grouping = false;
                this.grouper = grouper;
                this.days = days;
                this.versions = list;
                if let Some((bar, _)) = &this.find {
                    bar.update(cx, |bar, cx| bar.refresh(cx));
                }
                if std::mem::take(&mut this.group_again) {
                    this.rebuild(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks for several passes in a row, as a history does while it is read. Tells whether the later ones wait.
    #[cfg(test)]
    pub fn crowd(&mut self, cx: &mut Context<Self>) -> bool {
        (0..3).for_each(|_| self.rebuild(cx));
        self.grouping && self.group_again
    }

    /// Whether nothing is left to do and every version is listed.
    #[cfg(test)]
    pub fn is_settled(&self, versions: usize) -> bool {
        !self.grouping && !self.group_again && self.days.versions() == versions
    }

    /// The files of the opened version, or the versions from the topmost one on screen.
    pub fn diff(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    pub fn preview(&self, cx: &App) -> Option<PreviewList> {
        if self.viewing.is_some() {
            return self.detail.read(cx).preview();
        }
        let (days, list) = (self.days.clone(), self.versions.clone());
        let top = self.top_version.and_then(|ix| days.place_of(ix));
        (days.versions() > 0).then(|| {
            PreviewList::Commits(Items {
                count: days.versions(),
                ix: self.current_place().or(top).unwrap_or(0),
                get: Rc::new(move |ix| list.id(days.version(ix)?)),
            })
        })
    }

    fn view(&mut self, id: String, cx: &mut Context<Self>) {
        self.diff.update(cx, |diff, cx| diff.show(None, cx));
        self.viewing = Some(id.clone());
        self.detail.update(cx, |detail, cx| {
            // Showing the same version twice in a row must open its first file again
            detail.show(None, cx);
            detail.show(Some(id), cx);
        });
        cx.notify();
    }

    fn compare(&mut self, id: String, subject: String, window: &mut Window, cx: &mut Context<Self>) {
        let compare = cx.new(|cx| CompareView::new(self.repo.clone(), id, subject, cx));
        compare.update(cx, |compare, cx| compare.focus(window, cx));
        self.comparing = Some(compare);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.viewing = None;
        self.comparing = None;
        self.focus.focus(window, cx);
        self.diff.update(cx, |diff, cx| diff.show(None, cx));
        cx.notify();
    }

    fn open_file(&mut self, commit: String, path: String, cx: &mut Context<Self>) {
        self.detail
            .update(cx, |detail, cx| detail.set_open_file(Some(path.clone()), cx));
        let source = DiffSource::Commit { id: commit };
        self.diff
            .update(cx, |diff, cx| diff.show(Some(DiffTarget { source, path }), cx));
        cx.notify();
    }

    /// Reads the file counts of cards that just became visible, in one background task.
    fn request_counts(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| self.requested.insert(id.clone()))
            .collect();
        if ids.is_empty() {
            return;
        }
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let counts = cx
                .background_spawn(async move {
                    ids.into_iter()
                        .filter_map(|id| Some((id.clone(), repo.commit_detail(&id).ok()?.files.len())))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.file_counts.extend(counts);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_version(&self, ix: usize, is_current: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.versions.get(ix) else {
            return div().into_any_element();
        };
        let commit = &row.commit;
        let theme = cx.theme();
        let selected = self.current.as_ref() == Some(&commit.id);
        let (view_id, restore_id) = (commit.id.clone(), commit.id.clone());
        let (compare_id, subject) = (commit.id.clone(), commit.subject.clone());
        let repo = self.repo.clone();
        let files = self
            .file_counts
            .get(&commit.id)
            .map(|count| t!("app.common.file_count", count = count));
        let mut facts = vec![commit.author.to_string(), format::relative(commit.time)];
        facts.extend(files);
        let (menu_target, title) = (
            Target::new(&self.repo, Object::Commit(commit.id.clone())),
            commit.subject.clone(),
        );
        let menu_id = commit.id.clone();
        div()
            .h(rems(ROW_HEIGHT))
            .w_full()
            .px_4()
            .pb_2()
            .child(
                h_flex()
                    .id(("version", ix))
                    .test_support()
                    .role(gpui_kit::Role::ListItem)
                    .aria_label(commit.subject.clone())
                    .aria_selected(selected)
                    .size_full()
                    .max_w(rems(60.))
                    .mx_auto()
                    .px_3()
                    .gap_3()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(if is_current { theme.primary } else { theme.border })
                    .bg(if selected {
                        common::selection(cx)
                    } else {
                        theme.background
                    })
                    .child(common::avatar(&commit.author, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().font_medium().child(
                                if commit.subject.is_empty() {
                                    t!("app.history.no_subject")
                                } else {
                                    commit.subject.clone()
                                },
                            ))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(facts.join(" · ")),
                            ),
                    )
                    .when(is_current, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(theme.primary)
                                .child(t!("app.simple.current_version")),
                        )
                    })
                    .child(
                        Button::new("view-version")
                            .small()
                            .ghost()
                            .label(t!("app.simple.view_changes"))
                            .on_click(cx.listener(move |this, _, _, cx| this.view(view_id.clone(), cx))),
                    )
                    .when(!is_current, |this| {
                        this.child(
                            Button::new("compare-version")
                                .small()
                                .ghost()
                                .label(t!("app.compare.open"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.compare(compare_id.clone(), subject.clone(), window, cx);
                                })),
                        )
                        .child(
                            Button::new("restore-version")
                                .small()
                                .label(t!("app.simple.restore_version"))
                                .on_click(move |_, window, cx| {
                                    commands::restore_version(&repo, restore_id.clone(), window, cx);
                                }),
                        )
                    })
                    .when(selected, |this| this.child(self.anchor.mark()))
                    .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.current = Some(menu_id.clone());
                        cx.notify();
                    }))
                    .context_menu(move |menu, _, cx| {
                        let menu = items(
                            menu.label(title.clone()),
                            &[
                                &registry::RESTORE_VERSION,
                                &registry::COMMIT_BRANCH,
                                &registry::COMMIT_TAG,
                            ],
                            &menu_target,
                            cx,
                        );
                        items(
                            menu.separator(),
                            &[
                                &registry::COPY_SHORT_COMMIT,
                                &registry::COPY_COMMIT,
                                &registry::COPY_MESSAGE,
                                &registry::COMMIT_TERMINAL,
                            ],
                            &menu_target,
                            cx,
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.repo.read(cx);
        if state.history.value.is_none() {
            if let Some(error) = state.history.error.clone() {
                let repo = self.repo.clone();
                return common::error(
                    "timeline-error",
                    &error,
                    move |_, cx| repo.update(cx, |repo, cx| repo.refresh_everything(cx)),
                    window,
                    cx,
                );
            }
            return if state.history.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        }
        if state.history.value.as_ref().is_some_and(CommitList::is_empty) {
            return common::empty(
                IconName::Clock,
                t!("app.simple.no_versions_title"),
                t!("app.simple.no_versions_hint"),
                cx,
            );
        }
        let head = state.status().and_then(|status| status.head.clone());
        let view = cx.entity();
        uniform_list("timeline", self.days.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                let days = this.days.clone();
                let visible: Vec<_> = range.filter_map(|ix| days.row(ix)).collect();
                let ids: Vec<String> = visible
                    .iter()
                    .filter_map(|row| match row {
                        Row::Version(ix) => this.versions.id(*ix),
                        Row::Day(_) => None,
                    })
                    .collect();
                this.request_counts(ids, cx);
                visible
                    .into_iter()
                    .map(|row| match row {
                        Row::Day(day) => render_day(day, cx),
                        Row::Version(ix) => {
                            let current = this.versions.id(ix) == head;
                            this.render_version(ix, current, cx)
                        }
                    })
                    .collect::<Vec<_>>()
            })
        })
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }

    fn render_viewing(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = match &self.comparing {
            Some(compare) => compare.clone().into_any_element(),
            None => self.render_version_detail(cx),
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .px_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("close-version")
                            .small()
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label(t!("app.simple.back_to_timeline"))
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_version_detail(&self, cx: &App) -> AnyElement {
        h_resizable("version-split")
            .on_resize(Split::Version.keep())
            .child(
                resizable_panel()
                    .size(Split::Version.size(px(340.), cx))
                    .size_range(px(260.)..px(640.))
                    .child(self.detail.clone()),
            )
            .child(
                resizable_panel()
                    .size_range(px(300.)..px(10_000.))
                    .child(self.diff.clone()),
            )
            .into_any_element()
    }
}

fn render_day(day: &str, cx: &App) -> AnyElement {
    div()
        .h(rems(ROW_HEIGHT))
        .w_full()
        .px_4()
        .child(
            v_flex()
                .size_full()
                .max_w(rems(60.))
                .mx_auto()
                .justify_end()
                .pb_3()
                .text_sm()
                .font_semibold()
                .text_color(cx.theme().muted_foreground)
                .child(day.to_owned()),
        )
        .into_any_element()
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let offset = -self.scroll.0.borrow().base_handle.offset().y;
        let top = (offset / rems(ROW_HEIGHT).to_pixels(window.rem_size())).max(0.) as usize;
        let top_version = self.days.version_from(top);
        self.top_version = top_version;
        let needed = top_version.unwrap_or(0) + READ_AHEAD;
        self.repo.update(cx, |repo, _| repo.history_needed = needed);
        let open = self.is_open();
        self.anchor.clear();
        let body = if open {
            self.render_viewing(cx)
        } else {
            v_flex()
                .size_full()
                .children(self.find.as_ref().map(|(bar, _)| bar.clone()))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_list(window, cx))
                        .child(Scrollbar::vertical(&self.scroll)),
                )
                .into_any_element()
        };
        div()
            .id("timeline")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .when(!open, |this| {
                this.key_context(LIST_CONTEXT)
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
                    .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                        list::preview(&registry::PREVIEW, None, &this.focus, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                        if let Some(row) = this.current_row() {
                            this.focus.focus(window, cx);
                            this.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                            this.anchor.open_menu(window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &Activate, window, cx| {
                        if list::owns_key(&this.focus, window, cx)
                            && let Some(id) = this.current.clone()
                        {
                            this.view(id, cx);
                        }
                    }))
            })
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.is_open() {
                    this.close(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .child(body)
    }
}
