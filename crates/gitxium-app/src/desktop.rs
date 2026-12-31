//! Preferences of the desktop client beyond Git: fonts, motion, the terminal, tools, the home page.

use std::collections::BTreeMap;

use gitxium_core::{
    custom::Action,
    tools::{Tool, ToolKind},
};
use gitxium_terminal::{CursorShape, Preferences};
use serde::{Deserialize, Serialize};

use crate::library::Library;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    #[default]
    System,
    Reduced,
    Full,
}

/// What happens on its own when there is a newer version. Installing it always waits for the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Updates {
    #[default]
    Download,
    /// Only tells about it.
    Notify,
    Off,
}

/// Programs the user has chosen. Without a choice the first one found is used.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tools {
    pub terminal: Option<Tool>,
    pub editor: Option<Tool>,
    pub diff: Option<Tool>,
}

impl Tools {
    pub fn chosen(&self, kind: ToolKind) -> Option<&Tool> {
        match kind {
            ToolKind::Terminal => self.terminal.as_ref(),
            ToolKind::Editor => self.editor.as_ref(),
            ToolKind::Diff => self.diff.as_ref(),
        }
    }

    pub fn choose(&mut self, kind: ToolKind, tool: Option<Tool>) {
        match kind {
            ToolKind::Terminal => self.terminal = tool,
            ToolKind::Editor => self.editor = tool,
            ToolKind::Diff => self.diff = tool,
        }
    }
}

/// What a double click on a file opens it with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFiles {
    /// Whatever the system has for its type.
    #[default]
    System,
    /// The editor among the tools.
    Editor,
}

/// What the cursor of a terminal looks like while the program in it does not choose.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorLook {
    #[default]
    Block,
    Bar,
    Underline,
}

/// The built-in terminal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Terminal {
    /// Family; `None` is that of code.
    pub font: Option<String>,
    /// In pixels; `None` is the size of code.
    pub text_size: Option<f32>,
    /// Lines that can be scrolled back to.
    pub history: usize,
    pub cursor: CursorLook,
    /// Path of the shell; `None` is the one the system starts for the user.
    pub shell: Option<String>,
    /// Programs may put text into the clipboard.
    pub may_copy: bool,
    /// Asks before pasting lines that would run right away.
    pub ask_before_paste: bool,
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            font: None,
            text_size: None,
            history: 10_000,
            cursor: CursorLook::default(),
            shell: None,
            may_copy: false,
            ask_before_paste: true,
        }
    }
}

/// More lines than this take too much memory, also when they come from an edited file.
const MAX_HISTORY: usize = 100_000;

impl Terminal {
    pub fn preferences(&self) -> Preferences {
        Preferences {
            history: self.history.min(MAX_HISTORY),
            cursor: match self.cursor {
                CursorLook::Block => CursorShape::Block,
                CursorLook::Bar => CursorShape::Beam,
                CursorLook::Underline => CursorShape::Underline,
            },
            may_copy: self.may_copy,
        }
    }
}

/// An action of the user's own with its key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnAction {
    #[serde(flatten)]
    pub action: Action,
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desktop {
    /// Text size of the interface in pixels; everything else follows it. `None` is the theme's.
    pub text_size: Option<f32>,
    pub text_font: Option<String>,
    pub code_font: Option<String>,
    pub code_size: Option<f32>,
    /// Themes whose colors are used for code; `None` is the theme of the interface.
    pub light_code: Option<String>,
    pub dark_code: Option<String>,
    pub motion: Motion,
    /// The window lets the desktop shimmer through, where the system can blur it.
    pub frosted: bool,
    /// How much of it, in percent. The surfaces stay opaque enough for their text; see `surface`.
    pub transparency: f32,
    /// Pressing Shift twice opens the command palette.
    pub double_shift: bool,
    pub terminal_height: f32,
    pub terminal: Terminal,
    /// Starting brings back the windows and tabs of the last time.
    pub restore_windows: bool,
    /// Shows when something happened instead of how long ago.
    pub exact_time: bool,
    pub tools: Tools,
    pub open_files: OpenFiles,
    pub actions: Vec<OwnAction>,
    /// What the user agreed to run, by repository: the fingerprint of its shared actions.
    pub trusted: BTreeMap<String, String>,
    /// Name of the newest crash report the user has been told about.
    pub seen_crash: Option<String>,
    pub library: Library,
    pub updates: Updates,
    /// The version of GitXium the user does not want to be told about again.
    pub skipped_update: Option<String>,
    /// When releases were last looked at successfully, in seconds since 1970.
    pub updates_checked: Option<i64>,
    /// Width of the dialog about updates in pixels, once the user has dragged its edge.
    pub updates_width: Option<f32>,
    /// Height of the notes in that dialog, likewise.
    pub updates_height: Option<f32>,
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            text_size: None,
            text_font: None,
            code_font: None,
            code_size: None,
            light_code: None,
            dark_code: None,
            motion: Motion::System,
            frosted: true,
            transparency: 50.,
            double_shift: true,
            terminal_height: 260.,
            terminal: Terminal::default(),
            restore_windows: true,
            exact_time: false,
            tools: Tools::default(),
            open_files: OpenFiles::default(),
            actions: Vec::new(),
            trusted: BTreeMap::new(),
            seen_crash: None,
            library: Library::default(),
            updates: Updates::default(),
            skipped_update: None,
            updates_checked: None,
            updates_width: None,
            updates_height: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_survive_being_written_and_missing_ones_have_defaults() {
        let mut desktop = Desktop::default();
        desktop.actions.push(OwnAction {
            action: Action {
                id: "a".into(),
                name: "A".into(),
                program: "ls".into(),
                ..Action::default()
            },
            key: Some("secondary-e".into()),
        });
        desktop.tools.choose(ToolKind::Editor, Some(Tool::default()));
        let text = serde_json::to_string(&desktop).unwrap();
        assert_eq!(serde_json::from_str::<Desktop>(&text).unwrap(), desktop);
        assert_eq!(serde_json::from_str::<Desktop>("{}").unwrap(), Desktop::default());
        // Written before the transparency could be chosen
        let old: Desktop = serde_json::from_str(r#"{"frosted": false}"#).unwrap();
        assert!(!old.frosted);
        assert_eq!(old.transparency, Desktop::default().transparency);
    }
}
