//! "My changes": one list with check marks, a preview and one button to save a version.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use gitxium_core::{
    candidate::CommitScope,
    model::{ChangeKind, DiffSource, FileChange, Status},
    safety::{FindingKind, file_note},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use crate::{
    actions::{LIST_CONTEXT, SelectNext, SelectPrevious, ToggleStage},
    commands, format,
    icons::IconName,
    settings::settings,
    state::{RepoEvent, RepoState},
    views::{
        commit_box::CommitBox,
        common,
        conflict::ConflictView,
        diff_pane::{DiffPane, DiffTarget},
        luggage::{SimpleWork, TabView},
    },
};

/// From this many files on, the list is grouped by folder and can be filtered.
const LONG_LIST: usize = 10;

/// One line of the list.
enum Row {
    Folder {
        path: String,
        files: Vec<usize>,
        collapsed: bool,
    },
    File(usize),
}

pub struct SimpleChanges {
    repo: Entity<RepoState>,
    files: Arc<Vec<FileChange>>,
    rows: Vec<Row>,
    /// Files the user unticked. New files start ticked until the user has settled on a selection.
    excluded: HashSet<String>,
    /// The user ticked or unticked something since the last version.
    settled: bool,
    /// Files that turned up after that; they stay out until the user takes them in.
    arrived: HashSet<String>,
    collapsed: HashSet<String>,
    filter: Entity<InputState>,
    /// New files worth a second look before they are saved.
    notes: HashMap<String, FindingKind>,
    noting: Option<Task<()>>,
    current: Option<String>,
    diff: Entity<DiffPane>,
    conflict: Entity<ConflictView>,
    pub commit_box: Entity<CommitBox>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl SimpleChanges {
    pub fn new(repo: Entity<RepoState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly());
        let conflict = cx.new(|cx| ConflictView::new(repo.clone(), window, cx));
        let commit_box = cx.new(|cx| CommitBox::new(repo.clone(), window, cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("app.simple.filter")));
        let subscriptions = vec![
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| match event {
                RepoEvent::Status => this.on_status(cx),
                RepoEvent::Finished(done) if done.error.is_none() && done.op.name == "commit" => {
                    this.settled = false;
                    this.arrived.clear();
                }
                _ => {}
            }),
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.arrange(cx);
                    cx.notify();
                }
            }),
        ];
        let mut this = Self {
            repo,
            files: Arc::default(),
            rows: Vec::new(),
            excluded: HashSet::new(),
            settled: false,
            arrived: HashSet::new(),
            collapsed: HashSet::new(),
            filter,
            notes: HashMap::new(),
            noting: None,
            current: None,
            diff,
            conflict,
            commit_box,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.on_status(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn describe(&self, view: &mut TabView, cx: &App) {
        view.file = self.current.clone();
        view.staged = false;
        view.filter = self.filter.read(cx).value().to_string();
    }

    pub fn pack(&self, cx: &App) -> SimpleWork {
        SimpleWork {
            excluded: self.excluded.clone(),
            settled: self.settled,
            arrived: self.arrived.clone(),
            collapsed: self.collapsed.clone(),
            files: self.files.clone(),
            message: self.commit_box.read(cx).pack(cx),
            conflict: self.conflict.read(cx).pack(cx),
        }
    }

    pub fn unpack(
        &mut self,
        view: &TabView,
        work: Option<SimpleWork>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter.update(cx, |filter, cx| {
            filter.set_value(view.filter.clone(), window, cx);
        });
        if let Some(work) = work {
            self.commit_box
                .update(cx, |commit_box, cx| commit_box.unpack(work.message, window, cx));
            if let Some(conflict) = work.conflict {
                self.conflict
                    .update(cx, |view, cx| view.unpack(conflict, window, cx));
            }
            self.excluded = work.excluded;
            self.settled = work.settled;
            self.arrived = work.arrived;
            self.collapsed = work.collapsed;
            // Known to the user already, so they do not count as new when the list is compared
            self.files = work.files;
        }
        if view.file.is_some() {
            self.current = view.file.clone();
        }
        self.on_status(cx);
    }

    fn on_status(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.repo.read(cx).status() else {
            return;
        };
        let before = self.current_ix().unwrap_or(0);
        let files = merge_changes(status);
        let paths: HashSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
        self.excluded.retain(|path| paths.contains(path.as_str()));
        self.arrived.retain(|path| paths.contains(path.as_str()));
        // A program writing files in the meantime must not add to what the user has decided to save
        if self.settled || self.commit_box.read(cx).has_message(cx) {
            let known: HashSet<&str> = self.files.iter().map(|file| file.path.as_str()).collect();
            for path in paths.difference(&known) {
                self.excluded.insert((*path).to_owned());
                self.arrived.insert((*path).to_owned());
            }
        }
        self.files = Arc::new(files);
        self.take_notes(cx);
        self.arrange(cx);
        if self.current_ix().is_none() {
            let next = before.min(self.files.len().saturating_sub(1));
            self.current = self.files.get(next).map(|file| file.path.clone());
        }
        self.show_current(true, cx);
        self.update_scope(cx);
        cx.notify();
    }

    /// Looks at names and sizes of new files in the background.
    fn take_notes(&mut self, cx: &mut Context<Self>) {
        let root = self.repo.read(cx).path().to_owned();
        let files = self.files.clone();
        let notes = cx.background_spawn(async move {
            files
                .iter()
                .filter(|file| matches!(file.kind, ChangeKind::Untracked | ChangeKind::Added))
                .filter_map(|file| Some((file.path.clone(), file_note(&root, &file.path)?)))
                .collect()
        });
        // Replacing the task drops the result for an older list
        self.noting = Some(cx.spawn(async move |this, cx| {
            let notes = notes.await;
            let _ = this.update(cx, |this, cx| {
                this.notes = notes;
                cx.notify();
            });
        }));
    }

    /// Works out the visible lines from the files, the filter and the closed folders.
    fn arrange(&mut self, cx: &App) {
        let is_long = self.files.len() >= LONG_LIST;
        let filter = if is_long {
            self.filter.read(cx).value().trim().to_lowercase()
        } else {
            String::new()
        };
        let shown = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| filter.is_empty() || file.path.to_lowercase().contains(&filter));
        if !is_long {
            self.rows = shown.map(|(ix, _)| Row::File(ix)).collect();
            return;
        }
        let mut rows = vec![];
        let mut folders: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (ix, file) in shown {
            match file.path.rsplit_once('/') {
                // Conflicts stay at the top, where they cannot be missed
                Some((folder, _)) if file.kind != ChangeKind::Conflicted => {
                    folders.entry(folder).or_default().push(ix);
                }
                _ => rows.push(Row::File(ix)),
            }
        }
        for (folder, files) in folders {
            // Looking for something means wanting to see it
            let collapsed = filter.is_empty() && self.collapsed.contains(folder);
            let inside = if collapsed { vec![] } else { files.clone() };
            rows.push(Row::Folder {
                path: folder.to_owned(),
                files,
                collapsed,
            });
            rows.extend(inside.into_iter().map(Row::File));
        }
        self.rows = rows;
    }

    fn toggle_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(folder) {
            self.collapsed.insert(folder.to_owned());
        }
        self.arrange(cx);
        cx.notify();
    }

    /// Ticks or unticks several files at once.
    fn include_all(&mut self, paths: Vec<String>, included: bool, cx: &mut Context<Self>) {
        self.settled = true;
        for path in paths {
            self.arrived.remove(&path);
            if included {
                self.excluded.remove(&path);
            } else {
                self.excluded.insert(path);
            }
        }
        self.update_scope(cx);
        cx.notify();
    }

    fn include_arrived(&mut self, cx: &mut Context<Self>) {
        let paths = self.arrived.iter().cloned().collect();
        self.include_all(paths, true, cx);
    }

    /// The files in view, in the order of the list.
    fn visible(&self) -> impl Iterator<Item = usize> {
        self.rows.iter().filter_map(|row| match row {
            Row::File(ix) => Some(*ix),
            Row::Folder { .. } => None,
        })
    }

    fn current_ix(&self) -> Option<usize> {
        let current = self.current.as_ref()?;
        self.files.iter().position(|file| file.path == *current)
    }

    fn show_current(&mut self, reload: bool, cx: &mut Context<Self>) {
        let file = self.current_ix().and_then(|ix| self.files.get(ix)).cloned();
        let is_conflict = file
            .as_ref()
            .is_some_and(|file| file.kind == ChangeKind::Conflicted);
        let path = file.map(|file| file.path);
        let (conflict, target) = if is_conflict {
            (path, None)
        } else {
            let source = DiffSource::Worktree;
            (None, path.map(|path| DiffTarget { source, path }))
        };
        self.conflict.update(cx, |view, cx| view.show(conflict, cx));
        self.diff.update(cx, |diff, cx| {
            if diff.target() != target.as_ref() {
                diff.show(target, cx);
            } else if reload {
                diff.reload(cx);
            }
        });
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(ix) else {
            return;
        };
        self.current = Some(file.path.clone());
        let row = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::File(file) if *file == ix));
        if let Some(row) = row {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.show_current(false, cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let visible: Vec<usize> = self.visible().collect();
        let place = self
            .current_ix()
            .and_then(|current| visible.iter().position(|ix| *ix == current));
        let next = match (place, forward) {
            (Some(place), true) => place + 1,
            (Some(place), false) => place.saturating_sub(1),
            (None, _) => 0,
        };
        if let Some(ix) = visible.get(next) {
            self.select(*ix, cx);
        }
    }

    fn set_included(&mut self, path: &str, included: bool, cx: &mut Context<Self>) {
        self.include_all(vec![path.to_owned()], included, cx);
    }

    fn toggle_current(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.current.clone() {
            let included = self.excluded.contains(&path);
            self.set_included(&path, included, cx);
        }
    }

    fn toggle_all(&mut self, included: bool, cx: &mut Context<Self>) {
        // With a filter, only what it finds; files in closed folders belong to the list all the same
        let paths = self
            .rows
            .iter()
            .flat_map(|row| match row {
                Row::File(ix) => std::slice::from_ref(ix),
                Row::Folder {
                    files,
                    collapsed: true,
                    ..
                } => &files[..],
                Row::Folder { .. } => &[],
            })
            .filter_map(|ix| self.files.get(*ix))
            .map(|file| file.path.clone())
            .collect();
        self.include_all(paths, included, cx);
    }

    fn included(&self) -> impl Iterator<Item = &FileChange> {
        self.files
            .iter()
            .filter(|file| !self.excluded.contains(&file.path))
    }

    fn update_scope(&self, cx: &mut Context<Self>) {
        let paths = self.included().map(|file| file.path.clone()).collect();
        self.commit_box.update(cx, |commit_box, cx| {
            commit_box.set_scope(CommitScope::Paths(paths), cx)
        });
    }

    /// Conflicts have to be resolved first, so they never count as something to discard.
    fn discardable(&self) -> usize {
        self.included()
            .filter(|file| file.kind != ChangeKind::Conflicted)
            .count()
    }

    /// Discards the ticked files. Conflicted ones go along, so that the question can name them as left alone.
    fn discard_included(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.included().map(|file| file.path.clone()).collect();
        commands::discard(&self.repo, paths, true, window, cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.included().count();
        let all = count == self.files.len();
        let discardable = self.discardable();
        let sum = |count: fn(&FileChange) -> Option<u32>| self.included().filter_map(count).sum::<u32>();
        let (added, removed) = (sum(|file| file.additions), sum(|file| file.deletions));
        let bar = h_flex()
            .h_10()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().flex_1().min_w_0().child(
                    Checkbox::new("include-all")
                        .label(t!("app.simple.selected", count = count, total = self.files.len()))
                        .checked(all)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| this.toggle_all(*checked, cx))),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("app.simple.lines", added = added, removed = removed)),
            )
            .child(
                Button::new("discard")
                    .small()
                    .ghost()
                    .icon(IconName::Undo2)
                    .label(t!("app.simple.discard_selected", count = discardable))
                    .disabled(discardable == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.discard_included(window, cx))),
            );
        v_flex()
            .flex_none()
            .child(bar)
            .when(self.files.len() >= LONG_LIST, |this| {
                this.child(
                    div().px_3().py_1().child(
                        Input::new(&self.filter)
                            .small()
                            .aria_label(t!("app.simple.filter")),
                    ),
                )
            })
            .when(!self.arrived.is_empty(), |this| {
                this.child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .text_xs()
                        .bg(cx.theme().muted)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(t!("app.simple.arrived", count = self.arrived.len())),
                        )
                        .child(
                            Button::new("include-arrived")
                                .xsmall()
                                .label(t!("app.simple.include_arrived"))
                                .on_click(cx.listener(|this, _, _, cx| this.include_arrived(cx))),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.rows.get(row) {
            Some(Row::File(ix)) => self.render_file(*ix, cx),
            Some(Row::Folder {
                path,
                files,
                collapsed,
            }) => self.render_folder(path, files, *collapsed, cx),
            None => div().into_any_element(),
        }
    }

    fn render_folder(
        &self,
        folder: &str,
        files: &[usize],
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let paths: Vec<String> = files
            .iter()
            .filter_map(|ix| self.files.get(*ix))
            .map(|file| file.path.clone())
            .collect();
        let included = paths.iter().filter(|path| !self.excluded.contains(*path)).count();
        let total = paths.len();
        let name = folder.to_owned();
        h_flex()
            .id(SharedString::from(format!("folder:{folder}")))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(folder.to_owned())
            .aria_expanded(!collapsed)
            .h(rems(2.4))
            .w_full()
            .px_3()
            .gap_2()
            .text_sm()
            .child(
                Checkbox::new("include-folder")
                    .checked(included == total)
                    .accessibility_label(t!("app.simple.include", name = folder))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        cx.stop_propagation();
                        this.include_all(paths.clone(), *checked, cx);
                    })),
            )
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size_4()
                .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1().min_w_0().truncate().child(folder.to_owned()))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{included} / {total}")),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(&name, cx)))
            .into_any_element()
    }

    fn render_file(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.files.get(ix) else {
            return div().into_any_element();
        };
        let selected = self.current.as_ref() == Some(&file.path);
        let theme = cx.theme();
        let (hover, active) = (theme.list_hover, common::selection(cx));
        let conflicted = file.kind == ChangeKind::Conflicted;
        let path = file.path.clone();
        h_flex()
            .id(SharedString::from(format!("change:{path}")))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(path.clone())
            .aria_selected(selected)
            .h(rems(2.4))
            .w_full()
            .px_3()
            .gap_2()
            .text_sm()
            .when(selected, |this| this.bg(active))
            .when(!selected, |this| this.hover(|this| this.bg(hover)))
            .child(
                Checkbox::new("include")
                    .checked(!self.excluded.contains(&path))
                    .accessibility_label(t!("app.simple.include", name = path))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        cx.stop_propagation();
                        this.set_included(&path, *checked, cx);
                    })),
            )
            .child(common::path_label(&file.path, cx))
            .children(self.notes.get(&file.path).map(|note| {
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child(match note {
                        FindingKind::LargeFile => t!("app.safety.large_file"),
                        _ => t!("app.safety.unwanted"),
                    })
            }))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(common::change_color(file.kind, cx))
                    .child(if conflicted {
                        t!("app.simple.conflicted")
                    } else {
                        format::change_name(file.kind)
                    }),
            )
            .when(selected && file.kind == ChangeKind::Untracked, |this| {
                let (repo, path) = (self.repo.clone(), file.path.clone());
                this.child(
                    common::icon_button(
                        "ignore-file",
                        IconName::EyeOff,
                        t!("app.ignore.title", name = path),
                    )
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        commands::ignore_file(&repo, path.clone(), window, cx);
                    }),
                )
            })
            // Only for the highlighted file, whatever is ticked
            .when(selected && !conflicted, |this| {
                let (repo, path) = (self.repo.clone(), file.path.clone());
                this.child(
                    common::icon_button(
                        "discard-file",
                        IconName::Undo2,
                        t!("app.simple.discard_file", name = path),
                    )
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        commands::discard(&repo, vec![path.clone()], true, window, cx);
                    }),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.select(ix, cx);
            }))
            .into_any_element()
    }

    fn render_files(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let load = &self.repo.read(cx).status;
        if load.value.is_none() {
            if let Some(error) = load.error.clone() {
                let repo = self.repo.clone();
                return common::error(
                    "simple-status-error",
                    &error,
                    move |_, cx| repo.update(cx, |repo, cx| repo.refresh_all(cx)),
                    window,
                    cx,
                );
            }
            return if load.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        }
        if self.files.is_empty() {
            return common::empty(
                IconName::Check,
                t!("app.simple.clean_title"),
                t!("app.simple.clean_hint"),
                cx,
            );
        }
        let view = cx.entity();
        uniform_list("simple-changes", self.rows.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
            })
        })
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

/// One entry per path: simple mode does not tell staged from unstaged changes.
fn merge_changes(status: &Status) -> Vec<FileChange> {
    let mut files = status.conflicts.clone();
    let mut known: HashSet<String> = files.iter().map(|file| file.path.clone()).collect();
    for file in &status.staged {
        if known.insert(file.path.clone()) {
            files.push(file.clone());
        }
    }
    for file in &status.unstaged {
        if known.insert(file.path.clone()) {
            files.push(file.clone());
        }
    }
    let conflicts = status.conflicts.len();
    files[conflicts..].sort_by(|a, b| a.path.cmp(&b.path));
    files
}

impl Render for SimpleChanges {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_conflict = self
            .current_ix()
            .is_some_and(|ix| self.files[ix].kind == ChangeKind::Conflicted);
        let right = if is_conflict {
            self.conflict.clone().into_any_element()
        } else {
            self.diff.clone().into_any_element()
        };
        let repo = self.repo.clone();
        let files_width = repo.read(cx).widths.files.unwrap_or(settings(cx).files_width);
        h_resizable("simple-split")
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
                    .size(px(files_width.max(300.)))
                    .size_range(px(300.)..px(640.))
                    .child(
                        v_flex()
                            .size_full()
                            .when(!self.files.is_empty(), |this| this.child(self.render_header(cx)))
                            .child(
                                div()
                                    .id("simple-list")
                                    .test_support()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .track_focus(&self.focus)
                                    .key_context(LIST_CONTEXT)
                                    .role(gpui_kit::Role::List)
                                    .aria_label(t!("app.simple.changes"))
                                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
                                    .on_action(
                                        cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)),
                                    )
                                    .on_action(
                                        cx.listener(|this, _: &ToggleStage, _, cx| this.toggle_current(cx)),
                                    )
                                    .child(self.render_files(window, cx))
                                    .child(Scrollbar::vertical(&self.scroll)),
                            )
                            .child(self.commit_box.clone()),
                    ),
            )
            .child(resizable_panel().size_range(px(300.)..px(10_000.)).child(right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, kind: ChangeKind) -> FileChange {
        FileChange {
            path: path.into(),
            old_path: None,
            kind,
            additions: None,
            deletions: None,
            is_submodule: false,
        }
    }

    #[test]
    fn a_file_staged_and_edited_again_appears_once() {
        let status = Status {
            staged: vec![file("b", ChangeKind::Added), file("a", ChangeKind::Modified)],
            unstaged: vec![file("b", ChangeKind::Modified), file("c", ChangeKind::Untracked)],
            conflicts: vec![file("z", ChangeKind::Conflicted)],
            ..Status::default()
        };
        let paths: Vec<_> = merge_changes(&status).into_iter().map(|file| file.path).collect();
        assert_eq!(paths, ["z", "a", "b", "c"]);
    }
}
