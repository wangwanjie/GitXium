//! Timeline: saved versions grouped by day, with "view changes" and "back to this version".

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

use super::compare::CompareView;
use crate::{
    actions::{
        Activate, Dismiss, LIST_CONTEXT, QuickPreview, SelectNext, SelectPrevious, items, registry,
        target::{Object, Target},
    },
    commands, format,
    icons::IconName,
    state::{CommitList, RepoEvent, RepoState},
    views::{
        commit_detail::{CommitDetailEvent, CommitDetailView},
        common,
        diff_pane::{DiffPane, DiffTarget},
        find::{self, FindBar, FindEvent, Finder},
        list::{self, RowAnchor},
        preview::{Items, PreviewList},
    },
};

/// Rows loaded past the viewport before a refreshed list may replace the shown one.
const READ_AHEAD: usize = 200;
const ROW_HEIGHT: f32 = 4.4;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    Day(String),
    Version(usize),
}

impl Row {
    fn version(&self) -> Option<usize> {
        match self {
            Self::Version(ix) => Some(*ix),
            Self::Day(_) => None,
        }
    }
}

pub struct TimelineView {
    repo: Entity<RepoState>,
    rows: Arc<Vec<Row>>,
    /// The versions among the rows, for walking through them without the headings.
    order: Arc<Vec<usize>>,
    top_version: Option<usize>,
    versions: CommitList,
    generation: u64,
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
            rows: Arc::default(),
            order: Arc::default(),
            top_version: None,
            versions: CommitList::default(),
            generation: 0,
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

    fn current_row(&self) -> Option<usize> {
        let current = self.current.as_ref()?;
        self.rows.iter().position(|row| match row {
            Row::Version(ix) => self
                .versions
                .get(*ix)
                .is_some_and(|row| row.commit.id == *current),
            Row::Day(_) => false,
        })
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(Row::Version(ix)) = self.rows.get(row)
            && let Some(version) = self.versions.get(*ix)
        {
            self.current = Some(version.commit.id.clone());
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let is_version = |row: &usize| matches!(self.rows.get(*row), Some(Row::Version(_)));
        let next = match self.current_row() {
            Some(row) if forward => (row + 1..self.rows.len()).find(is_version),
            Some(row) => (0..row).rev().find(is_version),
            None => (0..self.rows.len()).find(is_version),
        };
        if let Some(row) = next {
            self.select_row(row, cx);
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
                let (rows, versions) = (self.rows.clone(), self.versions.clone());
                let (query, from) = (query.clone(), self.current_row().unwrap_or(0));
                let work = move || {
                    let matches = |row: &Row| match row {
                        Row::Version(ix) => versions.get(*ix).is_some_and(|row| {
                            find::contains(&row.commit.subject, &query)
                                || find::contains(&row.commit.author, &query)
                        }),
                        Row::Day(_) => false,
                    };
                    let hits = rows.iter().enumerate();
                    hits.filter(|(_, row)| matches(row)).map(|(ix, _)| ix).collect()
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

    /// Groups by day in the background; history can be very long.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let state = self.repo.read(cx);
        let Some(list) = state.history.value.clone() else {
            return;
        };
        let head = state.status().and_then(|status| status.head.clone());
        self.head = head.clone();
        self.generation += 1;
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let grouped = list.clone();
            let (rows, order) = cx
                .background_spawn(async move {
                    let rows = group_by_day(&grouped, head.as_deref());
                    let order = rows.iter().filter_map(Row::version).collect();
                    (rows, order)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.rows = Arc::new(rows);
                    this.order = Arc::new(order);
                    this.versions = list;
                    if let Some((bar, _)) = &this.find {
                        bar.update(cx, |bar, cx| bar.refresh(cx));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The files of the opened version, or the versions from the topmost one on screen.
    pub fn diff(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    pub fn preview(&self, cx: &App) -> Option<PreviewList> {
        if self.viewing.is_some() {
            return self.detail.read(cx).preview();
        }
        let (order, list) = (self.order.clone(), self.versions.clone());
        let top = self.top_version.and_then(|ix| order.binary_search(&ix).ok());
        let current = self.current.as_ref().and_then(|id| list.position(id));
        let current = current.and_then(|ix| order.binary_search(&ix).ok());
        (!order.is_empty()).then(|| {
            PreviewList::Commits(Items {
                count: order.len(),
                ix: current.or(top).unwrap_or(0),
                get: Rc::new(move |ix| Some(list.get(*order.get(ix)?)?.commit.id.clone())),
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
                            &[&registry::COPY_SHORT_COMMIT, &registry::COPY_COMMIT],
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
        uniform_list("timeline", self.rows.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                let rows = this.rows.clone();
                let visible: Vec<_> = range.filter_map(|ix| rows.get(ix)).collect();
                let ids: Vec<String> = visible
                    .iter()
                    .filter_map(|row| match row {
                        Row::Version(ix) => this.versions.get(*ix).map(|row| row.commit.id.clone()),
                        Row::Day(_) => None,
                    })
                    .collect();
                this.request_counts(ids, cx);
                visible
                    .into_iter()
                    .map(|row| match row {
                        Row::Day(day) => render_day(day, cx),
                        Row::Version(ix) => {
                            let current = this.versions.get(*ix).map(|row| &row.commit.id) == head.as_ref();
                            this.render_version(*ix, current, cx)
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
            None => self.render_version_detail(),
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

    fn render_version_detail(&self) -> AnyElement {
        h_resizable("version-split")
            .child(
                resizable_panel()
                    .size(px(340.))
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

/// Versions of the current branch only: other branches are separate progress and would confuse here.
fn group_by_day(list: &CommitList, head: Option<&str>) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut last_day = String::new();
    // Parents always come after their children, so one pass finds everything reachable from HEAD
    let mut wanted: HashSet<&str> = head.into_iter().collect();
    for (ix, row) in list.iter().enumerate() {
        if head.is_some() && !wanted.remove(row.commit.id.as_str()) {
            continue;
        }
        wanted.extend(row.commit.parents.iter().map(String::as_str));
        let day = format::day(row.commit.time);
        if day != last_day {
            rows.push(Row::Day(day.clone()));
            last_day = day;
        }
        rows.push(Row::Version(ix));
    }
    rows
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let offset = -self.scroll.0.borrow().base_handle.offset().y;
        let top = (offset / rems(ROW_HEIGHT).to_pixels(window.rem_size())).max(0.) as usize;
        let top_version = self.rows.iter().skip(top).find_map(Row::version);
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
