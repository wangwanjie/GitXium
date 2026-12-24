//! Preferences of the desktop client beyond Git: fonts, motion, the terminal, tools, the home page.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desktop {
    pub terminal_height: f32,
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            terminal_height: 260.,
        }
    }
}
