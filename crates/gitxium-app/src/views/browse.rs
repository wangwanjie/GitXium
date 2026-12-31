//! A window to look around in one version: all of its files, what its commit changed, and each file as it was. Nothing
//! is checked out.

mod code;
mod outline;
mod revisions;
#[cfg(test)]
pub use code::CodeView;

use std::sync::Arc;

use gitxium_core::{
    browse::Basis,
    line_history::{LineHistoryQuery, LineRange},
    model::{ChangeKind, CommitDetail, FileChange, Oid},
    runner::Cancel,
    tree::{Tree, TreeKind},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TaskExt as _,
    TestSupportExt as _, UniformListScrollHandle, WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _, Theme,
        TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};
use serde::{Deserialize, Serialize};

#[cfg(not(test))]
use self::code::CodeView;
use self::{
    code::{CodeEvent, Extras, Request},
    outline::{File, Outline, Row, Shape},
};
use super::{
    common,
    diff_pane::{DiffPane, DiffPaneEvent, DiffTarget},
    glide::Glide,
    mark::{Look, Mark},
    unfold,
};
use crate::{
    actions::{
        APP_CONTEXT, Activate, CloseTab, CloseWindow, LIST_CONTEXT, NextChange, PreviousChange, Search,
        SelectFirst, SelectLast, SelectNext, SelectPrevious, items, own_item, perform,
        registry::{self, Command},
        target::{FileSource, Files, Object, Target},
    },
    commands, format,
    icons::IconName,
    settings::{settings, update_settings},
    state::{Load, RepoState, repo::SLOW_AFTER},
    surface, windows,
};

/// What the window shows besides files, kept for the next one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowseLook {
    /// Only the files the commit changed.
    pub only_changed: bool,
    pub marks: bool,
    pub stories: bool,
    pub blame: bool,
    pub map: bool,
}

impl Default for BrowseLook {
    fn default() -> Self {
        Self {
            only_changed: false,
            marks: true,
            stories: true,
            blame: false,
            map: true,
        }
    }
}

impl BrowseLook {
    fn extras(&self) -> Extras {
        Extras {
            marks: self.marks,
            stories: self.stories,
            blame: self.blame,
            map: self.map,
        }
    }
}

/// What a version was picked as, such as a branch, and the commit that is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    commit: Oid,
    name: String,
}

/// The rows of the list and the outline they point into. Made in the background, so both may be older than what was
/// chosen last.
#[derive(Default)]
struct Listed {
    outline: Arc<Outline>,
    rows: Vec<Row>,
    /// Whether a folder is open.
    any_open: bool,
}

struct Opened {
    window: AnyWindowHandle,
    view: WeakEntity<BrowseView>,
}

#[derive(Default)]
struct OpenedWindows(Vec<Opened>);

impl Global for OpenedWindows {}

/// Opens the files of a commit, branch or tag.
pub fn open_object(repo: &Entity<RepoState>, object: &Object, _: &mut Window, cx: &mut App) {
    let (commit, name) = match object {
        Object::Commit(id) => (id.clone(), format::short_id(id).to_owned()),
        Object::Ref { info, .. } => (info.target.clone(), info.name.clone()),
        _ => return,
    };
    open(repo, Version { commit, name }, cx);
}

#[cfg(test)]
pub fn of_window(id: gpui_kit::WindowId, cx: &App) -> Option<Entity<BrowseView>> {
    let opened = &cx.try_global::<OpenedWindows>()?.0;
    let opened = opened.iter().find(|opened| opened.window.window_id() == id)?;
    opened.view.upgrade()
}

/// One window for each version: asking again brings it to the front.
fn open(repo: &Entity<RepoState>, version: Version, cx: &mut App) {
    let opened = &mut cx.default_global::<OpenedWindows>().0;
    opened.retain(|opened| opened.view.upgrade().is_some());
    let known: Vec<_> = opened
        .iter()
        .filter_map(|opened| Some((opened.window, opened.view.upgrade()?)))
        .collect();
    for (window, view) in known {
        let is_same = {
            let view = view.read(cx);
            view.repo == *repo && view.version.commit == version.commit
        };
        if is_same {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| crate::windows::activate(window, cx));
            });
            return;
        }
    }
    let repo = repo.clone();
    let opening = gpui_kit::open_window(windows::options(None, cx), cx, move |window, cx| {
        let view = cx.new(|cx| BrowseView::new(repo, version, window, cx));
        cx.default_global::<OpenedWindows>().0.push(Opened {
            window: window.window_handle(),
            view: view.downgrade(),
        });
        windows::register_guest(window, &view.read(cx).repo.clone(), cx);
        window.defer(cx, surface::dress);
        view.read(cx).focus.clone().focus(window, cx);
        view
    });
    cx.spawn(async move |cx| {
        let (handle, _) = opening.await?;
        cx.update(|cx| handle.update(cx, |_, window, cx| crate::windows::activate(window, cx)))
    })
    .detach_and_log_err(cx);
}

pub struct BrowseView {
    repo: Entity<RepoState>,
    /// Pinned: a branch that moves meanwhile does not change what is on screen.
    version: Version,
    detail: Load<Arc<CommitDetail>>,
    tree: Load<Arc<Tree>>,
    basis: Basis,
    changes: Load<Arc<Vec<FileChange>>>,
    outline: Arc<Outline>,
    outline_generation: u64,
    shape: Shape,
    /// The folders the other list had open.
    other_toggled: std::collections::HashSet<String>,
    listed: Arc<Listed>,
    listed_generation: u64,
    /// The rows on screen are not yet those that were asked for.
    arranging: bool,
    /// Where to bring the selected row once it is listed.
    scroll_due: Option<ScrollStrategy>,
    /// Enter was pressed in the filter before its answer was there.
    enter_due: bool,
    cancel: Cancel,
    filter: Entity<InputState>,
    /// The path the keyboard is on, a file or a folder.
    selected: Option<String>,
    /// The file on show, which stays while folders are walked through.
    shown: Option<File>,
    comparing: bool,
    code: Entity<CodeView>,
    diff: Entity<DiffPane>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    lists: Mark,
    bases: Mark,
    kinds: Mark,
    _subscriptions: Vec<Subscription>,
}

impl BrowseView {
    fn new(repo: Entity<RepoState>, version: Version, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let look = settings(cx).browse.clone();
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("browse.filter"))
                .clean_on_escape()
        });
        let code = cx.new(|cx| CodeView::new(repo.clone(), look.extras(), cx));
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly().offline().walks());
        let subscriptions = vec![
            cx.subscribe_in(
                &filter,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.enter_due = false;
                        this.shape.filter = this.filter.read(cx).value().trim().to_lowercase();
                        this.arrange(cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        this.enter_due = true;
                        this.enter_list(window, cx);
                    }
                    _ => {}
                },
            ),
            cx.observe(&code, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &code,
                window,
                |this, _, event: &CodeEvent, window, cx| match event {
                    CodeEvent::Commit(id) => this.show_in_history(id.clone(), window, cx),
                },
            ),
            cx.observe(&diff, |_, _, cx| cx.notify()),
            cx.subscribe_in(&diff, window, |this, _, event: &DiffPaneEvent, window, cx| {
                if let DiffPaneEvent::Leave { forward } = event {
                    this.step_file(*forward, true, window, cx);
                }
            }),
            cx.observe_global_in::<Theme>(window, |_, window, cx| surface::dress(window, cx)),
            cx.on_release(|this, _| this.cancel.cancel()),
        ];
        let mut this = Self {
            repo,
            version,
            detail: Load::default(),
            tree: Load::default(),
            basis: Basis::First,
            changes: Load::default(),
            outline: Arc::default(),
            outline_generation: 0,
            shape: Shape {
                only_changed: look.only_changed,
                ..Shape::default()
            },
            other_toggled: Default::default(),
            listed: Arc::default(),
            listed_generation: 0,
            arranging: false,
            scroll_due: None,
            enter_due: false,
            cancel: Cancel::new(),
            filter,
            selected: None,
            shown: None,
            comparing: false,
            code,
            diff,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            lists: Mark::default(),
            bases: Mark::default(),
            kinds: Mark::default(),
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
        this
    }

    #[cfg(test)]
    pub fn code(&self) -> &Entity<CodeView> {
        &self.code
    }

    fn title(&self, cx: &App) -> String {
        let folder = self.repo.read(cx).path();
        let folder = folder.file_name().map(|name| name.to_string_lossy().into_owned());
        format!("{} — {}", self.version_name(), folder.unwrap_or_default())
    }

    /// The commit, with the branch or tag it was picked as.
    fn version_name(&self) -> String {
        let id = format::short_id(&self.version.commit);
        if self.version.name == id {
            id.to_owned()
        } else {
            format!("{} ({id})", self.version.name)
        }
    }

    // ---- Loading ----

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.set_window_title(&self.title(cx));
        self.cancel.cancel();
        self.cancel = Cancel::new();
        let (repo, commit) = (self.repo.read(cx).repo.clone(), self.version.commit.clone());
        let (generation, detail_generation) = (self.tree.begin(), self.detail.begin());
        let tree = {
            let (repo, commit, cancel) = (repo.clone(), commit.clone(), self.cancel.clone());
            cx.background_spawn(async move { repo.list_tree(&commit, &cancel).map(Arc::new) })
        };
        let detail = cx.background_spawn(async move { repo.offline().commit_detail(&commit).map(Arc::new) });
        cx.spawn_in(window, async move |this, cx| {
            // Both decide what to begin with
            let (tree, detail) = (tree.await, detail.await);
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.tree.finish(generation, tree) {
                    return;
                }
                this.detail.finish(detail_generation, detail);
                if this.tree.error.is_some() {
                    this.forget_version(window, cx);
                } else {
                    this.load_changes(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.tree.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The files of the version before would pass for those of the one that cannot be read.
    fn forget_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tree.value = None;
        if self.detail.error.is_some() {
            self.detail.value = None;
        }
        self.changes.clear();
        self.outline_generation += 1;
        self.outline = Arc::default();
        self.arrange(cx);
        self.selected = None;
        self.shown = None;
        self.show_file(window, cx);
    }

    fn load_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            // The files can be looked at without knowing what changed
            self.changes.value = Some(Arc::default());
            self.build(window, cx);
            return;
        };
        let generation = self.changes.begin();
        let (repo, basis, cancel) = (self.repo.read(cx).repo.clone(), self.basis, self.cancel.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.changes_against(&detail, basis, &cancel).map(Arc::new) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.changes.finish(generation, result) {
                    if this.changes.error.is_some() {
                        this.changes.value = Some(Arc::default());
                    }
                    this.build(window, cx);
                }
            });
        })
        .detach();
    }

    /// Puts files and changes together, and begins with a file when nothing is on show.
    fn build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(tree), Some(changes)) = (self.tree.value.clone(), self.changes.value.clone()) else {
            return;
        };
        self.outline_generation += 1;
        let generation = self.outline_generation;
        cx.spawn_in(window, async move |this, cx| {
            let outline = cx
                .background_spawn(async move { Arc::new(Outline::new(&tree, &changes)) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.outline_generation != generation {
                    return;
                }
                this.outline = outline;
                let kept = this.shown.as_ref().map(|file| file.path.clone());
                let path = kept
                    .filter(|path| this.outline.find(path).is_some())
                    .or_else(|| this.outline.first().map(str::to_owned));
                match path {
                    Some(path) => {
                        this.shape.reveal(&path);
                        this.arrange(cx);
                        this.select(path, window, cx);
                    }
                    None => {
                        this.arrange(cx);
                        this.shown = None;
                        this.show_file(window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        self.listed_generation += 1;
        self.arranging = true;
        let generation = self.listed_generation;
        let (outline, shape) = (self.outline.clone(), self.shape.clone());
        cx.spawn(async move |this, cx| {
            let listed = cx
                .background_spawn(async move {
                    let rows = outline.rows(&shape);
                    let any_open = rows
                        .iter()
                        .any(|row| matches!(row, Row::Folder { open: true, .. }));
                    Arc::new(Listed {
                        outline,
                        rows,
                        any_open,
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.listed_generation != generation {
                    return;
                }
                this.arranging = false;
                this.listed = listed;
                if let Some(strategy) = this.scroll_due.take() {
                    this.scroll_to_selected(strategy);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn go_to(&mut self, version: Version, window: &mut Window, cx: &mut Context<Self>) {
        if self.version == version {
            return;
        }
        self.version = version;
        self.basis = Basis::First;
        // Whatever is on show stays until the new version is there, so that both can be compared at a glance
        self.load(window, cx);
        cx.notify();
    }

    fn set_basis(&mut self, basis: Basis, window: &mut Window, cx: &mut Context<Self>) {
        if self.basis != basis {
            self.basis = basis;
            self.load_changes(window, cx);
            cx.notify();
        }
    }

    // ---- The list ----

    fn row_path<'a>(&'a self, row: &'a Row) -> &'a str {
        match row {
            Row::Folder { path, .. } => path,
            Row::File { ix, .. } => &self.listed.outline.files[*ix].path,
        }
    }

    fn current(&self) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        let mut rows = self.listed.rows.iter();
        rows.position(|row| self.row_path(row) == selected)
    }

    /// Now, or as soon as the rows are there.
    fn scroll_to_selected(&mut self, strategy: ScrollStrategy) {
        if self.arranging {
            self.scroll_due = Some(strategy);
        } else if let Some(ix) = self.current() {
            self.scroll.scroll_to_item(ix, strategy);
        }
    }

    /// From the filter to the first file found, as the folders above it are only there to tell where it is.
    fn enter_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.arranging || !std::mem::take(&mut self.enter_due) {
            return;
        }
        let first = self.listed.rows.iter().find_map(|row| match row {
            Row::File { .. } => Some(self.row_path(row).to_owned()),
            Row::Folder { .. } => None,
        });
        if let Some(path) = first {
            self.select(path, window, cx);
            self.focus.focus(window, cx);
        }
    }

    fn select(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.outline.find(&path).map(|ix| self.outline.files[ix].clone());
        self.selected = Some(path);
        self.scroll_to_selected(ScrollStrategy::Nearest);
        if file.is_some() {
            self.shown = file;
            self.show_file(window, cx);
        }
        cx.notify();
    }

    fn select_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.listed.rows.get(ix).map(|row| self.row_path(row).to_owned()) {
            self.select(path, window, cx);
        }
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.listed.rows.len().saturating_sub(1);
        let next = match self.current() {
            Some(ix) if forward => (ix + 1).min(last),
            Some(ix) => ix.saturating_sub(1),
            None => 0,
        };
        self.select_row(next, window, cx);
    }

    fn jump(&mut self, last: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ix = if last {
            self.listed.rows.len().saturating_sub(1)
        } else {
            0
        };
        self.select_row(ix, window, cx);
    }

    /// Goes to the next changed file, as it is when all changes are read one after the other.
    fn step_file(&mut self, forward: bool, arriving: bool, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.shown.as_ref().and_then(|file| self.outline.find(&file.path));
        let changed = |(_, file): &(usize, &File)| file.change.is_some() && self.shape.shows(file);
        let files = || self.outline.files.iter().enumerate();
        let next = match (at, forward) {
            (Some(at), true) => files().skip(at + 1).find(changed),
            (Some(at), false) => files().take(at).rev().find(changed),
            (None, _) => files().find(changed),
        };
        if let Some((_, file)) = next {
            let path = file.path.clone();
            if arriving {
                self.diff.update(cx, |diff, _| diff.arrive(forward));
            }
            self.shape.reveal(&path);
            self.arrange(cx);
            self.select(path, window, cx);
        }
    }

    fn set_open(&mut self, folder: &str, open: bool, cx: &mut Context<Self>) {
        self.shape.set_open(folder, open);
        self.arrange(cx);
    }

    fn toggle(&mut self, folder: &str, cx: &mut Context<Self>) {
        // With a filter everything is open, because it shows where the matches are
        if !self.shape.narrows() {
            self.set_open(folder, !self.shape.is_open(folder), cx);
        }
    }

    /// Right opens a folder and then goes into it; left closes it, or goes to the one above.
    fn sideways(&mut self, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.current() else {
            return;
        };
        match &self.listed.rows[ix] {
            Row::Folder { path, open, .. } if *open != right => {
                let path = path.clone();
                self.toggle(&path, cx);
            }
            Row::Folder { .. } if right => self.step(true, window, cx),
            row => {
                let above = self
                    .row_path(row)
                    .rsplit_once('/')
                    .map(|(above, _)| above.to_owned());
                if let (Some(above), false) = (above, right) {
                    self.select(above, window, cx);
                }
            }
        }
    }

    fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.current().and_then(|ix| self.listed.rows.get(ix)) else {
            return;
        };
        match row {
            Row::Folder { path, .. } => {
                let path = path.clone();
                self.toggle(&path, cx);
            }
            Row::File { .. } => self.focus_file(window, cx),
        }
    }

    fn focus_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comparing {
            self.diff.update(cx, |diff, cx| diff.focus(window, cx));
        } else {
            self.code.update(cx, |code, cx| code.focus(window, cx));
        }
    }

    fn fold_all(&mut self, cx: &mut Context<Self>) {
        let open = !self.listed.any_open;
        for folder in self.outline.folders() {
            self.shape.set_open(&folder, open);
        }
        self.arrange(cx);
    }

    fn show_only_changed(&mut self, only: bool, cx: &mut Context<Self>) {
        if self.shape.only_changed == only {
            return;
        }
        self.shape.only_changed = only;
        self.shape.kind = None;
        // Each list keeps the folders that were opened or closed in it
        std::mem::swap(&mut self.shape.toggled, &mut self.other_toggled);
        update_settings(cx, |settings| settings.browse.only_changed = only);
        if let Some(path) = self.shown.as_ref().map(|file| file.path.clone()) {
            self.shape.reveal(&path);
        }
        self.arrange(cx);
        self.scroll_to_selected(ScrollStrategy::Center);
    }

    // ---- The file ----

    fn parents(&self) -> Vec<Oid> {
        let detail = self.detail.value.as_ref();
        detail.map(|detail| detail.parents.clone()).unwrap_or_default()
    }

    /// A deleted file only exists as a change, and one that was not changed only as content. A submodule has no content
    /// but the commits its change brings.
    fn compares(&self) -> bool {
        match &self.shown {
            Some(file) if file.is_gone() => true,
            Some(file) if file.kind == TreeKind::Submodule => file.change.is_some(),
            Some(file) => self.comparing && file.change.is_some(),
            None => false,
        }
    }

    fn show_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let compares = self.compares();
        let parents = self.parents();
        let path = self.shown.as_ref().map(|file| file.path.clone());
        let request = path.clone().filter(|_| !compares).map(|path| Request {
            commit: self.version.commit.clone(),
            parents: parents.clone(),
            basis: self.basis,
            path,
        });
        let target = path.filter(|_| compares).map(|path| DiffTarget {
            source: self.basis.source(&self.version.commit, &parents),
            path,
        });
        // The text stays loaded behind a diff, so that going back and forth costs nothing
        if request.is_some() || self.shown.is_none() {
            self.code.update(cx, |code, cx| code.show(request, window, cx));
        }
        self.diff.update(cx, |diff, cx| diff.show(target, cx));
        cx.notify();
    }

    fn compare(&mut self, comparing: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.comparing = comparing;
        self.show_file(window, cx);
    }

    fn step_change(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.compares() {
            self.diff.update(cx, |diff, cx| diff.step_change(forward, cx));
            return;
        }
        let (at, count) = self.code.read(cx).place();
        // Past the last change the next file goes on, as it does in a diff
        if count == 0 || (forward && at == count) || (!forward && at <= 1) {
            self.step_file(forward, false, window, cx);
        } else {
            self.code.update(cx, |code, cx| code.step_change(forward, cx));
        }
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.compares() && self.diff.read(cx).has_focus(window, cx) {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        } else if !self.compares() && self.code.read(cx).has_focus(window, cx) {
            self.code.update(cx, |code, cx| code.search(window, cx));
        } else {
            self.filter.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn change_look(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut BrowseLook)) {
        update_settings(cx, |settings| change(&mut settings.browse));
        let extras = settings(cx).browse.extras();
        self.code.update(cx, |code, cx| code.set_extras(extras, cx));
        cx.notify();
    }

    fn show_in_history(&mut self, id: Oid, window: &mut Window, cx: &mut Context<Self>) {
        let target = Target::new(&self.repo, Object::Commit(id));
        perform(&registry::SHOW_COMMIT, Some(target), window, cx);
    }

    /// The history of the lines selected in the text, or of those the user names. It opens where the repository is.
    fn show_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.shown.as_ref().map(|file| file.path.clone()) else {
            return;
        };
        let revision = Some(self.version.commit.clone());
        let selected = self.code.read(cx).selected_lines(cx).filter(|_| !self.compares());
        let repo = self.repo.clone();
        let Some((id, _)) = windows::home_of(&repo, cx) else {
            windows::refuse(t!("browse.closed"), window, cx);
            return;
        };
        let key = windows::worktree_key(&repo.read(cx).path());
        windows::bring_forward(id, Some(key), cx);
        windows::later(id, cx, move |_, window, cx| match selected {
            Some((start, end)) => {
                let query = LineHistoryQuery {
                    path,
                    range: LineRange::Lines { start, end },
                    revision,
                    limit: None,
                };
                commands::show_line_history(&repo, query, cx);
            }
            None => commands::ask_lines(&repo, path, revision, None, window, cx),
        });
    }

    fn ask_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        revisions::ask(&self.repo, window, cx, move |commit, name, window, cx| {
            let _ = owner.update(cx, |this, cx| this.go_to(Version { commit, name }, window, cx));
        });
    }

    fn file_target(&self, file: &File) -> Target {
        let commit = self.version.commit.clone();
        let (source, change) = match &file.change {
            Some(change) => (FileSource::Commit(commit), change.clone()),
            None => (
                FileSource::Tree(commit),
                FileChange {
                    path: file.path.clone(),
                    old_path: None,
                    // Not a change at all; nothing asks for the kind of a file from a tree
                    kind: ChangeKind::Modified,
                    additions: None,
                    deletions: None,
                    is_submodule: file.kind == TreeKind::Submodule,
                },
            ),
        };
        Target::new(&self.repo, Object::Files(Files::new(source, vec![change])))
    }

    // ---- Drawing ----

    fn render_title(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let commit = Target::new(&self.repo, Object::Commit(self.version.commit.clone()));
        // Without room the names go first; what they do is on the tooltips as well
        let is_wide = window.viewport_size().width > rems(76.).to_pixels(window.rem_size());
        let button = |id: &'static str, icon: IconName, label: String, command: &'static Command| {
            let target = commit.clone();
            Button::new(id)
                .small()
                .icon(icon)
                .accessibility_label(label.clone())
                .map(|this| {
                    if is_wide {
                        this.label(label)
                    } else {
                        this.tooltip(label)
                    }
                })
                .on_click(move |_, window, cx| perform(command, Some(target.clone()), window, cx))
        };
        let about = self.detail.value.as_ref().map(|detail| {
            let time = detail.author.time;
            h_flex()
                .id("browse-about")
                .test_support()
                .aria_label(detail.subject.clone())
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap_2()
                .text_sm()
                .child(common::avatar(&detail.author.name, cx))
                .child(
                    div()
                        .flex_none()
                        .max_w(rems(10.))
                        .truncate()
                        .child(detail.author.name.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_medium()
                        .child(detail.subject.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format::relative(time)),
                )
                .tooltip({
                    let text: SharedString = format!(
                        "{} <{}>\n{}\n{}",
                        detail.author.name,
                        detail.author.email,
                        format::date_time(time),
                        detail.subject
                    )
                    .into();
                    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                })
        });
        let name: SharedString = self.version_name().into();
        TitleBar::new()
            .on_close_window(|_, window, _| window.remove_window())
            .h_12()
            .bg(gpui_kit::transparent_black())
            .border_b_0()
            .child(common::title_content(
                h_flex()
                    .size_full()
                    .pr_3()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .font_semibold()
                            .child(t!("browse.title")),
                    )
                    .child(
                        Button::new("browse-version")
                            .small()
                            .icon(IconName::GitCommitHorizontal)
                            .max_w(common::name_limit(rems(12.), 0.2, window))
                            .label(name.clone())
                            .accessibility_label(name)
                            .tooltip(t!("browse.revision.title"))
                            .dropdown_caret(true)
                            .on_click(cx.listener(|this, _, window, cx| this.ask_version(window, cx))),
                    )
                    .children(about)
                    .when(self.detail.value.is_none(), |this| this.child(div().flex_1()))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .child(button(
                                "browse-in-history",
                                IconName::Clock,
                                t!("browse.in_history"),
                                &registry::SHOW_COMMIT,
                            ))
                            .child(button(
                                "browse-compare-folder",
                                IconName::Columns2,
                                t!("app.compare.with_folder"),
                                &registry::COMPARE_COMMIT_FOLDER,
                            ))
                            .child(button(
                                "browse-archive",
                                IconName::Archive,
                                t!("browse.archive"),
                                &registry::ARCHIVE_COMMIT,
                            )),
                    ),
            ))
            .into_any_element()
    }

    fn render_side(&self, cx: &mut Context<Self>) -> AnyElement {
        let only = self.shape.only_changed;
        let count = self.outline.changed;
        let lists = segments(
            "browse-lists",
            t!("browse.lists"),
            &self.lists,
            [
                ("browse-all", t!("browse.all"), !only),
                ("browse-changed", t!("browse.changed", count = count), only),
            ],
            cx,
            |this, ix, _, cx| this.show_only_changed(ix == 1, cx),
        );
        let parents = self.parents();
        let bases = (parents.len() > 1).then(|| {
            let ids = [
                "browse-basis-1",
                "browse-basis-2",
                "browse-basis-3",
                "browse-basis-4",
            ];
            let all = Basis::all(parents.len());
            // Merges of more than two branches are rare, and their other parents would not fit
            let shown: Vec<Basis> = all.iter().take(2).chain(all.last()).copied().collect();
            let items: Vec<(&'static str, String, bool)> = shown
                .iter()
                .zip(ids)
                .map(|(basis, id)| {
                    let parent = |ix: usize| {
                        let id = parents.get(ix).map(|id| format::short_id(id)).unwrap_or_default();
                        t!("browse.parent", number = ix + 1, id = id)
                    };
                    let name = match basis {
                        Basis::First => parent(0),
                        Basis::Parent(ix) => parent(*ix),
                        Basis::Merge => t!("browse.merge"),
                    };
                    (id, name, *basis == self.basis)
                })
                .collect();
            segments(
                "browse-bases",
                t!("browse.bases"),
                &self.bases,
                items,
                cx,
                move |this, ix, window, cx| this.set_basis(shown[ix], window, cx),
            )
        });
        let open = self.listed.any_open;
        let kinds = &self.outline.kinds;
        let chips = (only && kinds.len() > 1).then(|| {
            h_flex()
                .flex_none()
                .flex_wrap()
                .px_2()
                .pb_2()
                .gap_1()
                .children(kinds.iter().copied().map(|(kind, count)| {
                    let chosen = self.shape.kind == Some(kind);
                    Button::new(SharedString::from(format!(
                        "browse-kind:{}",
                        format::change_letter(kind)
                    )))
                    .xsmall()
                    .child(common::change_badge(kind, cx))
                    .child(count.to_string())
                    .accessibility_label(format!("{} {count}", format::change_name(kind)))
                    .tooltip(format::change_name(kind))
                    .selected(chosen)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.shape.kind = (!chosen).then_some(kind);
                        this.arrange(cx);
                    }))
                }))
        });
        let (added, removed) = self.outline.lines;
        let footer = match self.outline.changed {
            0 => t!("browse.unchanged"),
            count => t!("browse.changed_count", count = count),
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .p_2()
                    .gap_2()
                    .justify_between()
                    .child(lists)
                    .child(
                        common::icon_button(
                            "browse-fold",
                            if open {
                                IconName::FoldVertical
                            } else {
                                IconName::UnfoldVertical
                            },
                            if open {
                                t!("browse.fold")
                            } else {
                                t!("browse.unfold")
                            },
                        )
                        .disabled(self.shape.narrows())
                        .on_click(cx.listener(|this, _, _, cx| this.fold_all(cx))),
                    ),
            )
            .children(bases.map(|bases| div().flex_none().px_2().pb_2().child(bases)))
            .child(
                div().flex_none().px_2().pb_2().child(
                    Input::new(&self.filter)
                        .id("browse-filter")
                        .small()
                        .cleanable(true)
                        .aria_label(t!("browse.filter")),
                ),
            )
            .children(chips)
            .child(self.render_list(cx))
            .child(
                h_flex()
                    .id("browse-footer")
                    .test_support()
                    .aria_label(footer.clone())
                    .flex_none()
                    .h(rems(1.87))
                    .px_3()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(IconName::GitCommitHorizontal).xsmall())
                    .child(footer)
                    .child(common::counts(added, removed, cx)),
            )
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = if self.listed.rows.is_empty() {
            let title = if self.shape.narrows() {
                t!("app.compare.no_match")
            } else if self.shape.only_changed {
                t!("browse.unchanged")
            } else {
                t!("app.browse.empty")
            };
            common::empty(IconName::Folder, title, "", cx)
        } else {
            self.render_rows(cx)
        };
        div()
            .id("browse-list")
            .test_support()
            .relative()
            .flex_1()
            .min_h_0()
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| this.step(true, window, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| this.step(false, window, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| this.jump(false, window, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| this.jump(true, window, cx)))
            .on_action(cx.listener(|this, _: &Activate, window, cx| this.activate(window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "left" => this.sideways(false, window, cx),
                    "right" => this.sideways(true, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(body)
            .child(Scrollbar::vertical(&self.scroll))
            .into_any_element()
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let list = uniform_list(
            "browse-files",
            self.listed.rows.len(),
            move |range, window, cx| {
                view.update(cx, |this, cx| {
                    let listed = this.listed.clone();
                    range
                        .filter_map(|ix| Some((ix, listed.rows.get(ix)?)))
                        .map(|(ix, row)| this.render_row(ix, row, window, cx))
                        .collect::<Vec<_>>()
                })
            },
        )
        .size_full()
        .px_2()
        .track_scroll(&self.scroll);
        self.glide.behind(list, cx.theme().radius, cx).into_any_element()
    }

    fn render_row(&self, ix: usize, row: &Row, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let path = self.row_path(row).to_owned();
        let name = format::split_path(&path).1.to_owned();
        let is_selected = self.selected.as_deref() == Some(path.as_str());
        let theme = cx.theme();
        let (quiet, selection, radius) = (theme.muted_foreground, common::selection(cx), theme.radius);
        let (depth, open) = match row {
            Row::Folder { depth, open, .. } => (*depth, Some(*open)),
            Row::File { depth, .. } => (*depth, None),
        };
        let base = h_flex()
            .id(SharedString::from(format!("browse:{path}")))
            .test_support()
            .role(gpui_kit::Role::TreeItem)
            .aria_label(path.clone())
            .aria_selected(is_selected)
            .when_some(open, |this, open| this.aria_expanded(open))
            .relative()
            .h(rems(1.75))
            .w_full()
            .pl(rems(0.5 + depth as f32))
            .pr_2()
            .gap_1p5()
            .rounded(radius)
            .text_sm()
            .when(is_selected, |this| this.bg(selection))
            .when(!is_selected, |this| this.child(self.glide.row(ix.into())));
        let clicked = path.clone();
        match row {
            Row::Folder { open, changed, .. } => base
                .child(unfold::arrow(&path, *open, window, cx).text_color(quiet))
                .child(Icon::new(IconName::Folder).small().text_color(quiet))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .when(*changed > 0, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(t!("browse.changed_in", count = *changed)),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.selected = Some(clicked.clone());
                    this.toggle(&clicked, cx);
                    cx.notify();
                }))
                .context_menu({
                    let owner = cx.entity().downgrade();
                    move |menu, _, cx| match owner.upgrade() {
                        Some(view) => folder_menu(menu, &view, &path, cx),
                        None => menu,
                    }
                })
                .into_any_element(),
            Row::File { ix: file, .. } => {
                let file = self.listed.outline.files[*file].clone();
                let icon = match file.kind {
                    TreeKind::File => IconName::File,
                    TreeKind::Symlink => IconName::ExternalLink,
                    TreeKind::Submodule => IconName::FolderGit2,
                };
                let color = file
                    .change
                    .as_ref()
                    .map(|change| common::change_color(change.kind, cx));
                let marks = file.change.as_ref().map(|change| {
                    h_flex()
                        .flex_none()
                        .gap_2()
                        .child(common::line_counts(change, cx))
                        .child(common::change_badge(change.kind, cx))
                });
                let target = self.file_target(&file);
                let (gone, owner) = (file.is_gone(), cx.entity().downgrade());
                base
                    // Where the arrow of a folder would be
                    .child(div().flex_none().w(rems(0.75)))
                    .child(Icon::new(icon).small().text_color(quiet))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when_some(color, |this, color| this.text_color(color))
                            .when(gone, |this| this.line_through())
                            .child(name),
                    )
                    .children(marks)
                    .on_click(
                        cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                            this.focus.focus(window, cx);
                            this.select(clicked.clone(), window, cx);
                            if common::is_double_click(event) {
                                this.focus_file(window, cx);
                            }
                        }),
                    )
                    .context_menu(move |menu, window, cx| {
                        let _ = owner.update(cx, |this, cx| this.select(path.clone(), window, cx));
                        MENU.iter().enumerate().fold(menu, |menu, (ix, group)| {
                            let menu = if ix > 0 { menu.separator() } else { menu };
                            items(menu, group, &target, cx)
                        })
                    })
                    .into_any_element()
            }
        }
    }

    fn render_file(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.shown.clone() else {
            return common::empty(
                IconName::File,
                t!("app.browse.none_title"),
                t!("browse.none_hint"),
                cx,
            );
        };
        let body = if self.compares() {
            self.diff.clone().into_any_element()
        } else {
            self.code.clone().into_any_element()
        };
        v_flex()
            .size_full()
            .child(self.render_file_head(&file, window, cx))
            .child(self.render_file_tools(&file, window, cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_file_head(&self, file: &File, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        // Without room these are only in the menu of the options
        let has_room = window.viewport_size().width > rems(72.).to_pixels(window.rem_size());
        let compares = self.compares();
        let look = settings(cx).browse.clone();
        let changed = file.change.is_some();
        let kinds = (changed && !file.is_gone()).then(|| {
            segments(
                "browse-kinds",
                t!("browse.kinds"),
                &self.kinds,
                [
                    ("browse-content", t!("app.preview.content"), !compares),
                    ("browse-diff", t!("browse.diff"), compares),
                ],
                cx,
                |this, ix, window, cx| this.compare(ix == 1, window, cx),
            )
        });
        let (at, count) = self.code.read(cx).place();
        let position: SharedString = format!("{at}/{count}").into();
        h_flex()
            .id("browse-file")
            .test_support()
            .aria_label(file.path.clone())
            .flex_none()
            .h(rems(2.6))
            .px_3()
            .gap_2()
            .text_sm()
            .children(
                file.change
                    .as_ref()
                    .map(|change| common::change_badge(change.kind, cx)),
            )
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .overflow_hidden()
                    .child(common::path_label(&file.path, cx)),
            )
            .children(file.change.as_ref().map(|change| common::line_counts(change, cx)))
            .children(kinds)
            .when(!compares && has_room, |this| {
                this.child(
                    Button::new("browse-marks")
                        .small()
                        .ghost()
                        .label(t!("browse.marks"))
                        .tooltip(t!("browse.marks_hint"))
                        .selected(look.marks)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.change_look(cx, |look| look.marks ^= true);
                        })),
                )
                .child(
                    Button::new("browse-blame")
                        .small()
                        .ghost()
                        .icon(IconName::CircleUser)
                        .label(t!("browse.blame"))
                        .tooltip(t!("browse.blame_hint"))
                        .selected(look.blame)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.change_look(cx, |look| look.blame ^= true);
                        })),
                )
            })
            .child(div().flex_1())
            .children(
                self.code
                    .read(cx)
                    .same_words()
                    .filter(|_| !compares && has_room)
                    .map(|count| {
                        div()
                            .id("browse-words")
                            .test_support()
                            .role(gpui_kit::Role::Status)
                            .aria_label(t!("browse.words", count = count))
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("browse.words", count = count))
                    }),
            )
            // A diff has buttons of its own for this
            .when(changed && !compares, |this| {
                this.child(
                    common::icon_button(
                        "browse-previous",
                        IconName::ChevronUp,
                        t!("diff.command.previous"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.step_change(false, window, cx))),
                )
                .child(
                    div()
                        .id("browse-place")
                        .test_support()
                        .aria_label(position.clone())
                        .flex_none()
                        .min_w(rems(2.5))
                        .text_center()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(position),
                )
                .child(
                    common::icon_button("browse-next", IconName::ChevronDown, t!("diff.command.next"))
                        .on_click(cx.listener(|this, _, window, cx| this.step_change(true, window, cx))),
                )
            })
            .child(self.render_options(cx))
            .into_any_element()
    }

    fn render_options(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        type Flip = fn(&mut BrowseLook);
        common::icon_button("browse-options", IconName::Settings, t!("browse.options"))
            .dropdown_menu(move |menu, _, cx| {
                let look = settings(cx).browse.clone();
                let choices: [(String, bool, Flip); 4] = [
                    (t!("browse.marks_hint"), look.marks, |look| look.marks ^= true),
                    (t!("browse.stories"), look.stories, |look| look.stories ^= true),
                    (t!("browse.blame_hint"), look.blame, |look| look.blame ^= true),
                    (t!("browse.map"), look.map, |look| look.map ^= true),
                ];
                choices.into_iter().fold(menu, |menu, (label, checked, flip)| {
                    let owner = owner.clone();
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| this.change_look(cx, flip));
                            }),
                    )
                })
            })
            .into_any_element()
    }

    /// Which version this is, and what can be done with the file in it.
    fn render_file_tools(&self, file: &File, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let target = self.file_target(file);
        let gone = file.is_gone();
        let command = |id: &'static str, label: String, command: &'static Command| {
            let target = target.clone();
            Button::new(id)
                .xsmall()
                .ghost()
                .label(label)
                .tooltip(command.label())
                .on_click(move |_, window, cx| perform(command, Some(target.clone()), window, cx))
        };
        h_flex()
            .flex_none()
            // A narrow window takes a second line for what does not fit
            .flex_wrap()
            .min_h(rems(2.))
            .px_3()
            .py_1()
            .gap_x_2()
            .gap_y_1()
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .child(
                Icon::new(IconName::Lock)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .font_family(theme.mono_font_family.clone())
                    .child(format::short_id(&self.version.commit).to_owned()),
            )
            .child(
                div()
                    .px_1p5()
                    .rounded(theme.radius)
                    .bg(theme.muted)
                    .text_color(theme.muted_foreground)
                    .child(t!("browse.read_only")),
            )
            .child(div().flex_1())
            .when(!gone, |this| {
                this.child(command(
                    "browse-restore",
                    t!("browse.restore"),
                    &registry::RESTORE_FILE,
                ))
            })
            .child(command(
                "browse-history",
                t!("browse.history"),
                &registry::FILE_HISTORY,
            ))
            .child(
                Button::new("browse-lines")
                    .xsmall()
                    .ghost()
                    .label(t!("app.lines.button"))
                    .tooltip(t!("app.lines.select_hint"))
                    .on_click(cx.listener(|this, _, window, cx| this.show_lines(window, cx))),
            )
            .when(!gone, |this| {
                let target = target.clone();
                this.child(command(
                    "browse-export",
                    t!("browse.export"),
                    &registry::EXPORT_FILE,
                ))
                .child(
                    common::icon_button(
                        "browse-open",
                        IconName::ExternalLink,
                        registry::OPEN_VERSION.label(),
                    )
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        perform(&registry::OPEN_VERSION, Some(target.clone()), window, cx);
                    }),
                )
            })
            .into_any_element()
    }
}

/// Looking at an old file or taking it back is why most people come here.
const MENU: [&[&Command]; 4] = [
    &[
        &registry::OPEN_VERSION,
        &registry::EDIT_OUTSIDE,
        &registry::REVEAL_FILE,
    ],
    &[
        &registry::RESTORE_FILE,
        &registry::RESTORE_FILE_INDEX,
        &registry::EXPORT_FILE,
    ],
    &[
        &registry::FILE_HISTORY,
        &registry::LINE_HISTORY,
        &registry::WEB_FILE,
    ],
    &[&registry::COPY_PATH, &registry::COPY_FULL_PATH],
];

fn folder_menu(menu: PopupMenu, view: &Entity<BrowseView>, path: &str, cx: &App) -> PopupMenu {
    let this = view.read(cx);
    let changes = this.outline.changes_in(path);
    let open = this.shape.is_open(path);
    let toggled = (view.downgrade(), path.to_owned());
    let fold = if open {
        t!("browse.close_folder")
    } else {
        t!("browse.open_folder")
    };
    let check = if !this.shape.narrows() {
        Ok(())
    } else {
        Err(t!("browse.filtered"))
    };
    let copied = path.to_owned();
    let menu = menu
        .item(own_item(fold, &check, move |_, cx| {
            let _ = toggled.0.update(cx, |this, cx| this.toggle(&toggled.1, cx));
        }))
        .item(own_item(t!("browse.copy_folder"), &Ok(()), move |_, cx| {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copied.clone()));
        }));
    if changes.is_empty() {
        return menu;
    }
    // Only what the commit changed: taking back a whole folder is a matter for the commit
    let source = FileSource::Commit(this.version.commit.clone());
    let target = Target::new(&this.repo, Object::Files(Files::new(source, changes)));
    items(
        menu.separator()
            .label(t!("browse.changed_in", count = target.object.count())),
        &[
            &registry::RESTORE_FILE,
            &registry::EXPORT_FILE,
            &registry::COPY_PATH,
        ],
        &target,
        cx,
    )
}

/// Choices next to each other. The fill of the chosen one slides.
fn segments(
    id: &'static str,
    label: String,
    mark: &Mark,
    choices: impl IntoIterator<Item = (&'static str, String, bool)>,
    cx: &mut Context<BrowseView>,
    choose: impl Fn(&mut BrowseView, usize, &mut Window, &mut Context<BrowseView>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let (radius, strong, quiet) = (theme.radius, theme.foreground, theme.muted_foreground);
    let look = Look {
        fill: surface::raised_fill(cx),
        border: None,
        shadows: surface::raised(cx),
        radius,
    };
    let track = theme.foreground.opacity(0.06);
    let choose = std::rc::Rc::new(choose);
    let choices: Vec<AnyElement> = choices
        .into_iter()
        .enumerate()
        .map(|(ix, (id, name, chosen))| {
            let choose = choose.clone();
            h_flex()
                .id(id)
                .test_support()
                .role(gpui_kit::Role::RadioButton)
                .aria_label(name.clone())
                .aria_selected(chosen)
                .tab_index(0)
                .relative()
                .h_full()
                .min_w_0()
                .px_2()
                .rounded(radius)
                .cursor_pointer()
                .text_color(if chosen { strong } else { quiet })
                .hover(|this| this.text_color(strong))
                .when(chosen, |this| this.child(mark.spot(id)))
                .child(div().relative().truncate().child(name))
                .on_click(cx.listener(move |this, _, window, cx| choose(this, ix, window, cx)))
                .into_any_element()
        })
        .collect();
    h_flex()
        .id(id)
        .role(gpui_kit::Role::RadioGroup)
        .aria_label(label)
        .relative()
        .when(id == "browse-kinds", |this| this.flex_none())
        .min_w_0()
        .h(rems(1.75))
        .p(px(2.))
        .rounded(radius)
        .bg(track)
        .text_xs()
        .child(mark.layer(look))
        .children(choices)
        .into_any_element()
}

impl Render for BrowseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.enter_list(window, cx);
        let title = self.render_title(window, cx);
        let content = if self.tree.value.is_some() {
            h_resizable("browse-split")
                .on_resize(common::Split::Browse.keep())
                .child(
                    resizable_panel()
                        .size(common::Split::Browse.size(px(360.), cx))
                        .size_range(px(260.)..px(720.))
                        .child(
                            div()
                                .size_full()
                                .pr_1()
                                .child(surface::sheet(cx).child(self.render_side(cx))),
                        ),
                )
                .child(
                    resizable_panel().size_range(px(360.)..px(10_000.)).child(
                        div()
                            .size_full()
                            .pl_1()
                            .child(surface::sheet(cx).child(self.render_file(window, cx))),
                    ),
                )
                .into_any_element()
        } else if let Some(error) = self.tree.error.clone() {
            let owner = cx.entity().downgrade();
            surface::sheet(cx)
                .child(common::error(
                    "browse-error",
                    &error,
                    move |window, cx| {
                        let _ = owner.update(cx, |this, cx| this.load(window, cx));
                    },
                    window,
                    cx,
                ))
                .into_any_element()
        } else {
            surface::sheet(cx)
                .when(self.tree.is_slow(), |this| this.child(common::loading_rows(cx)))
                .into_any_element()
        };
        v_flex()
            .id("browse-window")
            .test_support()
            .size_full()
            .bg(surface::base(cx))
            .text_color(cx.theme().foreground)
            .key_context(APP_CONTEXT)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_action(|_: &CloseTab, window, _| window.remove_window())
            .on_action(cx.listener(|this, _: &Search, window, cx| this.search(window, cx)))
            .on_action(cx.listener(|this, _: &NextChange, window, cx| this.step_change(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousChange, window, cx| this.step_change(false, window, cx)),
            )
            .child(title)
            .child(div().flex_1().min_h_0().px_2().pb_2().child(content))
    }
}
