//! Commands, key bindings and the system menu. Buttons, menus, the palette and keys all dispatch these.

use gitxium_i18n::t;
use gpui_kit::{App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType};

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
        NavigateBack,
        NavigateForward,
        QuickPreview,
        ClosePreview,
        Quit,
    ]
);

/// Key context of lists that move with J/K and the arrow keys.
pub const LIST_CONTEXT: &str = "GitXiumList";
/// Key context of the quick preview.
pub const PREVIEW_CONTEXT: &str = "GitXiumPreview";
pub const APP_CONTEXT: &str = "GitXium";

/// Command on macOS, Ctrl elsewhere.
macro_rules! primary {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

pub fn init(cx: &mut App) {
    let app = Some(APP_CONTEXT);
    let list = Some(LIST_CONTEXT);
    // `KeyBinding::new` only accepts explicit modifiers
    cx.bind_keys([
        KeyBinding::new(primary!("k"), CommandPalette, app),
        KeyBinding::new(primary!("1"), ShowChanges, app),
        KeyBinding::new(primary!("2"), ShowHistory, app),
        KeyBinding::new(primary!("3"), ShowJournal, app),
        KeyBinding::new(primary!("f"), Search, app),
        KeyBinding::new(primary!("enter"), Commit, app),
        KeyBinding::new(primary!("z"), UndoOperation, app),
        KeyBinding::new(primary!("shift-z"), RedoOperation, app),
        KeyBinding::new(primary!("r"), Refresh, app),
        KeyBinding::new(primary!("t"), OpenRepository, app),
        KeyBinding::new(primary!("w"), CloseTab, app),
        KeyBinding::new("ctrl-tab", NextTab, app),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, app),
        KeyBinding::new(primary!(","), OpenSettings, app),
        KeyBinding::new("escape", Dismiss, app),
        KeyBinding::new("j", SelectNext, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("k", SelectPrevious, list),
        KeyBinding::new("up", SelectPrevious, list),
        KeyBinding::new("space", ToggleStage, list),
        KeyBinding::new("enter", Activate, list),
        KeyBinding::new(primary!("q"), Quit, None),
    ]);
    bind_preview(cx);
    let (back, forward) = match cfg!(target_os = "macos") {
        true => ("cmd-[", "cmd-]"),
        false => ("alt-left", "alt-right"),
    };
    cx.bind_keys([
        KeyBinding::new(back, NavigateBack, app),
        KeyBinding::new(forward, NavigateForward, app),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    set_menus(cx);
}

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
            MenuItem::action(t!("app.nav.back"), NavigateBack),
            MenuItem::action(t!("app.nav.forward"), NavigateForward),
            MenuItem::separator(),
            MenuItem::action(t!("app.command.preview"), QuickPreview),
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
