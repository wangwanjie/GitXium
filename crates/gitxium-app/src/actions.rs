//! Commands, key bindings and the system menu. Buttons, menus, the palette and keys all go through the registry,
//! which decides whether a command can run and how.

pub mod registry;
pub mod scene;
pub mod target;

use std::collections::HashMap;

use gitxium_i18n::t;
use gpui_kit::{
    Action, App, Entity, Global, InteractiveElement, KeyBinding, KeyBindingContextPredicate, Menu, MenuItem,
    OsAction, SystemMenuType, WeakEntity, Window, WindowId,
    component::{WindowExt as _, menu::PopupMenuItem, notification::Notification},
};

use self::{
    registry::{Call, Command, Risk, Scope},
    scene::Scene,
    target::Target,
};
use crate::{shell::Shell, state::RepoState};

gpui_kit::actions!(
    gitxium,
    [
        OpenRepository,
        CloneRepository,
        CreateRepository,
        CloseTab,
        NextTab,
        PreviousTab,
        OpenSettings,
        CommandPalette,
        ShowChanges,
        ShowHistory,
        ShowJournal,
        Search,
        Commit,
        UndoOperation,
        RedoOperation,
        Refresh,
        ToggleMode,
        ToggleAppearance,
        SelectNext,
        SelectPrevious,
        ToggleStage,
        Activate,
        Dismiss,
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
        Quit,
    ]
);

/// Key context of lists that move with J/K and the arrow keys.
pub const LIST_CONTEXT: &str = "GitXiumList";
pub const APP_CONTEXT: &str = "GitXium";

/// Runs a command that has no action of its own, on the current selection where it needs an object.
#[derive(Debug, Clone, Action)]
#[action(namespace = gitxium, no_json)]
pub struct Invoke(pub &'static Command);

impl PartialEq for Invoke {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

/// The shell of each window, so that menus and dialogs outside its element tree reach it.
#[derive(Default)]
struct Shells(HashMap<WindowId, WeakEntity<Shell>>);

impl Global for Shells {}

pub fn register_shell(shell: WeakEntity<Shell>, window: &Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    cx.default_global::<Shells>().0.insert(id, shell);
}

fn shell(window: &Window, cx: &App) -> Option<Entity<Shell>> {
    let id = window.window_handle().window_id();
    cx.try_global::<Shells>()?.0.get(&id)?.upgrade()
}

/// The latest reason shown, because a notice does not expose its text to tests.
#[cfg(test)]
#[derive(Default)]
pub struct LastRefusal(pub String);

#[cfg(test)]
impl Global for LastRefusal {}

/// Runs a command, or says why it cannot run. This is the only way in: every menu, button and key ends up here.
///
/// Without a target the command acts on what is selected now. A target from a menu is looked up again first.
pub fn perform(command: &'static Command, target: Option<Target>, window: &mut Window, cx: &mut App) {
    // The caller may be the very view the command changes
    window.defer(cx, move |window, cx| {
        let Some(shell) = shell(window, cx) else {
            return;
        };
        match prepare(command, target, &shell, window, cx) {
            Ok(call) => command.run(call, window, cx),
            Err(reason) => {
                struct Refused;
                #[cfg(test)]
                cx.set_global(LastRefusal(reason.clone()));
                window.push_notification(Notification::warning(reason).id::<Refused>(), cx);
            }
        }
    });
}

fn prepare(
    command: &'static Command,
    target: Option<Target>,
    shell: &Entity<Shell>,
    window: &Window,
    cx: &App,
) -> Result<Call, String> {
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
    command.check(&scene, object.as_ref())?;
    Ok(Call {
        shell: shell.clone(),
        workspace,
        object,
    })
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

fn entry(command: &'static Command, label: String, check: &Result<(), String>) -> PopupMenuItem {
    // The action only provides the shortcut shown next to the name: the click handler takes precedence
    let item = PopupMenuItem::new(with_reason(label, check))
        .disabled(check.is_err())
        .action(command.action());
    if command.risk == Risk::Danger {
        item.danger()
    } else {
        item
    }
}

fn with_reason(label: String, check: &Result<(), String>) -> String {
    match check {
        Ok(()) => label,
        Err(reason) => t!("app.menu.unavailable", name = label, reason = reason),
    }
}

/// Listens for the actions of all registered commands. Attached by the shell, so they work wherever the focus is.
pub fn attach<E: InteractiveElement>(mut element: E) -> E {
    for command in registry::ALL.iter().copied() {
        if command.has_own_action() && !command.is_handled_by_lists() {
            element
                .interactivity()
                .on_boxed_action(&*command.action(), move |_, window, cx| {
                    perform(command, None, window, cx)
                });
        }
    }
    element.on_action(|action: &Invoke, window, cx| perform(action.0, None, window, cx))
}

pub fn init(cx: &mut App) {
    let mut bindings = Vec::new();
    for command in registry::ALL {
        let context = match command.scope {
            Scope::List => LIST_CONTEXT,
            Scope::App | Scope::Repository => APP_CONTEXT,
        };
        bindings.extend(
            command
                .keys
                .iter()
                .filter_map(|keys| bind(keys, command.action(), context, cx)),
        );
    }
    bindings.extend(bind("escape", Box::new(Dismiss), APP_CONTEXT, cx));
    cx.bind_keys(bindings);
    if let Ok(quit) = KeyBinding::load("secondary-q", Box::new(Quit), None, false, None, cx) {
        cx.bind_keys([quit]);
    }
    cx.on_action(|_: &Quit, cx| cx.quit());
    set_menus(cx);
}

fn bind(keys: &str, action: Box<dyn Action>, context: &str, cx: &App) -> Option<KeyBinding> {
    let context = KeyBindingContextPredicate::parse(context).ok()?;
    KeyBinding::load(keys, action, Some(context.into()), false, None, cx).ok()
}

/// Rebuilds the system menu. Must run after binding keys and after every language change,
/// because titles and shortcuts are copied into the native menu.
pub fn set_menus(cx: &mut App) {
    use gpui_kit::component::input;
    cx.set_menus([
        Menu::new("GitXium").items([
            MenuItem::action(t!("app.command.settings"), OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu(t!("app.menu.services"), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(t!("app.command.quit"), Quit),
        ]),
        Menu::new(t!("app.menu.file")).items([
            MenuItem::action(t!("app.command.open"), OpenRepository),
            MenuItem::action(t!("app.command.clone"), CloneRepository),
            MenuItem::action(t!("app.command.create"), CreateRepository),
            MenuItem::separator(),
            MenuItem::action(t!("app.command.close_tab"), CloseTab),
        ]),
        Menu::new(t!("app.menu.edit")).items([
            MenuItem::action(t!("app.command.undo"), UndoOperation),
            MenuItem::action(t!("app.command.redo"), RedoOperation),
            MenuItem::separator(),
            MenuItem::os_action(t!("app.menu.cut"), input::Cut, OsAction::Cut),
            MenuItem::os_action(t!("app.menu.copy"), input::Copy, OsAction::Copy),
            MenuItem::os_action(t!("app.menu.paste"), input::Paste, OsAction::Paste),
            MenuItem::os_action(t!("app.menu.select_all"), input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new(t!("app.menu.view")).items([
            MenuItem::action(t!("app.nav.changes"), ShowChanges),
            MenuItem::action(t!("app.nav.history"), ShowHistory),
            MenuItem::action(t!("app.nav.journal"), ShowJournal),
            MenuItem::separator(),
            MenuItem::action(t!("app.command.toggle_mode"), ToggleMode),
            MenuItem::action(t!("app.command.toggle_appearance"), ToggleAppearance),
            MenuItem::separator(),
            MenuItem::action(t!("app.command.palette"), CommandPalette),
            MenuItem::action(t!("app.command.refresh"), Refresh),
        ]),
        Menu::new(t!("app.menu.repository")).items([
            MenuItem::action(t!("app.command.sync"), Sync),
            MenuItem::action(t!("app.command.fetch"), Fetch),
            MenuItem::action(t!("app.command.pull"), Pull),
            MenuItem::action(t!("app.command.push"), Push),
            MenuItem::separator(),
            MenuItem::action(t!("app.command.commit"), Commit),
            MenuItem::action(t!("app.command.stash"), StashChanges),
            MenuItem::action(t!("app.command.branch"), CreateBranch),
            MenuItem::action(t!("app.command.tag"), CreateTag),
            MenuItem::action(t!("app.command.checkpoint"), CreateCheckpoint),
        ]),
    ]);
}
