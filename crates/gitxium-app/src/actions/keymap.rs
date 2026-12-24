//! Which keys run which command: the defaults of the registry, the user's own keys and the meaning of Space.

use std::{collections::BTreeMap, time::Instant};

use gpui_kit::{
    Action, App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, OperatingSystem,
    component::{input, menu::ShowContextMenu},
};

use super::{
    APP_CONTEXT, Activate, ClosePreview, Dismiss, PREVIEW_CONTEXT, RunCustom, SelectNext, SelectPrevious,
    registry::{self, Command},
};
use crate::{
    commands::CustomId,
    settings::{Settings, SpaceKey, settings},
};

/// Keys of the component library and of leaving things. Whoever loses one of these gets stuck.
const RESERVED: &[&str] = &[
    "escape",
    "tab",
    "shift-tab",
    "shift-f10",
    "menu",
    "secondary-c",
    "secondary-v",
    "secondary-x",
    "secondary-a",
];

/// Opens the preview while Space stages.
const CLASSIC_PREVIEW: &str = "p";

/// A held key repeats well within this time. Only counts when the release went unseen, for example into a dialog.
const REPEAT_SECONDS: f32 = 2.;

/// What Space does in lists.
pub fn space_command(scheme: SpaceKey) -> &'static Command {
    match scheme {
        SpaceKey::Preview => &registry::PREVIEW,
        SpaceKey::Classic => &registry::LIST_TOGGLE,
    }
}

/// While both schemes do the same there is nothing to choose, so nothing about it is shown.
pub fn has_space_choice() -> bool {
    space_command(SpaceKey::Preview) != space_command(SpaceKey::Classic)
}

fn os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else if cfg!(windows) {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    }
}

pub fn parse(keys: &str) -> Option<Keystroke> {
    Keystroke::parse_with_os(keys, os()).ok()
}

/// How settings store a key: the same text works on every system.
pub fn written(key: &Keystroke) -> String {
    let modifiers = key.modifiers;
    let mac = cfg!(target_os = "macos");
    let secondary = if mac {
        modifiers.platform
    } else {
        modifiers.control
    };
    let parts = [
        (secondary, "secondary-"),
        (mac && modifiers.control, "ctrl-"),
        (modifiers.alt, "alt-"),
        (modifiers.shift, "shift-"),
    ];
    let mut text: String = parts
        .into_iter()
        .filter(|(pressed, _)| *pressed)
        .map(|(_, name)| name)
        .collect();
    text.push_str(&key.key);
    text
}

/// The parts of a key as people write them: `⌘⇧K`, `cmd+shift+k` and `Shift-Command-K` are the same.
fn parts(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    for character in text.to_lowercase().chars() {
        let symbol = match character {
            '⌘' => Some("cmd"),
            '⌃' => Some("ctrl"),
            '⌥' => Some("alt"),
            '⇧' => Some("shift"),
            '↑' => Some("up"),
            '↓' => Some("down"),
            '←' => Some("left"),
            '→' => Some("right"),
            _ => None,
        };
        // The keys "+" and "-" themselves come right after a separator
        let separates = character.is_whitespace() || "+-".contains(character) && !word.is_empty();
        if symbol.is_some() || separates {
            words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
            words.extend(symbol.map(str::to_owned));
        } else {
            word.push(character);
        }
    }
    words.extend((!word.is_empty()).then_some(word));
    let secondary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    for word in &mut words {
        let same = match word.as_str() {
            "secondary" => secondary,
            "command" | "super" | "win" => "cmd",
            "control" | "strg" => "ctrl",
            "option" | "opt" => "alt",
            "esc" => "escape",
            "return" => "enter",
            _ => continue,
        };
        *word = same.into();
    }
    words
}

/// Whether a search means one of these keys. A part of a combination finds it as well.
pub fn is_meant(query: &str, keys: &[String]) -> bool {
    let wanted = parts(query);
    !wanted.is_empty()
        && keys.iter().any(|keys| {
            let all = parts(keys);
            wanted.iter().all(|part| all.contains(part))
        })
}

/// Keys a command has without the user's changes.
pub fn default_keys(command: &Command, scheme: SpaceKey) -> Vec<String> {
    let mut keys: Vec<String> = command.keys.iter().map(|keys| (*keys).to_owned()).collect();
    if *space_command(scheme) == *command {
        keys.push("space".into());
    } else if *command == registry::PREVIEW {
        keys.push(CLASSIC_PREVIEW.into());
    }
    keys
}

pub fn keys(command: &Command, settings: &Settings) -> Vec<String> {
    match settings.keymap.get(command.id) {
        Some(own) => own.clone(),
        None => default_keys(command, settings.space),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Problem {
    Reserved,
    /// Outside lists a plain letter belongs to whatever text is typed.
    NeedsModifier,
    /// Lists are inside the window, so the scopes of all commands overlap.
    Taken(&'static Command),
    /// One of the user's own actions has it.
    TakenByOwn,
}

/// Whether a command may get this key.
pub fn check(command: &Command, key: &Keystroke, settings: &Settings) -> Result<(), Problem> {
    check_for(Owner::Command(command), key, settings)
}

/// The same for an action of the user's own, by its ID.
pub fn check_own(id: &str, key: &Keystroke, settings: &Settings) -> Result<(), Problem> {
    check_for(Owner::Own(id), key, settings)
}

#[derive(Clone, Copy)]
enum Owner<'a> {
    Command(&'a Command),
    Own(&'a str),
}

fn check_for(owner: Owner, key: &Keystroke, settings: &Settings) -> Result<(), Problem> {
    let same = |keys: &str| {
        parse(keys).is_some_and(|other| other.modifiers == key.modifiers && other.key == key.key)
    };
    let in_lists = matches!(owner, Owner::Command(command) if command.has_list_keys());
    if RESERVED.iter().any(|keys| same(keys)) {
        return Err(Problem::Reserved);
    }
    let modifiers = key.modifiers;
    let function = key.key.len() > 1 && key.key.starts_with('f') && key.key[1..].parse::<u8>().is_ok();
    // Alt alone, and Ctrl with Alt on Windows, type characters
    let types = !(modifiers.platform || modifiers.control)
        || (!cfg!(target_os = "macos") && modifiers.control && modifiers.alt);
    if !in_lists && !function && types {
        return Err(Problem::NeedsModifier);
    }
    let taken = registry::ALL
        .iter()
        .filter(|other| !matches!(owner, Owner::Command(command) if **other == command))
        .find(|other| keys(other, settings).iter().any(|keys| same(keys)));
    if let Some(other) = taken {
        return Err(Problem::Taken(other));
    }
    let own = settings
        .desktop
        .actions
        .iter()
        .filter(|own| !matches!(owner, Owner::Own(id) if id == own.action.id))
        .any(|own| own.key.as_deref().is_some_and(same));
    if own { Err(Problem::TakenByOwn) } else { Ok(()) }
}

/// Bindings of the component library, which clearing removes as well.
struct Base(Vec<KeyBinding>);

impl Global for Base {}

/// What the current bindings were made from.
#[derive(PartialEq)]
struct Applied {
    keymap: BTreeMap<String, Vec<String>>,
    space: SpaceKey,
    double_shift: bool,
    /// Keys of the user's own actions, by their IDs.
    own: Vec<(String, String)>,
}

impl Global for Applied {}

pub fn init(cx: &mut App) {
    let base = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(Base(base));
    apply(cx);
}

/// Binds the keys again after the user changed them. Returns whether anything changed.
pub fn apply(cx: &mut App) -> bool {
    let current = settings(cx);
    let own = current.desktop.actions.iter();
    let wanted = Applied {
        keymap: current.keymap.clone(),
        space: current.space,
        double_shift: current.desktop.double_shift,
        own: own
            .filter_map(|own| Some((own.action.id.clone(), own.key.clone()?)))
            .collect(),
    };
    if cx
        .try_global::<Applied>()
        .is_some_and(|applied| *applied == wanted)
    {
        return false;
    }
    let mut bindings = cx.global::<Base>().0.clone();
    for command in registry::ALL {
        let context = context(command);
        for keys in keys(command, settings(cx)) {
            bindings.extend(bind(&keys, command.action(), context, cx));
        }
    }
    bindings.extend(preview_bindings(settings(cx), cx));
    let app = Some(APP_CONTEXT);
    for (id, keys) in &wanted.own {
        let action = Box::new(RunCustom(CustomId::Own(id.clone())));
        bindings.extend(bind(keys, action, app, cx));
    }
    if wanted.double_shift {
        bindings.extend(bind("shift shift", registry::PALETTE.action(), app, cx));
    }
    bindings.extend(bind("escape", Box::new(Dismiss), app, cx));
    bindings.extend(bind("menu", Box::new(ShowContextMenu), None, cx));
    if !cfg!(target_os = "macos") {
        // Pressed and released on its own, as in every other window there
        bindings.extend(bind("alt", registry::MENU_BAR.action(), app, cx));
        // The component library only knows Ctrl+Y there
        bindings.extend(bind("ctrl-shift-z", Box::new(input::Redo), Some("Input"), cx));
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    cx.set_global(wanted);
    true
}

/// Keys inside the open preview. What opened it closes it again, and so does Space in either scheme.
fn preview_bindings(settings: &Settings, cx: &App) -> Vec<KeyBinding> {
    let context = format!("{PREVIEW_CONTEXT} && !Input");
    let mut closing = keys(&registry::PREVIEW, settings);
    closing.push("space".into());
    let moving: [(&str, Box<dyn Action>); 5] = [
        ("j", Box::new(SelectNext)),
        ("down", Box::new(SelectNext)),
        ("k", Box::new(SelectPrevious)),
        ("up", Box::new(SelectPrevious)),
        ("enter", Box::new(Activate)),
    ];
    closing
        .iter()
        .map(|keys| (keys.as_str(), Box::new(ClosePreview) as Box<dyn Action>))
        .chain(moving)
        .filter_map(|(keys, action)| bind(keys, action, Some(&context), cx))
        .collect()
}

/// Where the keys of a command count. Text being typed always comes first.
fn context(command: &Command) -> Option<&'static str> {
    match command.scope {
        // Dialogs are outside the shell, and quitting has to work there as well
        _ if *command == registry::QUIT => None,
        _ if command.has_list_keys() => Some("GitXiumList && !Input"),
        _ if command.not_in_text => Some("GitXium && !Input"),
        _ => Some(APP_CONTEXT),
    }
}

fn bind(keys: &str, action: Box<dyn Action>, context: Option<&str>, cx: &App) -> Option<KeyBinding> {
    let context = context.map(KeyBindingContextPredicate::parse).transpose().ok()?;
    KeyBinding::load(keys, action, context.map(Into::into), false, None, cx).ok()
}

/// The switch a held key flipped last. Actions do not tell a repeated key from a new press.
#[derive(Default)]
struct Held(Option<(&'static str, Instant)>);

impl Global for Held {}

/// Whether this is the same key still being held, for switches that must flip only once per press.
pub fn is_repeat(command: &Command, cx: &mut App) -> bool {
    let now = Instant::now();
    let before = cx.default_global::<Held>().0.replace((command.id, now));
    before.is_some_and(|(id, at)| id == command.id && (now - at).as_secs_f32() < REPEAT_SECONDS)
}

pub fn released(cx: &mut App) {
    if cx.has_global::<Held>() {
        cx.global_mut::<Held>().0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::LIST_CONTEXT;

    #[test]
    fn contexts_match_the_constants() {
        assert_eq!(LIST_CONTEXT, "GitXiumList");
        assert_eq!(APP_CONTEXT, "GitXium");
        for command in registry::ALL {
            if let Some(context) = context(command) {
                assert!(KeyBindingContextPredicate::parse(context).is_ok(), "{context}");
            }
        }
    }

    #[test]
    fn keys_survive_being_written_down() {
        for keys in ["secondary-shift-k", "alt-f4", "j", "secondary-/", "shift-s"] {
            assert_eq!(written(&parse(keys).unwrap()), keys);
        }
    }

    #[test]
    fn unusable_keys_are_refused_with_the_reason() {
        let settings = Settings::default();
        let check = |command, keys| check(command, &parse(keys).unwrap(), &settings);
        assert_eq!(check(&registry::SYNC, "escape"), Err(Problem::Reserved));
        assert_eq!(check(&registry::SYNC, "secondary-v"), Err(Problem::Reserved));
        assert_eq!(check(&registry::SYNC, "u"), Err(Problem::NeedsModifier));
        assert_eq!(check(&registry::SYNC, "alt-u"), Err(Problem::NeedsModifier));
        assert_eq!(
            check(&registry::SYNC, "secondary-k"),
            Err(Problem::Taken(&registry::PALETTE))
        );
        assert_eq!(check(&registry::SYNC, "secondary-u"), Ok(()));
        assert_eq!(check(&registry::SYNC, "f9"), Ok(()));
        assert_eq!(check(&registry::LIST_STAGE, "u"), Ok(()));
        assert_eq!(
            check(&registry::LIST_STAGE, "space"),
            Err(Problem::Taken(space_command(settings.space)))
        );
    }

    #[test]
    fn a_changed_key_frees_the_old_one() {
        let mut settings = Settings::default();
        settings
            .keymap
            .insert(registry::PALETTE.id.into(), vec!["secondary-p".into()]);
        let key = parse("secondary-k").unwrap();
        assert_eq!(check(&registry::SYNC, &key, &settings), Ok(()));
        assert_eq!(keys(&registry::PALETTE, &settings), ["secondary-p"]);
        settings.keymap.insert(registry::PALETTE.id.into(), Vec::new());
        assert!(keys(&registry::PALETTE, &settings).is_empty());
    }

    #[test]
    fn keys_are_found_however_they_are_written() {
        let keys = ["secondary-shift-k".to_owned(), "f10".to_owned()];
        let main = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        for query in [
            format!("{main}+shift+k"),
            format!("K {main}"),
            "⇧k".into(),
            "F10".into(),
            "shift".into(),
        ] {
            assert!(is_meant(&query, &keys), "{query}");
        }
        for query in ["alt+k", "f1", "", "shift+j"] {
            assert!(!is_meant(query, &keys), "{query}");
        }
        assert!(is_meant("ctrl+-", &["ctrl--".into()]));
    }

    #[test]
    fn own_actions_and_commands_do_not_share_a_key() {
        let mut settings = Settings::default();
        let key = parse("secondary-shift-e").unwrap();
        assert_eq!(check_own("a", &key, &settings), Ok(()));
        settings.desktop.actions.push(crate::desktop::OwnAction {
            action: gitxium_core::custom::Action {
                id: "a".into(),
                ..Default::default()
            },
            key: Some("secondary-shift-e".into()),
        });
        assert_eq!(check_own("a", &key, &settings), Ok(()));
        assert_eq!(check_own("b", &key, &settings), Err(Problem::TakenByOwn));
        assert_eq!(check(&registry::SYNC, &key, &settings), Err(Problem::TakenByOwn));
        let palette = parse("secondary-k").unwrap();
        assert_eq!(
            check_own("a", &palette, &settings),
            Err(Problem::Taken(&registry::PALETTE))
        );
    }

    /// Space means exactly one thing in either scheme, and staging keeps a key of its own in both.
    #[test]
    fn space_has_one_meaning() {
        for space in [SpaceKey::Preview, SpaceKey::Classic] {
            let settings = Settings {
                space,
                ..Settings::default()
            };
            let users: Vec<_> = registry::ALL
                .iter()
                .filter(|command| keys(command, &settings).iter().any(|keys| keys == "space"))
                .collect();
            assert_eq!(users.len(), 1, "{users:?}");
            assert_eq!(keys(&registry::LIST_STAGE, &settings), ["s"]);
        }
    }
}
