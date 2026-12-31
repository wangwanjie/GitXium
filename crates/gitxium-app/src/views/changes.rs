//! Working tree changes: staged and unstaged files, the diff, conflicts and the commit box.

use std::{rc::Rc, sync::Arc};

use gitxium_core::model::{ChangeKind, DiffSource, FileChange, Status};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    Modifiers, MouseButton, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle,
    Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, ShowContextMenu},
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::{
    commit_box::CommitBox,
    common,
    conflict::ConflictView,
    diff_pane::{DiffPane, DiffPaneEvent, DiffTarget},
    find::{self, FindBar, FindEvent, Finder},
    glide::Glide,
    list::{self, RowAnchor},
    local_files,
    luggage::{ProfessionalWork, TabView},
    preview::{Items, PreviewFile, PreviewList},
    selection::{self, Selection},
};
use crate::{
    actions::{
        Activate, ExtendFirst, ExtendLast, ExtendNext, ExtendPrevious, LIST_CONTEXT, QuickPreview,
        SelectFirst, SelectLast, SelectNext, SelectPrevious, StageSelected, ToggleStage, UnstageSelected,
        items,
        keymap::is_repeat,
        own_item, perform,
        registry::{self, Command},
        target::{FileSource, Files, Object, Target},
    },
    commands,
    icons::IconName,
    settings::settings,
    state::{RepoEvent, RepoState},
};

const ROW_HEIGHT: f32 = 1.87;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Conflicts,
    Staged,
    Unstaged,
}

impl Group {
    fn files(self, status: &Status) -> &[FileChange] {
        match self {
            Self::Conflicts => &status.conflicts,
            Self::Staged => &status.staged,
            Self::Unstaged => &status.unstaged,
        }
    }

    fn source(self) -> FileSource {
        match self {
            Self::Conflicts => FileSource::Conflicts,
            Self::Staged => FileSource::Staged,
            Self::Unstaged => FileSource::Unstaged,
        }
    }

    fn title(self, count: usize) -> String {
        match self {
            Self::Conflicts => t!("app.changes.conflicts", count = count),
            Self::Staged => t!("app.changes.staged", count = count),
            Self::Unstaged => t!("app.changes.unstaged", count = count),
        }
    }
}

type Key = (Group, String);

impl selection::Row for Key {
    type Id = Self;

    fn id(&self) -> &Self {
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Header(Group),
    File(Group, usize),
}

pub struct ChangesView {
    repo: Entity<RepoState>,
    rows: Rc<Vec<Row>>,
    status: Arc<Status>,
    /// The file whose diff is shown.
    current: Option<Key>,
    /// The file to return to once the files are known.
    wanted: Option<(bool, String)>,
    /// Where the current file was, so staging it moves on to its neighbour.
    current_row: usize,
    selected: Selection<Key>,
    diff: Entity<DiffPane>,
    conflict: Entity<ConflictView>,
    pub commit_box: Entity<CommitBox>,
    find: Finder,
    anchor: RowAnchor,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    _subscriptions: Vec<Subscription>,
}

impl ChangesView {
    pub fn new(repo: Entity<RepoState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let diff = cx.new(|cx| {
            DiffPane::new(repo.clone(), cx)
                .walks()
                .fills()
                .editable()
                .commits()
        });
        let conflict = cx.new(|cx| ConflictView::new(repo.clone(), window, cx));
        let commit_box = cx.new(|cx| CommitBox::new(repo.clone(), window, cx));
        let subscriptions = vec![
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                if matches!(event, RepoEvent::Status) {
                    this.on_status(cx);
                }
            }),
            cx.subscribe_in(
                &diff,
                window,
                |this, _, event: &DiffPaneEvent, window, cx| match event {
                    DiffPaneEvent::Leave { forward } => this.walk(*forward, cx),
                    DiffPaneEvent::Looked => cx.notify(),
                    DiffPaneEvent::Commit(part) => {
                        this.commit_box.update(cx, |commit_box, cx| {
                            commit_box.commit_lines(part.clone(), window, cx)
                        });
                    }
                },
            ),
        ];
        let mut this = Self {
            repo,
            rows: Rc::default(),
            status: Arc::default(),
            current: None,
            wanted: None,
            current_row: 0,
            selected: Selection::default(),
            diff,
            conflict,
            commit_box,
            find: None,
            anchor: RowAnchor::default(),
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            _subscriptions: subscriptions,
        };
        this.on_status(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn describe(&self, view: &mut TabView, cx: &App) {
        view.changes_diff = self.diff.read(cx).look(cx);
        // The file to come back to is not found before the status is read, but must not be forgotten until then
        let (staged, path) = match (&self.wanted, &self.current) {
            (Some((staged, path)), _) => (*staged, Some(path)),
            (None, Some((group, path))) => (*group == Group::Staged, Some(path)),
            (None, None) => (false, None),
        };
        view.file = path.cloned();
        view.staged = staged;
    }

    /// A decision about a conflict is being checked, which only this view can finish.
    pub fn is_working(&self, cx: &App) -> bool {
        self.commit_box.read(cx).is_working() || self.conflict.read(cx).is_working()
    }

    pub fn pack(&self, cx: &App) -> ProfessionalWork {
        ProfessionalWork {
            message: self.commit_box.read(cx).pack(cx),
        }
    }

    pub fn unpack(
        &mut self,
        view: &TabView,
        work: Option<ProfessionalWork>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(work) = work {
            self.commit_box
                .update(cx, |commit_box, cx| commit_box.unpack(work.message, window, cx));
        }
        self.diff
            .update(cx, |diff, cx| diff.unpack(&view.changes_diff, cx));
        if let Some(path) = &view.file {
            self.wanted = Some((view.staged, path.clone()));
            self.on_status(cx);
        }
    }

    fn key(&self, row: usize) -> Option<Key> {
        match self.rows.get(row)? {
            Row::Header(_) => None,
            Row::File(group, ix) => Some((*group, group.files(&self.status).get(*ix)?.path.clone())),
        }
    }

    fn row_of(&self, key: &Key) -> Option<usize> {
        (0..self.rows.len()).find(|row| self.key(*row).as_ref() == Some(key))
    }

    fn on_status(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.repo.read(cx).status.value.clone() else {
            return;
        };
        let mut rows = Vec::new();
        for group in [Group::Conflicts, Group::Staged, Group::Unstaged] {
            let count = group.files(&status).len();
            if count > 0 {
                rows.push(Row::Header(group));
                rows.extend((0..count).map(|ix| Row::File(group, ix)));
            }
        }
        self.status = status;
        self.rows = Rc::new(rows);
        self.selected.prune(&self.keys());
        if let Some((staged, path)) = self.wanted.take() {
            let groups = if staged {
                [Group::Staged, Group::Conflicts, Group::Unstaged]
            } else {
                [Group::Conflicts, Group::Unstaged, Group::Staged]
            };
            let known = groups.map(|group| (group, path.clone()));
            if let Some(key) = known.into_iter().find(|key| self.row_of(key).is_some()) {
                self.selected.select(key.clone());
                self.current = Some(key);
            }
        }
        let row = self.current.as_ref().and_then(|key| self.row_of(key));
        match row {
            Some(row) => self.current_row = row,
            None => {
                let next = self
                    .file_row_from(self.current_row, true)
                    .or_else(|| self.file_row_from(self.current_row, false));
                self.current = next.and_then(|row| self.key(row));
                self.current_row = next.unwrap_or(0);
                match &self.current {
                    Some(key) => self.selected.select(key.clone()),
                    None => self.selected = Selection::default(),
                }
            }
        }
        self.show_current(true, cx);
        if let Some((bar, _)) = &self.find {
            bar.update(cx, |bar, cx| bar.refresh(cx));
        }
        cx.notify();
    }

    /// All files as they are listed.
    fn keys(&self) -> Vec<Key> {
        (0..self.rows.len()).filter_map(|row| self.key(row)).collect()
    }

    /// The nearest file row at or after (or before) a position, skipping headings.
    fn file_row_from(&self, row: usize, forward: bool) -> Option<usize> {
        let is_file = |row: &usize| matches!(self.rows.get(*row), Some(Row::File(..)));
        if forward {
            (row..self.rows.len()).find(is_file)
        } else {
            (0..=row.min(self.rows.len().saturating_sub(1)))
                .rev()
                .find(is_file)
        }
    }

    fn show_current(&mut self, reload: bool, cx: &mut Context<Self>) {
        let target = self.current.as_ref().and_then(|(group, path)| {
            let source = match group {
                Group::Conflicts => return None,
                Group::Staged => DiffSource::Staged,
                Group::Unstaged => DiffSource::Unstaged,
            };
            Some(DiffTarget {
                source,
                path: path.clone(),
            })
        });
        let conflict = match &self.current {
            Some((Group::Conflicts, path)) => Some(path.clone()),
            _ => None,
        };
        self.diff.update(cx, |diff, cx| {
            if diff.target() == target.as_ref() {
                if reload {
                    diff.reload(cx);
                }
            } else {
                diff.show(target, cx);
            }
        });
        self.conflict.update(cx, |view, cx| view.show(conflict, cx));
    }

    fn click(&mut self, row: usize, modifiers: Modifiers, cx: &mut Context<Self>) {
        let Some(key) = self.key(row) else {
            return;
        };
        let mut selected = std::mem::take(&mut self.selected);
        selected.click(key.clone(), modifiers, || self.keys(), cx);
        // Files of different groups have different commands, so a selection stays in one group
        selected.retain(|(group, _)| *group == key.0);
        self.selected = selected;
        if !modifiers.shift {
            self.current_row = row;
        }
        self.current = Some(key);
        self.show_current(false, cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let row = if forward {
            self.file_row_from(self.current_row + 1, true)
        } else {
            self.current_row
                .checked_sub(1)
                .and_then(|row| self.file_row_from(row, false))
        };
        if let Some(row) = row {
            self.click(row, Modifiers::none(), cx);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// Goes to the first or last file.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let row = if last {
            self.file_row_from(self.rows.len().saturating_sub(1), false)
        } else {
            self.file_row_from(0, true)
        };
        if let Some(row) = row {
            self.click(row, Modifiers::none(), cx);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    pub fn conflict(&self) -> &Entity<ConflictView> {
        &self.conflict
    }

    pub fn diff(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    /// Goes on to the changes of the next file. Conflicts have a page of their own and are left out.
    fn walk(&mut self, forward: bool, cx: &mut Context<Self>) {
        let row = if forward {
            self.file_row_from(self.current_row + 1, true)
        } else {
            self.current_row
                .checked_sub(1)
                .and_then(|row| self.file_row_from(row, false))
        };
        let row = row.filter(|row| !matches!(self.rows.get(*row), Some(Row::File(Group::Conflicts, _))));
        if row.is_some() {
            self.diff.update(cx, |diff, _| diff.arrive(forward));
            self.step(forward, cx);
        }
    }

    /// Row of the current file. After a range was selected that is its moving end, not `current_row`.
    fn cursor(&self) -> usize {
        let current = self.current.as_ref();
        (0..self.rows.len())
            .find(|row| current.is_some() && self.key(*row).as_ref() == current)
            .unwrap_or(self.current_row)
    }

    /// Grows or shrinks the range, which stays in the group it began in.
    fn extend(&mut self, forward: bool, cx: &mut Context<Self>) {
        let cursor = self.cursor();
        let row = if forward {
            Some(cursor + 1)
        } else {
            cursor.checked_sub(1)
        };
        let group = |row: usize| self.key(row).map(|(group, _)| group);
        if let Some(row) = row
            && group(row).is_some()
            && group(row) == group(self.current_row)
        {
            self.click(row, Modifiers::shift(), cx);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// Takes the range to the first or last file of the group it began in.
    fn extend_to_end(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(Row::File(group, _)) = self.rows.get(self.current_row).copied() else {
            return;
        };
        let is_same = |row: &Row| matches!(row, Row::File(other, _) if *other == group);
        let row = if last {
            self.rows.iter().rposition(is_same)
        } else {
            self.rows.iter().position(is_same)
        };
        if let Some(row) = row {
            self.click(row, Modifiers::shift(), cx);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// Paths of the selected files in a group. Renames also cover the old path.
    fn selected_paths(&self, group: Group) -> Vec<String> {
        let files = group.files(&self.status).iter();
        files
            .filter(|file| self.selected.contains(&(group, file.path.clone())))
            .flat_map(|file| file.old_path.iter().chain([&file.path]).cloned())
            .collect()
    }

    /// Starts at the current file and walks through all of them.
    pub fn preview(&self) -> Option<PreviewList> {
        let (group, path) = self.current.as_ref()?;
        Some(preview_from(&self.status, *group, path))
    }

    /// Finds in the diff while that has the keyboard, otherwise among the files.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff.read(cx).has_focus(window, cx) {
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
                let (status, query) = (self.status.clone(), query.clone());
                let from = self.current_row;
                bar.update(cx, |bar, cx| {
                    bar.search(from, move || matching_rows(&status, &query), cx);
                });
            }
            FindEvent::Go(row) => {
                self.click(*row, Modifiers::none(), cx);
                self.scroll.scroll_to_item(*row, ScrollStrategy::Nearest);
            }
            FindEvent::Close => self.focus.focus(window, cx),
        }
    }

    /// Stages or unstages, whatever the current file needs. `only` limits it to one direction.
    fn stage_selected(&mut self, only: Group, cx: &mut Context<Self>) {
        if self.current.as_ref().is_some_and(|(group, _)| *group == only) {
            self.toggle_stage(cx);
        }
    }

    fn toggle_stage(&mut self, cx: &mut Context<Self>) {
        let Some((group, _)) = &self.current else {
            return;
        };
        let paths = self.selected_paths(*group);
        match group {
            _ if paths.is_empty() => {}
            Group::Conflicts => {}
            Group::Staged => commands::unstage(&self.repo, paths, cx),
            Group::Unstaged => commands::stage(&self.repo, paths, cx),
        }
    }

    /// The selected files of the current group; ranges and additions never mix groups.
    pub fn selection(&self) -> Option<Object> {
        let (group, _) = self.current.as_ref()?;
        let files: Vec<FileChange> = group
            .files(&self.status)
            .iter()
            .filter(|file| self.selected.contains(&(*group, file.path.clone())))
            .cloned()
            .collect();
        (!files.is_empty()).then(|| Object::Files(Files::new(group.source(), files)))
    }

    /// What the menu of a row acts on: the whole selection if the row belongs to it, otherwise that file alone.
    fn files_at(&self, key: &Key) -> Option<Files> {
        if self.selected.contains(key)
            && let Some(Object::Files(files)) = self.selection()
        {
            return Some(files);
        }
        let (group, path) = key;
        let file = group.files(&self.status).iter().find(|file| file.path == *path)?;
        Some(Files::new(group.source(), vec![file.clone()]))
    }

    fn file_menu(&self, menu: PopupMenu, key: &Key, cx: &App) -> PopupMenu {
        let Some(files) = self.files_at(key) else {
            return menu;
        };
        let menu = menu.label(files.title());
        let menu = if key.0 == Group::Conflicts {
            self.side_items(
                menu,
                files.files.iter().map(|file| file.path.clone()).collect(),
                cx,
            )
        } else {
            menu
        };
        let is_new = files.files.iter().all(|file| file.kind == ChangeKind::Untracked);
        let target = Target::new(&self.repo, Object::Files(files));
        let index: &[&'static Command] = match key.0 {
            Group::Staged => &[
                &registry::UNSTAGE_FILES,
                &registry::STASH_FILES,
                &registry::EXPORT_FILES,
                &registry::KEEP_LOCAL,
                &registry::UNTRACK_FILES,
            ],
            // Discarding a new file deletes it, so the menu says that
            Group::Unstaged if is_new => &[
                &registry::STAGE_FILES,
                &registry::STASH_FILES,
                &registry::IGNORE_FILE,
                &registry::DELETE_FILES,
            ],
            Group::Unstaged => &[
                &registry::STAGE_FILES,
                &registry::STASH_FILES,
                &registry::EXPORT_FILES,
                &registry::KEEP_LOCAL,
                &registry::UNTRACK_FILES,
                &registry::DISCARD_FILES,
            ],
            Group::Conflicts => &[],
        };
        let menu = items(menu, &[&registry::PREVIEW_FILES], &target, cx);
        let menu = crate::commands::with_submodule_item(menu, &target, cx).separator();
        let mut menu = items(menu, index, &target, cx);
        if !index.is_empty() {
            menu = menu.separator();
        }
        let menu = items(
            menu,
            &[
                &registry::OPEN_FILE,
                &registry::EDIT_OUTSIDE,
                &registry::EXTERNAL_DIFF,
                &registry::REVEAL_FILE,
                &registry::FILE_HISTORY,
                &registry::BLAME,
            ],
            &target,
            cx,
        );
        let menu = items(
            menu.separator(),
            &[&registry::COPY_PATH, &registry::COPY_FULL_PATH],
            &target,
            cx,
        );
        commands::custom_items(menu, &target, cx)
    }

    /// Deciding files as a whole, which spares opening each of many that all go the same way.
    fn side_items(&self, menu: PopupMenu, paths: Vec<String>, cx: &App) -> PopupMenu {
        let (ours, theirs) = self.conflict.read(cx).side_names();
        let item = |side: String, is_theirs: bool| {
            let (repo, paths) = (self.repo.clone(), paths.clone());
            let label = t!("merging.take_side", side = side, count = paths.len());
            own_item(label, &Ok(()), move |_, cx| {
                commands::take_side(&repo, paths.clone(), is_theirs, cx);
            })
        };
        menu.item(item(ours, false)).item(item(theirs, true)).separator()
    }

    /// The button that opens the menu of a row, for those who do not think of a right click.
    fn render_more(&self, key: Key, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let button = common::icon_button("file-more", IconName::Ellipsis, t!("app.common.more")).xsmall();
        div()
            .flex_none()
            // A press on the button is no click on the row, which would reduce a selection to this file
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                button.dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, window, cx| {
                    let Some(view) = owner.upgrade() else {
                        return menu;
                    };
                    let menu = view.read(cx).file_menu(menu, &key, cx);
                    // The menu is built while the window is drawn, when nothing can be highlighted any more
                    let key = key.clone();
                    window.defer(cx, move |_, cx| {
                        view.update(cx, |this, cx| {
                            if !this.selected.contains(&key)
                                && let Some(row) = this.row_of(&key)
                            {
                                this.click(row, Modifiers::none(), cx);
                            }
                        });
                    });
                    menu
                }),
            )
            .into_any_element()
    }

    fn render_header(&self, group: Group, cx: &App) -> AnyElement {
        let count = group.files(&self.status).len();
        h_flex()
            .h(rems(ROW_HEIGHT))
            .w_full()
            .px_2()
            .gap_2()
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_semibold()
                    .text_color(cx.theme().muted_foreground)
                    .child(group.title(count)),
            )
            .map(|this| match group {
                Group::Conflicts => this,
                Group::Staged => this.child(
                    Button::new("unstage-all")
                        .xsmall()
                        .label(t!("app.changes.unstage_all"))
                        .on_click(|_, window, cx| perform(&registry::UNSTAGE_ALL, None, window, cx)),
                ),
                Group::Unstaged => this.child(
                    Button::new("stage-all")
                        .xsmall()
                        .label(t!("app.changes.stage_all"))
                        .on_click(|_, window, cx| perform(&registry::STAGE_ALL, None, window, cx)),
                ),
            })
            .into_any_element()
    }

    fn render_file(&self, row: usize, group: Group, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = group.files(&self.status).get(ix) else {
            return div().into_any_element();
        };
        let key = (group, file.path.clone());
        let selected = self.selected.contains(&key);
        let active = common::selection(cx);
        let owner = cx.entity().downgrade();
        let menu_key = key.clone();
        let path = file.path.clone();
        let toggle_paths: Vec<String> = file.old_path.iter().chain([&file.path]).cloned().collect();
        let repo = self.repo.clone();
        let (group_name, action) = match group {
            Group::Staged => ("staged", Some((IconName::Minus, t!("app.changes.unstage")))),
            Group::Unstaged => ("unstaged", Some((IconName::Plus, t!("app.changes.stage")))),
            Group::Conflicts => ("conflict", None),
        };
        h_flex()
            .id(SharedString::from(format!("{group_name}:{path}")))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(path.clone())
            .aria_selected(selected)
            .relative()
            .h(rems(ROW_HEIGHT))
            .w_full()
            .px_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .text_sm()
            .when(selected, |this| this.bg(active))
            .when(!selected, |this| this.child(self.glide.row(row.into())))
            .child(common::change_badge(file.kind, cx))
            .child(common::path_label(&file.path, cx))
            .children(
                (group == Group::Unstaged)
                    .then(|| local_files::phantom_mark(self.repo.read(cx), &file.path, cx))
                    .flatten(),
            )
            .child(common::line_counts(file, cx))
            .when(self.current.as_ref() == Some(&key), |this| {
                this.child(self.anchor.mark())
            })
            .when_some(action, |this, (icon, label)| {
                this.child(
                    common::icon_button("toggle-stage", icon, label)
                        .xsmall()
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            if group == Group::Staged {
                                commands::unstage(&repo, toggle_paths.clone(), cx);
                            } else {
                                commands::stage(&repo, toggle_paths.clone(), cx);
                            }
                        }),
                )
            })
            .child(self.render_more(key.clone(), cx))
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.click(row, event.modifiers(), cx);
                    if common::is_double_click(event)
                        && let Some(file) = group.files(&this.status).get(ix).cloned()
                    {
                        let files = Files::new(group.source(), vec![file]);
                        commands::open_clicked(&this.repo, files, window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    // The menu gives the focus back to where it was before
                    this.focus.focus(window, cx);
                    // A right click outside the selection acts on that file alone
                    if !this.selected.contains(&key) {
                        this.click(row, Modifiers::none(), cx);
                    }
                }),
            )
            .context_menu(move |menu, _, cx| match owner.upgrade() {
                Some(owner) => owner.read(cx).file_menu(menu, &menu_key, cx),
                None => menu,
            })
            .into_any_element()
    }

    fn render_files(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.repo.read(cx);
        if state.status.value.is_none() {
            if let Some(error) = state.status.error.clone() {
                let repo = self.repo.clone();
                return common::error(
                    "status-error",
                    &error,
                    move |_, cx| repo.update(cx, |repo, cx| repo.refresh_all(cx)),
                    window,
                    cx,
                );
            }
            return if state.status.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        }
        if self.rows.is_empty() {
            return common::empty(
                IconName::Check,
                t!("app.changes.clean_title"),
                t!("app.changes.clean_hint"),
                cx,
            );
        }
        let view = cx.entity();
        let list = uniform_list("changes", self.rows.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                range
                    .filter_map(|row| {
                        Some(match *this.rows.get(row)? {
                            Row::Header(group) => this.render_header(group, cx),
                            Row::File(group, ix) => this.render_file(row, group, ix, cx),
                        })
                    })
                    .collect()
            })
        })
        .size_full()
        .px_2()
        .pt_1()
        .track_scroll(&self.scroll);
        let radius = cx.theme().radius;
        self.glide.behind(list, radius, cx).into_any_element()
    }
}

fn preview_from(status: &Arc<Status>, group: Group, path: &str) -> PreviewList {
    const GROUPS: [Group; 3] = [Group::Conflicts, Group::Staged, Group::Unstaged];
    let before: usize = GROUPS
        .iter()
        .take_while(|other| **other != group)
        .map(|group| group.files(status).len())
        .sum();
    let in_group = group.files(status).iter().position(|file| file.path == path);
    let status = status.clone();
    PreviewList::Files(Items {
        count: GROUPS.iter().map(|group| group.files(&status).len()).sum(),
        ix: before + in_group.unwrap_or(0),
        get: Rc::new(move |mut ix| {
            for group in GROUPS {
                let files = group.files(&status);
                if let Some(file) = files.get(ix) {
                    let source = match group {
                        Group::Staged => DiffSource::Staged,
                        Group::Conflicts | Group::Unstaged => DiffSource::Unstaged,
                    };
                    return Some(PreviewFile::new(source, file));
                }
                ix -= files.len();
            }
            None
        }),
    })
}

/// Rows of the files whose path contains the text, numbered as in `on_status`.
fn matching_rows(status: &Status, query: &str) -> Vec<usize> {
    let mut rows = Vec::new();
    let mut row = 0;
    for group in [Group::Conflicts, Group::Staged, Group::Unstaged] {
        let files = group.files(status);
        if files.is_empty() {
            continue;
        }
        let first = row + 1;
        let hits = files
            .iter()
            .enumerate()
            .filter(|(_, file)| find::contains(&file.path, query));
        rows.extend(hits.map(|(ix, _)| first + ix));
        row = first + files.len();
    }
    rows
}

impl Render for ChangesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.anchor.clear();
        let conflict = matches!(self.current, Some((Group::Conflicts, _)));
        let right = if conflict {
            self.conflict.clone().into_any_element()
        } else {
            self.diff.clone().into_any_element()
        };
        let repo = self.repo.clone();
        let files_width = repo.read(cx).widths.files.unwrap_or(settings(cx).files_width);
        h_resizable("changes-split")
            .on_resize(move |state, _, cx| {
                if let Some(width) = state.read(cx).sizes().first().copied() {
                    let width = f32::from(width);
                    repo.update(cx, |repo, cx| {
                        repo.set_widths(
                            cx,
                            |widths| widths.files = Some(width),
                            |settings| settings.files_width = width,
                        );
                    });
                }
            })
            .child(
                resizable_panel()
                    .size(px(files_width))
                    .size_range(px(240.)..px(640.))
                    .child(
                        v_flex()
                            .size_full()
                            .children(self.find.as_ref().map(|(bar, _)| bar.clone()))
                            .child(
                                div()
                                    .id("changes-list")
                                    .test_support()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .track_focus(&self.focus)
                                    .key_context(LIST_CONTEXT)
                                    .role(gpui_kit::Role::List)
                                    .aria_label(t!("app.nav.changes"))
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
                                    .on_action(
                                        cx.listener(|this, _: &ExtendNext, _, cx| this.extend(true, cx)),
                                    )
                                    .on_action(cx.listener(|this, _: &ExtendFirst, _, cx| {
                                        this.extend_to_end(false, cx)
                                    }))
                                    .on_action(
                                        cx.listener(|this, _: &ExtendLast, _, cx| {
                                            this.extend_to_end(true, cx)
                                        }),
                                    )
                                    .on_action(
                                        cx.listener(|this, _: &ExtendPrevious, _, cx| this.extend(false, cx)),
                                    )
                                    .on_action(cx.listener(|this, _: &ToggleStage, window, cx| {
                                        if list::flips(&registry::LIST_TOGGLE, &this.focus, window, cx) {
                                            this.toggle_stage(cx);
                                        }
                                    }))
                                    .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                                        list::preview(&registry::PREVIEW, None, &this.focus, window, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &StageSelected, _, cx| {
                                        if !is_repeat(&registry::LIST_STAGE, cx) {
                                            this.stage_selected(Group::Unstaged, cx);
                                        }
                                    }))
                                    .on_action(cx.listener(|this, _: &UnstageSelected, _, cx| {
                                        if !is_repeat(&registry::LIST_UNSTAGE, cx) {
                                            this.stage_selected(Group::Staged, cx);
                                        }
                                    }))
                                    .on_action(cx.listener(|this, _: &Activate, window, cx| {
                                        if list::owns_key(&this.focus, window, cx) {
                                            this.diff.update(cx, |diff, cx| diff.focus(window, cx));
                                        }
                                    }))
                                    .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                                        if this.current.is_some() {
                                            this.scroll
                                                .scroll_to_item(this.cursor(), ScrollStrategy::Nearest);
                                            this.anchor.open_menu(window, cx);
                                        }
                                    }))
                                    .child(self.render_files(window, cx))
                                    .child(Scrollbar::vertical(&self.scroll)),
                            )
                            .children(local_files::bars(&self.repo, cx))
                            .child(self.commit_box.clone()),
                    ),
            )
            .child(resizable_panel().size_range(px(300.)..px(10_000.)).child(right))
    }
}
