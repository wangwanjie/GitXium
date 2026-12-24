//! Commit history: graph, search, details and diffs, for the whole repository or one file.

use std::{collections::HashSet, sync::Arc};

use futures::{StreamExt as _, channel::mpsc};
use gitxium_core::{graph::GraphBuilder, history::HistoryQuery, model::DiffSource, runner::Cancel};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, h_flex,
        input::{Input, InputEvent, InputState},
        menu::ContextMenuExt as _,
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        spinner::Spinner,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::{
    commit_detail::{CommitDetailEvent, CommitDetailView},
    common,
    diff_pane::{DiffPane, DiffTarget},
    graph,
    history_row::{ROW_HEIGHT, commit_menu, render_columns, render_row},
};
use crate::{
    actions::{Activate, Dismiss, LIST_CONTEXT, SelectNext, SelectPrevious},
    format,
    icons::IconName,
    settings::{settings, update_settings},
    state::{CommitList, HistoryRow, Load, RepoEvent, RepoState, history::layout, repo::SLOW_AFTER},
};

/// Rows loaded past the viewport before a refreshed list may replace the shown one.
const READ_AHEAD: usize = 200;

/// Results of the current search; `None` in the view means no search.
struct Matches {
    rows: Arc<Vec<usize>>,
    searching: bool,
}

pub struct HistoryView {
    repo: Entity<RepoState>,
    /// Set for a file's history; the whole repository uses the shared list instead.
    path: Option<String>,
    file_history: Load<CommitList>,
    search: Entity<InputState>,
    search_content: bool,
    search_generation: u64,
    search_cancel: Cancel,
    matches: Option<Matches>,
    selected: Option<String>,
    selected_ix: Option<usize>,
    /// First visible commit, used to keep the viewport in place when commits appear above it.
    anchor: Option<(String, usize)>,
    detail: Entity<CommitDetailView>,
    diff: Entity<DiffPane>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl HistoryView {
    pub fn new(
        repo: Entity<RepoState>,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("app.history.search"))
                .clean_on_escape()
        });
        let detail = cx.new(|cx| CommitDetailView::new(repo.clone(), cx));
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx));
        let subscriptions = vec![
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| match event {
                RepoEvent::History if this.path.is_none() => this.on_rows_changed(cx),
                RepoEvent::Refs if this.path.is_some() => this.load_file_history(cx),
                _ => {}
            }),
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    // Searching contents reads every diff, so it waits for Enter
                    InputEvent::Change if !this.search_content => this.run_search(cx),
                    InputEvent::PressEnter { .. } => this.run_search(cx),
                    InputEvent::Change => {
                        if this.search.read(cx).value().is_empty() {
                            this.run_search(cx);
                        }
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&detail, |this, _, event: &CommitDetailEvent, cx| match event {
                CommitDetailEvent::OpenFile { commit, path } => {
                    this.open_file(commit.clone(), path.clone(), cx);
                }
                CommitDetailEvent::SelectCommit(id) => this.reveal(id, cx),
            }),
        ];
        let mut this = Self {
            repo,
            path,
            file_history: Load::default(),
            search,
            search_content: false,
            search_generation: 0,
            search_cancel: Cancel::new(),
            matches: None,
            selected: None,
            selected_ix: None,
            anchor: None,
            detail,
            diff,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        if this.path.is_some() {
            this.load_file_history(cx);
        } else {
            this.on_rows_changed(cx);
        }
        this
    }

    pub fn diff(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Texts copied into inputs must follow a language change.
    pub fn relabel(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(t!("app.history.search"), window, cx);
        });
    }

    fn list<'a>(&'a self, cx: &'a App) -> &'a Load<CommitList> {
        if self.path.is_some() {
            &self.file_history
        } else {
            &self.repo.read(cx).history
        }
    }

    fn rows<'a>(&'a self, cx: &'a App) -> Option<&'a CommitList> {
        self.list(cx).value.as_ref()
    }

    fn row_count(&self, cx: &App) -> usize {
        match &self.matches {
            Some(matches) => matches.rows.len(),
            None => self.rows(cx).map_or(0, CommitList::len),
        }
    }

    /// Position in the commit list of a visible row.
    fn commit_ix(&self, row: usize) -> Option<usize> {
        match &self.matches {
            Some(matches) => matches.rows.get(row).copied(),
            None => Some(row),
        }
    }

    fn row_of_commit(&self, commit_ix: usize) -> Option<usize> {
        match &self.matches {
            Some(matches) => matches.rows.binary_search(&commit_ix).ok(),
            None => Some(commit_ix),
        }
    }

    fn load_file_history(&mut self, cx: &mut Context<Self>) {
        let generation = self.file_history.begin();
        let query = HistoryQuery {
            path: self.path.clone(),
            revisions: vec!["HEAD".into()],
            ..HistoryQuery::default()
        };
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut list = CommitList::default();
                    let mut builder = GraphBuilder::new();
                    repo.history(&query, &Cancel::new(), &mut |commits| {
                        list.push(layout(&mut builder, commits));
                        true
                    })?;
                    Ok(list)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.file_history.finish(generation, result) {
                    this.on_rows_changed(cx);
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.file_history.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Restores selection and viewport after the list grew or was replaced.
    fn on_rows_changed(&mut self, cx: &mut Context<Self>) {
        let Some(list) = self.rows(cx).cloned() else {
            return;
        };
        self.selected_ix = self.selected.as_ref().and_then(|id| list.position(id));
        if self.selected.is_none()
            && let Some(first) = list.get(0)
        {
            self.selected = Some(first.commit.id.clone());
            self.selected_ix = Some(0);
            self.detail
                .update(cx, |detail, cx| detail.show(self.selected.clone(), cx));
        }
        if self.matches.is_some() {
            self.run_search(cx);
        } else if let Some((id, before)) = &self.anchor
            && *before > 0
            && list.get(*before).is_none_or(|row| row.commit.id != *id)
            && let Some(after) = list.position(id)
        {
            self.scroll.scroll_to_item_strict(after, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.search_cancel.cancel();
        self.search_generation += 1;
        let generation = self.search_generation;
        let query = self.search.read(cx).value().trim().to_owned();
        let (Some(list), false) = (self.rows(cx).cloned(), query.is_empty()) else {
            if self.matches.take().is_some()
                && let Some(ix) = self.selected_ix
            {
                self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
            }
            cx.notify();
            return;
        };
        let shown = self
            .matches
            .take()
            .map(|matches| matches.rows)
            .unwrap_or_default();
        self.matches = Some(Matches {
            rows: shown,
            searching: true,
        });
        cx.notify();
        if self.search_content {
            self.run_content_search(query, list, generation, cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let rows = cx.background_spawn(async move { list.search(&query) }).await;
            let _ = this.update(cx, |this, cx| this.show_matches(generation, rows, false, cx));
        })
        .detach();
    }

    /// Finds commits that added or removed the text; hits appear while Git is still searching.
    fn run_content_search(
        &mut self,
        query: String,
        list: CommitList,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.search_cancel = Cancel::new();
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.search_cancel.clone());
        let (sender, receiver) = mpsc::unbounded::<String>();
        cx.background_spawn(async move {
            // A failed or cancelled search simply ends with the hits found so far
            let _ = repo.search_content(&query, &cancel, &mut |id| sender.unbounded_send(id).is_ok());
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut hits = HashSet::new();
            let mut batches = receiver.ready_chunks(256);
            while let Some(batch) = batches.next().await {
                hits.extend(batch);
                let (wanted, list) = (hits.clone(), list.clone());
                let rows = cx
                    .background_spawn(async move {
                        let matches = list.iter().enumerate();
                        matches
                            .filter(|(_, row)| wanted.contains(&row.commit.id))
                            .map(|(ix, _)| ix)
                            .collect()
                    })
                    .await;
                let current = this.update(cx, |this, cx| this.show_matches(generation, rows, true, cx));
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.search_generation == generation
                    && let Some(matches) = &mut this.matches
                {
                    matches.searching = false;
                    if hits.is_empty() {
                        matches.rows = Arc::default();
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_matches(
        &mut self,
        generation: u64,
        rows: Vec<usize>,
        searching: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.search_generation != generation {
            return false;
        }
        self.matches = Some(Matches {
            rows: Arc::new(rows),
            searching,
        });
        cx.notify();
        true
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(ix) = self.commit_ix(row) else {
            return;
        };
        let Some(id) = self
            .rows(cx)
            .and_then(|list| list.get(ix))
            .map(|row| row.commit.id.clone())
        else {
            return;
        };
        self.selected_ix = Some(ix);
        self.selected = Some(id.clone());
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.detail.update(cx, |detail, cx| detail.show(Some(id), cx));
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.diff.read(cx).target().is_some() {
            self.detail.update(cx, |detail, cx| detail.step_file(forward, cx));
            return;
        }
        let count = self.row_count(cx);
        if count == 0 {
            return;
        }
        let row = match self.selected_ix.and_then(|ix| self.row_of_commit(ix)) {
            Some(row) if forward => (row + 1).min(count - 1),
            Some(row) => row.saturating_sub(1),
            None => 0,
        };
        self.select_row(row, cx);
    }

    /// Selects and scrolls to a commit, leaving search and diff if they hide it.
    pub fn reveal(&mut self, id: &str, cx: &mut Context<Self>) {
        self.close_diff(cx);
        let ix = self.rows(cx).and_then(|list| list.position(id));
        self.selected = Some(id.to_owned());
        self.selected_ix = ix;
        self.detail
            .update(cx, |detail, cx| detail.show(Some(id.to_owned()), cx));
        if let Some(ix) = ix {
            if self.row_of_commit(ix).is_none() {
                self.search_generation += 1;
                self.matches = None;
            }
            if let Some(row) = self.row_of_commit(ix) {
                self.scroll.scroll_to_item(row, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    fn open_file(&mut self, commit: String, path: String, cx: &mut Context<Self>) {
        self.detail
            .update(cx, |detail, cx| detail.set_open_file(Some(path.clone()), cx));
        self.diff.update(cx, |diff, cx| {
            diff.show(
                Some(DiffTarget {
                    source: DiffSource::Commit { id: commit },
                    path,
                }),
                cx,
            );
        });
        cx.notify();
    }

    /// Returns whether there was a diff to close.
    pub fn close_diff(&mut self, cx: &mut Context<Self>) -> bool {
        if self.diff.read(cx).target().is_none() {
            return false;
        }
        self.detail
            .update(cx, |detail, cx| detail.set_open_file(None, cx));
        self.diff.update(cx, |diff, cx| diff.show(None, cx));
        cx.notify();
        true
    }

    fn toggle_content_search(&mut self, cx: &mut Context<Self>) {
        self.search_content ^= true;
        self.run_search(cx);
    }

    /// Remembers what is on screen so a refresh can keep it there.
    fn track_viewport(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.matches.is_some() {
            return;
        }
        let offset = -self.scroll.0.borrow().base_handle.offset().y;
        let row_height = rems(ROW_HEIGHT).to_pixels(window.rem_size());
        let top = (offset / row_height).max(0.) as usize;
        let id = self
            .rows(cx)
            .and_then(|list| list.get(top))
            .map(|row| row.commit.id.clone());
        if self.anchor.as_ref().map(|(_, ix)| *ix) != Some(top) {
            self.anchor = id.map(|id| (id, top));
        }
        if self.path.is_none() {
            let needed = top.max(self.selected_ix.unwrap_or(0)) + READ_AHEAD;
            self.repo.update(cx, |repo, _| repo.history_needed = needed);
        }
    }

    fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let status: Option<SharedString> = self.matches.as_ref().map(|matches| {
            if matches.searching && matches.rows.is_empty() {
                t!("app.history.searching").into()
            } else {
                t!("app.history.matches", count = matches.rows.len()).into()
            }
        });
        let searching = self.matches.as_ref().is_some_and(|matches| matches.searching);
        h_flex()
            .h_10()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .when_some(self.path.clone(), |this, path| {
                this.child(
                    div()
                        .max_w(rems(20.))
                        .truncate()
                        .text_sm()
                        .child(t!("app.file.history_of", name = format::split_path(&path).1)),
                )
            })
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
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
            .when(searching, |this| this.child(Spinner::new().small()))
            .when_some(status, |this, status| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                )
            })
            .child(
                common::icon_button(
                    "search-content",
                    IconName::FileDiff,
                    t!("app.history.search_content"),
                )
                .selected(self.search_content)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_content_search(cx))),
            )
            .into_any_element()
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let list = self.list(cx);
        let Some(rows) = list.value.clone() else {
            if let Some(error) = &list.error {
                let error = error.clone();
                let owner = cx.entity().downgrade();
                return common::error(
                    "history-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            if this.path.is_some() {
                                this.load_file_history(cx);
                            } else {
                                this.repo.update(cx, |repo, cx| repo.refresh_everything(cx));
                            }
                        });
                    },
                    window,
                    cx,
                );
            }
            return if list.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        if rows.is_empty() {
            return common::empty(
                IconName::GitCommitHorizontal,
                t!("app.history.empty_title"),
                t!("app.history.empty_hint"),
                cx,
            );
        }
        let count = self.row_count(cx);
        if count == 0 && self.matches.as_ref().is_some_and(|matches| !matches.searching) {
            return common::empty(
                IconName::Search,
                t!("app.history.no_match_title"),
                t!("app.history.no_match_hint"),
                cx,
            );
        }
        let matches = self.matches.as_ref().map(|matches| matches.rows.clone());
        // Filtered rows are not neighbours, so lanes between them would be meaningless
        let show_graph = matches.is_none() && self.path.is_none();
        let refs = self.repo.read(cx).refs.value.clone().unwrap_or_default();
        let head = self.repo.read(cx).status().and_then(|status| status.head.clone());
        let selected = self.selected_ix;
        let owner = cx.entity().downgrade();
        let repo = self.repo.clone();
        uniform_list("history", count, move |range, _, cx| {
            let commit_ix = |row: usize| matches.as_ref().map_or(Some(row), |rows| rows.get(row).copied());
            let visible: Vec<(usize, usize, &HistoryRow)> = range
                .filter_map(|row| {
                    let ix = commit_ix(row)?;
                    Some((row, ix, rows.get(ix)?))
                })
                .collect();
            let lanes = visible
                .iter()
                .map(|(_, _, row)| row.graph.width)
                .max()
                .unwrap_or(1);
            visible
                .into_iter()
                .map(|(row, ix, item)| {
                    let is_head = head.as_ref() == Some(&item.commit.id);
                    let owner = owner.clone();
                    let menu_owner = owner.clone();
                    let (repo, id) = (repo.clone(), item.commit.id.clone());
                    render_row(item, &refs, selected == Some(ix), cx)
                        .when(show_graph, |this| {
                            // The graph belongs before the text, and `child` appends
                            this.child(graph::cell(item.graph.clone(), lanes, is_head))
                        })
                        .child(render_columns(item, &refs, cx))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.select_row(row, cx);
                            });
                        })
                        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                            let _ = menu_owner.update(cx, |this, cx| this.select_row(row, cx));
                        })
                        .context_menu(move |menu, window, cx| commit_menu(menu, &repo, &id, window, cx))
                        .into_any_element()
                })
                .collect()
        })
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

impl Render for HistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.track_viewport(window, cx);
        let showing_diff = self.diff.read(cx).target().is_some();
        let main = if showing_diff {
            v_flex()
                .size_full()
                .child(
                    h_flex()
                        .h_8()
                        .flex_none()
                        .px_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            common::icon_button("close-diff", IconName::ArrowLeft, t!("app.history.back"))
                                .label(t!("app.history.back"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_diff(cx);
                                    this.focus.focus(window, cx);
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(self.diff.clone()))
                .into_any_element()
        } else {
            v_flex()
                .size_full()
                .child(self.render_search(cx))
                .child(
                    div()
                        .id("history-list")
                        .test_support()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .role(gpui_kit::Role::List)
                        .aria_label(t!("app.nav.history"))
                        .child(self.render_list(window, cx))
                        .child(Scrollbar::vertical(&self.scroll)),
                )
                .into_any_element()
        };
        let detail_width = settings(cx).detail_width;
        div()
            .id("history-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &Activate, _, cx| {
                if this.diff.read(cx).target().is_none() {
                    this.detail.update(cx, |detail, cx| detail.step_file(true, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.close_diff(cx) {
                    this.focus.focus(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .child(
                h_resizable("history-split")
                    .on_resize(|state, _, cx| {
                        if let Some(width) = state.read(cx).sizes().get(1).copied() {
                            update_settings(cx, |settings| settings.detail_width = width.into());
                        }
                    })
                    .child(resizable_panel().size_range(px(320.)..px(10_000.)).child(main))
                    .child(
                        resizable_panel()
                            .size(px(detail_width))
                            .size_range(px(260.)..px(720.))
                            .child(self.detail.clone()),
                    ),
            )
    }
}
