//! Every file of one commit, folder by folder, without checking anything out.

use std::{collections::BTreeSet, sync::Arc};

use gitxium_core::{
    content::{ContentSource, is_missing_object},
    line_history::{LineHistoryQuery, LineRange},
    model::{ChangeKind, DiffSource, FileChange},
    runner::Cancel,
    tree::{Tree, TreeKind},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::ContextMenuExt as _,
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use super::{
    common,
    content_pane::{self, ContentPane, ContentRequest},
    diff_pane::{DiffPane, DiffTarget},
    glide::Glide,
};
use crate::{
    actions::{
        Activate, LIST_CONTEXT, SelectFirst, SelectLast, SelectNext, SelectPrevious, item, perform, registry,
        target::{FileSource, Files, Object, Target},
    },
    commands, format,
    icons::IconName,
    settings::settings,
    state::{Load, RepoEvent, RepoState, repo::SLOW_AFTER},
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    /// Path without a slash at the end.
    Folder(String),
    /// Position in the tree.
    File(usize),
}

/// The entries of one folder, folders first; with a filter, all matching files wherever they are.
fn rows(tree: &Tree, folder: &str, filter: &str) -> Vec<Row> {
    let files = tree.files.iter().enumerate();
    if !filter.is_empty() {
        return files
            .filter(|(_, file)| file.path.to_lowercase().contains(filter))
            .map(|(ix, _)| Row::File(ix))
            .collect();
    }
    let prefix = if folder.is_empty() {
        String::new()
    } else {
        format!("{folder}/")
    };
    let (mut folders, mut own) = (BTreeSet::new(), vec![]);
    for (ix, file) in files {
        let Some(rest) = file.path.strip_prefix(&prefix) else {
            continue;
        };
        match rest.split_once('/') {
            Some((name, _)) => {
                if !folders.contains(name) {
                    folders.insert(name);
                }
            }
            None => own.push(Row::File(ix)),
        }
    }
    folders
        .into_iter()
        .map(|name| Row::Folder(format!("{prefix}{name}")))
        .chain(own)
        .collect()
}

fn row_path<'a>(tree: &'a Tree, row: &'a Row) -> Option<&'a str> {
    match row {
        Row::Folder(path) => Some(path),
        Row::File(ix) => Some(&tree.files.get(*ix)?.path),
    }
}

pub struct BrowserView {
    repo: Entity<RepoState>,
    /// Pinned: a branch that moves meanwhile does not change what is on screen.
    commit: String,
    name: String,
    tree: Load<Arc<Tree>>,
    cancel: Cancel,
    folder: String,
    filter: Entity<InputState>,
    rows: Arc<Vec<Row>>,
    rows_generation: u64,
    /// The selected row.
    selected: Option<usize>,
    comparing: bool,
    content: Entity<ContentPane>,
    diff: Entity<DiffPane>,
    /// Files changed since the comparison was loaded.
    outdated: bool,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    glide: Glide,
    _subscriptions: Vec<Subscription>,
}

impl BrowserView {
    /// `name` is what the commit was picked as, such as a branch.
    pub fn new(
        repo: Entity<RepoState>,
        commit: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("app.browse.filter"))
                .clean_on_escape()
        });
        let subscriptions = vec![
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                if matches!(event, RepoEvent::Status) {
                    // Loaded when it is drawn, which never happens for one kept for going back
                    this.outdated = true;
                    cx.notify();
                }
            }),
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.update_rows(None, cx);
                }
            }),
            cx.on_release(|this, _| this.cancel.cancel()),
        ];
        let mut this = Self {
            content: cx.new(|cx| ContentPane::new(repo.clone(), cx)),
            diff: cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly().offline()),
            repo,
            commit,
            name,
            tree: Load::default(),
            cancel: Cancel::new(),
            folder: String::new(),
            filter,
            rows: Arc::default(),
            rows_generation: 0,
            selected: None,
            comparing: false,
            outdated: false,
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

    /// Finds in the comparison while that has the keyboard, otherwise among all files.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comparing && self.diff.read(cx).has_focus(window, cx) {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        } else {
            self.filter.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// The commit, with the branch or tag it was picked as.
    pub fn title(&self) -> String {
        let id = format::short_id(&self.commit);
        if self.name == id {
            t!("app.browse.title", name = id)
        } else {
            t!("app.browse.title", name = format!("{} ({id})", self.name))
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = Cancel::new();
        let generation = self.tree.begin();
        let (repo, commit) = (self.repo.read(cx).repo.clone(), self.commit.clone());
        let cancel = self.cancel.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.list_tree(&commit, &cancel).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.tree.finish(generation, result) {
                    this.update_rows(None, cx);
                    cx.notify();
                }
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

    /// Works out the list again. `select` is the path to select if it is there; otherwise the first row is.
    fn update_rows(&mut self, select: Option<String>, cx: &mut Context<Self>) {
        self.rows_generation += 1;
        let generation = self.rows_generation;
        let Some(tree) = self.tree.value.clone() else {
            return;
        };
        let folder = self.folder.clone();
        let filter = self.filter.read(cx).value().trim().to_lowercase();
        let wanted = select.or_else(|| self.selected_path().map(str::to_owned));
        cx.spawn(async move |this, cx| {
            let (rows, row) = cx
                .background_spawn(async move {
                    let rows = rows(&tree, &folder, &filter);
                    let row = wanted.and_then(|path| {
                        rows.iter()
                            .position(|row| row_path(&tree, row) == Some(path.as_str()))
                    });
                    (rows, row.unwrap_or(0))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.rows_generation == generation {
                    this.rows = Arc::new(rows);
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    this.select_row(row, cx);
                }
            });
        })
        .detach();
    }

    fn selected_path(&self) -> Option<&str> {
        row_path(self.tree.value.as_ref()?, self.rows.get(self.selected?)?)
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = (row < self.rows.len()).then_some(row);
        if self.selected.is_some() {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.show_selected(cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        let row = match self.selected {
            Some(row) if forward => (row + 1).min(last),
            Some(row) => row.saturating_sub(1),
            None => 0,
        };
        self.select_row(row, cx);
    }

    /// Goes to the first or last row.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.rows.len();
        if count > 0 {
            self.select_row(if last { count - 1 } else { 0 }, cx);
        }
    }

    fn selected_file(&self) -> Option<(&str, TreeKind)> {
        let row = self.rows.get(self.selected?)?;
        match row {
            Row::Folder(_) => None,
            Row::File(ix) => {
                let file = self.tree.value.as_ref()?.files.get(*ix)?;
                Some((&file.path, file.kind))
            }
        }
    }

    fn show_selected(&mut self, cx: &mut Context<Self>) {
        let path = self.selected_file().map(|(path, _)| path.to_owned());
        let (content, diff) = if self.comparing {
            (None, path)
        } else {
            (path, None)
        };
        let request = content.map(|path| ContentRequest::At {
            source: ContentSource::Commit {
                id: self.commit.clone(),
            },
            path,
        });
        let target = diff.map(|path| DiffTarget {
            source: DiffSource::Local {
                commit: Some(self.commit.clone()),
                staged: false,
                reverse: false,
            },
            path,
        });
        self.content.update(cx, |pane, cx| pane.show(request, cx));
        self.diff.update(cx, |pane, cx| pane.show(target, cx));
    }

    /// The history of the lines selected in the content, or of those the user names.
    fn show_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file().map(|(path, _)| path.to_owned()) else {
            return;
        };
        let selected = self.content.read(cx).selected_lines().filter(|_| !self.comparing);
        let (repo, revision) = (self.repo.clone(), Some(self.commit.clone()));
        match selected {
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
        }
    }

    fn compare(&mut self, comparing: bool, cx: &mut Context<Self>) {
        self.comparing = comparing;
        self.show_selected(cx);
        cx.notify();
    }

    fn open_folder(&mut self, folder: String, select: Option<String>, cx: &mut Context<Self>) {
        self.folder = folder;
        self.update_rows(select, cx);
        cx.notify();
    }

    fn activate(&mut self, cx: &mut Context<Self>) {
        let row = self.selected.and_then(|row| self.rows.get(row));
        if let Some(Row::Folder(path)) = row {
            self.open_folder(path.clone(), None, cx);
        }
    }

    /// To the folder above, with the one that was left selected.
    fn go_up(&mut self, cx: &mut Context<Self>) {
        if self.is_filtered(cx) || self.folder.is_empty() {
            return;
        }
        let left = self.folder.clone();
        let above = left
            .rsplit_once('/')
            .map_or_else(String::new, |(above, _)| above.to_owned());
        self.open_folder(above, Some(left), cx);
    }

    fn is_filtered(&self, cx: &App) -> bool {
        !self.filter.read(cx).value().trim().is_empty()
    }

    /// The file commands act on, as an object of this version.
    pub fn diff(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    pub fn selection(&self) -> Option<Object> {
        let (path, kind) = self.selected_file()?;
        Some(file_object(&self.commit, path, kind))
    }

    fn render_location(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut crumbs = vec![(t!("app.browse.root"), String::new())];
        let mut path = String::new();
        for name in self.folder.split('/').filter(|name| !name.is_empty()) {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(name);
            crumbs.push((name.to_owned(), path.clone()));
        }
        let last = crumbs.len() - 1;
        h_flex()
            .id("browse-location")
            .test_support()
            .aria_label(format!("/{}", self.folder))
            .flex_none()
            .flex_wrap()
            .px_2()
            .pb_1()
            .text_xs()
            .children(crumbs.into_iter().enumerate().map(|(ix, (name, path))| {
                h_flex()
                    .when(ix > 0, |this| {
                        this.child(div().text_color(cx.theme().muted_foreground).child("/"))
                    })
                    // Where the user is; a disabled button would be too faint to read
                    .when(ix == last, |this| this.child(div().px_1().child(name.clone())))
                    .when(ix < last, |this| {
                        this.child(
                            Button::new(("browse-crumb", ix))
                                .xsmall()
                                .ghost()
                                .label(name)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    // The folder on the way down stays selected
                                    let below = this.folder.get(path.len()..).unwrap_or_default();
                                    let next = below.trim_start_matches('/').split('/').next();
                                    let select = next.map(|next| {
                                        if path.is_empty() {
                                            next.to_owned()
                                        } else {
                                            format!("{path}/{next}")
                                        }
                                    });
                                    this.open_folder(path.clone(), select, cx);
                                    this.focus.focus(window, cx);
                                })),
                        )
                    })
            }))
            .into_any_element()
    }

    fn render_rows(&self, tree: Arc<Tree>, cx: &mut Context<Self>) -> AnyElement {
        if self.rows.is_empty() && self.is_filtered(cx) {
            return common::empty(IconName::Search, t!("app.compare.no_match"), "", cx);
        }
        let (rows, selected) = (self.rows.clone(), self.selected);
        let (owner, filtered) = (cx.entity().downgrade(), self.is_filtered(cx));
        let repo = self.repo.clone();
        let glide = self.glide.clone();
        let list = uniform_list("browse-files", rows.len(), move |range, _, cx| {
            range
                .filter_map(|ix| {
                    let row = rows.get(ix)?;
                    let (path, kind) = match row {
                        Row::Folder(path) => (path, None),
                        Row::File(file) => {
                            let file = tree.files.get(*file)?;
                            (&file.path, Some(file.kind))
                        }
                    };
                    let icon = match kind {
                        None => IconName::Folder,
                        Some(TreeKind::File) => IconName::File,
                        Some(TreeKind::Symlink) => IconName::ExternalLink,
                        Some(TreeKind::Submodule) => IconName::FolderGit2,
                    };
                    let name = if filtered {
                        path.clone()
                    } else {
                        format::split_path(path).1.to_owned()
                    };
                    let active = selected == Some(ix);
                    let (click, menu) = (owner.clone(), owner.clone());
                    let row = h_flex()
                        .id(SharedString::from(format!("browse:{path}")))
                        .test_support()
                        .role(gpui_kit::Role::ListItem)
                        .aria_label(path.clone())
                        .aria_selected(active)
                        .relative()
                        .h(rems(1.87))
                        .w_full()
                        .px_3()
                        .gap_2()
                        .text_sm()
                        .when(active, |this| this.bg(common::selection(cx)))
                        .when(!active, |this| this.child(glide.row(ix.into())))
                        .child(Icon::new(icon).small().text_color(cx.theme().muted_foreground))
                        .child(div().min_w_0().truncate().child(name))
                        .on_click(move |event, window, cx| {
                            let open = event.click_count() == 2;
                            let _ = click.update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.select_row(ix, cx);
                                if open {
                                    this.activate(cx);
                                }
                            });
                        });
                    let Some(kind) = kind else {
                        return Some(row.into_any_element());
                    };
                    let commit = tree.commit.clone();
                    let (repo, path) = (repo.clone(), path.clone());
                    Some(
                        row.context_menu(move |mut list, _, cx| {
                            let _ = menu.update(cx, |this, cx| this.select_row(ix, cx));
                            let target = Target::new(&repo, file_object(&commit, &path, kind));
                            for (ix, group) in MENU.iter().enumerate() {
                                if ix > 0 {
                                    list = list.separator();
                                }
                                for command in *group {
                                    list = list.item(item(command, &target, cx));
                                }
                            }
                            list
                        })
                        .into_any_element(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&self.scroll);
        self.glide.behind(list, px(0.), cx).into_any_element()
    }

    fn render_file(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(object) = self.selection() else {
            return common::empty(
                IconName::File,
                t!("app.browse.none_title"),
                t!("app.browse.none_hint"),
                cx,
            );
        };
        let path = self.selected_path().unwrap_or_default().to_owned();
        let target = Target::new(&self.repo, object);
        let tab = |id: &'static str, label: String, comparing: bool| {
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .selected(self.comparing == comparing)
                .on_click(cx.listener(move |this, _, _, cx| this.compare(comparing, cx)))
        };
        let command = |id: &'static str, command: &'static registry::Command| {
            let target = target.clone();
            Button::new(id)
                .small()
                .icon(command.icon)
                .label(command.label())
                .on_click(move |_, window, cx| perform(command, Some(target.clone()), window, cx))
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .min_w(rems(8.))
                            .child(common::path_label(&path, cx)),
                    )
                    .child(tab("browse-content", t!("app.preview.content"), false))
                    .child(tab("browse-compare", t!("app.compare.with_folder"), true))
                    .child(
                        Button::new("browse-lines")
                            .small()
                            .icon(IconName::Clock)
                            .label(t!("app.lines.button"))
                            .tooltip(t!("app.lines.select_hint"))
                            .on_click(cx.listener(|this, _, window, cx| this.show_lines(window, cx))),
                    )
                    .child(command("browse-restore", &registry::RESTORE_FILE))
                    .child(command("browse-export", &registry::EXPORT_FILE)),
            )
            .child(div().flex_1().min_h_0().child(if self.comparing {
                self.diff.clone().into_any_element()
            } else {
                self.content.clone().into_any_element()
            }))
            .into_any_element()
    }

    fn render_body(&self, tree: Arc<Tree>, cx: &mut Context<Self>) -> AnyElement {
        if tree.files.is_empty() {
            return common::empty(IconName::Folder, t!("app.browse.empty"), "", cx);
        }
        h_resizable("browse-split")
            .on_resize(common::Split::Browse.keep())
            .child(
                resizable_panel()
                    .size(common::Split::Browse.size(px(settings(cx).files_width), cx))
                    .size_range(px(240.)..px(640.))
                    .child(
                        v_flex()
                            .size_full()
                            .child(
                                div().flex_none().p_2().child(
                                    Input::new(&self.filter)
                                        .id("browse-filter")
                                        .small()
                                        .cleanable(true)
                                        .aria_label(t!("app.browse.filter")),
                                ),
                            )
                            .when(!self.is_filtered(cx), |this| this.child(self.render_location(cx)))
                            .child(
                                div()
                                    .id("browse-list")
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .track_focus(&self.focus)
                                    .key_context(LIST_CONTEXT)
                                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
                                    .on_action(
                                        cx.listener(|this, _: &SelectFirst, _, cx| this.jump(false, cx)),
                                    )
                                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.jump(true, cx)))
                                    .on_action(
                                        cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)),
                                    )
                                    .on_action(cx.listener(|this, _: &Activate, _, cx| this.activate(cx)))
                                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                        if event.keystroke.modifiers.modified() {
                                            return;
                                        }
                                        match event.keystroke.key.as_str() {
                                            "left" | "backspace" => this.go_up(cx),
                                            "right" => this.activate(cx),
                                            _ => return,
                                        }
                                        cx.stop_propagation();
                                    }))
                                    .child(self.render_rows(tree, cx))
                                    .child(Scrollbar::vertical(&self.scroll)),
                            ),
                    ),
            )
            .child(
                resizable_panel()
                    .size_range(px(300.)..px(10_000.))
                    .child(self.render_file(cx)),
            )
            .into_any_element()
    }
}

/// Looking at an old file or taking it back is why most people come here.
const MENU: [&[&registry::Command]; 4] = [
    &[&registry::OPEN_VERSION],
    &[
        &registry::RESTORE_FILE,
        &registry::RESTORE_FILE_INDEX,
        &registry::EXPORT_FILE,
    ],
    &[&registry::FILE_HISTORY, &registry::LINE_HISTORY],
    &[&registry::COPY_PATH],
];

fn file_object(commit: &str, path: &str, kind: TreeKind) -> Object {
    Object::Files(Files::new(
        FileSource::Tree(commit.to_owned()),
        vec![FileChange {
            path: path.to_owned(),
            old_path: None,
            // Not a change at all; nothing asks for the kind of a file from a tree
            kind: ChangeKind::Modified,
            additions: None,
            deletions: None,
            is_submodule: kind == TreeKind::Submodule,
        }],
    ))
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.outdated) && self.comparing {
            self.diff.update(cx, |diff, cx| diff.reload(cx));
        }
        let body = match (self.tree.value.clone(), self.tree.error.clone()) {
            (Some(tree), _) => self.render_body(tree, cx),
            (None, Some(error)) if is_missing_object(&error) => content_pane::missing(cx),
            (None, Some(error)) => {
                let owner = cx.entity().downgrade();
                common::error(
                    "browse-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| this.load(cx));
                    },
                    window,
                    cx,
                )
            }
            _ if self.tree.is_slow() => common::loading_rows(cx),
            _ => div().into_any_element(),
        };
        div().id("browser").test_support().size_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use gitxium_core::tree::TreeFile;

    use super::*;

    #[test]
    fn folders_come_first_and_a_filter_looks_everywhere() {
        let paths = ["README.md", "src-old/x", "src/a/deep.rs", "src/b.rs", "src/c.rs"];
        let tree = Tree {
            commit: "c".into(),
            files: paths
                .iter()
                .map(|path| TreeFile {
                    path: (*path).into(),
                    kind: TreeKind::File,
                    oid: "o".into(),
                })
                .collect(),
        };
        let folder = |path: &str| Row::Folder(path.into());
        assert_eq!(
            rows(&tree, "", ""),
            [folder("src"), folder("src-old"), Row::File(0)]
        );
        assert_eq!(
            rows(&tree, "src", ""),
            [folder("src/a"), Row::File(3), Row::File(4)]
        );
        assert_eq!(rows(&tree, "src/a", ""), [Row::File(2)]);
        assert_eq!(
            rows(&tree, "src/a", ".rs"),
            [Row::File(2), Row::File(3), Row::File(4)]
        );
        assert!(rows(&tree, "", "none").is_empty());
    }
}
