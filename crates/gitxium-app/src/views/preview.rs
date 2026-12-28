//! Quick preview: the selected file or commit in a large overlay, without leaving the list.
//!
//! The list below keeps its selection and scroll position; moving to the next object only happens in here.

use std::{rc::Rc, sync::Arc};

use gitxium_core::{
    Repository, Result,
    content::{ContentSource, is_missing_object},
    model::{ChangeKind, CommitDetail, DiffSource, FileChange},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, FocusTrapElement as _, Selectable as _, Sizable as _,
        StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        list::ListItem,
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{
    common,
    content_pane::{self, ContentPane, ContentRequest},
    diff_pane::{DiffPane, DiffTarget},
};
use crate::{
    actions::{
        Activate, ClosePreview, Dismiss, PREVIEW_CONTEXT, SelectFirst, SelectLast, SelectNext,
        SelectPrevious, keymap, registry,
    },
    format,
    icons::IconName,
    state::{Load, RepoEvent, RepoState, repo::SLOW_AFTER},
};

/// A changed file and where the change is.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewFile {
    pub source: DiffSource,
    pub path: String,
    pub old_path: Option<String>,
    pub kind: ChangeKind,
}

impl PreviewFile {
    pub fn new(source: DiffSource, change: &FileChange) -> Self {
        Self {
            source,
            path: change.path.clone(),
            old_path: change.old_path.clone(),
            kind: change.kind,
        }
    }

    fn is_live(&self) -> bool {
        !matches!(self.source, DiffSource::Commit { .. } | DiffSource::Range { .. })
    }
}

/// A list the preview walks through. Items are looked up one by one: copying a list of 50,000 files would be felt.
pub struct Items<T> {
    pub count: usize,
    pub ix: usize,
    pub get: Rc<dyn Fn(usize) -> Option<T>>,
}

impl<T> Clone for Items<T> {
    fn clone(&self) -> Self {
        Self {
            get: self.get.clone(),
            ..*self
        }
    }
}

impl PreviewList {
    pub fn of_files(source: DiffSource, files: Vec<FileChange>) -> Self {
        Self::Files(Items {
            count: files.len(),
            ix: 0,
            get: Rc::new(move |ix| Some(PreviewFile::new(source.clone(), files.get(ix)?))),
        })
    }

    pub fn starts_at(&self, path: &str) -> bool {
        match self {
            Self::Files(items) => (items.get)(items.ix).is_some_and(|file| file.path == path),
            _ => false,
        }
    }
}

impl<T: Clone + 'static> Items<T> {
    pub fn one(item: T) -> Self {
        Self {
            count: 1,
            ix: 0,
            get: Rc::new(move |_| Some(item.clone())),
        }
    }

    fn current(&self) -> Option<T> {
        (self.get)(self.ix)
    }

    /// Returns whether there was another one.
    fn step(&mut self, forward: bool) -> bool {
        let next = if forward {
            Some(self.ix + 1).filter(|ix| *ix < self.count)
        } else {
            self.ix.checked_sub(1)
        };
        self.ix = next.unwrap_or(self.ix);
        next.is_some()
    }

    /// Goes to the first or last one. Returns whether that is another one.
    fn jump(&mut self, last: bool) -> bool {
        let ix = if last { self.count.saturating_sub(1) } else { 0 };
        std::mem::replace(&mut self.ix, ix) != ix
    }
}

/// What to preview.
#[derive(Clone)]
pub enum PreviewList {
    Files(Items<PreviewFile>),
    /// Commit IDs.
    Commits(Items<String>),
    Stash(String),
}

/// A commit with its files, or a stash with its untracked files as well.
struct CommitFiles {
    detail: CommitDetail,
    files: Vec<PreviewFile>,
}

struct CommitPage {
    id: String,
    stash: bool,
    /// Which parent a merge is compared with.
    parent: usize,
    loaded: Load<Arc<CommitFiles>>,
    /// The file being looked at; `None` shows the commit itself.
    file: Option<usize>,
}

pub enum PreviewEvent {
    Close,
}

pub struct QuickPreview {
    repo: Entity<RepoState>,
    list: PreviewList,
    commit: Option<CommitPage>,
    show_diff: bool,
    content: Entity<ContentPane>,
    /// The version before the change, only for comparing images.
    before: Entity<ContentPane>,
    diff: Entity<DiffPane>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PreviewEvent> for QuickPreview {}

impl QuickPreview {
    pub fn new(repo: Entity<RepoState>, list: PreviewList, cx: &mut Context<Self>) -> Self {
        let content = cx.new(|cx| ContentPane::new(repo.clone(), cx));
        let before = cx.new(|cx| ContentPane::new(repo.clone(), cx));
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly().offline());
        let subscriptions = vec![
            // Only the loaded content tells whether this is an image
            cx.observe(&content, |this, _, cx| this.show_current(cx)),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                if matches!(event, RepoEvent::Status) && this.file().is_some_and(|file| file.is_live()) {
                    this.content.update(cx, |pane, cx| pane.reload(cx));
                    this.diff.update(cx, |pane, cx| pane.reload(cx));
                }
            }),
        ];
        let mut this = Self {
            repo,
            list,
            commit: None,
            show_diff: false,
            content,
            before,
            diff,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.open_item(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// Finds in what is on show: the text or the diff.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff.read(cx).target().is_some() {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        } else {
            let back = self.focus.clone();
            self.content
                .update(cx, |content, cx| content.search(back, window, cx));
        }
    }

    fn file(&self) -> Option<PreviewFile> {
        match (&self.list, &self.commit) {
            (PreviewList::Files(items), _) => items.current(),
            (_, Some(page)) => page.loaded.value.as_ref()?.files.get(page.file?).cloned(),
            _ => None,
        }
    }

    /// Starts over with the current object of the list.
    fn open_item(&mut self, cx: &mut Context<Self>) {
        let commit = match &self.list {
            PreviewList::Files(_) => None,
            PreviewList::Commits(items) => items.current().map(|id| (id, false)),
            PreviewList::Stash(id) => Some((id.clone(), true)),
        };
        self.commit = commit.map(|(id, stash)| CommitPage {
            id,
            stash,
            parent: 0,
            loaded: Load::default(),
            file: None,
        });
        self.load_commit(cx);
        self.show_current(cx);
        cx.notify();
    }

    fn load_commit(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &mut self.commit else {
            return;
        };
        page.loaded.clear();
        page.file = None;
        let generation = page.loaded.begin();
        let (id, stash, parent) = (page.id.clone(), page.stash, page.parent);
        let repo = self.repo.read(cx).repo.offline();
        let shown = (id.clone(), parent);
        let finish = move |this: &mut Self, act: &mut dyn FnMut(&mut CommitPage) -> bool| {
            let page = this
                .commit
                .as_mut()
                .filter(|page| (&page.id, page.parent) == (&shown.0, shown.1));
            page.is_some_and(act)
        };
        let mark = finish.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { read_commit(&repo, &id, stash, parent).map(Arc::new) })
                .await;
            let mut result = Some(result);
            let _ = this.update(cx, |this, cx| {
                if finish(this, &mut |page| {
                    result
                        .take()
                        .is_some_and(|result| page.loaded.finish(generation, result))
                }) {
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if mark(this, &mut |page| page.loaded.mark_slow(generation)) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Points the panes at the current file. Panes that already show it do nothing.
    fn show_current(&mut self, cx: &mut Context<Self>) {
        let file = self.file();
        let request = file.clone().map(|file| ContentRequest::Change {
            source: file.source,
            path: file.path,
            old_path: file.old_path,
        });
        self.content.update(cx, |pane, cx| pane.show(request, cx));
        let compared = file.filter(|file| self.show_diff && file.kind != ChangeKind::Conflicted);
        let is_image = self.content.read(cx).is_image();
        let before = compared
            .clone()
            .filter(|_| is_image)
            .map(|file| ContentRequest::Before {
                source: file.source,
                path: file.path,
                old_path: file.old_path,
            });
        self.before.update(cx, |pane, cx| pane.show(before, cx));
        let target = compared.filter(|_| !is_image).map(|file| DiffTarget {
            source: file.source,
            path: file.path,
        });
        self.diff.update(cx, |pane, cx| pane.show(target, cx));
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.commit
            && let Some(file) = page.file
        {
            let count = page.loaded.value.as_ref().map_or(0, |loaded| loaded.files.len());
            let next = if forward {
                (file + 1).min(count.saturating_sub(1))
            } else {
                file.saturating_sub(1)
            };
            self.open_file(next, cx);
            return;
        }
        let moved = match &mut self.list {
            PreviewList::Files(items) => items.step(forward),
            PreviewList::Commits(items) => items.step(forward),
            PreviewList::Stash(_) => false,
        };
        if moved {
            self.open_item(cx);
        }
    }

    /// Goes to the first or last file or commit.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        if let Some(page) = &self.commit
            && page.file.is_some()
        {
            let count = page.loaded.value.as_ref().map_or(0, |loaded| loaded.files.len());
            self.open_file(if last { count.saturating_sub(1) } else { 0 }, cx);
            return;
        }
        let moved = match &mut self.list {
            PreviewList::Files(items) => items.jump(last),
            PreviewList::Commits(items) => items.jump(last),
            PreviewList::Stash(_) => false,
        };
        if moved {
            self.open_item(cx);
        }
    }

    /// Looks at one file of the shown commit.
    fn open_file(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.commit
            && page
                .loaded
                .value
                .as_ref()
                .is_some_and(|loaded| ix < loaded.files.len())
        {
            page.file = Some(ix);
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            self.show_current(cx);
        }
    }

    /// Returns whether there was a file to leave.
    fn back_to_commit(&mut self, cx: &mut Context<Self>) -> bool {
        let left = self
            .commit
            .as_mut()
            .is_some_and(|page| page.file.take().is_some());
        if left {
            self.show_current(cx);
        }
        left
    }

    fn set_diff(&mut self, show_diff: bool, cx: &mut Context<Self>) {
        self.show_diff = show_diff;
        self.show_current(cx);
    }

    fn next_parent(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.commit
            && let Some(loaded) = &page.loaded.value
        {
            page.parent = (page.parent + 1) % loaded.detail.parents.len().max(1);
            self.load_commit(cx);
            self.show_current(cx);
        }
    }

    /// `path · source · n/m`
    fn title(&self, cx: &App) -> String {
        let place = |ix: usize, count: usize| format!("{}/{count}", ix + 1);
        let Some(file) = self.file() else {
            let Some(page) = &self.commit else {
                return String::new();
            };
            let subject = page.loaded.value.as_ref().map(|loaded| subject(&loaded.detail));
            let mut parts: Vec<String> = subject.into_iter().collect();
            parts.push(format::short_id(&page.id).to_owned());
            if let PreviewList::Commits(items) = &self.list {
                parts.push(place(items.ix, items.count));
            }
            return parts.join(" · ");
        };
        let place = match (&self.list, &self.commit) {
            (PreviewList::Files(items), _) => place(items.ix, items.count),
            (_, Some(page)) => place(
                page.file.unwrap_or(0),
                page.loaded.value.as_ref().map_or(0, |loaded| loaded.files.len()),
            ),
            _ => String::new(),
        };
        // A deleted file is shown as it was before, which is another place than the change itself
        let source = match self.content.read(cx).source() {
            Some(source) => source_name(source),
            None => source_name(&match &file.source {
                DiffSource::Staged => ContentSource::Index,
                DiffSource::Unstaged | DiffSource::Worktree => ContentSource::Worktree,
                DiffSource::Commit { id }
                | DiffSource::Range { to: id, .. }
                | DiffSource::Restoring { id } => ContentSource::Commit { id: id.clone() },
                DiffSource::Local {
                    commit: Some(id),
                    reverse: true,
                    ..
                } => ContentSource::Commit { id: id.clone() },
                DiffSource::Local { staged, reverse, .. } if *staged || *reverse => ContentSource::Index,
                DiffSource::Local { .. } => ContentSource::Worktree,
            }),
        };
        [file.path, source, place].join(" · ")
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let title: SharedString = self.title(cx).into();
        let file = self.file();
        let in_commit = self.commit.as_ref().is_some_and(|page| page.file.is_some());
        let conflicted = file
            .as_ref()
            .is_some_and(|file| file.kind == ChangeKind::Conflicted);
        let parents = self.commit.as_ref().and_then(|page| {
            let count = page.loaded.value.as_ref()?.detail.parents.len();
            (count > 1 && !page.stash && page.file.is_none()).then_some(page.parent + 1)
        });
        let tab = |id: &'static str, label: String, diff: bool| {
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .selected(self.show_diff == diff)
                .disabled(diff && conflicted)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_diff(diff, cx);
                    this.focus(window, cx);
                }))
        };
        let step = |id: &'static str, icon: IconName, label: String, forward: bool| {
            common::icon_button(id, icon, label).on_click(cx.listener(move |this, _, window, cx| {
                this.step(forward, cx);
                this.focus(window, cx);
            }))
        };
        h_flex()
            .h_10()
            .flex_none()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(in_commit, |this| {
                this.child(
                    common::icon_button(
                        "preview-back",
                        IconName::ArrowLeft,
                        t!("app.preview.back_to_commit"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.back_to_commit(cx);
                        this.focus(window, cx);
                    })),
                )
            })
            .child(
                div()
                    .id("preview-title")
                    .test_support()
                    .aria_label(title.clone())
                    .flex_1()
                    .min_w_0()
                    .pl_1()
                    .truncate()
                    .text_sm()
                    .font_medium()
                    .child(title),
            )
            .when_some(parents, |this, number| {
                this.child(
                    Button::new("preview-parent")
                        .small()
                        .ghost()
                        .label(t!("app.preview.parent", number = number))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.next_parent(cx);
                            this.focus(window, cx);
                        })),
                )
            })
            .when(file.is_some(), |this| {
                this.child(tab("preview-content", t!("app.preview.content"), false))
                    .child(tab("preview-diff", t!("app.preview.diff"), true))
            })
            .child(step(
                "preview-previous",
                IconName::ArrowUp,
                t!("app.preview.previous"),
                false,
            ))
            .child(step(
                "preview-next",
                IconName::ArrowDown,
                t!("app.preview.next"),
                true,
            ))
            .child(
                common::icon_button("preview-close", IconName::Close, t!("app.preview.close"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Close))),
            )
            .into_any_element()
    }

    fn render_file(&self, file: &PreviewFile, cx: &mut Context<Self>) -> AnyElement {
        if file.kind == ChangeKind::Conflicted {
            return v_flex()
                .size_full()
                .child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .bg(cx.theme().muted)
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("app.preview.conflict")),
                )
                .child(div().flex_1().min_h_0().child(self.content.clone()))
                .into_any_element();
        }
        if !self.show_diff {
            return self.content.clone().into_any_element();
        }
        if !self.content.read(cx).is_image() {
            return self.diff.clone().into_any_element();
        }
        let side = |label: String, pane: &Entity<ContentPane>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(div().flex_1().min_h_0().child(pane.clone()))
        };
        // The content of a deleted file already is the version before the change
        let deleted = file.kind == ChangeKind::Deleted;
        h_flex()
            .size_full()
            .child(side(t!("app.preview.before"), &self.before))
            .when(!deleted, |this| {
                this.child(side(t!("app.preview.after"), &self.content))
            })
            .into_any_element()
    }

    fn render_commit(&self, loaded: Arc<CommitFiles>, cx: &mut Context<Self>) -> AnyElement {
        let detail = &loaded.detail;
        let muted = cx.theme().muted_foreground;
        let count = loaded.files.len();
        let owner = cx.entity().downgrade();
        let files = loaded.clone();
        v_flex()
            .id("preview-commit")
            .test_support()
            .size_full()
            .child(
                v_flex()
                    .id("preview-message")
                    .flex_none()
                    .max_h(gpui_kit::relative(0.5))
                    .overflow_y_scroll()
                    .p_4()
                    .gap_2()
                    .child(div().font_semibold().child(subject(detail)))
                    .child(div().text_xs().text_color(muted).child(format!(
                        "{}  {} · {}",
                        detail.author.name,
                        detail.author.email,
                        format::date_time(detail.author.time)
                    )))
                    .when(!detail.body.trim().is_empty(), |this| {
                        this.child(div().text_sm().child(detail.body.trim().to_owned()))
                    }),
            )
            .child(
                h_flex()
                    .h_8()
                    .flex_none()
                    .px_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(muted)
                    .child(if count == 0 {
                        t!("app.preview.no_files")
                    } else {
                        format!(
                            "{} · {}",
                            t!("app.common.file_count", count = count),
                            t!("app.preview.files_hint")
                        )
                    }),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list("preview-files", count, move |range, _, cx| {
                            range
                                .map(|ix| {
                                    let file = &files.files[ix];
                                    let owner = owner.clone();
                                    ListItem::new(("preview-file", ix))
                                        .accessibility_label(file.path.clone())
                                        .h(rems(1.87))
                                        .w_full()
                                        .px_4()
                                        .text_sm()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_2()
                                                .child(common::change_badge(file.kind, cx))
                                                .child(common::path_label(&file.path, cx)),
                                        )
                                        .on_click(move |_, window, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.open_file(ix, cx);
                                                this.focus(window, cx);
                                            });
                                        })
                                })
                                .collect::<Vec<_>>()
                        })
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .into_any_element()
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(file) = self.file() {
            return self.render_file(&file, cx);
        }
        let Some(page) = &self.commit else {
            return div().into_any_element();
        };
        if let Some(loaded) = page.loaded.value.clone() {
            return self.render_commit(loaded, cx);
        }
        match &page.loaded.error {
            Some(error) if is_missing_object(error) => content_pane::missing(cx),
            Some(error) => {
                let (error, owner) = (error.clone(), cx.entity().downgrade());
                common::error(
                    "preview-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| this.load_commit(cx));
                    },
                    window,
                    cx,
                )
            }
            None if page.loaded.is_slow() => common::loading_rows(cx),
            None => div().into_any_element(),
        }
    }

    /// Whether a key is meant for the preview and not for a button reached with Tab.
    fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window) || self.diff.read(cx).contains_focus(window, cx)
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let handled = match event.keystroke.key.as_str() {
            "pageup" | "pagedown" => {
                let forward = event.keystroke.key == "pagedown";
                self.content.update(cx, |pane, cx| pane.page(forward, window, cx));
                true
            }
            "home" | "end" if !event.keystroke.modifiers.modified() => {
                let last = event.keystroke.key == "end";
                self.content.update(cx, |pane, cx| pane.scroll_to_end(last, cx));
                true
            }
            "left" | "backspace" => self.back_to_commit(cx),
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }
}

fn subject(detail: &CommitDetail) -> String {
    if detail.subject.is_empty() {
        t!("app.history.no_subject")
    } else {
        detail.subject.clone()
    }
}

pub fn source_name(source: &ContentSource) -> String {
    match source {
        ContentSource::Worktree => t!("app.preview.source_worktree"),
        ContentSource::Index => t!("app.preview.source_index"),
        ContentSource::Commit { id } => format::short_id(id).to_owned(),
    }
}

fn read_commit(repo: &Repository, id: &str, stash: bool, parent: usize) -> Result<CommitFiles> {
    let mut detail = repo.commit_detail(id)?;
    let changes = std::mem::take(&mut detail.files);
    let commit = DiffSource::Commit {
        id: detail.id.clone(),
    };
    let list = |source: &DiffSource, changes: &[FileChange]| -> Vec<PreviewFile> {
        changes
            .iter()
            .map(|change| PreviewFile::new(source.clone(), change))
            .collect()
    };
    let files = match detail.parents.get(parent) {
        Some(from) if parent > 0 => {
            let source = DiffSource::Range {
                from: from.clone(),
                to: detail.id.clone(),
                three_dot: false,
            };
            list(&source, &repo.changed_files(&source)?)
        }
        _ => {
            let mut files = list(&commit, &changes);
            // Git keeps the untracked files of a stash in a third parent of its own
            if let Some(untracked) = detail.parents.get(2).filter(|_| stash) {
                let source = DiffSource::Commit {
                    id: untracked.clone(),
                };
                files.extend(list(&source, &repo.changed_files(&source)?));
            }
            files
        }
    };
    Ok(CommitFiles { detail, files })
}

impl Render for QuickPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title: SharedString = self.title(cx).into();
        let theme = cx.theme();
        let (scrim, background, border) = (theme.overlay, theme.background, theme.border);
        let radius = theme.radius_lg;
        div()
            .id("preview-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .p_4()
            .bg(scrim)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Close)))
            .child(
                v_flex()
                    .id("quick-preview")
                    .test_support()
                    .role(gpui_kit::Role::Dialog)
                    .aria_label(title)
                    .key_context(PREVIEW_CONTEXT)
                    .occlude()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.jump(false, cx)))
                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.jump(true, cx)))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
                    .on_action(cx.listener(|this, _: &Activate, window, cx| {
                        let on_commit = this.commit.as_ref().is_some_and(|page| page.file.is_none());
                        if on_commit && this.owns_focus(window, cx) {
                            this.open_file(0, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
                    .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(PreviewEvent::Close)))
                    .on_action(cx.listener(|this, _: &ClosePreview, window, cx| {
                        if this.owns_focus(window, cx) {
                            // Still held since it opened the preview
                            if !keymap::is_repeat(&registry::PREVIEW, cx) {
                                cx.emit(PreviewEvent::Close);
                            }
                        } else {
                            cx.propagate();
                        }
                    }))
                    .on_key_down(cx.listener(Self::on_key))
                    .size_full()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .bg(background)
                    .shadow_lg()
                    .overflow_hidden()
                    .child(self.render_header(cx))
                    .child(div().flex_1().min_h_0().child(self.render_body(window, cx)))
                    .focus_trap("quick-preview", &self.focus),
            )
    }
}
