//! Which keys run which command: the user's own keys, then those of the chosen scheme, then the base in the registry,
//! and the meaning of Space.

use std::{collections::BTreeMap, time::Instant};

use gpui_kit::{
    Action, App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, OperatingSystem,
    component::{dialog::Cancel, input, menu::ShowContextMenu},
};

use super::{
    APP_CONTEXT, Activate, AltAlone, CloseFront, ClosePreview, Dismiss, FRONT_CONTEXT, PREVIEW_CONTEXT,
    RunCustom, SelectFirst, SelectLast, SelectNext, SelectPrevious, TERMINAL_CONTEXT,
    registry::{self, Command},
    schemes::Scheme,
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
pub fn default_keys(command: &Command, settings: &Settings) -> Vec<String> {
    default_keys_on(os(), command, settings)
}

pub(super) fn default_keys_on(os: OperatingSystem, command: &Command, settings: &Settings) -> Vec<String> {
    let given = Scheme::of(settings).keys(command).on(os);
    let mut keys: Vec<String> = given.iter().map(|keys| (*keys).to_owned()).collect();
    if *space_command(settings.space) == *command {
        keys.push("space".into());
    } else if *command == registry::PREVIEW {
        keys.push(CLASSIC_PREVIEW.into());
    }
    keys
}

pub fn keys(command: &Command, settings: &Settings) -> Vec<String> {
    match settings.keymap.get(command.id) {
        Some(own) => own.clone(),
        None => {
            let mut keys = default_keys(command, settings);
            keys.retain(|keys| chosen_for(keys, settings).is_none());
            keys
        }
    }
}

/// Keys that close a terminal that has the keyboard: those that close a tab elsewhere. Outside macOS the shell needs
/// plain Ctrl with a letter itself, so there Shift is added, as in other terminals.
pub fn closing_terminal(settings: &Settings) -> Vec<String> {
    let mut all = keys(&registry::CLOSE_TAB, settings);
    if cfg!(target_os = "macos") {
        return all;
    }
    all.retain_mut(|keys| {
        let Some(mut key) = parse(keys) else {
            return false;
        };
        if key.modifiers == gpui_kit::Modifiers::control() && key.key.chars().count() == 1 {
            key.modifiers.shift = true;
            *keys = written(&key);
            // What the user chose for it comes first
            return chosen_for(keys, settings).is_none();
        }
        true
    });
    all
}

/// Default keys a command does without because the user has given them to something else.
pub fn displaced(command: &Command, settings: &Settings) -> Vec<(String, Problem)> {
    if settings.keymap.contains_key(command.id) {
        return Vec::new();
    }
    default_keys(command, settings)
        .into_iter()
        .filter_map(|keys| {
            let holder = chosen_for(&keys, settings)?;
            Some((keys, holder))
        })
        .collect()
}

/// What the user has given a key to.
fn chosen_for(keys: &str, settings: &Settings) -> Option<Problem> {
    let key = parse(keys)?;
    let same = |keys: &str| parse(keys).is_some_and(|other| is_same(&other, &key));
    let mut own = settings.keymap.iter();
    let command = own.find_map(|(id, own)| {
        // Settings may still name a command that is gone
        let command = registry::ALL.iter().find(|command| command.id == *id)?;
        own.iter().any(|keys| same(keys)).then_some(*command)
    });
    let mut actions = settings.desktop.actions.iter();
    command.map(Problem::Taken).or_else(|| {
        actions
            .any(|own| own.key.as_deref().is_some_and(same))
            .then_some(Problem::TakenByOwn)
    })
}

fn is_same(one: &Keystroke, other: &Keystroke) -> bool {
    one.modifiers == other.modifiers && one.key == other.key
}

fn is_reserved(key: &Keystroke, os: OperatingSystem) -> bool {
    let mut reserved = RESERVED
        .iter()
        .filter_map(|keys| Keystroke::parse_with_os(keys, os).ok());
    reserved.any(|reserved| is_same(&reserved, key))
}

/// Whether a key types something instead of being a combination.
fn types(key: &Keystroke, os: OperatingSystem) -> bool {
    let modifiers = key.modifiers;
    let function = key.key.len() > 1 && key.key.starts_with('f') && key.key[1..].parse::<u8>().is_ok();
    // Alt alone, and Ctrl with Alt on Windows, type characters
    !function
        && (!(modifiers.platform || modifiers.control)
            || (os != OperatingSystem::Mac && modifiers.control && modifiers.alt))
}

/// Why a default key would not work, for the tests of all schemes.
#[cfg(test)]
pub(super) fn unusable(key: &Keystroke, os: OperatingSystem, in_lists: bool) -> Option<&'static str> {
    let modifiers = key.modifiers;
    let single = key.key.chars().count() == 1;
    // Nobody types with these. The user still cannot choose them, because Alt also belongs to menus and layouts
    let harmless = os != OperatingSystem::Mac
        && modifiers.alt
        && !modifiers.control
        && (!single || key.key.parse::<u8>().is_ok());
    if is_reserved(key, os) {
        Some("it is reserved")
    } else if modifiers.shift && single && !key.key.chars().all(char::is_alphabetic) {
        Some("the system reports the symbol without Shift")
    } else if !in_lists && types(key, os) && !harmless {
        Some("it types text")
    } else {
        None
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
    let same = |keys: &str| parse(keys).is_some_and(|other| is_same(&other, key));
    let in_lists = matches!(owner, Owner::Command(command) if command.has_list_keys());
    if is_reserved(key, os()) {
        return Err(Problem::Reserved);
    }
    if !in_lists && types(key, os()) {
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
    scheme: &'static str,
    keymap: BTreeMap<String, Vec<String>>,
    space: SpaceKey,
    double_shift: bool,
    /// Keys of the user's own actions, by their IDs.
    own: Vec<(String, String)>,
}

impl Global for Applied {}

/// Counts how often the bindings were made anew.
#[derive(Default)]
struct Revision(u64);

impl Global for Revision {}

/// Changes whenever keys do, for whoever keeps a copy of them.
pub fn revision(cx: &App) -> u64 {
    cx.try_global::<Revision>().map_or(0, |revision| revision.0)
}

pub fn init(cx: &mut App) {
    #[allow(unused_mut)]
    let mut base: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
    // Only debug builds have it, on Ctrl+Shift+I outside macOS; tests are about what users get
    #[cfg(test)]
    base.retain(|binding| {
        !binding
            .action()
            .as_any()
            .is::<gpui_kit::component::ToggleInspector>()
    });
    cx.set_global(Base(base));
    apply(cx);
}

/// Binds the keys again after the user changed them. Returns whether anything changed.
pub fn apply(cx: &mut App) -> bool {
    let current = settings(cx);
    let own = current.desktop.actions.iter();
    let wanted = Applied {
        scheme: Scheme::of(current).id,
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
    let app = Some(APP_CONTEXT);
    if wanted.double_shift {
        // Before the real key of the palette, which is the one to show
        bindings.extend(bind("shift shift", registry::PALETTE.action(), app, cx));
    }
    for command in registry::ALL {
        let context = context(command);
        let keys = keys(command, settings(cx));
        // The system menu shows the first binding of a command and everything else the last one, so with several keys
        // the first is bound at both ends
        let again = keys.first().filter(|_| keys.len() > 1);
        for keys in keys.iter().chain(again) {
            bindings.extend(bind(keys, command.action(), context, cx));
        }
    }
    for keys in keys(&registry::CLOSE_TAB, settings(cx)) {
        // Dialogs are outside the shell. Taking the way of Escape, they can still refuse or ask first
        bindings.extend(bind(&keys, Box::new(Cancel), Some("Dialog"), cx));
        // After the command itself, so that it wins while something lies in front of the repository
        bindings.extend(bind(&keys, Box::new(CloseFront), Some(FRONT_CONTEXT), cx));
    }
    for keys in closing_terminal(settings(cx)) {
        bindings.extend(bind(&keys, Box::new(CloseFront), Some(TERMINAL_CONTEXT), cx));
    }
    bindings.extend(preview_bindings(settings(cx), cx));
    bindings.extend(diff_bindings(settings(cx), cx));
    for (id, keys) in &wanted.own {
        let action = Box::new(RunCustom(CustomId::Own(id.clone())));
        bindings.extend(bind(keys, action, app, cx));
    }
    bindings.extend(bind("escape", Box::new(Dismiss), app, cx));
    bindings.extend(bind("menu", Box::new(ShowContextMenu), None, cx));
    if !cfg!(target_os = "macos") {
        // Pressed and released on its own, as in every other window there
        bindings.extend(bind("alt", Box::new(AltAlone), app, cx));
        // The component library only knows Ctrl+Y there
        bindings.extend(bind("ctrl-shift-z", Box::new(input::Redo), Some("Input"), cx));
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    cx.set_global(wanted);
    cx.default_global::<Revision>().0 += 1;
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
    let ends = [
        (&registry::LIST_FIRST, Box::new(SelectFirst) as Box<dyn Action>),
        (&registry::LIST_LAST, Box::new(SelectLast)),
    ]
    .into_iter()
    .flat_map(|(command, action)| {
        // Next to Page Up and Page Down, these scroll the text instead
        let mut keys = keys(command, settings);
        keys.retain(|keys| keys != "home" && keys != "end");
        keys.into_iter().map(move |keys| (keys, action.boxed_clone()))
    });
    closing
        .iter()
        .map(|keys| (keys.as_str(), Box::new(ClosePreview) as Box<dyn Action>))
        .chain(moving)
        .filter_map(|(keys, action)| bind(keys, action, Some(&context), cx))
        .chain(ends.filter_map(|(keys, action)| bind(&keys, action, Some(&context), cx)))
        .collect()
}

/// A diff that has the keyboard scrolls to its ends with the keys that lead to the ends of a list. Otherwise they would
/// reach the list around it, which would open another file.
fn diff_bindings(settings: &Settings, cx: &App) -> Vec<KeyBinding> {
    // The component library keeps the types of these actions to itself
    [
        (&registry::LIST_FIRST, "diff::First"),
        (&registry::LIST_LAST, "diff::Last"),
    ]
    .into_iter()
    .flat_map(|(command, name)| keys(command, settings).into_iter().map(move |keys| (keys, name)))
    .filter_map(|(keys, name)| {
        bind(
            &keys,
            cx.build_action(name, None).ok()?,
            Some("Diff && !Input"),
            cx,
        )
    })
    .collect()
}

/// Whether a key leads to the end of a list (`true`) or to its start, for views that read their keys themselves.
pub fn list_end(key: &Keystroke, settings: &Settings) -> Option<bool> {
    let has = |command| {
        let keys = keys(command, settings);
        keys.iter()
            .filter_map(|keys| parse(keys))
            .any(|own| is_same(&own, key))
    };
    if has(&registry::LIST_LAST) {
        Some(true)
    } else {
        has(&registry::LIST_FIRST).then_some(false)
    }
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
        assert_eq!(check(&registry::SYNC, "f8"), Ok(()));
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
            .insert(registry::PALETTE.id.into(), vec!["secondary-u".into()]);
        let key = parse("secondary-k").unwrap();
        assert_eq!(check(&registry::SYNC, &key, &settings), Ok(()));
        assert_eq!(keys(&registry::PALETTE, &settings), ["secondary-u"]);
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
        let key = parse("secondary-shift-u").unwrap();
        assert_eq!(check_own("a", &key, &settings), Ok(()));
        settings.desktop.actions.push(crate::desktop::OwnAction {
            action: gitxium_core::custom::Action {
                id: "a".into(),
                ..Default::default()
            },
            key: Some("secondary-shift-u".into()),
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

    #[test]
    fn the_users_key_beats_the_scheme_which_beats_the_base() {
        let mut settings = Settings::default();
        assert_eq!(keys(&registry::SHOW_PROJECTS, &settings), ["secondary-0"]);
        assert_eq!(keys(&registry::PUSH, &settings), ["secondary-p"]);
        settings.key_scheme = Some("gitxium".into());
        assert!(keys(&registry::PUSH, &settings).is_empty());
        settings
            .keymap
            .insert(registry::PUSH.id.into(), vec!["secondary-u".into()]);
        for scheme in crate::actions::schemes::ALL {
            settings.key_scheme = Some(scheme.id.into());
            assert_eq!(keys(&registry::PUSH, &settings), ["secondary-u"]);
        }
    }

    #[test]
    fn a_clash_with_a_scheme_goes_to_the_user_and_is_told() {
        let mut settings = Settings::default();
        assert!(displaced(&registry::COMMIT, &settings).is_empty());
        settings
            .keymap
            .insert(registry::SYNC.id.into(), vec!["shift-secondary-c".into()]);
        settings
            .keymap
            .insert("command.gone".into(), vec!["secondary-enter".into()]);
        // The other key of the command stays
        assert_eq!(keys(&registry::COMMIT, &settings), ["secondary-enter"]);
        assert_eq!(
            displaced(&registry::COMMIT, &settings),
            [("secondary-shift-c".into(), Problem::Taken(&registry::SYNC))]
        );
        settings.key_scheme = Some("gitxium".into());
        assert!(displaced(&registry::COMMIT, &settings).is_empty());
        assert_eq!(displaced(&registry::COPY_COMMIT, &settings).len(), 1);
        // Without a key of its own by the user's wish there is nothing to miss
        settings
            .keymap
            .insert(registry::COPY_COMMIT.id.into(), Vec::new());
        assert!(displaced(&registry::COPY_COMMIT, &settings).is_empty());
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
