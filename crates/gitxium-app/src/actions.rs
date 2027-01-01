//! Commands, key bindings and the system menu. Buttons, menus, the palette and keys all go through the registry,
//! which decides whether a command can run and how.

pub mod keymap;
pub mod menus;
pub mod registry;
pub mod scene;
pub mod schemes;
pub mod target;

use std::path::PathBuf;

use gitxium_i18n::t;
use gpui_kit::{
    Action, App, Context, Entity, InteractiveElement, WeakEntity, Window, WindowId,
    component::{
        Icon,
        menu::{PopupMenu, PopupMenuItem},
    },
};

use self::{
    registry::{Call, Command, Risk},
    scene::{Head, Scene},
    target::{Object, Target},
};
use crate::{
    closing,
    commands::{self, CustomId},
    format, hosting,
    icons::IconName,
    settings::AppSettings,
    shell::Shell,
    state::RepoState,
    windows,
};

gpui_kit::actions!(
    gitxium,
    [
        OpenRepository,
        ShowProjects,
        CloneRepository,
        CreateRepository,
        CloseTab,
        CloseFront,
        NewWindow,
        ReopenTab,
        CloseWindow,
        NextTab,
        PreviousTab,
        OpenSettings,
        CommandPalette,
        ShowShortcuts,
        ShowChanges,
        ShowHistory,
        ShowJournal,
        ShowRescue,
        ShowBisect,
        ShowWorktrees,
        ShowStorage,
        Search,
        Commit,
        UndoOperation,
        RedoOperation,
        Refresh,
        ToggleMode,
        ToggleAppearance,
        SelectNext,
        SelectPrevious,
        SelectFirst,
        SelectLast,
        ExtendNext,
        ExtendPrevious,
        ExtendFirst,
        ExtendLast,
        SelectAllRows,
        InvertSelection,
        ForgetProjects,
        FavoriteProjects,
        MoveItemUp,
        MoveItemDown,
        ToggleStage,
        StageSelected,
        UnstageSelected,
        Activate,
        Dismiss,
        AltAlone,
        Sync,
        Fetch,
        Pull,
        Push,
        StashChanges,
        CreateBranch,
        CreateTag,
        CreateCheckpoint,
        AddRemote,
        AddWorktree,
        QuickPreview,
        ClosePreview,
        NavigateBack,
        NavigateForward,
        NextChange,
        PreviousChange,
        TakeLeft,
        TakeRight,
        TakeBoth,
        TakeNeither,
        FullDiff,
        SaveFile,
        Quit,
        ToggleTerminal,
        FillTerminal,
        NewTerminal,
        SplitTerminalRight,
        SplitTerminalDown,
        CloseTerminal,
        NextTerminal,
        PreviousTerminal,
        FocusTerminalLeft,
        FocusTerminalRight,
        FocusTerminalUp,
        FocusTerminalDown,
        EnlargeTerminalText,
        ReduceTerminalText,
        OpenTerminal,
    ]
);

/// Key context of lists that move with J/K and the arrow keys.
pub const LIST_CONTEXT: &str = "GitXiumList";
/// Key context of the quick preview, whose keys are bound in `keymap`.
pub const PREVIEW_CONTEXT: &str = "GitXiumPreview";
pub const APP_CONTEXT: &str = "GitXium";
/// Key context of the window while something lies in front of the repository; see `Workspace::has_front`.
pub const FRONT_CONTEXT: &str = "GitXiumFront";
/// Key context of the window while a terminal has the keyboard.
pub const TERMINAL_CONTEXT: &str = "GitXiumTerminal";

/// Runs a command that has no action of its own, on the current selection where it needs an object.
#[derive(Debug, Clone, Action)]
#[action(namespace = gitxium, no_json)]
pub struct Invoke(pub &'static Command);

impl PartialEq for Invoke {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

/// Opens a recent repository from the system menu.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = gitxium, no_json)]
pub struct OpenProject(pub PathBuf);

/// Runs a custom action on what is selected, from a key or the menu bar.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = gitxium, no_json)]
pub struct RunCustom(pub CustomId);

/// Brings another window to the front, from the list in the menu.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = gitxium, no_json)]
pub struct ShowWindow(pub WindowId);

/// The latest reason shown, because a notice does not expose its text to tests.
#[cfg(test)]
#[derive(Default)]
pub struct LastRefusal(pub String);

#[cfg(test)]
impl gpui_kit::Global for LastRefusal {}

/// Runs a command, or says why it cannot run. This is the only way in: every menu, button and key ends up here.
///
/// Without a target the command acts on what is selected now. A target from a menu is looked up again first.
pub fn perform(command: &'static Command, target: Option<Target>, window: &mut Window, cx: &mut App) {
    // The caller may be the very view the command changes
    window.defer(cx, move |window, cx| {
        let Some(shell) = windows::shell_of(window.window_handle().window_id(), cx) else {
            perform_apart(command, target, window, cx);
            return;
        };
        match prepare(command, target, &shell, window, cx) {
            Ok(Some(call)) => command.run(call, window, cx),
            Ok(None) => shell.update(cx, |shell, cx| shell.ask_object(command, window, cx)),
            Err(reason) => windows::refuse(reason, window, cx),
        }
    });
}

/// The same in a window that shows something of a repository without being its own, such as the files of a version.
/// Pages open where the repository is, which comes to the front; questions are asked here.
fn perform_apart(command: &'static Command, target: Option<Target>, window: &mut Window, cx: &mut App) {
    let repo = target.as_ref().and_then(|target| target.repo.as_ref()?.upgrade());
    let Some((id, shell)) = repo.as_ref().and_then(|repo| windows::home_of(repo, cx)) else {
        windows::refuse(t!("browse.closed"), window, cx);
        return;
    };
    if command.needs_home() {
        let key = repo.map(|repo| windows::worktree_key(&repo.read(cx).path()));
        windows::bring_forward(id, key, cx);
        windows::later(id, cx, move |_, window, cx| perform(command, target, window, cx));
        return;
    }
    match prepare(command, target, &shell, window, cx) {
        Ok(Some(call)) => command.run(call, window, cx),
        Ok(None) => {}
        Err(reason) => windows::refuse(reason, window, cx),
    }
}

/// Runs a custom action on what is selected now.
pub fn perform_custom(id: CustomId, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let Some(shell) = windows::shell_of(window.window_handle().window_id(), cx) else {
            return;
        };
        let Some(workspace) = shell.read(cx).workspace() else {
            windows::refuse(t!("app.reason.no_repository"), window, cx);
            return;
        };
        let repo = workspace.read(cx).state.clone();
        let action = commands::custom_actions(Some(repo.read(cx)), cx)
            .into_iter()
            .find(|(known, _)| *known == id);
        let kind = action.and_then(|(_, action)| commands::wanted(action.place));
        let object = kind.and_then(|kind| shell.read(cx).selection(kind, window, cx));
        commands::run_custom(&repo, &id, object, window, cx);
    });
}

/// `None` means that the object has to be asked for first.
fn prepare(
    command: &'static Command,
    target: Option<Target>,
    shell: &Entity<Shell>,
    window: &Window,
    cx: &App,
) -> Result<Option<Call>, String> {
    let view = shell.read(cx);
    let (workspace, object) = match target {
        Some(Target {
            repo: Some(repo),
            object,
        }) => {
            // The tab may have been closed or another one opened while the menu was showing
            let workspace = view
                .workspace_of(&repo, cx)
                .ok_or_else(|| t!("app.reason.changed"))?;
            (Some(workspace), Some(object))
        }
        Some(Target { repo: None, object }) => (None, Some(object)),
        None => {
            let workspace = view.workspace();
            let object = command.wants.and_then(|kind| view.selection(kind, window, cx));
            (workspace, object)
        }
    };
    let state = workspace
        .as_ref()
        .map(|workspace| workspace.read(cx).state.read(cx));
    let scene = Scene {
        repo: state,
        ..view.scene(cx)
    };
    if let Some(running) = command.waits_for(&scene) {
        return Err(scene.wait_for(running));
    }
    if object.is_none() && command.can_ask() {
        command.check_offer(&scene, None)?;
        return Ok(None);
    }
    command.check(&scene, object.as_ref())?;
    Ok(Some(Call {
        shell: shell.clone(),
        workspace,
        object,
    }))
}

/// A menu entry for a command on one object. A command that cannot run stays visible and says why.
pub fn item(command: &'static Command, target: &Target, cx: &App) -> PopupMenuItem {
    let state = target.repo.as_ref().and_then(WeakEntity::upgrade);
    let scene = Scene::of(state.as_ref().map(|state| state.read(cx)), cx);
    item_in(command, target, &scene)
}

pub fn item_in(command: &'static Command, target: &Target, scene: &Scene) -> PopupMenuItem {
    let label = command.label_for(Some(&target.object), scene);
    let check = command.check(scene, Some(&target.object));
    let target = target.clone();
    entry(command, label, &check)
        .on_click(move |_, window, cx| perform(command, Some(target.clone()), window, cx))
}

/// A menu entry for a command without an object.
pub fn plain_item(command: &'static Command, repo: &Entity<RepoState>, cx: &App) -> PopupMenuItem {
    let scene = Scene::of(Some(repo.read(cx)), cx);
    let check = command.check(&scene, None);
    entry(command, command.label(), &check).on_click(move |_, window, cx| perform(command, None, window, cx))
}

/// The same where it is certain that the command can run.
pub fn sure_item(command: &'static Command) -> PopupMenuItem {
    entry(command, command.label(), &Ok(())).on_click(move |_, window, cx| perform(command, None, window, cx))
}

fn entry(command: &'static Command, label: String, check: &Result<(), String>) -> PopupMenuItem {
    // The action only provides the shortcut shown next to the name: the click handler takes precedence
    let item = PopupMenuItem::new(with_reason(label, check))
        .disabled(check.is_err())
        .action(command.action());
    let item = match command.menu_icon() {
        Some(icon) => item.icon(icon),
        None => item,
    };
    if command.risk == Risk::Danger {
        item.danger()
    } else {
        item
    }
}

/// A menu entry that asks for the object once it is chosen.
pub fn asking_item(command: &'static Command, repo: &Entity<RepoState>, cx: &App) -> PopupMenuItem {
    let scene = Scene::of(Some(repo.read(cx)), cx);
    let check = command.check_offer(&scene, None);
    entry(command, command.label(), &check).on_click(move |_, window, cx| perform(command, None, window, cx))
}

/// A menu entry for what only the view with the menu can do, such as commands for selected lines.
pub fn own_item(
    label: String,
    check: &Result<(), String>,
    run: impl Fn(&mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    PopupMenuItem::new(with_reason(label, check))
        .disabled(check.is_err())
        .on_click(move |_, window, cx| run(window, cx))
}

/// Several entries for one object. What only professional mode has would be noise in a menu of simple mode.
pub fn items(menu: PopupMenu, commands: &[&'static Command], target: &Target, cx: &App) -> PopupMenu {
    let simple = crate::settings::settings(cx).simple;
    commands
        .iter()
        .filter(|command| !(simple && command.advanced))
        .fold(menu, |menu, command| menu.item(item(command, target, cx)))
}

/// Commands for the same object behind one entry, for what would make the menu too long.
pub fn submenu(
    menu: PopupMenu,
    icon: Option<IconName>,
    title: String,
    commands: &[&'static Command],
    target: &Target,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (commands, target) = (commands.to_vec(), target.clone());
    menu.submenu_with_icon(icon.map(Icon::new), title, window, cx, move |menu, _, cx| {
        commands
            .iter()
            .fold(menu, |menu, command| menu.item(item(command, &target, cx)))
    })
}

/// The title above the ways to reset, which says what moves.
pub fn reset_title(scene: &Scene) -> String {
    match scene.head() {
        Some(Head::Branch(name)) => t!("app.history.reset_named", branch = format::shortened(&name)),
        Some(Head::Detached) => t!("app.history.reset_named_detached"),
        None => t!("app.history.reset"),
    }
}

fn with_reason(label: String, check: &Result<(), String>) -> String {
    match check {
        Ok(()) => label,
        Err(reason) => unavailable(&label, reason),
    }
}

fn unavailable(label: &str, reason: &str) -> String {
    t!("app.menu.unavailable", name = label, reason = reason)
}

/// Listens for the actions of all registered commands. Attached by the shell, so they work wherever the focus is.
pub fn attach<E: InteractiveElement>(mut element: E) -> E {
    for command in registry::ALL.iter().copied() {
        // Lists handle their keys themselves, because a focused check box or button inside comes first
        if command.has_own_action() && !command.has_list_keys() {
            element
                .interactivity()
                .on_boxed_action(&*command.action(), move |_, window, cx| {
                    perform(command, None, window, cx)
                });
        }
    }
    element
        .on_action(|action: &Invoke, window, cx| perform(action.0, None, window, cx))
        .on_action(|action: &RunCustom, window, cx| perform_custom(action.0.clone(), window, cx))
        .on_action(|action: &OpenProject, window, cx| {
            let target = Target::outside(Object::Project(action.0.clone()));
            perform(&registry::OPEN_PROJECT, Some(target), window, cx);
        })
}

pub fn init(cx: &mut App) {
    keymap::init(cx);
    cx.observe_global::<AppSettings>(|cx| {
        keymap::apply(cx);
    })
    .detach();
    cx.on_action(|_: &Quit, cx| closing::request(closing::What::App, cx));
    listen_without_window(cx);
    menus::install_empty(cx);
    hosting::learn(cx);
    commands::find_editor(cx);
}

/// macOS keeps the menu bar after the last window is closed. Windows and lists of windows do not need one either.
fn listen_without_window(cx: &mut App) {
    cx.on_action(|_: &NewWindow, cx| windows::open_new(cx, |_, _, _| {}));
    cx.on_action(|action: &ShowWindow, cx| windows::bring_forward(action.0, None, cx));
    cx.on_action(|action: &OpenProject, cx| {
        let path = action.0.clone();
        open_first(cx, move |shell, window, cx| shell.open(path, window, cx));
    });
    cx.on_action(|_: &ShowProjects, cx| open_first(cx, Shell::show_projects));
    cx.on_action(|_: &OpenRepository, cx| open_first(cx, Shell::choose_repository));
    cx.on_action(|_: &CloneRepository, cx| open_first(cx, Shell::clone_repository));
    cx.on_action(|_: &CreateRepository, cx| open_first(cx, Shell::create));
}

/// With a window these belong to that window, which has not taken them because a dialog is open.
fn open_first(
    cx: &mut App,
    then: impl FnOnce(&mut Shell, &mut Window, &mut gpui_kit::Context<Shell>) + 'static,
) {
    if windows::all(cx).is_empty() {
        windows::open_new(cx, then);
    }
}
