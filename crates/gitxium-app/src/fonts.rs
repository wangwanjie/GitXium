//! Fonts for the terminal: the one the user chose, and symbols that hardly any font has.
//!
//! Prompts such as Powerlevel10k and Starship draw icons with characters for private use, which only patched fonts
//! ("Nerd Fonts") know. The symbols alone come with the application, so that they show whatever font is chosen.

use std::borrow::Cow;

use gpui_kit::{App, Font, Global, SharedString, component::ActiveTheme as _};

use crate::settings::settings;

/// Made from Symbols Nerd Font Mono by `assets/fonts/generate.py`.
static SYMBOLS: &[u8] = include_bytes!("../../../assets/fonts/GitXiumSymbols.ttf");
const SYMBOLS_FAMILY: &str = "GitXium Symbols";

struct Added;

impl Global for Added {}

/// Makes the symbols available. Only terminals need them, so this waits until there is one.
pub fn add_symbols(cx: &mut App) {
    if cx.has_global::<Added>() {
        return;
    }
    cx.set_global(Added);
    // Without them there are gaps in some prompts, which is no reason to give up
    let _ = cx.text_system().add_fonts(vec![Cow::Borrowed(SYMBOLS)]);
}

/// The family for terminals, which is that of code unless the user has chosen another.
pub fn terminal_family(cx: &App) -> SharedString {
    match &settings(cx).desktop.terminal.font {
        Some(font) => font.clone().into(),
        None => cx.theme().mono_font_family.clone(),
    }
}

/// Characters for private use, of which every symbol font makes something else. The last of the first block is
/// Apple's logo, which is in the fonts of macOS.
pub fn is_symbol(character: char) -> bool {
    matches!(character, '\u{e000}'..='\u{f8fe}' | '\u{f0000}'..='\u{ffffd}')
}

/// The font that comes with the application, for symbols that the user's own font does not have.
pub fn symbols() -> Font {
    gpui_kit::font(SYMBOLS_FAMILY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_characters_for_private_use_are_symbols() {
        for symbol in ['\u{e0b0}', '\u{f179}', '\u{f07c}', '\u{f0001}'] {
            assert!(is_symbol(symbol), "{symbol:?}");
        }
        for other in ['a', '─', '❯', '中', '\u{f8ff}', '🙂'] {
            assert!(!is_symbol(other), "{other:?}");
        }
    }
}
