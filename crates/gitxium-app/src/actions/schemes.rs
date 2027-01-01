//! Shortcut schemes: the keys people know from another program, as one table each. A table only says where it differs
//! from the registry, whose keys are the base of all schemes. A further scheme is a further table in `ALL`.
//!
//! Where the keys come from, read on 2026-12-25:
//! - SourceTree for macOS 4.2.18: the main menu of the installed application (`English.lproj/MainMenu.nib`).
//! - SourceTree for Windows 3.4.33: Atlassian documents no list. The key bindings of its main window are listed in
//!   <https://github.com/thpoll83/PolyKybdHost/pull/609>. There is no SourceTree for Linux, which gets the same keys.
//! - JetBrains: `keymaps/$default.xml`, `Mac OS X 10.5+.xml` and the VCS plugins of the IntelliJ platform 2026.1, and
//!   <https://www.jetbrains.com/help/idea/reference-keymap-mac-default.html> with its Windows counterpart.
//!
//! What differs from the originals and why is listed in `docs/DESIGN.md`. Two rules cause most of it: outside macOS
//! Ctrl with Alt is AltGr and types characters, and a symbol typed with Shift arrives as that symbol without Shift,
//! so Shift with `=` is written `+`.

use gitxium_i18n::t;
use gpui_kit::OperatingSystem;

use super::registry::{self, Command};
use crate::settings::Settings;

/// Default keys of a command; `secondary` is Command on macOS and Ctrl elsewhere. Entries show the first one.
#[derive(Debug, Clone, Copy)]
pub struct Keys {
    mac: &'static [&'static str],
    other: &'static [&'static str],
}

impl Keys {
    pub const NONE: Self = Self::same(&[]);

    pub const fn same(keys: &'static [&'static str]) -> Self {
        Self {
            mac: keys,
            other: keys,
        }
    }

    pub const fn by_system(mac: &'static [&'static str], other: &'static [&'static str]) -> Self {
        Self { mac, other }
    }

    pub fn on(self, os: OperatingSystem) -> &'static [&'static str] {
        if os == OperatingSystem::Mac {
            self.mac
        } else {
            self.other
        }
    }
}

pub struct Scheme {
    /// Stable: settings store it.
    pub id: &'static str,
    /// The name of a program, which is the same in every language; see `label`.
    name: Option<&'static str>,
    keys: &'static [(&'static Command, Keys)],
}

/// The first one is for everyone who never chose.
pub const ALL: &[&Scheme] = &[&SOURCETREE, &JETBRAINS, &GITXIUM];

impl Scheme {
    pub fn label(&self) -> String {
        self.name
            .map_or_else(|| t!("app.scheme.classic").to_string(), str::to_owned)
    }

    /// An unknown name, for example from a newer version, counts as no choice.
    pub fn of(settings: &Settings) -> &'static Self {
        let chosen = settings.key_scheme.as_deref();
        let known = ALL.iter().find(|scheme| Some(scheme.id) == chosen);
        known.unwrap_or(&ALL[0])
    }

    /// Keys of a command before the user's changes.
    pub fn keys(&self, command: &Command) -> Keys {
        let own = self.keys.iter().find(|(other, _)| *other == command);
        own.map_or(command.keys, |(_, keys)| *keys)
    }
}

/// The keys of versions up to 0.2: the base as it is.
pub static GITXIUM: Scheme = Scheme {
    id: "gitxium",
    name: Some("GitXium"),
    keys: &[],
};

static SOURCETREE: Scheme = Scheme {
    id: "sourcetree",
    name: None,
    keys: &[
        // "Show Repository Browser"
        (&registry::SHOW_PROJECTS, Keys::same(&["secondary-0"])),
        (&registry::CLONE, Keys::same(&["secondary-n"])),
        (
            &registry::COMMIT,
            Keys::same(&["secondary-shift-c", "secondary-enter"]),
        ),
        // Cmd+Shift+P in SourceTree, which opens the palette here as in most editors
        (&registry::PUSH, Keys::same(&["secondary-p"])),
        (
            &registry::PALETTE,
            Keys::same(&["secondary-shift-p", "secondary-k"]),
        ),
        (&registry::PULL, Keys::same(&["secondary-shift-l"])),
        (&registry::FETCH, Keys::same(&["secondary-shift-f"])),
        (&registry::CREATE_BRANCH, Keys::same(&["secondary-shift-b"])),
        (&registry::INTEGRATE, Keys::same(&["secondary-shift-m"])),
        (&registry::CREATE_TAG, Keys::same(&["secondary-shift-t"])),
        (&registry::STASH, Keys::same(&["secondary-shift-s"])),
        (&registry::DISCARD_FILES, Keys::same(&["secondary-shift-r"])),
        (&registry::STAGE_FILES, Keys::same(&["secondary-+"])),
        (&registry::UNSTAGE_FILES, Keys::same(&["secondary-_"])),
        (
            &registry::REFRESH,
            Keys::by_system(&["secondary-r"], &["f5", "secondary-r"]),
        ),
        // The view has no page of its own here: searching starts on the page in front
        (&registry::SEARCH, Keys::same(&["secondary-f", "secondary-3"])),
        (&registry::OPEN_FILE, Keys::same(&["secondary-shift-o"])),
        (&registry::EXTERNAL_DIFF, Keys::same(&["secondary-d"])),
        // Ctrl+Shift+U enters characters by their code on Linux, Alt+Shift switches the keyboard layout on Windows
        (&registry::SWITCH, Keys::by_system(&["secondary-alt-u"], &[])),
        (&registry::BLAME, Keys::by_system(&["secondary-alt-b"], &[])),
        (
            &registry::FILE_HISTORY,
            Keys::by_system(&["secondary-alt-l"], &[]),
        ),
        (
            &registry::OPEN_TERMINAL,
            Keys::by_system(&["secondary-ctrl-t"], &["secondary-shift-e"]),
        ),
        // Only "=" enlarges here, as "+" stages
        (&registry::ENLARGE_TERMINAL_TEXT, Keys::same(&["secondary-="])),
        // Not in SourceTree. Their base keys belong to searching, committing and tagging now
        (&registry::SHOW_JOURNAL, Keys::same(&["secondary-4"])),
        (&registry::COPY_COMMIT, Keys::same(&["secondary-shift-y"])),
        (&registry::REOPEN_TAB, Keys::same(&["secondary-shift-x"])),
    ],
};

static JETBRAINS: Scheme = Scheme {
    id: "jetbrains",
    name: Some("JetBrains"),
    keys: &[
        // The tool windows "Project", "Commit" and "Version Control"
        (
            &registry::SHOW_PROJECTS,
            Keys::by_system(&["secondary-1"], &["alt-1"]),
        ),
        (
            &registry::SHOW_CHANGES,
            Keys::by_system(&["secondary-0"], &["alt-0"]),
        ),
        (
            &registry::SHOW_HISTORY,
            Keys::by_system(&["secondary-9"], &["alt-9"]),
        ),
        (&registry::TOGGLE_TERMINAL, Keys::same(&["alt-f12", "ctrl-`"])),
        (&registry::COMMIT, Keys::same(&["secondary-k", "secondary-enter"])),
        (
            &registry::COMMIT_PUSH,
            Keys::by_system(
                &["secondary-alt-k", "secondary-shift-enter"],
                &["secondary-shift-enter"],
            ),
        ),
        (&registry::PUSH, Keys::same(&["secondary-shift-k"])),
        // "Update Project"
        (&registry::PULL, Keys::same(&["secondary-t"])),
        (&registry::OPEN, Keys::same(&["secondary-o"])),
        (
            &registry::CREATE_BRANCH,
            Keys::by_system(&["secondary-alt-n"], &["secondary-n"]),
        ),
        // "Shelve Silently"
        (&registry::STASH, Keys::same(&["secondary-shift-h"])),
        // "Rollback"
        (
            &registry::DISCARD_FILES,
            Keys::by_system(&["secondary-alt-z"], &["secondary-shift-r"]),
        ),
        // "Add to VCS"
        (&registry::STAGE_FILES, Keys::by_system(&["secondary-alt-a"], &[])),
        (
            &registry::REFRESH,
            Keys::by_system(&["secondary-r"], &["secondary-f5", "secondary-r"]),
        ),
        // "Find" and "Find in Files"
        (
            &registry::SEARCH,
            Keys::same(&["secondary-f", "secondary-shift-f"]),
        ),
        // "Find Action"
        (&registry::PALETTE, Keys::same(&["secondary-shift-a"])),
        // As in the keymap for GNOME, which cannot use Ctrl+Alt with the arrows either
        (
            &registry::GO_BACK,
            Keys::by_system(&["secondary-["], &["alt-shift-left"]),
        ),
        (
            &registry::GO_FORWARD,
            Keys::by_system(&["secondary-]"], &["alt-shift-right"]),
        ),
        // Their base keys go back and forward outside macOS
        (
            &registry::TAKE_LEFT,
            Keys::by_system(&["ctrl-cmd-left"], &["ctrl-f7"]),
        ),
        (
            &registry::TAKE_RIGHT,
            Keys::by_system(&["ctrl-cmd-right"], &["ctrl-f8"]),
        ),
        (
            &registry::NEXT_TAB,
            Keys::by_system(
                &["secondary-}", "ctrl-tab", "secondary-right"],
                &["alt-right", "ctrl-tab", "secondary-right"],
            ),
        ),
        (
            &registry::PREVIOUS_TAB,
            Keys::by_system(
                &["secondary-{", "ctrl-shift-tab", "secondary-left"],
                &["alt-left", "ctrl-shift-tab", "secondary-left"],
            ),
        ),
        // Their base keys switch between the tabs of the window
        (&registry::NEXT_TERMINAL, Keys::NONE),
        (&registry::PREVIOUS_TERMINAL, Keys::NONE),
        (
            &registry::CLOSE_TAB,
            Keys::by_system(&["secondary-w"], &["secondary-f4", "secondary-w"]),
        ),
    ],
};

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use gpui_kit::Keystroke;

    use super::*;
    use crate::{actions::keymap, settings::SpaceKey};

    const SYSTEMS: [OperatingSystem; 3] = [
        OperatingSystem::Mac,
        OperatingSystem::Windows,
        OperatingSystem::Linux,
    ];

    /// Every combination of scheme, system and meaning of Space.
    fn situations() -> impl Iterator<Item = (Settings, OperatingSystem, String)> {
        ALL.iter().flat_map(|scheme| {
            SYSTEMS.into_iter().flat_map(move |os| {
                [SpaceKey::Preview, SpaceKey::Classic].map(|space| {
                    let settings = Settings {
                        key_scheme: Some(scheme.id.into()),
                        space,
                        ..Settings::default()
                    };
                    (settings, os, format!("{} on {os:?} with {space:?}", scheme.id))
                })
            })
        })
    }

    /// A list is inside the window, so a key of a list command would hide the same key of a window command.
    #[test]
    fn no_two_commands_share_a_key_in_any_scheme() {
        let mut clashes = Vec::new();
        for (settings, os, situation) in situations() {
            let mut taken: HashMap<_, &str> = HashMap::new();
            for command in registry::ALL {
                for keys in keymap::default_keys_on(os, command, &settings) {
                    let parsed = Keystroke::parse_with_os(&keys, os).unwrap();
                    if let Some(other) = taken.insert((parsed.modifiers, parsed.key), command.id) {
                        clashes.push(format!("{situation}: {other} and {} share {keys}", command.id));
                    }
                }
            }
        }
        assert!(clashes.is_empty(), "\n{}", clashes.join("\n"));
    }

    #[test]
    fn keys_can_be_pressed_and_belong_to_nobody_else() {
        let mut problems = Vec::new();
        for (settings, os, situation) in situations() {
            for command in registry::ALL {
                for keys in keymap::default_keys_on(os, command, &settings) {
                    if **command == registry::LIST_SELECT_ALL && keys == "secondary-a" {
                        // Reserved for exactly this meaning
                        continue;
                    }
                    let key = Keystroke::parse_with_os(&keys, os).unwrap();
                    if let Some(problem) = keymap::unusable(&key, os, command.has_list_keys()) {
                        problems.push(format!("{situation}: {} has {keys}: {problem}", command.id));
                    }
                }
            }
        }
        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    }

    #[test]
    fn tables_name_existing_commands_once() {
        let mut names = HashSet::new();
        for scheme in ALL {
            assert!(names.insert(scheme.id), "two schemes are called {}", scheme.id);
            let mut seen = HashSet::new();
            for (command, _) in scheme.keys {
                assert!(
                    registry::ALL.contains(command),
                    "{}: {} is not registered",
                    scheme.id,
                    command.id
                );
                assert!(
                    seen.insert(command.id),
                    "{}: {} is there twice",
                    scheme.id,
                    command.id
                );
                assert!(
                    !command.menu_only,
                    "{}: {} is only in menus",
                    scheme.id, command.id
                );
            }
        }
    }

    #[test]
    fn a_scheme_overrides_the_base_and_an_unknown_one_is_no_choice() {
        let settings = |scheme: Option<&str>| Settings {
            key_scheme: scheme.map(str::to_owned),
            ..Settings::default()
        };
        assert_eq!(Scheme::of(&settings(None)).id, "sourcetree");
        assert_eq!(Scheme::of(&settings(Some("from the future"))).id, "sourcetree");
        let mac = |scheme: &Scheme, command| scheme.keys(command).on(OperatingSystem::Mac);
        assert_eq!(mac(&GITXIUM, &registry::PALETTE), ["secondary-k"]);
        assert_eq!(
            mac(&SOURCETREE, &registry::PALETTE),
            ["secondary-shift-p", "secondary-k"]
        );
        assert_eq!(mac(&SOURCETREE, &registry::PUSH), ["secondary-p"]);
        assert_eq!(mac(&JETBRAINS, &registry::PALETTE), ["secondary-shift-a"]);
        assert_eq!(mac(&SOURCETREE, &registry::SHOW_PROJECTS), ["secondary-0"]);
        assert!(mac(&GITXIUM, &registry::PUSH).is_empty());
    }
}
