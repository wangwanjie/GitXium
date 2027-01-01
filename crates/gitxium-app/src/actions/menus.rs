//! The menu bar as data. macOS shows it as the system menu; elsewhere the window draws the same tree.

use std::path::PathBuf;

use gitxium_core::custom::Place;
use gitxium_i18n::{t, translate};
use gpui_kit::{Action, App, Menu, MenuItem, OsAction, SystemMenuType, WindowId, component::input};

use super::{
    Invoke, OpenProject, RunCustom, ShowWindow,
    registry::{self as all, Command},
    reset_title,
    scene::Scene,
    target::{Kind, Object},
    unavailable,
};
use crate::{
    commands::{self, CustomId},
    windows,
};

/// Commands of the focused text field. The repository's own undo is in the repository menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEdit {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

impl TextEdit {
    pub fn label(self) -> String {
        match self {
            Self::Undo => t!("app.common.undo"),
            Self::Redo => t!("app.common.redo"),
            Self::Cut => t!("app.menu.cut"),
            Self::Copy => t!("app.menu.copy"),
            Self::Paste => t!("app.menu.paste"),
            Self::SelectAll => t!("app.menu.select_all"),
        }
    }

    pub fn action(self) -> Box<dyn Action> {
        match self {
            Self::Undo => Box::new(input::Undo),
            Self::Redo => Box::new(input::Redo),
            Self::Cut => Box::new(input::Cut),
            Self::Copy => Box::new(input::Copy),
            Self::Paste => Box::new(input::Paste),
            Self::SelectAll => Box::new(input::SelectAll),
        }
    }

    fn os_action(self) -> OsAction {
        match self {
            Self::Undo => OsAction::Undo,
            Self::Redo => OsAction::Redo,
            Self::Cut => OsAction::Cut,
            Self::Copy => OsAction::Copy,
            Self::Paste => OsAction::Paste,
            Self::SelectAll => OsAction::SelectAll,
        }
    }
}

enum Node {
    Command(&'static Command),
    Text(TextEdit),
    Separator,
    /// Recently opened repositories.
    Recent,
    /// All open windows.
    Windows,
    /// Custom actions for the repository as a whole.
    Custom,
    /// Provided by macOS.
    Services,
    Group(Title, &'static [Node]),
}

enum Title {
    Plain(&'static str),
    /// Names the selected commit, so that it is clear what the entries act on.
    Commit,
    /// Names the branch or tag selected in the sidebar, or says how many there are.
    Refs,
    /// Names the branch that a reset moves.
    Reset,
}

use Node::{Command as C, Separator, Text};

const APPLICATION: &[Node] = &[
    C(&all::ABOUT),
    C(&all::CHECK_UPDATES),
    Separator,
    C(&all::SETTINGS),
    C(&all::ACCOUNTS),
    Separator,
    Node::Services,
    Separator,
    C(&all::QUIT),
];

const FILE: &[Node] = &[
    C(&all::NEW_WINDOW),
    C(&all::SHOW_PROJECTS),
    C(&all::OPEN),
    Node::Group(
        Title::Plain("app.menu.recent"),
        &[Node::Recent, Separator, C(&all::FORGET_ALL)],
    ),
    C(&all::CLONE),
    C(&all::CREATE),
    C(&all::RECAP),
    C(&all::SCAN_FOLDER),
    C(&all::IMPORT_SOURCETREE),
    C(&all::UPDATE_PROJECTS),
    Separator,
    C(&all::REVEAL_PROJECT),
    C(&all::COPY_PROJECT_PATH),
    Separator,
    C(&all::CLOSE_TAB),
    C(&all::REOPEN_TAB),
    C(&all::CLOSE_WINDOW),
];

const EDIT: &[Node] = &[
    Text(TextEdit::Undo),
    Text(TextEdit::Redo),
    Separator,
    Text(TextEdit::Cut),
    Text(TextEdit::Copy),
    Text(TextEdit::Paste),
    Text(TextEdit::SelectAll),
    Separator,
    C(&all::SEARCH),
    C(&all::FILTER),
    C(&all::COPY_SEARCH),
];

const VIEW: &[Node] = &[
    C(&all::SHOW_CHANGES),
    C(&all::SHOW_HISTORY),
    C(&all::SHOW_JOURNAL),
    C(&all::HANDOVER),
    C(&all::PULLS),
    C(&all::ISSUES),
    C(&all::ANNOTATIONS),
    Separator,
    C(&all::SHOW_HEAD),
    C(&all::LOCATE_BRANCH),
    C(&all::SHOW_REF),
    C(&all::SHOW_COMMIT),
    C(&all::GO_BACK),
    C(&all::GO_FORWARD),
    Separator,
    C(&all::TOGGLE_SIDEBAR),
    C(&all::FOLD_BRANCHES),
    C(&all::UNFOLD_BRANCHES),
    Separator,
    C(&all::CURRENT_BRANCH),
    C(&all::DETAIL_PLACE),
    C(&all::REFLOG),
    C(&all::REFLOG_OF),
    Separator,
    C(&all::PREVIEW),
    Node::Group(
        Title::Plain("app.compare.page_title"),
        &[
            C(&all::COMPARE_BASE_COMMIT),
            C(&all::COMPARE_BASE_REF),
            Separator,
            C(&all::COMPARE_COMMIT),
            C(&all::COMPARE_REF),
            Separator,
            C(&all::COMPARE_COMMIT_HEAD),
            C(&all::COMPARE_REF_HEAD),
            Separator,
            C(&all::COMPARE_COMMIT_FOLDER),
            C(&all::COMPARE_REF_FOLDER),
            Separator,
            C(&all::COMPARE_CLEAR),
            Separator,
            C(&all::COMPARE_FILES),
            C(&all::COMPARE_FOLDERS),
            C(&all::COMPARE_FILE_WITH),
            C(&all::COMPARE_FILE_CLIPBOARD),
        ],
    ),
    Node::Group(
        Title::Plain("merging.menu"),
        &[
            C(&all::MERGE_FILES),
            C(&all::MERGE_THREE_FILES),
            C(&all::MERGE_FILE_WITH),
            C(&all::MERGE_FILE_REVISION),
            C(&all::MERGE_CONFLICT),
            Separator,
            C(&all::TAKE_LEFT),
            C(&all::TAKE_RIGHT),
            C(&all::TAKE_BOTH),
            C(&all::TAKE_NEITHER),
            Separator,
            C(&all::MERGE_TOOL_SETUP),
        ],
    ),
    C(&all::BROWSE_COMMIT),
    C(&all::BROWSE_REF),
    Separator,
    C(&all::SPLIT_DIFF),
    C(&all::WRAP_DIFF),
    C(&all::FULL_DIFF),
    C(&all::NEXT_CHANGE),
    C(&all::PREVIOUS_CHANGE),
    Separator,
    C(&all::TOGGLE_MODE),
    C(&all::TOGGLE_APPEARANCE),
    Separator,
    Node::Group(
        Title::Plain("desktop.terminal.toggle"),
        &[
            C(&all::TOGGLE_TERMINAL),
            C(&all::FILL_TERMINAL),
            C(&all::NEW_TERMINAL),
            Separator,
            C(&all::SPLIT_TERMINAL_RIGHT),
            C(&all::SPLIT_TERMINAL_DOWN),
            C(&all::FOCUS_TERMINAL_LEFT),
            C(&all::FOCUS_TERMINAL_RIGHT),
            C(&all::FOCUS_TERMINAL_UP),
            C(&all::FOCUS_TERMINAL_DOWN),
            Separator,
            C(&all::NEXT_TERMINAL),
            C(&all::PREVIOUS_TERMINAL),
            C(&all::CLOSE_TERMINAL),
            C(&all::CLEAR_TERMINAL),
            Separator,
            C(&all::ENLARGE_TERMINAL_TEXT),
            C(&all::REDUCE_TERMINAL_TEXT),
        ],
    ),
    Separator,
    C(&all::PALETTE),
    C(&all::REFRESH),
];

const REPOSITORY: &[Node] = &[
    C(&all::UNDO),
    C(&all::REDO),
    C(&all::CHECKPOINT),
    C(&all::RESCUE),
    C(&all::CHECK_LOCK),
    C(&all::STORAGE),
    Separator,
    C(&all::SYNC),
    C(&all::TAKE_NEW),
    C(&all::FETCH),
    C(&all::FETCH_REMOTE),
    C(&all::FETCH_OPTIONS),
    Node::Group(
        Title::Plain("app.command.pull"),
        &[
            C(&all::PULL_FAST_FORWARD),
            C(&all::PULL),
            C(&all::PULL_REBASE),
            Separator,
            C(&all::PULL_BRANCHES),
            C(&all::PULL_OPTIONS),
        ],
    ),
    C(&all::PUSH),
    C(&all::PUSH_TAGS),
    C(&all::FORCE_PUSH),
    Separator,
    C(&all::IDENTITY),
    Node::Group(
        Title::Plain("fixes.menu"),
        &[C(&all::FIX_BRANCH), C(&all::FIX_AUTHOR), C(&all::FIX_FILE)],
    ),
    C(&all::EXPLAIN_CHANGES),
    C(&all::WEB_PROJECT),
    Separator,
    C(&all::ADD_REMOTE),
    C(&all::EDIT_REMOTE),
    C(&all::REMOVE_REMOTE),
    Separator,
    Node::Group(
        Title::Plain("repo.submodule.title"),
        &[
            C(&all::ADD_SUBMODULE),
            C(&all::UPDATE_SUBMODULES),
            C(&all::UPDATE_SUBMODULES_LATEST),
            C(&all::FETCH_SUBMODULES),
            C(&all::SYNC_SUBMODULES),
            Separator,
            C(&all::OPEN_SUBMODULE),
            C(&all::SUBMODULE_COMMITS),
            C(&all::INIT_SUBMODULE),
            C(&all::UPDATE_SUBMODULE),
            C(&all::UPDATE_SUBMODULE_LATEST),
            Separator,
            C(&all::EDIT_SUBMODULE),
            C(&all::SYNC_SUBMODULE),
            C(&all::DEINIT_SUBMODULE),
            C(&all::REMOVE_SUBMODULE),
        ],
    ),
    C(&all::LFS),
    C(&all::SPARSE),
    C(&all::SPARSE_OFF),
    C(&all::UNSHALLOW),
    C(&all::MAINTENANCE),
    Separator,
    C(&all::PROJECT_TERMINAL),
    C(&all::OPEN_TERMINAL),
    C(&all::OPEN_EDITOR),
    Node::Custom,
    C(&all::EDIT_ACTIONS),
];

const BRANCH: &[Node] = &[
    C(&all::CREATE_BRANCH),
    C(&all::SWITCH),
    C(&all::REF_WORKTREE),
    C(&all::REF_TAG),
    Separator,
    // Also in the repository menu, but this is where they are looked for
    C(&all::PULL),
    C(&all::PUSH),
    C(&all::FETCH),
    C(&all::INTEGRATE),
    C(&all::REBASE_ONTO),
    C(&all::SWITCH_AND_REBASE),
    C(&all::MISSING_COMMITS),
    C(&all::TAKEN_BACK),
    Node::Group(
        Title::Refs,
        &[
            C(&all::REFS_PULL),
            C(&all::REFS_PUSH),
            C(&all::REFS_FETCH),
            C(&all::REFS_INTEGRATE),
            Separator,
            C(&all::REFS_DELETE),
        ],
    ),
    Separator,
    C(&all::SET_UPSTREAM),
    C(&all::RENAME_BRANCH),
    C(&all::DELETE_REF),
    C(&all::TIDY_BRANCHES),
    C(&all::DELETE_GONE),
    C(&all::BRANCH_TERMINAL),
    Separator,
    Node::Group(
        Title::Plain("repo.flow.title"),
        &[
            C(&all::FLOW_START),
            C(&all::FLOW_FINISH),
            C(&all::FLOW_CONTINUE),
            C(&all::FLOW_ABORT),
            Separator,
            C(&all::FLOW_INIT),
        ],
    ),
    Separator,
    Node::Group(
        Title::Commit,
        &[
            C(&all::COPY_COMMIT),
            C(&all::COPY_MESSAGE),
            C(&all::COPY_LINK),
            C(&all::EXPORT_COMMIT),
            C(&all::ARCHIVE_COMMIT),
            C(&all::EXPLAIN_COMMIT),
            C(&all::WEB_COMMIT),
            Separator,
            C(&all::COMMIT_BRANCH),
            C(&all::COMMIT_TAG),
            C(&all::COMMIT_WORKTREE),
            C(&all::CHECKOUT_COMMIT),
            C(&all::CONTAINING),
            C(&all::BISECT_FROM),
            C(&all::COMMIT_TERMINAL),
            Separator,
            C(&all::CHERRY_PICK),
            C(&all::REVERT),
            C(&all::INTEGRATE_COMMIT),
            C(&all::REBASE_ONTO_COMMIT),
            C(&all::ORGANIZE),
            C(&all::SPLIT_COMMIT),
            C(&all::AMEND_INTO),
            Separator,
            C(&all::REWORD),
            C(&all::SQUASH),
            C(&all::FIXUP),
            C(&all::DROP_COMMIT),
            Separator,
            C(&all::MOVE_COMMITS),
            C(&all::CORRECT_AUTHOR),
            Separator,
            C(&all::RESTORE_VERSION),
            Node::Group(
                Title::Reset,
                &[C(&all::RESET_SOFT), C(&all::RESET_MIXED), C(&all::RESET_HARD)],
            ),
        ],
    ),
    Separator,
    C(&all::CREATE_TAG),
    C(&all::RELEASE_NOTES),
    C(&all::PUSH_TAG),
    C(&all::DELETE_REMOTE_TAG),
    C(&all::ARCHIVE_REF),
    C(&all::BISECT),
    Separator,
    C(&all::STASH),
    C(&all::PUT_BACK),
    C(&all::POP_STASH),
    C(&all::APPLY_STASH),
    C(&all::TAKE_FROM_STASH),
    C(&all::BRANCH_FROM_STASH),
    C(&all::DROP_STASH),
    Separator,
    C(&all::WORKTREES),
    C(&all::NEW_TASK),
    C(&all::ADD_WORKTREE),
    C(&all::OPEN_WORKTREE),
    C(&all::WORKTREE_TERMINAL),
    C(&all::MOVE_WORKTREE),
    C(&all::LOCK_WORKTREE),
    C(&all::UNLOCK_WORKTREE),
    C(&all::DETACH_WORKTREE),
    C(&all::REMOVE_WORKTREE),
    C(&all::REPAIR_WORKTREES),
    C(&all::PRUNE_WORKTREES),
];

const CHANGES: &[Node] = &[
    C(&all::STAGE_FILES),
    C(&all::UNSTAGE_FILES),
    C(&all::DISCARD_FILES),
    C(&all::STASH_FILES),
    C(&all::EXPORT_FILES),
    C(&all::EDIT_FILE),
    C(&all::EDIT_OUTSIDE),
    C(&all::SAVE_FILE),
    C(&all::EXTERNAL_DIFF),
    C(&all::IGNORE_FILE),
    C(&all::IGNORED),
    Separator,
    C(&all::KEEP_LOCAL),
    C(&all::LOCAL_FILES),
    C(&all::UNTRACK_FILES),
    C(&all::UNTRACK),
    C(&all::PHANTOMS),
    Separator,
    Node::Group(
        Title::Plain("app.menu.old_file"),
        &[
            C(&all::OPEN_VERSION),
            C(&all::RESTORE_FILE),
            C(&all::RESTORE_FILE_BEFORE),
            C(&all::RESTORE_FILE_INDEX),
            C(&all::EXPORT_FILE),
            C(&all::TAKE_OUT_FILE),
        ],
    ),
    Separator,
    C(&all::STAGE_ALL),
    C(&all::UNSTAGE_ALL),
    C(&all::DISCARD_ALL),
    Separator,
    C(&all::REVIEW_STAGED),
    C(&all::REVIEW_REST),
    C(&all::COMMIT),
    C(&all::COMMIT_PUSH),
    C(&all::EXPORT_STAGED),
    C(&all::IMPORT_PATCH),
    Separator,
    C(&all::CONTINUE),
    C(&all::SKIP),
    C(&all::ABORT),
    C(&all::REOPEN_CONFLICT),
    C(&all::REMEMBER_CONFLICTS),
];

const WINDOW: &[Node] = &[
    C(&all::MINIMIZE),
    C(&all::FULL_SCREEN),
    Separator,
    C(&all::NEXT_TAB),
    C(&all::PREVIOUS_TAB),
    C(&all::MOVE_TAB_LEFT),
    C(&all::MOVE_TAB_RIGHT),
    C(&all::PIN_TAB),
    C(&all::CLOSE_OTHERS),
    Separator,
    C(&all::MOVE_TO_NEW_WINDOW),
    C(&all::MOVE_TO_WINDOW),
    Separator,
    Node::Windows,
];

const HELP: &[Node] = &[
    C(&all::TROUBLE),
    C(&all::GUIDE),
    C(&all::SHORTCUTS),
    C(&all::MENU_BAR),
    C(&all::DIAGNOSTICS),
    C(&all::CRASH_REPORTS),
    C(&all::CHECK_UPDATES),
    Separator,
    C(&all::ABOUT),
];

/// What an application menu holds elsewhere belongs to "File" on Windows and Linux.
const FILE_END: &[Node] = &[
    Separator,
    C(&all::SETTINGS),
    C(&all::ACCOUNTS),
    Separator,
    C(&all::QUIT),
];

/// A menu as it stands now: names, reasons and check marks are filled in.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Command {
        command: &'static Command,
        label: String,
        enabled: bool,
        checked: bool,
    },
    Text(TextEdit),
    Project(PathBuf, String),
    Custom(CustomId, String),
    Window {
        id: WindowId,
        title: String,
        /// The window the menu belongs to.
        current: bool,
    },
    Separator,
    Services,
    Group(String, Vec<Entry>),
}

/// Titles and entries of the whole menu bar for the current situation.
pub fn resolve(
    scene: &Scene,
    system: bool,
    selection: &dyn Fn(Kind) -> Option<Object>,
) -> Vec<(String, Vec<Entry>)> {
    let menus: [(&str, &[&[Node]]); 9] = [
        ("GitXium", if system { &[APPLICATION] } else { &[] }),
        ("app.menu.file", if system { &[FILE] } else { &[FILE, FILE_END] }),
        ("app.menu.edit", &[EDIT]),
        ("app.menu.view", &[VIEW]),
        ("app.menu.repository", &[REPOSITORY]),
        ("app.menu.branch", &[BRANCH]),
        ("app.menu.changes", &[CHANGES]),
        ("app.menu.window", &[WINDOW]),
        ("app.menu.help", &[HELP]),
    ];
    menus
        .into_iter()
        .filter(|(_, parts)| !parts.is_empty())
        .map(|(title, parts)| {
            let nodes = parts.iter().flat_map(|part| part.iter());
            (translate(title, &[]), entries(nodes, scene, selection))
        })
        .collect()
}

fn entries<'a>(
    nodes: impl Iterator<Item = &'a Node>,
    scene: &Scene,
    selection: &dyn Fn(Kind) -> Option<Object>,
) -> Vec<Entry> {
    let mut out = Vec::new();
    for node in nodes {
        match node {
            Node::Command(command) if command.is_hidden(scene.settings) => {}
            Node::Command(command) => out.push(command_entry(command, scene, selection)),
            Node::Text(edit) => out.push(Entry::Text(*edit)),
            Node::Separator => out.push(Entry::Separator),
            Node::Services => out.push(Entry::Services),
            Node::Recent => out.extend(
                all::project_names(scene.settings)
                    .into_iter()
                    .map(|(path, name)| Entry::Project(path, name)),
            ),
            Node::Custom if scene.repo.is_none() => {}
            Node::Custom => out.extend(
                commands::custom_actions_in(scene.repo, scene.settings)
                    .into_iter()
                    .filter(|(_, action)| action.place == Place::Repository)
                    .map(|(id, action)| {
                        let name = commands::custom_name(&id, &action);
                        Entry::Custom(id, name)
                    }),
            ),
            Node::Windows => {
                let names = windows::names(scene.windows);
                out.extend(names.into_iter().map(|(id, title)| Entry::Window {
                    id,
                    title,
                    current: scene.window == Some(id),
                }));
            }
            Node::Group(title, nodes) => {
                let title = match title {
                    Title::Plain(key) => translate(key, &[]),
                    Title::Commit => match selection(Kind::Commit) {
                        Some(commits @ Object::Commits(_)) => commits.name(),
                        Some(commit) => t!("app.menu.commit_named", name = commit.name()),
                        None => t!("app.menu.commit"),
                    },
                    Title::Reset => reset_title(scene),
                    Title::Refs => {
                        selection(Kind::Refs).map_or_else(|| t!("app.menu.refs"), |refs| refs.name())
                    }
                };
                out.push(Entry::Group(title, entries(nodes.iter(), scene, selection)));
            }
        }
    }
    out
}

fn command_entry(
    command: &'static Command,
    scene: &Scene,
    selection: &dyn Fn(Kind) -> Option<Object>,
) -> Entry {
    let object = command.wants.and_then(selection);
    let mut label = command.label_for(object.as_ref(), scene);
    if object.is_none() && command.can_ask() && !label.ends_with('…') {
        // It asks for the object first
        label.push('…');
    }
    let check = command.check_offer(scene, object.as_ref());
    Entry::Command {
        command,
        // Without a repository half of the menu bar would repeat the same reason
        label: match &check {
            Err(reason) if scene.repo.is_some() => unavailable(&label, reason),
            _ => label,
        },
        enabled: check.is_ok(),
        checked: command.is_checked(scene.settings),
    }
}

/// Puts the menus into the system menu bar. Shortcuts are copied at this moment.
pub fn install(menus: Vec<(String, Vec<Entry>)>, cx: &mut App) {
    cx.set_menus(
        menus
            .into_iter()
            .map(|(title, entries)| Menu::new(title).items(entries.into_iter().map(native)))
            .collect::<Vec<_>>(),
    );
}

fn native(entry: Entry) -> MenuItem {
    match entry {
        Entry::Command {
            command,
            label,
            enabled,
            checked,
        } => MenuItem::Action {
            name: label.into(),
            // Shown as a menu shortcut, this key would reach the command even while text is typed
            action: if command.not_in_text {
                Box::new(Invoke(command))
            } else {
                command.action()
            },
            os_action: None,
            checked,
            disabled: !enabled,
        },
        Entry::Text(edit) => MenuItem::Action {
            name: edit.label().into(),
            action: edit.action(),
            os_action: Some(edit.os_action()),
            checked: false,
            disabled: false,
        },
        Entry::Project(path, name) => MenuItem::action(name, OpenProject(path)),
        Entry::Custom(id, name) => MenuItem::action(name, RunCustom(id)),
        Entry::Window { id, title, current } => MenuItem::Action {
            name: title.into(),
            action: Box::new(ShowWindow(id)),
            os_action: None,
            checked: current,
            disabled: false,
        },
        Entry::Separator => MenuItem::separator(),
        Entry::Services => MenuItem::os_submenu(t!("app.menu.services"), SystemMenuType::Services),
        Entry::Group(title, entries) => {
            MenuItem::submenu(Menu::new(title).items(entries.into_iter().map(native)))
        }
    }
}

/// The menu bar before the first window is there.
pub fn install_empty(cx: &mut App) {
    let menus = resolve(&Scene::of(None, cx), true, &|_| None);
    install(menus, cx);
}
