//! Information about one commit and its files.

use std::{collections::HashSet, rc::Rc, sync::Arc};

use gitxium_core::{
    containing::ContainingRef,
    model::{CommitDetail, DiffSource, FileChange},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, Modifiers, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, PopupMenu, ShowContextMenu},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{
    common,
    glide::Glide,
    list::{self, RowAnchor},
    preview::{Items, PreviewFile, PreviewList},
    selection::{self, Selection},
};
use crate::{
    actions::{
        Activate, ExtendFirst, ExtendLast, ExtendNext, ExtendPrevious, LIST_CONTEXT, QuickPreview,
        SelectFirst, SelectLast, SelectNext, SelectPrevious, items, perform, registry,
        target::{FileSource, Files, Object, Target},
    },
    commands::{custom_items, open_clicked},
    format,
    icons::IconName,
    state::{Load, RepoState, repo::SLOW_AFTER},
    views::signature::SignatureView,
};

/// Branches and tags shown of those that contain a commit; an old one is in thousands.
const MAX_CONTAINING: usize = 60;

impl selection::Row for String {
    type Id = Self;

    fn id(&self) -> &Self {
        self
    }
}

pub enum CommitDetailEvent {
    OpenFile {
        commit: String,
        path: String,
    },
    SelectCommit(String),
    /// The keyboard goes on into the diff.
    EnterDiff,
}

pub struct CommitDetailView {
    repo: Entity<RepoState>,
    id: Option<String>,
    detail: Load<Arc<CommitDetail>>,
    signature: Entity<SignatureView>,
    /// Branches and tags that contain the commit, once somebody has asked.
    containing: Load<Arc<Vec<ContainingRef>>>,
    containing_cancel: Cancel,
    open_file: Option<String>,
    /// The file the keyboard is on, which need not be open.
    current: Option<String>,
    /// The files commands are about. Going to or opening a file selects that one alone.
    selected: Selection<String>,
    anchor: RowAnchor,
    focus: FocusHandle,
    /// Around message and files.
    whole: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
}

impl EventEmitter<CommitDetailEvent> for CommitDetailView {}

impl CommitDetailView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        Self {
            signature: cx.new(|cx| SignatureView::new(repo.clone(), cx)),
            repo,
            id: None,
            detail: Load::default(),
            containing: Load::default(),
            containing_cancel: Cancel::new(),
            open_file: None,
            current: None,
            selected: Selection::default(),
            anchor: RowAnchor::default(),
            focus: cx.focus_handle().tab_stop(true),
            whole: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
        }
    }

    pub fn show(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.id == id {
            return;
        }
        self.id = id;
        self.open_file = None;
        self.current = None;
        self.selected = Selection::default();
        self.containing_cancel.cancel();
        self.containing.clear();
        // The previous commit stays visible until the next one is ready, so moving with the
        // arrow keys does not flicker; `load` drops results that arrive out of order
        self.load(cx);
        cx.notify();
    }

    pub fn set_open_file(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if let Some(path) = &path {
            self.go_to(path.clone());
        }
        self.open_file = path;
        cx.notify();
    }

    /// Commit and path of the first file, once loaded.
    pub fn first_file(&self) -> Option<(String, String)> {
        let detail = self.detail.value.as_ref()?;
        Some((detail.id.clone(), detail.files.first()?.path.clone()))
    }

    /// The commit that was asked for last, once it is read.
    pub fn ready(&self) -> Option<&CommitDetail> {
        let is_ready = self.id.is_some() && !self.detail.is_loading() && self.detail.error.is_none();
        self.detail.value.as_deref().filter(|_| is_ready)
    }

    pub fn has_failed(&self) -> bool {
        self.detail.error.is_some() && !self.detail.is_loading()
    }

    /// The file to begin with: the one the user is on, otherwise `wanted` or what is likely to be the same file under
    /// an earlier folder, otherwise the first.
    pub fn file_to_open(&self, wanted: Option<&str>) -> Option<String> {
        let files = &self.ready()?.files;
        let find = |is_it: &dyn Fn(&FileChange) -> bool| files.iter().find(|file| is_it(file));
        let current = self.open_file.as_ref().or(self.current.as_ref());
        let name = wanted.map(|path| format::split_path(path).1);
        let found = find(&|file| Some(&file.path) == current)
            .or_else(|| find(&|file| Some(file.path.as_str()) == wanted))
            .or_else(|| find(&|file| Some(format::split_path(&file.path).1) == name))
            .or_else(|| files.first());
        found.map(|file| file.path.clone())
    }

    /// The file below the pointer.
    #[cfg(test)]
    pub fn pointed_file(&self) -> Option<gpui_kit::ElementId> {
        self.glide.target()
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.whole.contains_focused(window, cx)
    }

    /// Gives the keyboard to the files, if there are any.
    pub fn focus_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ready().is_some_and(|detail| !detail.files.is_empty()) {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    /// Puts the keyboard on a file and selects nothing else.
    fn go_to(&mut self, path: String) {
        self.selected.select(path.clone());
        self.current = Some(path);
    }

    /// Several selected files as they are listed.
    fn several(&self) -> Option<Object> {
        let detail = self.detail.value.as_ref()?;
        let files = detail.files.iter();
        let files: Vec<FileChange> = files
            .filter(|file| self.selected.contains(&file.path))
            .cloned()
            .collect();
        let source = FileSource::Commit(detail.id.clone());
        (files.len() > 1).then(|| Object::Files(Files::new(source, files)))
    }

    /// What the menu of a file is about: the whole selection if it belongs to that, otherwise that file alone.
    fn files_at(&self, detail: &CommitDetail, file: &FileChange) -> Object {
        self.several()
            .filter(|_| self.selected.contains(&file.path))
            .unwrap_or_else(|| changed_file(detail, file))
    }

    fn click(&mut self, path: String, modifiers: Modifiers, cx: &mut Context<Self>) {
        let detail = self.detail.value.clone();
        let shown = || {
            let files = detail.iter().flat_map(|detail| &detail.files);
            files.map(|file| file.path.clone()).collect()
        };
        self.selected.click(path.clone(), modifiers, shown, cx);
        self.current = Some(path);
        cx.notify();
    }

    /// Grows or shrinks the range with the keyboard: by one file, or to an end of the list.
    fn extend(&mut self, forward: bool, to_end: bool, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let last = detail.files.len().saturating_sub(1);
        let ix = match self.current_ix() {
            _ if to_end => {
                if forward {
                    last
                } else {
                    0
                }
            }
            Some(ix) if forward => (ix + 1).min(last),
            Some(ix) => ix.saturating_sub(1),
            None => 0,
        };
        if let Some(file) = detail.files.get(ix) {
            self.click(file.path.clone(), Modifiers::shift(), cx);
            self.scroll.scroll_to_item(ix, gpui_kit::ScrollStrategy::Nearest);
        }
    }

    /// The selected files, or the opened or highlighted one, as an object for commands.
    pub fn selection(&self) -> Option<Object> {
        let detail = self.detail.value.as_ref()?;
        let current = Some(&detail.id) == self.id.as_ref();
        if let Some(several) = self.several().filter(|_| current) {
            return Some(several);
        }
        let open = self.open_file.as_ref().or(self.current.as_ref());
        let files = detail.files.iter().filter(|_| current);
        // What is highlighted counts, even when the diff shows another file
        let file = files
            .clone()
            .find(|file| self.selected.contains(&file.path))
            .or_else(|| files.clone().find(|file| Some(&file.path) == open))?;
        Some(changed_file(detail, file))
    }

    /// The files of the commit, starting at the opened one.
    pub fn preview(&self) -> Option<PreviewList> {
        self.preview_of(self.id.as_ref()?, self.open_file.as_ref()?)
    }

    pub fn preview_of(&self, commit: &str, path: &str) -> Option<PreviewList> {
        let detail = self.detail.value.clone().filter(|detail| detail.id == commit)?;
        let ix = detail.files.iter().position(|file| file.path == path)?;
        Some(preview_from(&detail, ix))
    }

    /// The highlighted file.
    fn current_file(&self) -> Option<Object> {
        let detail = self.detail.value.as_ref()?;
        Some(changed_file(detail, detail.files.get(self.current_ix()?)?))
    }

    fn current_ix(&self) -> Option<usize> {
        let current = self.current.as_ref()?;
        let files = &self.detail.value.as_ref()?.files;
        files.iter().position(|file| file.path == *current)
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let next = match (self.current_ix(), forward) {
            (Some(ix), true) => ix + 1,
            (Some(ix), false) => ix.saturating_sub(1),
            (None, _) => 0,
        };
        let files = self.detail.value.as_ref().map(|detail| &detail.files);
        if let Some(file) = files.and_then(|files| files.get(next)) {
            let path = file.path.clone();
            self.go_to(path);
            self.scroll
                .scroll_to_item(next, gpui_kit::ScrollStrategy::Nearest);
            self.open_current(cx);
            cx.notify();
        }
    }

    /// Goes to the first or last file.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let files = self.detail.value.as_ref().map(|detail| &detail.files);
        let ix = files.map_or(0, |files| if last { files.len().saturating_sub(1) } else { 0 });
        if let Some(file) = files.and_then(|files| files.get(ix)) {
            let path = file.path.clone();
            self.go_to(path);
            self.scroll.scroll_to_item(ix, gpui_kit::ScrollStrategy::Nearest);
            self.open_current(cx);
            cx.notify();
        }
    }

    /// Shows the diff of the file the keyboard is on. The keyboard stays in the list.
    fn open_current(&mut self, cx: &mut Context<Self>) {
        if let (Some(detail), Some(path)) = (&self.detail.value, self.current.clone()) {
            cx.emit(CommitDetailEvent::OpenFile {
                commit: detail.id.clone(),
                path,
            });
        }
    }

    /// Moves the opened file up or down.
    /// Whether there is a file after or before the opened one.
    pub fn has_neighbour(&self, forward: bool) -> bool {
        let count = self.detail.value.as_ref().map_or(0, |detail| detail.files.len());
        self.current_ix()
            .is_some_and(|ix| if forward { ix + 1 < count } else { ix > 0 })
    }

    pub fn step_file(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let current = detail
            .files
            .iter()
            .position(|file| Some(&file.path) == self.open_file.as_ref());
        let next = match (current, forward) {
            (None, _) => 0,
            (Some(ix), true) => (ix + 1).min(detail.files.len().saturating_sub(1)),
            (Some(ix), false) => ix.saturating_sub(1),
        };
        self.open_at(&detail, next, cx);
    }

    /// Opens the first or last file instead of the opened one.
    pub fn jump_file(&mut self, last: bool, cx: &mut Context<Self>) {
        if let Some(detail) = self.detail.value.clone() {
            let ix = if last {
                detail.files.len().saturating_sub(1)
            } else {
                0
            };
            self.open_at(&detail, ix, cx);
        }
    }

    fn open_at(&self, detail: &CommitDetail, ix: usize, cx: &mut Context<Self>) {
        if let Some(file) = detail.files.get(ix) {
            self.scroll.scroll_to_item(ix, gpui_kit::ScrollStrategy::Nearest);
            cx.emit(CommitDetailEvent::OpenFile {
                commit: detail.id.clone(),
                path: file.path.clone(),
            });
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.id.clone() else {
            self.detail.clear();
            return;
        };
        let generation = self.detail.begin();
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.commit_detail(&id).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.detail.finish(generation, result) {
                    this.scroll.scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.detail.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Walks much of the history, so only on request.
    fn load_containing(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.id.clone() else {
            return;
        };
        self.containing_cancel = Cancel::new();
        let generation = self.containing.begin();
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.containing_cancel.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.refs_containing(&id, &cancel).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.containing.finish(generation, result) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn render_containing(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let error = self.containing.error.as_ref().map(format::error_title);
        let Some(found) = self.containing.value.as_ref().filter(|_| error.is_none()) else {
            return h_flex()
                .gap_2()
                .text_xs()
                .text_color(quiet)
                .child(
                    Button::new("containing")
                        .ghost()
                        .xsmall()
                        .icon(IconName::GitBranch)
                        .label(t!("app.containing.ask"))
                        .tooltip(t!("app.containing.ask_hint"))
                        .loading(self.containing.is_loading())
                        .on_click(cx.listener(|this, _, _, cx| this.load_containing(cx))),
                )
                .children(error)
                .into_any_element();
        };
        let names: Vec<&str> = found.iter().map(|found| found.name.as_str()).collect();
        let label = if names.is_empty() {
            t!("app.containing.none")
        } else {
            t!("app.containing.title", count = names.len())
        };
        let badges = found.iter().take(MAX_CONTAINING).map(|found| {
            h_flex()
                .gap_1()
                .child(Icon::new(common::ref_icon(found.kind)).size_3())
                .child(found.name.clone())
        });
        let more = found.len().saturating_sub(MAX_CONTAINING);
        v_flex()
            .id("containing-refs")
            .test_support()
            .aria_label(format!("{label} {}", names.join(" ")))
            .gap_1()
            .text_xs()
            .child(div().text_color(quiet).child(label))
            .child(h_flex().flex_wrap().gap_x_3().gap_y_1().children(badges))
            .when(more > 0, |this| {
                this.child(
                    div()
                        .text_color(quiet)
                        .child(t!("app.containing.more", count = more)),
                )
            })
            .into_any_element()
    }

    fn render_message(&self, detail: &CommitDetail, cx: &mut Context<Self>) -> AnyElement {
        self.signature
            .update(cx, |signature, cx| signature.show(&detail.id, cx));
        let theme = cx.theme();
        let refs = self.repo.read(cx).refs.value.clone();
        let badges: Vec<_> = refs
            .iter()
            .flat_map(|refs| refs.at(&detail.id))
            .map(|info| common::ref_badge(info, None, cx).into_any_element())
            .collect();
        let target = Target::new(&self.repo, Object::Commit(detail.id.clone()));
        let message = target.clone();
        v_flex()
            .p_4()
            .gap_3()
            .child(div().font_semibold().child(if detail.subject.is_empty() {
                t!("app.history.no_subject")
            } else {
                detail.subject.clone()
            }))
            .when(!badges.is_empty(), |this| {
                this.child(h_flex().flex_wrap().gap_1().children(badges))
            })
            .when(!detail.body.trim().is_empty(), |this| {
                this.child(div().text_sm().child(detail.body.trim().to_owned()))
            })
            .child(
                h_flex()
                    .gap_3()
                    .child(common::avatar(&detail.author.name, cx))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .text_sm()
                            .child(
                                div()
                                    .truncate()
                                    .child(format!("{}  {}", detail.author.name, detail.author.email)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format::date_time(detail.author.time)),
                            ),
                    ),
            )
            .child(self.signature.clone())
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(
                        Button::new("copy-id")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .label(format::short_id(&detail.id).to_owned())
                            .tooltip(t!("app.history.copy_id"))
                            .on_click(move |_, window, cx| {
                                perform(&registry::COPY_COMMIT, Some(target.clone()), window, cx);
                            }),
                    )
                    .child(
                        Button::new("copy-message")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .label(t!("app.commit.message_label"))
                            .tooltip(t!("app.history.copy_message"))
                            .on_click(move |_, window, cx| {
                                perform(&registry::COPY_MESSAGE, Some(message.clone()), window, cx);
                            }),
                    )
                    .children(detail.parents.iter().enumerate().map(|(ix, parent)| {
                        let target = parent.clone();
                        Button::new(("parent", ix))
                            .ghost()
                            .xsmall()
                            .label(format!("↑ {}", format::short_id(parent)))
                            .tooltip(t!("app.history.go_parent"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(CommitDetailEvent::SelectCommit(target.clone()));
                            }))
                    })),
            )
            .child(self.render_containing(cx))
            .into_any_element()
    }

    fn render_files(&self, detail: &Arc<CommitDetail>, cx: &mut Context<Self>) -> AnyElement {
        let detail = detail.clone();
        let (current, anchor, repo) = (self.current.clone(), self.anchor.clone(), self.repo.clone());
        let (owner, glide) = (cx.entity().downgrade(), self.glide.clone());
        let selected: Rc<HashSet<String>> = Rc::new(
            detail
                .files
                .iter()
                .map(|file| &file.path)
                .filter(|path| self.selected.contains(path))
                .cloned()
                .collect(),
        );
        let (additions, deletions) = detail.files.iter().fold((0u32, 0u32), |(a, d), file| {
            (
                a.saturating_add(file.additions.unwrap_or(0)),
                d.saturating_add(file.deletions.unwrap_or(0)),
            )
        });
        v_flex()
            .flex_1()
            // A long message scrolls before the files disappear
            .min_h(rems(6.))
            .min_w_0()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .h_8()
                    .flex_none()
                    .px_4()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.common.file_count", count = detail.files.len())),
                    )
                    .child(common::counts(additions, deletions, cx)),
            )
            .child(
                div()
                    .id("commit-files-list")
                    .test_support()
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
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
                        this.focus.focus(window, cx);
                        this.step(false, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ExtendNext, _, cx| this.extend(true, false, cx)))
                    .on_action(cx.listener(|this, _: &ExtendPrevious, _, cx| this.extend(false, false, cx)))
                    .on_action(cx.listener(|this, _: &ExtendLast, _, cx| this.extend(true, true, cx)))
                    .on_action(cx.listener(|this, _: &ExtendFirst, _, cx| this.extend(false, true, cx)))
                    .on_action(cx.listener(|this, _: &Activate, window, cx| {
                        if list::owns_key(&this.focus, window, cx) {
                            this.open_current(cx);
                            cx.emit(CommitDetailEvent::EnterDiff);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                        let target = this.current_file().map(|file| Target::new(&this.repo, file));
                        list::preview(&registry::PREVIEW_FILES, target, &this.focus, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                        if let Some(ix) = this.current_ix() {
                            this.focus.focus(window, cx);
                            this.scroll.scroll_to_item(ix, gpui_kit::ScrollStrategy::Nearest);
                            this.anchor.open_menu(window, cx);
                        }
                    }))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.glide.layer(cx.theme().list_hover, cx.theme().radius))
                    .child(
                        uniform_list("commit-files", detail.files.len(), move |range, _, cx| {
                            range
                                .map(|ix| {
                                    let file = &detail.files[ix];
                                    let (commit, path) = (detail.id.clone(), file.path.clone());
                                    let owner = owner.clone();
                                    let is_current = current.as_ref() == Some(&file.path);
                                    let files =
                                        Files::new(FileSource::Commit(detail.id.clone()), vec![file.clone()]);
                                    let (clicked, opened) = (repo.clone(), files);
                                    let (menu_owner, menu_detail) = (owner.clone(), detail.clone());
                                    let is_selected = if selected.is_empty() {
                                        is_current
                                    } else {
                                        selected.contains(&file.path)
                                    };
                                    let (pressed, pressed_path) = (owner.clone(), path.clone());
                                    let row = h_flex()
                                        .id(("commit-file", ix))
                                        .h(rems(1.87))
                                        .w_full()
                                        .px_2()
                                        .gap_2()
                                        .rounded(cx.theme().radius)
                                        .text_sm()
                                        .when(is_selected, |this| this.bg(common::selection(cx)))
                                        .child(common::change_badge(file.kind, cx))
                                        .child(common::path_label(&file.path, cx))
                                        .child(common::line_counts(file, cx))
                                        .on_click(move |event, window, cx| {
                                            let modifiers = event.modifiers();
                                            let _ = owner.update(cx, |this, cx| {
                                                this.click(path.clone(), modifiers, cx);
                                                // Several are selected for a command and not to look at them
                                                if modifiers.shift || modifiers.secondary(cx) {
                                                    return;
                                                }
                                                cx.emit(CommitDetailEvent::OpenFile {
                                                    commit: commit.clone(),
                                                    path: path.clone(),
                                                });
                                            });
                                            if common::is_double_click(event) {
                                                open_clicked(&clicked, opened.clone(), window, cx);
                                            }
                                        });
                                    div()
                                        .id(("commit-file-row", ix))
                                        .test_support()
                                        .relative()
                                        .w_full()
                                        .role(gpui_kit::Role::ListItem)
                                        .aria_label(file.path.clone())
                                        .aria_selected(is_selected)
                                        .when(!is_selected, |this| {
                                            this.child(
                                                glide.row(SharedString::from(file.path.clone()).into()),
                                            )
                                        })
                                        .child(row)
                                        .when(is_current, |this| this.child(anchor.mark()))
                                        .capture_any_mouse_down(move |event, window, cx| {
                                            let _ = pressed.update(cx, |this, cx| {
                                                this.focus.focus(window, cx);
                                                // A right click outside the selection is about that file alone
                                                if event.button == MouseButton::Right
                                                    && !this.selected.contains(&pressed_path)
                                                {
                                                    this.go_to(pressed_path.clone());
                                                    this.open_current(cx);
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .context_menu(move |menu, window, cx| {
                                            let Some(owner) = menu_owner.upgrade() else {
                                                return menu;
                                            };
                                            let this = owner.read(cx);
                                            let Some(file) = menu_detail.files.get(ix) else {
                                                return menu;
                                            };
                                            let object = this.files_at(&menu_detail, file);
                                            let title = match &object {
                                                Object::Files(files) => files.title(),
                                                other => other.name(),
                                            };
                                            let target = Target::new(&this.repo, object);
                                            // By default half of the window, which would cut off the end
                                            let menu = menu.max_h(window.viewport_size().height * 0.9);
                                            file_menu(menu.label(title), &target, cx)
                                        })
                                })
                                .collect::<Vec<_>>()
                        })
                        .size_full()
                        .px_2()
                        .track_scroll(&self.scroll),
                    )
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .into_any_element()
    }
}

fn preview_from(detail: &Arc<CommitDetail>, ix: usize) -> PreviewList {
    let detail = detail.clone();
    PreviewList::Files(Items {
        count: detail.files.len(),
        ix,
        get: Rc::new(move |ix| {
            let source = DiffSource::Commit {
                id: detail.id.clone(),
            };
            Some(PreviewFile::new(source, detail.files.get(ix)?))
        }),
    })
}

fn changed_file(detail: &CommitDetail, file: &FileChange) -> Object {
    let source = FileSource::Commit(detail.id.clone());
    Object::Files(Files::new(source, vec![file.clone()]))
}

/// Opening is about the file on disk, so it is refused once that is gone or a new one of the same name.
fn file_menu(menu: PopupMenu, target: &Target, cx: &App) -> PopupMenu {
    let groups: [&[&'static registry::Command]; 4] = [
        &[
            &registry::PREVIEW_FILES,
            &registry::OPEN_VERSION,
            &registry::EDIT_OUTSIDE,
            &registry::OPEN_FILE,
            &registry::REVEAL_FILE,
        ],
        &[
            &registry::EXTERNAL_DIFF,
            &registry::FILE_HISTORY,
            &registry::LINE_HISTORY,
            &registry::BLAME,
            &registry::EXPLAIN_FILES,
        ],
        &[
            &registry::RESTORE_FILE,
            &registry::RESTORE_FILE_BEFORE,
            &registry::RESTORE_FILE_INDEX,
            &registry::TAKE_OUT_FILE,
        ],
        &[
            &registry::COPY_PATH,
            &registry::COPY_FULL_PATH,
            &registry::WEB_FILE,
            &registry::EXPORT_FILE,
        ],
    ];
    let menu = crate::commands::with_submodule_item(menu, target, cx);
    let menu = groups.iter().enumerate().fold(menu, |menu, (ix, group)| {
        let menu = if ix > 0 { menu.separator() } else { menu };
        items(menu, group, target, cx)
    });
    custom_items(menu, target, cx)
}

impl Render for CommitDetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.anchor.clear();
        let body = if self.id.is_none() {
            common::empty(
                IconName::GitCommitHorizontal,
                t!("app.history.none_title"),
                t!("app.history.none_hint"),
                cx,
            )
        } else if let Some(error) = &self.detail.error {
            let owner = cx.entity().downgrade();
            common::error(
                "detail-error",
                error,
                move |_, cx: &mut App| {
                    let _ = owner.update(cx, |this, cx| this.load(cx));
                },
                window,
                cx,
            )
        } else if let Some(detail) = self.detail.value.clone() {
            v_flex()
                .size_full()
                .child(
                    div()
                        .id("commit-message")
                        .flex_none()
                        .map(|this| {
                            if detail.files.is_empty() {
                                this.max_h(gpui_kit::relative(0.8))
                            } else {
                                this.max_h(gpui_kit::relative(0.5))
                            }
                        })
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(self.render_message(&detail, cx)),
                )
                .child(self.render_files(&detail, cx))
                .into_any_element()
        } else if self.detail.is_slow() {
            common::loading_rows(cx)
        } else {
            div().into_any_element()
        };
        div()
            .id("commit-detail")
            .track_focus(&self.whole)
            .size_full()
            .child(body)
    }
}
