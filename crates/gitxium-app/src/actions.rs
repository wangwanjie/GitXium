//! Commands, key bindings and the system menu. Buttons, menus, the palette and keys all go through the registry,
//! which decides whether a command can run and how.

pub mod menus;
pub mod registry;
pub mod scene;
pub mod target;

use std::{collections::HashMap, path::PathBuf};

use gitxium_i18n::t;
use gpui_kit::{
    Action, App, Entity, Global, InteractiveElement, KeyBinding, KeyBindingContextPredicate, WeakEntity,
    Window, WindowId,
    component::{WindowExt as _, menu::PopupMenuItem, notification::Notification},
};

use self::{
    registry::{Call, Command, Risk, Scope},
    scene::Scene,
    target::{Object, Target},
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
        QuickPreview,
        ClosePreview,
        NavigateBack,
        NavigateForward,
        Quit,
    ]
);

/// Key context of lists that move with J/K and the arrow keys.
pub const LIST_CONTEXT: &str = "GitXiumList";
/// Key context of the quick preview.
pub const PREVIEW_CONTEXT: &str = "GitXiumPreview";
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

/// Opens a recent repository from the system menu.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = gitxium, no_json)]
pub struct OpenProject(pub PathBuf);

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
            Ok(Some(call)) => command.run(call, window, cx),
            Ok(None) => shell.update(cx, |shell, cx| shell.ask_object(command, window, cx)),
            Err(reason) => {
                struct Refused;
                #[cfg(test)]
                cx.set_global(LastRefusal(reason.clone()));
                window.push_notification(Notification::warning(reason).id::<Refused>(), cx);
            }
        }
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
        Err(reason) => unavailable(&label, reason),
    }
}

fn unavailable(label: &str, reason: &str) -> String {
    t!("app.menu.unavailable", name = label, reason = reason)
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
    element
        .on_action(|action: &Invoke, window, cx| perform(action.0, None, window, cx))
        .on_action(|action: &OpenProject, window, cx| {
            let target = Target::outside(Object::Project(action.0.clone()));
            perform(&registry::OPEN_PROJECT, Some(target), window, cx);
        })
}

pub fn init(cx: &mut App) {
    let mut bindings = Vec::new();
    for command in registry::ALL {
        let context = match command.scope {
            // Dialogs are outside the shell, and quitting has to work there as well
            _ if command.id == registry::QUIT.id => None,
            Scope::List => Some(LIST_CONTEXT),
            Scope::App | Scope::Repository => Some(APP_CONTEXT),
        };
        bindings.extend(
            command
                .keys
                .iter()
                .filter_map(|keys| bind(keys, command.action(), context, cx)),
        );
    }
    bindings.extend(bind("escape", Box::new(Dismiss), Some(APP_CONTEXT), cx));
    if !cfg!(target_os = "macos") {
        // Pressed and released on its own, as in every other window there
        bindings.extend(bind("alt", registry::MENU_BAR.action(), Some(APP_CONTEXT), cx));
    }
    cx.bind_keys(bindings);
    bind_preview(cx);
    cx.on_action(|_: &Quit, cx| cx.quit());
    menus::install_empty(cx);
}

/// "P" stands in until the key scheme gives the preview its own key.
fn bind_preview(cx: &mut App) {
    let preview = Some(PREVIEW_CONTEXT);
    cx.bind_keys([
        // Lists can contain input fields, where the letter has to stay a letter
        KeyBinding::new("p", QuickPreview, Some("GitXiumList && !Input")),
        KeyBinding::new("p", QuickPreview, preview),
        KeyBinding::new("space", ClosePreview, preview),
        KeyBinding::new("j", SelectNext, preview),
        KeyBinding::new("down", SelectNext, preview),
        KeyBinding::new("k", SelectPrevious, preview),
        KeyBinding::new("up", SelectPrevious, preview),
        KeyBinding::new("enter", Activate, preview),
    ]);
}

fn bind(keys: &str, action: Box<dyn Action>, context: Option<&str>, cx: &App) -> Option<KeyBinding> {
    let context = context.map(KeyBindingContextPredicate::parse).transpose().ok()?;
    KeyBinding::load(keys, action, context.map(Into::into), false, None, cx).ok()
}
