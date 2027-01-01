//! The commits that changed some lines or one function, each with just that part of its diff.

use std::sync::Arc;

use futures::{StreamExt as _, channel::mpsc};
use gitxium_core::{
    line_history::{LineChange, LineHistoryQuery, LineRange},
    runner::Cancel,
    view::FileView,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::{Diff, DiffState},
        h_flex,
        menu::ContextMenuExt as _,
        resizable::{h_resizable, resizable_panel},
        spinner::Spinner,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::{common, glide::Glide, halves};
use crate::{
    actions::{
        Activate, LIST_CONTEXT, SelectFirst, SelectLast, SelectNext, SelectPrevious, items, registry,
        target::{FileSource, Files, Object, Target},
    },
    format,
    icons::IconName,
    scrolling::ScrollGutter as _,
    settings::settings,
    state::{Load, RepoState, patch::PreparedDiff},
};

pub enum LineHistoryEvent {
    /// Show the commit in the history.
    Reveal(String),
}

/// A commit with its diff ready to be shown.
struct Entry {
    change: LineChange,
    diff: Arc<PreparedDiff>,
}

pub struct LineHistoryView {
    repo: Entity<RepoState>,
    query: LineHistoryQuery,
    entries: Load<Vec<Arc<Entry>>>,
    cancel: Cancel,
    selected: usize,
    diff: Entity<DiffState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    _release: Subscription,
}

impl EventEmitter<LineHistoryEvent> for LineHistoryView {}

impl LineHistoryView {
    pub fn new(repo: Entity<RepoState>, query: LineHistoryQuery, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            repo,
            query,
            entries: Load::default(),
            cancel: Cancel::new(),
            selected: 0,
            diff: cx.new(|cx| DiffState::new([], cx)),
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            _release: cx.on_release(|this, _| this.cancel.cancel()),
        };
        this.load(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn title(&self) -> String {
        let name = format::split_path(&self.query.path).1;
        match &self.query.range {
            LineRange::Lines { start, end } if start == end => {
                t!("app.lines.of_line", name = name, line = start)
            }
            LineRange::Lines { start, end } => {
                t!("app.lines.of_lines", name = name, start = start, end = end)
            }
            LineRange::Function { name: function } => {
                t!("app.lines.of_function", name = name, function = function)
            }
        }
    }

    pub fn selection(&self) -> Option<Object> {
        Some(Object::Commit(
            self.entry(self.selected)?.change.commit.id.clone(),
        ))
    }

    fn entry(&self, ix: usize) -> Option<&Arc<Entry>> {
        self.entries.value.as_ref()?.get(ix)
    }

    /// Git follows the lines commit by commit, which takes a while in a long history, so results appear as found.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = Cancel::new();
        self.entries.clear();
        let generation = self.entries.begin();
        let (repo, query, cancel) = (
            self.repo.read(cx).repo.clone(),
            self.query.clone(),
            self.cancel.clone(),
        );
        let (sender, mut receiver) = mpsc::unbounded();
        let work = cx.background_spawn(async move {
            let mut broken = None;
            repo.line_history(
                &query,
                &cancel,
                &mut |change| match PreparedDiff::new(FileView::plain(change.file.clone())) {
                    Ok(diff) => sender.unbounded_send(Arc::new(Entry { change, diff })).is_ok(),
                    Err(error) => {
                        broken = Some(error);
                        false
                    }
                },
            )?;
            broken.map_or(Ok(()), Err)
        });
        cx.spawn(async move |this, cx| {
            while let Some(entry) = receiver.next().await {
                let current = this.update(cx, |this, cx| {
                    let current = this.entries.is_current(generation);
                    if current {
                        this.entries.value.get_or_insert_default().push(entry);
                        if this
                            .entries
                            .value
                            .as_ref()
                            .is_some_and(|entries| entries.len() == 1)
                        {
                            this.select(0, cx);
                        }
                        cx.notify();
                    }
                    current
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                let found = this.entries.value.take().unwrap_or_default();
                let failed = result.is_err();
                let done = this.entries.finish(generation, result.map(|()| Vec::new()));
                if !failed || !found.is_empty() {
                    this.entries.value = Some(found);
                }
                if done {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.entry(ix).cloned() else {
            return;
        };
        self.selected = ix;
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.diff
            .update(cx, |diff, cx| diff.set_files(entry.diff.view.clone(), cx));
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let ix = if forward {
            self.selected + 1
        } else {
            self.selected.saturating_sub(1)
        };
        self.select(ix, cx);
    }

    /// Goes to the first or last row.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.entries.value.as_ref().map_or(0, |entries| entries.len());
        if count > 0 {
            self.select(if last { count - 1 } else { 0 }, cx);
        }
    }

    fn reveal(&self, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry(self.selected) {
            cx.emit(LineHistoryEvent::Reveal(entry.change.commit.id.clone()));
        }
    }

    fn render_list(&self, entries: &[Arc<Entry>], cx: &mut Context<Self>) -> AnyElement {
        let entries: Arc<[Arc<Entry>]> = entries.into();
        let (repo, owner, selected) = (self.repo.clone(), cx.entity().downgrade(), self.selected);
        let glide = self.glide.clone();
        let list = uniform_list("line-changes", entries.len(), move |range, _, cx| {
            range
                .filter_map(|ix| Some((ix, entries.get(ix)?)))
                .map(|(ix, entry)| {
                    let (theme, commit) = (cx.theme(), &entry.change.commit);
                    let active = ix == selected;
                    let (click, press) = (owner.clone(), owner.clone());
                    let target = Target::new(&repo, Object::Commit(commit.id.clone()));
                    let source = FileSource::Commit(commit.id.clone());
                    let file = Files::new(source, vec![entry.change.file.change.clone()]);
                    let file = Target::new(&repo, Object::Files(file));
                    v_flex()
                        .id(SharedString::from(format!("line:{}", commit.id)))
                        .test_support()
                        .role(gpui_kit::Role::ListItem)
                        .aria_label(format!("{} {}", commit.subject, commit.author))
                        .aria_selected(active)
                        .relative()
                        .h(rems(3.))
                        .w_full()
                        .px_3()
                        .justify_center()
                        .when(active, |this| this.bg(common::selection(cx)))
                        .when(!active, |this| this.child(glide.row(ix.into())))
                        .child(div().truncate().text_sm().child(if commit.subject.is_empty() {
                            t!("app.history.no_subject")
                        } else {
                            commit.subject.clone()
                        }))
                        .child(
                            h_flex()
                                .gap_2()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(div().min_w_0().truncate().child(commit.author.to_string()))
                                .child(format::relative(commit.time))
                                .child(format::short_id(&commit.id).to_owned()),
                        )
                        .on_click(move |event, window, cx| {
                            let open = event.click_count() == 2;
                            let _ = click.update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.select(ix, cx);
                                if open {
                                    this.reveal(cx);
                                }
                            });
                        })
                        .context_menu(move |menu, _, cx| {
                            let _ = press.update(cx, |this, cx| this.select(ix, cx));
                            let menu = items(menu, &[&registry::OPEN_VERSION], &file, cx).separator();
                            items(menu, MENU, &target, cx)
                        })
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll);
        self.glide.behind(list, px(0.), cx).into_any_element()
    }

    fn render_change(&self, entry: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let file = &entry.change.file;
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .h_10()
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .child(common::path_label(&file.change.path, cx))
                    .child(common::line_counts(&file.change, cx))
                    .child(
                        Button::new("line-reveal")
                            .small()
                            .ghost()
                            .label(t!("app.lines.reveal"))
                            .on_click(cx.listener(|this, _, _, cx| this.reveal(cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(if entry.diff.view.is_some() {
                let diff = Diff::new(&self.diff)
                    .header_visible(false)
                    .soft_wrap(settings(cx).wrap_diff);
                halves::diff(diff, &self.diff, cx)
            } else {
                // A merge can touch the lines without changing them
                common::empty(IconName::FileDiff, t!("app.lines.no_text"), "", cx)
            }))
            .into_any_element()
    }
}

const MENU: &[&registry::Command] = &[
    &registry::SHOW_COMMIT,
    &registry::BROWSE_COMMIT,
    &registry::COMMIT_BRANCH,
    &registry::COPY_COMMIT,
    &registry::COPY_MESSAGE,
];

impl Render for LineHistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries.value.clone().unwrap_or_default();
        let loading = self.entries.is_loading();
        let count: SharedString = if loading {
            t!("app.history.matches_so_far", count = entries.len()).into()
        } else {
            t!("app.lines.count", count = entries.len()).into()
        };
        let body = if let (true, Some(error)) = (entries.is_empty(), self.entries.error.clone()) {
            let owner = cx.entity().downgrade();
            common::error(
                "lines-error",
                &error,
                move |_, cx| {
                    let _ = owner.update(cx, |this, cx| this.load(cx));
                },
                window,
                cx,
            )
        } else if entries.is_empty() {
            let title = if loading {
                t!("app.history.searching")
            } else {
                t!("app.history.no_match_title")
            };
            common::empty(IconName::Clock, title, "", cx)
        } else {
            let change = entries
                .get(self.selected)
                .map(|entry| self.render_change(entry, cx));
            h_resizable("lines-split")
                .on_resize(common::Split::Lines.keep())
                .child(
                    resizable_panel()
                        .size(common::Split::Lines.size(px(settings(cx).files_width), cx))
                        .size_range(px(240.)..px(640.))
                        .child(
                            div()
                                .relative()
                                .size_full()
                                .child(self.render_list(&entries, cx))
                                .scroll_gutter(&self.scroll),
                        ),
                )
                .child(
                    resizable_panel()
                        .size_range(px(300.)..px(10_000.))
                        .children(change),
                )
                .into_any_element()
        };
        v_flex()
            .id("line-history-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.jump(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.jump(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &Activate, _, cx| this.reveal(cx)))
            .child(
                h_flex()
                    .flex_none()
                    .h_8()
                    .px_3()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .when(loading, |this| this.child(Spinner::new().small()))
                    .child(
                        div()
                            .id("line-history-count")
                            .test_support()
                            .aria_label(count.clone())
                            .child(count),
                    )
                    // What was found before a failure is still true, but not everything
                    .children(
                        self.entries
                            .error
                            .as_ref()
                            .filter(|_| !entries.is_empty())
                            .map(format::error_title),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
