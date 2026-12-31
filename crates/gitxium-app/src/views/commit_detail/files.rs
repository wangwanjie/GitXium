//! The changed files of a commit, as a plain list or as a tree of folders: what is on screen, what the keys and clicks
//! do, and how the rows look. "Place" is the position of a file in the order of the list on show, and "row" the
//! position of anything on screen; without folders they are the same.

use std::{rc::Rc, sync::Arc};

use gitxium_core::model::{DiffSource, FileChange};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, InteractiveElement as _, IntoElement, KeyDownEvent, Modifiers,
    MouseButton, ParentElement as _, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
    base::motion::TransitionState,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex,
        menu::{ContextMenuExt as _, PopupMenu, ShowContextMenu},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{
    super::{
        common, list,
        preview::{Items, PreviewFile, PreviewList},
        segments::{Segment, Segments, segments},
        unfold::{self, Entrance},
    },
    CommitDetailEvent, CommitDetailView, Loaded, changed_file, file_menu,
    tree::{Kind, NodeIx, Shown},
};
use crate::{
    actions::{
        Activate, ExtendFirst, ExtendLast, ExtendNext, ExtendPrevious, LIST_CONTEXT, QuickPreview,
        SelectFirst, SelectLast, SelectNext, SelectPrevious, registry,
        target::{FileSource, Files, Object, Target},
    },
    commands::open_clicked,
    format,
    icons::IconName,
    settings::{settings, update_settings},
};

const ROW_HEIGHT: f32 = 1.87;
/// Deeper folders are not moved further to the right, which would leave no space for names.
const MAX_INDENT: usize = 12;

/// How the files are listed.
pub(super) struct Listing {
    is_tree: bool,
    shown: Shown,
    /// The folder the keyboard is on. The file it was on before is still the one with the diff.
    pub(super) folder: Option<NodeIx>,
    entrance: Entrance,
    /// The mark of the chosen look.
    chosen: TransitionState<f32>,
}

impl Listing {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            is_tree: settings(cx).history.tree,
            shown: Shown::default(),
            folder: None,
            entrance: Entrance::default(),
            chosen: TransitionState::default(),
        }
    }
}

/// What a row stands for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// By its place.
    File(usize),
    Folder(NodeIx),
}

impl CommitDetailView {
    /// Lists the files of a commit that has just been read, with every folder open.
    pub(super) fn start_listing(&mut self) {
        self.listing.folder = None;
        self.listing.entrance = Entrance::default();
        self.listing.shown = match &self.detail.value {
            Some(loaded) => Shown::all_of(&loaded.tree),
            None => Shown::default(),
        };
    }

    /// Follows the choice between tree and list.
    pub(super) fn sync_look(&mut self, cx: &mut Context<Self>) {
        let is_tree = settings(cx).history.tree;
        if is_tree != self.listing.is_tree {
            self.listing.is_tree = is_tree;
            self.listing.folder = None;
            self.listing.entrance = Entrance::default();
            if let Some(path) = self.current.clone() {
                self.reveal(&path);
            }
            if let Some(row) = self.cursor_row() {
                self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            }
        }
        cx.notify();
    }

    fn file_ix(&self, place: usize) -> Option<usize> {
        let loaded = self.detail.value.as_ref()?;
        if self.listing.is_tree {
            loaded.tree.order.get(place).copied()
        } else {
            Some(place)
        }
    }

    pub(super) fn file_at(&self, place: usize) -> Option<&FileChange> {
        self.detail.value.as_ref()?.files.get(self.file_ix(place)?)
    }

    fn place_of(&self, path: &str) -> Option<usize> {
        let loaded = self.detail.value.as_ref()?;
        let ix = *loaded.index.get(path)?;
        if self.listing.is_tree {
            loaded.tree.places.get(ix).copied()
        } else {
            Some(ix)
        }
    }

    fn file_count(&self) -> usize {
        self.detail.value.as_ref().map_or(0, |loaded| loaded.files.len())
    }

    fn row_count(&self) -> usize {
        if self.listing.is_tree {
            self.listing.shown.rows.len()
        } else {
            self.file_count()
        }
    }

    fn stop_at(&self, row: usize) -> Option<Stop> {
        if !self.listing.is_tree {
            return (row < self.file_count()).then_some(Stop::File(row));
        }
        let node = *self.listing.shown.rows.get(row)?;
        match self.detail.value.as_ref()?.tree.nodes.get(node)?.kind {
            Kind::File(place) => Some(Stop::File(place)),
            Kind::Folder { .. } => Some(Stop::Folder(node)),
        }
    }

    /// The row of a file, or of the closed folder it is in.
    fn row_of(&self, place: usize) -> Option<usize> {
        if !self.listing.is_tree {
            return Some(place);
        }
        let node = *self.detail.value.as_ref()?.tree.node_of.get(place)?;
        Some(self.listing.shown.row_of(node))
    }

    /// The row the keyboard is on.
    fn cursor_row(&self) -> Option<usize> {
        match self.listing.folder {
            Some(node) => Some(self.listing.shown.row_of(node)),
            None => self.row_of(self.place_of(self.current.as_ref()?)?),
        }
    }

    /// Opens the folders a file is in.
    pub(super) fn reveal(&mut self, path: &str) {
        if !self.listing.is_tree {
            return;
        }
        let (Some(loaded), Some(place)) = (self.detail.value.clone(), self.place_of(path)) else {
            return;
        };
        let node = loaded.tree.node_of[place];
        if !self.listing.shown.is_visible(node) {
            self.listing.shown.reveal(&loaded.tree, node);
            self.listing.entrance = Entrance::default();
        }
    }

    /// Puts the keyboard on a file and selects nothing else.
    pub(super) fn go_to(&mut self, path: String) {
        self.selected.select(path.clone());
        self.current = Some(path);
        self.listing.folder = None;
    }

    /// Puts the keyboard on a folder, which commands are about then. The diff stays.
    fn go_to_folder(&mut self, node: NodeIx) {
        self.selected = Default::default();
        self.listing.folder = Some(node);
    }

    fn go_to_row(&mut self, row: usize, cx: &mut Context<Self>) {
        match self.stop_at(row) {
            Some(Stop::File(place)) => {
                let Some(path) = self.file_at(place).map(|file| file.path.clone()) else {
                    return;
                };
                self.go_to(path);
                self.open_current(cx);
            }
            Some(Stop::Folder(node)) => self.go_to_folder(node),
            None => return,
        }
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let next = match (self.cursor_row(), forward) {
            (Some(row), true) => row + 1,
            (Some(row), false) => row.saturating_sub(1),
            (None, _) => 0,
        };
        self.go_to_row(next, cx);
    }

    /// Goes to the first or last row.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        self.go_to_row(
            if last {
                self.row_count().saturating_sub(1)
            } else {
                0
            },
            cx,
        );
    }

    /// Shows the diff of the file the keyboard is on. The keyboard stays in the list.
    fn open_current(&mut self, cx: &mut Context<Self>) {
        if let (Some(loaded), Some(path)) = (&self.detail.value, self.current.clone()) {
            cx.emit(CommitDetailEvent::OpenFile {
                commit: loaded.id.clone(),
                path,
            });
        }
    }

    /// All files as they are listed, those in closed folders included.
    fn paths(&self) -> Vec<String> {
        let files = (0..self.file_count()).filter_map(|place| self.file_at(place));
        files.map(|file| file.path.clone()).collect()
    }

    /// The files of a folder.
    fn files_in(&self, node: NodeIx) -> Vec<FileChange> {
        let Some(loaded) = &self.detail.value else {
            return Vec::new();
        };
        let files = loaded.tree.files(node).filter_map(|place| self.file_at(place));
        files.cloned().collect()
    }

    fn click(&mut self, path: String, modifiers: Modifiers, cx: &mut Context<Self>) {
        if modifiers.shift {
            let place = self.place_of(&path);
            let start = self.listing.folder.zip(place).map(|(node, place)| {
                let below = self.detail.value.as_ref().map(|loaded| loaded.tree.files(node));
                below.is_some_and(|files| place >= files.start)
            });
            if let Some(forward) = start {
                self.anchor_at_folder(forward);
            }
        }
        let shown = if modifiers.shift { self.paths() } else { Vec::new() };
        self.selected.click(path.clone(), modifiers, || shown, cx);
        self.current = Some(path);
        self.listing.folder = None;
        cx.notify();
    }

    /// A range that starts at a folder starts with its files, or next to them if it leads away from an open one.
    fn anchor_at_folder(&mut self, forward: bool) {
        let (Some(node), true) = (self.listing.folder, self.selected.is_empty()) else {
            return;
        };
        let Some(loaded) = self.detail.value.clone() else {
            return;
        };
        let files = loaded.tree.files(node);
        let place = match (forward, self.listing.shown.is_closed(node)) {
            (true, _) => files.start,
            (false, true) => files.end - 1,
            (false, false) => files.start.saturating_sub(1),
        };
        if let Some(path) = self.file_at(place).map(|file| file.path.clone()) {
            self.selected.select(path);
        }
    }

    /// Takes the range to a row. Going over a closed folder takes all of its files.
    fn extend_to(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(stop) = self.stop_at(row) else {
            return;
        };
        let place = match stop {
            Stop::File(place) => place,
            Stop::Folder(node) => {
                let Some(files) = self.detail.value.as_ref().map(|loaded| loaded.tree.files(node)) else {
                    return;
                };
                let anchor = self.selected.anchor().and_then(|path| self.place_of(path));
                let is_after = anchor.is_some_and(|anchor| anchor < files.start);
                match (is_after, self.listing.shown.is_closed(node)) {
                    (true, true) => files.end - 1,
                    // The files of an open folder are still to come
                    (true, false) => files.start - 1,
                    (false, _) => files.start,
                }
            }
        };
        let Some(path) = self.file_at(place).map(|file| file.path.clone()) else {
            return;
        };
        self.selected.extend(path.clone(), &self.paths());
        match stop {
            Stop::File(_) => {
                self.current = Some(path);
                self.listing.folder = None;
            }
            Stop::Folder(node) => self.listing.folder = Some(node),
        }
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Grows or shrinks the range with the keyboard: by one row, or to an end of the list.
    fn extend(&mut self, forward: bool, to_end: bool, cx: &mut Context<Self>) {
        let last = self.row_count().saturating_sub(1);
        let row = match self.cursor_row() {
            _ if to_end => {
                if forward {
                    last
                } else {
                    0
                }
            }
            Some(row) if forward => (row + 1).min(last),
            Some(row) => row.saturating_sub(1),
            None => 0,
        };
        self.anchor_at_folder(forward);
        self.extend_to(row, cx);
    }

    /// Several selected files as they are listed.
    fn several(&self) -> Option<Object> {
        if self.selected.len() < 2 {
            return None;
        }
        let loaded = self.detail.value.as_ref()?;
        let files = (0..self.file_count()).filter_map(|place| self.file_at(place));
        let files: Vec<FileChange> = files
            .filter(|file| self.selected.contains(&file.path))
            .cloned()
            .collect();
        let source = FileSource::Commit(loaded.id.clone());
        (files.len() > 1).then(|| Object::Files(Files::new(source, files)))
    }

    /// What the menu of a file is about: the whole selection if it belongs to that, otherwise that file alone.
    fn files_at(&self, loaded: &Loaded, file: &FileChange) -> Object {
        self.several()
            .filter(|_| self.selected.contains(&file.path))
            .unwrap_or_else(|| changed_file(loaded, file))
    }

    /// The folder the keyboard is on, unless a range was taken there.
    fn folder_object(&self) -> Option<Object> {
        let node = self.listing.folder.filter(|_| self.selected.is_empty())?;
        let source = FileSource::Commit(self.detail.value.as_ref()?.id.clone());
        Some(Object::Files(Files::new(source, self.files_in(node))))
    }

    /// The selected files, those of the folder the keyboard is on, or the opened or highlighted one, as an object for
    /// commands.
    pub fn selection(&self) -> Option<Object> {
        let loaded = self.detail.value.as_ref()?;
        if Some(&loaded.id) != self.id.as_ref() {
            return None;
        }
        if let Some(object) = self.several().or_else(|| self.folder_object()) {
            return Some(object);
        }
        // What is highlighted counts, even when the diff shows another file
        let path = if self.selected.len() == 1 {
            let mut known = self.selected.ids();
            known.next()
        } else {
            self.open_file.as_ref().or(self.current.as_ref())
        };
        let ix = *loaded.index.get(path?)?;
        Some(changed_file(loaded, loaded.files.get(ix)?))
    }

    /// The files of the commit, starting at the opened one.
    pub fn preview(&self) -> Option<PreviewList> {
        self.preview_of(self.id.as_ref()?, self.open_file.as_ref()?)
    }

    pub fn preview_of(&self, commit: &str, path: &str) -> Option<PreviewList> {
        let loaded = self.detail.value.clone().filter(|loaded| loaded.id == commit)?;
        let (ix, is_tree) = (self.place_of(path)?, self.listing.is_tree);
        Some(PreviewList::Files(Items {
            count: loaded.files.len(),
            ix,
            get: Rc::new(move |place| {
                let source = DiffSource::Commit {
                    id: loaded.id.clone(),
                };
                let ix = if is_tree {
                    *loaded.tree.order.get(place)?
                } else {
                    place
                };
                Some(PreviewFile::new(source, loaded.files.get(ix)?))
            }),
        }))
    }

    /// The file or folder the keyboard is on.
    fn below_cursor(&self) -> Option<Object> {
        if let Some(node) = self.listing.folder {
            let source = FileSource::Commit(self.detail.value.as_ref()?.id.clone());
            return Some(Object::Files(Files::new(source, self.files_in(node))));
        }
        let loaded = self.detail.value.as_ref()?;
        let place = self.place_of(self.current.as_ref()?)?;
        Some(changed_file(loaded, self.file_at(place)?))
    }

    fn opened_place(&self) -> Option<usize> {
        self.place_of(self.open_file.as_ref()?)
    }

    /// Whether there is a file after or before the opened one.
    pub fn has_neighbour(&self, forward: bool) -> bool {
        let count = self.file_count();
        self.opened_place()
            .is_some_and(|place| if forward { place + 1 < count } else { place > 0 })
    }

    /// Opens the file after or before the opened one, also where a folder hides it.
    pub fn step_file(&mut self, forward: bool, cx: &mut Context<Self>) {
        let place = match (self.opened_place(), forward) {
            (None, _) => 0,
            (Some(place), true) => (place + 1).min(self.file_count().saturating_sub(1)),
            (Some(place), false) => place.saturating_sub(1),
        };
        self.open_at(place, cx);
    }

    /// Opens the first or last file instead of the opened one.
    pub fn jump_file(&mut self, last: bool, cx: &mut Context<Self>) {
        let place = if last {
            self.file_count().saturating_sub(1)
        } else {
            0
        };
        self.open_at(place, cx);
    }

    fn open_at(&mut self, place: usize, cx: &mut Context<Self>) {
        let Some(path) = self.file_at(place).map(|file| file.path.clone()) else {
            return;
        };
        self.reveal(&path);
        if let Some(row) = self.row_of(place) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        if let Some(loaded) = &self.detail.value {
            cx.emit(CommitDetailEvent::OpenFile {
                commit: loaded.id.clone(),
                path,
            });
        }
    }

    /// Opens or closes a folder and puts the keyboard on it.
    fn set_open(&mut self, node: NodeIx, open: bool, cx: &mut Context<Self>) {
        let Some(loaded) = self.detail.value.clone() else {
            return;
        };
        self.listing.entrance = if open {
            Entrance::of(self.listing.shown.open(&loaded.tree, node))
        } else {
            self.listing.shown.close(&loaded.tree, node);
            Entrance::default()
        };
        self.go_to_folder(node);
        cx.notify();
    }

    fn toggle_folder(&mut self, node: NodeIx, cx: &mut Context<Self>) {
        let is_closed = self.listing.shown.is_closed(node);
        self.set_open(node, is_closed, cx);
    }

    /// Opens every folder, or closes them all while one is open.
    fn toggle_all_folders(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.detail.value.clone() else {
            return;
        };
        self.listing.entrance = Entrance::default();
        if self.listing.shown.has_open(&loaded.tree) {
            self.listing.shown.close_all(&loaded.tree);
            self.leave_hidden(&loaded);
        } else {
            self.listing.shown.open_all(&loaded.tree);
        }
        if let Some(row) = self.cursor_row() {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Commands must not reach what cannot be seen, so the keyboard goes to the folder that hides it.
    fn leave_hidden(&mut self, loaded: &Loaded) {
        let shown = &self.listing.shown;
        let node_of = |path: &String| {
            let place = loaded.tree.places.get(*loaded.index.get(path)?)?;
            loaded.tree.node_of.get(*place).copied()
        };
        let cursor = self.listing.folder.or_else(|| node_of(self.current.as_ref()?));
        let hidden = cursor.filter(|node| !shown.is_visible(*node));
        let folder = hidden.and_then(|node| shown.rows.get(shown.row_of(node)).copied());
        if let Some(folder) = folder {
            self.go_to_folder(folder);
        } else {
            self.selected
                .retain(|path| node_of(path).is_some_and(|node| shown.is_visible(node)));
        }
    }

    /// Left closes a folder or goes to the one around it, right opens it or goes into it.
    fn on_side_key(&mut self, right: bool, cx: &mut Context<Self>) {
        let (Some(loaded), Some(row)) = (self.detail.value.clone(), self.cursor_row()) else {
            return;
        };
        let Some(node) = self.listing.shown.rows.get(row).copied() else {
            return;
        };
        let is_folder = loaded.tree.is_folder(node);
        let is_closed = self.listing.shown.is_closed(node);
        if right {
            if is_folder && is_closed {
                self.set_open(node, true, cx);
            } else if is_folder {
                self.go_to_row(row + 1, cx);
            }
        } else if is_folder && !is_closed {
            self.set_open(node, false, cx);
        } else if let Some(parent) = loaded.tree.nodes[node].parent {
            self.go_to_row(self.listing.shown.row_of(parent), cx);
        }
    }

    fn render_files_header(
        &self,
        loaded: &Loaded,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = t!("past.tree.title");
        let count = loaded.files.len();
        let (additions, deletions) = loaded.totals;
        let fold = (self.listing.is_tree && loaded.tree.has_folders()).then(|| {
            let (icon, label) = if self.listing.shown.has_open(&loaded.tree) {
                (IconName::FoldVertical, t!("past.tree.fold"))
            } else {
                (IconName::UnfoldVertical, t!("past.tree.unfold"))
            };
            common::icon_button("fold-files", icon, label)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_all_folders(cx)))
        });
        let looks = Segments {
            id: "files-look",
            label: title.clone(),
            all: vec![
                Segment {
                    id: "files-tree",
                    icon: IconName::ListTree,
                    label: t!("past.tree.tree"),
                },
                Segment {
                    id: "files-flat",
                    icon: IconName::List,
                    label: t!("past.tree.flat"),
                },
            ],
            chosen: usize::from(!self.listing.is_tree),
        };
        let choose = |ix: usize, cx: &mut App| {
            update_settings(cx, |settings| settings.history.tree = ix == 0);
        };
        let looks = segments(looks, &self.listing.chosen, choose, window, cx);
        h_flex()
            .id("files-header")
            .test_support()
            .aria_label(format!("{title} {count}"))
            .h_9()
            .flex_none()
            .pl_4()
            .pr_3()
            .gap_2()
            .text_sm()
            .child(div().min_w_0().truncate().font_semibold().child(title))
            .child(
                div()
                    .flex_none()
                    .px_1p5()
                    .rounded_full()
                    .bg(cx.theme().foreground.opacity(0.08))
                    .text_xs()
                    .child(count.to_string()),
            )
            .child(common::counts(additions, deletions, cx))
            .child(div().flex_1())
            .children(fold)
            .child(looks)
            .into_any_element()
    }

    pub(super) fn render_files(
        &self,
        loaded: &Arc<Loaded>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = uniform_list(
            "commit-files",
            self.row_count(),
            cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                range
                    .filter_map(|row| {
                        let element = this.render_row(row, window, cx)?;
                        Some(this.listing.entrance.apply(row, element, window, cx))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .px_2()
        .track_scroll(&self.scroll);
        v_flex()
            .relative()
            .flex_1()
            // A long message scrolls before the files disappear
            .min_h(rems(5.))
            .min_w_0()
            .child(self.render_files_header(loaded, window, cx))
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
                        if !list::owns_key(&this.focus, window, cx) {
                            return;
                        }
                        if let Some(node) = this.listing.folder {
                            this.toggle_folder(node, cx);
                        } else {
                            this.open_current(cx);
                            cx.emit(CommitDetailEvent::EnterDiff);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                        let target = this.below_cursor().map(|files| Target::new(&this.repo, files));
                        list::preview(&registry::PREVIEW_FILES, target, &this.focus, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                        if let Some(row) = this.cursor_row() {
                            this.focus.focus(window, cx);
                            this.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                            this.anchor.open_menu(window, cx);
                        }
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        let key = event.keystroke.key.as_str();
                        let is_plain = !event.keystroke.modifiers.modified();
                        if this.listing.is_tree && is_plain && ["left", "right"].contains(&key) {
                            this.on_side_key(key == "right", cx);
                            cx.stop_propagation();
                        }
                    }))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.glide.layer(cx.theme().list_hover, cx.theme().radius))
                    .child(rows)
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            // Without files there is nothing to share the space with
            .map(|this| {
                if loaded.files.is_empty() {
                    this.border_t_1().border_color(cx.theme().border)
                } else {
                    this.child(self.render_message_edge(cx))
                }
            })
            .into_any_element()
    }

    fn render_row(&self, row: usize, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.stop_at(row)? {
            Stop::File(place) => self.render_file(place, cx),
            Stop::Folder(node) => self.render_folder(node, window, cx),
        }
    }

    /// What files and folders have in common.
    fn row_base(
        id: gpui_kit::ElementId,
        depth: usize,
        is_lit: bool,
        cx: &App,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        h_flex()
            .id(id)
            .h(rems(ROW_HEIGHT))
            .w_full()
            .pr_2()
            .pl(rems(0.5 + depth.min(MAX_INDENT) as f32))
            .gap_2()
            .rounded(cx.theme().radius)
            .text_sm()
            .when(is_lit, |this| this.bg(common::selection(cx)))
    }

    fn render_file(&self, place: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let loaded = self.detail.value.clone()?;
        let ix = self.file_ix(place)?;
        let file = loaded.files.get(ix)?;
        let node = loaded
            .tree
            .node_of
            .get(place)
            .and_then(|node| loaded.tree.nodes.get(*node));
        let depth = node.filter(|_| self.listing.is_tree).map_or(0, |node| node.depth);
        let (commit, path) = (loaded.id.clone(), file.path.clone());
        let is_cursor = self.listing.folder.is_none() && self.current.as_ref() == Some(&file.path);
        let is_lit = if self.selected.is_empty() {
            is_cursor
        } else {
            self.selected.contains(&file.path)
        };
        let opened = Files::new(FileSource::Commit(loaded.id.clone()), vec![file.clone()]);
        let pressed_path = path.clone();
        let on_click = cx.listener(move |this, event: &ClickEvent, window, cx| {
            let modifiers = event.modifiers();
            this.click(path.clone(), modifiers, cx);
            // Several are selected for a command and not to look at them
            if !modifiers.shift && !modifiers.secondary(cx) {
                cx.emit(CommitDetailEvent::OpenFile {
                    commit: commit.clone(),
                    path: path.clone(),
                });
            }
            if common::is_double_click(event) {
                open_clicked(&this.repo, opened.clone(), window, cx);
            }
        });
        let label = if self.listing.is_tree {
            // The folder is above it
            let name = format::split_path(&file.path).1.to_owned();
            div().flex_1().min_w_0().truncate().child(name).into_any_element()
        } else {
            common::path_label(&file.path, cx).into_any_element()
        };
        let row = Self::row_base(("commit-file", place).into(), depth, is_lit, cx)
            // Below the icon of its folder
            .when(depth > 0, |this| this.child(div().flex_none().w(rems(0.4))))
            .child(common::change_badge(file.kind, cx))
            .child(label)
            .child(common::line_counts(file, cx))
            .on_click(on_click);
        let owner = cx.entity().downgrade();
        let element = div()
            .id(("commit-file-row", place))
            .test_support()
            .relative()
            .w_full()
            .role(gpui_kit::Role::ListItem)
            .aria_label(file.path.clone())
            .aria_selected(is_lit)
            .when(!is_lit, |this| {
                this.child(self.glide.row(SharedString::from(file.path.clone()).into()))
            })
            .child(row)
            .when(is_cursor, |this| this.child(self.anchor.mark()))
            .capture_any_mouse_down(
                cx.listener(move |this, event: &gpui_kit::MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    // A right click outside the selection is about that file alone
                    if event.button == MouseButton::Right && !this.selected.contains(&pressed_path) {
                        this.go_to(pressed_path.clone());
                        this.open_current(cx);
                    }
                    cx.notify();
                }),
            )
            .context_menu(move |menu, window, cx| {
                let Some(owner) = owner.upgrade() else {
                    return menu;
                };
                let this = owner.read(cx);
                let Some(file) = loaded.files.get(ix) else {
                    return menu;
                };
                let object = this.files_at(&loaded, file);
                menu_of(menu, object, this, window, cx)
            });
        Some(element.into_any_element())
    }

    fn render_folder(&self, node: NodeIx, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let loaded = self.detail.value.clone()?;
        let known = loaded.tree.nodes.get(node)?;
        let Kind::Folder {
            path, label, files, ..
        } = &known.kind
        else {
            return None;
        };
        let is_closed = self.listing.shown.is_closed(node);
        let is_cursor = self.listing.folder == Some(node);
        let is_chosen = |place: usize| {
            let file = self.file_at(place);
            file.is_some_and(|file| self.selected.contains(&file.path))
        };
        let is_lit = if self.selected.is_empty() {
            is_cursor
        } else {
            // Stands for the files it hides
            is_closed && self.selected.len() >= files.len() && files.clone().all(is_chosen)
        };
        let count = t!("app.common.file_count", count = files.len());
        let muted = cx.theme().muted_foreground;
        let arrow = unfold::arrow(path, !is_closed, window, cx).text_color(muted);
        let row = Self::row_base(("commit-folder", node).into(), known.depth, is_lit, cx)
            .gap_1p5()
            .child(arrow)
            .child(Icon::new(IconName::Folder).small().text_color(muted))
            .child(div().min_w_0().truncate().child(label.clone()))
            .child(div().flex_none().text_xs().text_color(muted).child(count.clone()))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.click_folder(node, event.modifiers(), cx);
            }));
        let key = SharedString::from(format!("commit-folder:{path}"));
        let owner = cx.entity().downgrade();
        let element = div()
            .id(key.clone())
            .test_support()
            .relative()
            .w_full()
            .role(gpui_kit::Role::ListItem)
            .aria_label(format!("{path} {count}"))
            .aria_selected(is_lit)
            .aria_expanded(!is_closed)
            .when(!is_lit, |this| this.child(self.glide.row(key.into())))
            .child(row)
            .when(is_cursor, |this| this.child(self.anchor.mark()))
            .capture_any_mouse_down(
                cx.listener(move |this, event: &gpui_kit::MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    if event.button == MouseButton::Right {
                        this.go_to_folder(node);
                    }
                    cx.notify();
                }),
            )
            .context_menu(move |menu, window, cx| {
                let Some(owner) = owner.upgrade() else {
                    return menu;
                };
                let this = owner.read(cx);
                let source = FileSource::Commit(loaded.id.clone());
                let object = Object::Files(Files::new(source, this.files_in(node)));
                menu_of(menu, object, this, window, cx)
            });
        Some(element.into_any_element())
    }

    /// Alone a click opens or closes the folder, with the primary key it adds its files or takes them out, and with
    /// Shift it takes the range there.
    fn click_folder(&mut self, node: NodeIx, modifiers: Modifiers, cx: &mut Context<Self>) {
        if modifiers.shift {
            let row = self.listing.shown.row_of(node);
            let is_after = self.cursor_row().is_none_or(|cursor| cursor <= row);
            self.anchor_at_folder(is_after);
            self.extend_to(row, cx);
        } else if modifiers.secondary(cx) {
            let files = self.files_in(node).into_iter();
            let paths: Vec<String> = files.map(|file| file.path).collect();
            self.selected.toggle_all(&paths);
            if self.selected.is_empty() {
                self.listing.folder = None;
            }
            cx.notify();
        } else {
            self.toggle_folder(node, cx);
        }
    }
}

fn menu_of(menu: PopupMenu, object: Object, view: &CommitDetailView, window: &Window, cx: &App) -> PopupMenu {
    let title = match &object {
        Object::Files(files) => files.title(),
        other => other.name(),
    };
    let target = Target::new(&view.repo, object);
    // By default half of the window, which would cut off the end
    let menu = menu.max_h(window.viewport_size().height * 0.9);
    file_menu(menu.label(title), &target, cx)
}
