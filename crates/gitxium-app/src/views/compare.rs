//! Comparing two places: `A → B`, which question is asked, and the files that differ.

use std::{rc::Rc, sync::Arc};

use gitxium_core::compare::{CompareMode, CompareSide, Comparison};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative, rems, uniform_list,
};

use super::{
    common,
    diff_pane::{DiffPane, DiffPaneEvent, DiffTarget},
    glide::Glide,
    list, missing,
    preview::{Items, PreviewFile, PreviewList},
    release_notes,
};
use crate::{
    actions::{
        Activate, LIST_CONTEXT, QuickPreview, SelectFirst, SelectLast, SelectNext, SelectPrevious, perform,
        registry,
    },
    commands::{self, CompareEnd},
    format,
    icons::IconName,
    settings::settings,
    state::{Load, RepoEvent, RepoState, repo::SLOW_AFTER},
};

const ROW_HEIGHT: f32 = 1.87;

pub enum CompareEvent {
    /// The base was cleared, so there is nothing left to compare.
    Close,
}

pub struct CompareView {
    repo: Entity<RepoState>,
    from: CompareEnd,
    to: CompareEnd,
    mode: CompareMode,
    /// The user's choice among several common ancestors.
    base: Option<String>,
    content: Load<Arc<Comparison>>,
    /// Added and removed lines of all files.
    totals: (u32, u32),
    filter: Entity<InputState>,
    /// Files matching the filter; `None` while there is no filter.
    matches: Option<Arc<Vec<usize>>>,
    filter_generation: u64,
    /// The repository changed since the last load.
    outdated: bool,
    selected: Option<String>,
    diff: Entity<DiffPane>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CompareEvent> for CompareView {}

impl CompareView {
    pub fn new(
        repo: Entity<RepoState>,
        from: CompareEnd,
        to: CompareEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("app.compare.filter"))
                .clean_on_escape()
        });
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly().walks().fills());
        let subscriptions = vec![
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                let changed =
                    matches!(event, RepoEvent::Refs) || matches!(event, RepoEvent::Status) && this.is_local();
                if changed {
                    // Loaded when it is drawn, which never happens for one kept for going back
                    this.outdated = true;
                    cx.notify();
                }
            }),
            cx.subscribe(&diff, |this, _, event: &DiffPaneEvent, cx| match event {
                DiffPaneEvent::Leave { forward } => this.walk(*forward, cx),
                DiffPaneEvent::Looked | DiffPaneEvent::Commit(_) => {}
            }),
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.apply_filter(cx);
                }
            }),
        ];
        let mut this = Self {
            repo,
            from,
            to,
            mode: CompareMode::Contents,
            base: None,
            content: Load::default(),
            totals: (0, 0),
            filter,
            matches: None,
            filter_generation: 0,
            outdated: false,
            selected: None,
            diff,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            _subscriptions: subscriptions,
        };
        this.load(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// Finds in the diff while that has the keyboard, otherwise among the files.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff.read(cx).has_focus(window, cx) {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        } else {
            self.filter.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn is_local(&self) -> bool {
        [&self.from, &self.to]
            .iter()
            .any(|end| !matches!(end.side, CompareSide::Revision { .. }))
    }

    /// Only the last commit, the index and the folder are involved: there is one history, so nothing ever parted.
    fn is_one_history(&self) -> bool {
        [&self.from, &self.to]
            .iter()
            .all(|end| !matches!(end.side, CompareSide::Revision { .. }))
    }

    /// Another question or other sides: the old answer must not stay on screen under a new title.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.content.clear();
        self.matches = None;
        self.diff.update(cx, |diff, cx| diff.show(None, cx));
        self.load(cx);
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let generation = self.content.begin();
        let repo = self.repo.read(cx).repo.clone();
        let (from, to) = (self.from.side.clone(), self.to.side.clone());
        let (mode, base) = (self.mode, self.base.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let comparison = repo.compare(&from, &to, mode, base.as_deref())?;
                    let totals = totals(&comparison);
                    Ok((Arc::new(comparison), totals))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let totals = result.as_ref().map(|(_, totals)| *totals).unwrap_or_default();
                if !this
                    .content
                    .finish(generation, result.map(|(comparison, _)| comparison))
                {
                    return;
                }
                this.totals = totals;
                if this.content.error.is_some() {
                    // For example a deleted branch; what it once contained would be misleading
                    this.content.value = None;
                }
                this.apply_filter(cx);
                this.keep_selection(cx);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.content.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_generation += 1;
        let generation = self.filter_generation;
        let text = self.filter.read(cx).value().trim().to_lowercase();
        let Some(content) = self.content.value.clone().filter(|_| !text.is_empty()) else {
            self.matches = None;
            cx.notify();
            return;
        };
        cx.spawn(async move |this, cx| {
            let matches = cx
                .background_spawn(async move {
                    let contains = |path: &String| path.to_lowercase().contains(&text);
                    let files = content.files.iter().enumerate();
                    files
                        .filter(|(_, file)| {
                            contains(&file.path) || file.old_path.as_ref().is_some_and(contains)
                        })
                        .map(|(ix, _)| ix)
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.filter_generation == generation {
                    this.matches = Some(Arc::new(matches));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn row_count(&self) -> usize {
        match (&self.matches, &self.content.value) {
            (Some(matches), _) => matches.len(),
            (None, Some(content)) => content.files.len(),
            _ => 0,
        }
    }

    fn file_ix(&self, row: usize) -> Option<usize> {
        self.matches
            .as_ref()
            .map_or(Some(row), |matches| matches.get(row).copied())
    }

    fn selected_row(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        let files = &self.content.value.as_ref()?.files;
        (0..self.row_count()).find(|row| {
            self.file_ix(*row)
                .and_then(|ix| files.get(ix))
                .is_some_and(|file| file.path == *selected)
        })
    }

    /// After a refresh the same file stays open; otherwise the first one opens.
    fn keep_selection(&mut self, cx: &mut Context<Self>) {
        let Some(content) = self.content.value.clone() else {
            self.diff.update(cx, |diff, cx| diff.show(None, cx));
            return;
        };
        let known = |path: &String| content.files.iter().any(|file| file.path == *path);
        if !self.selected.as_ref().is_some_and(known) {
            self.selected = content.files.first().map(|file| file.path.clone());
        }
        self.show_selected(cx);
    }

    fn show_selected(&mut self, cx: &mut Context<Self>) {
        let source = self
            .content
            .value
            .as_ref()
            .and_then(|content| content.source.clone());
        let target = source
            .zip(self.selected.clone())
            .map(|(source, path)| DiffTarget { source, path });
        self.diff.update(cx, |diff, cx| diff.show(target, cx));
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let content = self.content.value.clone();
        let file = self.file_ix(row).and_then(|ix| content.as_ref()?.files.get(ix));
        if let Some(file) = file {
            self.selected = Some(file.path.clone());
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            self.show_selected(cx);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let row = match self.selected_row() {
            Some(row) if forward => row + 1,
            Some(row) => row.saturating_sub(1),
            None => 0,
        };
        self.select_row(row, cx);
    }

    /// Goes to the first or last row.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.row_count();
        if count > 0 {
            self.select_row(if last { count - 1 } else { 0 }, cx);
        }
    }

    pub fn diff(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    fn walk(&mut self, forward: bool, cx: &mut Context<Self>) {
        let row = self.selected_row();
        let last = self.row_count().saturating_sub(1);
        if row.is_some_and(|row| if forward { row < last } else { row > 0 }) {
            self.diff.update(cx, |diff, _| diff.arrive(forward));
            self.step(forward, cx);
        }
    }

    #[cfg(test)]
    pub fn changed_lines(&self, cx: &App) -> Vec<String> {
        self.diff.read(cx).changed_lines()
    }

    pub fn preview(&self) -> Option<PreviewList> {
        let content = self.content.value.clone()?;
        let (source, matches) = (content.source.clone()?, self.matches.clone());
        Some(PreviewList::Files(Items {
            count: self.row_count(),
            ix: self.selected_row()?,
            get: Rc::new(move |row| {
                let ix = matches
                    .as_ref()
                    .map_or(Some(row), |matches| matches.get(row).copied())?;
                Some(PreviewFile::new(source.clone(), content.files.get(ix)?))
            }),
        }))
    }

    pub fn ends(&self) -> (CompareEnd, CompareEnd) {
        (self.from.clone(), self.to.clone())
    }

    fn swap(&mut self, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.from, &mut self.to);
        self.restart(cx);
    }

    fn set_mode(&mut self, mode: CompareMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            self.base = None;
            self.restart(cx);
        }
    }

    fn choose_base(&mut self, id: String, cx: &mut Context<Self>) {
        self.base = Some(id);
        self.restart(cx);
    }

    fn render_end(
        &self,
        id: &'static str,
        end: &CompareEnd,
        commit: Option<&String>,
        cx: &App,
    ) -> AnyElement {
        let commit = commit
            .map(|id| format::short_id(id).to_owned())
            .unwrap_or_default();
        let known = commit == end.label;
        h_flex()
            .id(id)
            .test_support()
            .aria_label(format!("{} {commit}", end.label))
            .min_w_0()
            .gap_2()
            .child(div().min_w_0().truncate().font_medium().child(end.label.clone()))
            .when(!known && !commit.is_empty(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(commit),
                )
            })
            .into_any_element()
    }

    /// Between two versions the commits are of interest as well as the files.
    fn render_notes_button(&self) -> Option<Button> {
        let (CompareSide::Revision { name: from }, CompareSide::Revision { name: to }) =
            (&self.from.side, &self.to.side)
        else {
            return None;
        };
        let (repo, from, to) = (self.repo.clone(), from.clone(), to.clone());
        let label = t!("recap.release.title");
        let button = common::icon_button("compare-release-notes", IconName::ScrollText, label);
        Some(button.on_click(move |_, window, cx| {
            release_notes::open(&repo, Some(from.clone()), Some(to.clone()), window, cx);
        }))
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let content = self.content.value.clone();
        let muted = cx.theme().muted_foreground;
        let commits = content
            .as_ref()
            .map(|content| (content.from.clone(), content.to.clone()))
            .unwrap_or_default();
        let mode = |id: &'static str, label: String, mode: CompareMode| {
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .selected(self.mode == mode)
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
        };
        let one_history = self.is_one_history();
        let mut notes = vec![];
        if !one_history {
            notes.push(match self.mode {
                CompareMode::Contents => t!("app.compare.contents_note"),
                CompareMode::SinceBase => t!("app.compare.since_note", name = self.to.label),
            });
        }
        if let Some(content) = &content {
            if !one_history {
                notes.push(t!(
                    "app.compare.apart",
                    from = self.from.label,
                    left = content.only_from,
                    to = self.to.label,
                    right = content.only_to
                ));
                if self.is_local() {
                    notes.push(t!("app.compare.head"));
                }
            }
            if let Some(base) = &content.base {
                notes.push(t!("app.compare.ancestor", id = format::short_id(base)));
            }
            if content.shallow && !one_history {
                notes.push(t!("app.compare.shallow"));
            }
            if content.untracked > 0 {
                notes.push(t!("app.compare.untracked", count = content.untracked));
            }
        }
        let notes: SharedString = notes.join(" ").into();
        let (additions, deletions) = self.totals;
        v_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.render_end("compare-from", &self.from, commits.0.as_ref(), cx))
                    .child(Icon::new(IconName::ArrowRight).small().text_color(muted))
                    .child(self.render_end("compare-to", &self.to, commits.1.as_ref(), cx))
                    .child(div().flex_1())
                    .children(self.render_notes_button())
                    .when(
                        missing::can_compare(&self.from, &self.to) && !one_history,
                        |this| {
                            this.child(
                                Button::new("compare-missing")
                                    .small()
                                    .ghost()
                                    .label(t!("merge_traps.missing.compare"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let (from, to) = this.ends();
                                        missing::open(&this.repo, to, from, window, cx);
                                    })),
                            )
                        },
                    )
                    .child(
                        common::icon_button("compare-swap", IconName::Replace, t!("app.compare.swap"))
                            .label(t!("app.compare.swap"))
                            .on_click(cx.listener(|this, _, _, cx| this.swap(cx))),
                    )
                    .child(
                        common::icon_button("compare-clear", IconName::Close, t!("app.compare.clear"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                commands::set_compare_base(&this.repo, None, cx);
                                cx.emit(CompareEvent::Close);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .when(!one_history, |this| {
                        this.child(mode(
                            "compare-contents",
                            t!("app.compare.contents"),
                            CompareMode::Contents,
                        ))
                        .child(mode(
                            "compare-since",
                            t!("app.compare.since", name = self.to.label),
                            CompareMode::SinceBase,
                        ))
                    })
                    .child(div().flex_1())
                    .when_some(content, |this, content| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(t!("app.common.file_count", count = content.files.len())),
                        )
                        .child(common::counts(additions, deletions, cx))
                    }),
            )
            .when(!notes.is_empty(), |this| {
                this.child(
                    div()
                        .id("compare-notes")
                        .test_support()
                        .aria_label(notes.clone())
                        .text_xs()
                        .text_color(muted)
                        .child(notes),
                )
            })
            .into_any_element()
    }

    /// Why there is nothing to list, or the choice that has to be made first.
    fn render_undecided(&self, content: &Comparison, cx: &mut Context<Self>) -> AnyElement {
        if content.bases.is_empty() {
            return div()
                .id("compare-no-base")
                .test_support()
                .size_full()
                .child(common::empty(
                    IconName::GitBranch,
                    t!("app.compare.no_base_title"),
                    if content.shallow {
                        t!("app.compare.no_base_shallow")
                    } else {
                        t!("app.compare.no_base_hint")
                    },
                    cx,
                ))
                .into_any_element();
        }
        v_flex()
            .id("compare-bases")
            .test_support()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .text_sm()
            .child(div().max_w(rems(30.)).child(t!("app.compare.choose_base")))
            .children(content.bases.iter().enumerate().map(|(ix, id)| {
                let subject = self.repo.read(cx).history.value.as_ref().and_then(|list| {
                    let ix = list.position(id)?;
                    Some(list.row(ix)?.subject().to_owned())
                });
                let id = id.clone();
                Button::new(("compare-base", ix))
                    .label(format!(
                        "{} {}",
                        format::short_id(&id),
                        subject.unwrap_or_default()
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| this.choose_base(id.clone(), cx)))
            }))
            .into_any_element()
    }

    fn render_files(&self, content: Arc<Comparison>, cx: &mut Context<Self>) -> AnyElement {
        let count = self.row_count();
        if count == 0 {
            return common::empty(IconName::Search, t!("app.compare.no_match"), "", cx);
        }
        let (matches, selected) = (self.matches.clone(), self.selected.clone());
        let owner = cx.entity().downgrade();
        let glide = self.glide.clone();
        let list = uniform_list("compare-files", count, move |range, _, cx| {
            range
                .filter_map(|row| {
                    let ix = matches
                        .as_ref()
                        .map_or(Some(row), |matches| matches.get(row).copied())?;
                    let file = content.files.get(ix)?;
                    let active = selected.as_ref() == Some(&file.path);
                    let owner = owner.clone();
                    Some(
                        h_flex()
                            .id(SharedString::from(format!("compared:{}", file.path)))
                            .test_support()
                            .role(gpui_kit::Role::ListItem)
                            .aria_label(file.path.clone())
                            .aria_selected(active)
                            .relative()
                            .h(rems(ROW_HEIGHT))
                            .w_full()
                            .px_3()
                            .gap_2()
                            .text_sm()
                            .when(active, |this| this.bg(common::selection(cx)))
                            .when(!active, |this| this.child(glide.row(row.into())))
                            .child(common::change_badge(file.kind, cx))
                            .child(common::path_label(&file.path, cx))
                            .child(common::line_counts(file, cx))
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.focus.focus(window, cx);
                                    this.select_row(row, cx);
                                });
                            }),
                    )
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll);
        self.glide.behind(list, px(0.), cx).into_any_element()
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(content) = self.content.value.clone() else {
            if let Some(error) = self.content.error.clone() {
                let owner = cx.entity().downgrade();
                return common::error(
                    "compare-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            // An ancestor chosen before a branch moved is chosen again
                            this.base = None;
                            this.restart(cx);
                        });
                    },
                    window,
                    cx,
                );
            }
            return if self.content.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        if content.source.is_none() {
            return self.render_undecided(&content, cx);
        }
        if content.files.is_empty() {
            return common::empty(
                IconName::Check,
                t!("app.compare.same_title"),
                t!("app.compare.no_difference"),
                cx,
            );
        }
        h_resizable("compare-split")
            .on_resize(common::Split::Compare.keep())
            .child(
                resizable_panel()
                    .size(common::Split::Compare.size(px(settings(cx).files_width), cx))
                    .size_range(px(240.)..px(640.))
                    .child(
                        v_flex()
                            .size_full()
                            .child(
                                div().flex_none().p_2().child(
                                    Input::new(&self.filter)
                                        .id("compare-filter")
                                        .small()
                                        .cleanable(true)
                                        .aria_label(t!("app.compare.filter")),
                                ),
                            )
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .child(self.render_files(content, cx))
                                    .child(Scrollbar::vertical(&self.scroll)),
                            ),
                    ),
            )
            .child(
                resizable_panel()
                    .size_range(px(300.)..px(10_000.))
                    .child(self.diff.clone()),
            )
            .into_any_element()
    }
}

fn totals(comparison: &Comparison) -> (u32, u32) {
    comparison
        .files
        .iter()
        .fold((0, 0), |(additions, deletions): (u32, u32), file| {
            (
                additions.saturating_add(file.additions.unwrap_or(0)),
                deletions.saturating_add(file.deletions.unwrap_or(0)),
            )
        })
}

/// Reminds of the chosen base on every page until it is cleared.
pub fn base_bar(repo: &Entity<RepoState>, cx: &App) -> Option<AnyElement> {
    let base = repo.read(cx).compare_base.clone()?;
    let with = |id: &'static str, other: CompareEnd| {
        let (repo, base) = (repo.clone(), base.clone());
        Button::new(id)
            .xsmall()
            .label(t!("app.compare.with", name = other.label))
            .on_click(move |_, _, cx| commands::compare(&repo, base.clone(), other.clone(), cx))
    };
    let title: SharedString = t!("app.compare.base", name = base.label).into();
    Some(
        h_flex()
            .id("compare-bar")
            .test_support()
            .aria_label(title.clone())
            .h_8()
            .flex_none()
            .px_3()
            .gap_2()
            .mx_2()
            .mb_2()
            .rounded(cx.theme().radius_lg)
            .bg(cx.theme().foreground.opacity(0.06))
            .text_xs()
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.5))
                    .truncate()
                    .font_medium()
                    .child(title),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("app.compare.base_hint")),
            )
            .child(with("compare-with-worktree", CompareEnd::worktree()))
            .child(with("compare-with-index", CompareEnd::index()))
            .child(
                common::icon_button("compare-bar-clear", IconName::Close, t!("app.compare.clear"))
                    .xsmall()
                    .on_click(|_, window, cx| perform(&registry::COMPARE_CLEAR, None, window, cx)),
            )
            .into_any_element(),
    )
}

impl Render for CompareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.outdated) {
            self.load(cx);
            if self.is_local() {
                self.diff.update(cx, |diff, cx| diff.reload(cx));
            }
        }
        v_flex()
            .id("compare-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.jump(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.jump(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                list::preview(&registry::PREVIEW, None, &this.focus, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Activate, window, cx| {
                this.diff.update(cx, |diff, cx| diff.focus(window, cx));
            }))
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().child(self.render_body(window, cx)))
    }
}
