//! Which keys go to the shell, and text from the input method.

use std::ops::Range;

use gitxium_terminal::Key;
use gpui_kit::{
    Bounds, Context, EntityInputHandler, Keystroke, Modifiers, Pixels, Point, Subscription, UTF16Selection,
    Window,
};

use super::TerminalPanel;
use crate::{
    actions::{keymap, registry},
    settings::{Settings, settings},
};

pub(super) fn key(name: &str, modifiers: Modifiers) -> Key<'_> {
    Key {
        name,
        control: modifiers.control,
        alt: modifiers.alt,
        shift: modifiers.shift,
    }
}

/// What a key means while the terminal has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Meaning {
    Copy,
    Paste,
    SelectAll,
    PageUp,
    PageDown,
    /// Encoded for the shell.
    Send,
    /// A shortcut of the application, or text that the input method delivers.
    Leave,
}

/// Elsewhere Ctrl belongs to both the shell and the application. As in other terminals, the shell gets the plain
/// combinations and the application those with Shift.
fn meaning(stroke: &Keystroke, mac: bool, settings: &Settings) -> Meaning {
    let modifiers = stroke.modifiers;
    let name = stroke.key.as_str();
    // The way out has to work from inside as well
    let own = [&registry::TOGGLE_TERMINAL, &registry::NEW_TERMINAL];
    let is_own = own.into_iter().any(|command| {
        let keys = keymap::keys(command, settings);
        keys.iter()
            .filter_map(|keys| keymap::parse(keys))
            .any(|key| key.modifiers == modifiers && key.key == name)
    });
    if is_own || modifiers.function && !name.starts_with('f') && name.len() == 1 {
        return Meaning::Leave;
    }
    let editing = match name {
        "c" => Some(Meaning::Copy),
        "v" => Some(Meaning::Paste),
        "a" if mac => Some(Meaning::SelectAll),
        _ => None,
    };
    if modifiers.platform {
        let alone = !(modifiers.control || modifiers.alt || modifiers.shift);
        return editing.filter(|_| mac && alone).unwrap_or(Meaning::Leave);
    }
    if modifiers.control && name == "tab" {
        return Meaning::Leave;
    }
    if !mac && modifiers.control && modifiers.shift {
        return editing.unwrap_or(Meaning::Leave);
    }
    // AltGr arrives as Ctrl with Alt and types a character
    if modifiers.control && modifiers.alt && stroke.key_char.is_some() {
        return Meaning::Leave;
    }
    match name {
        "pageup" if modifiers.shift => Meaning::PageUp,
        "pagedown" if modifiers.shift => Meaning::PageDown,
        _ => Meaning::Send,
    }
}

/// Runs before key bindings, because tab, escape and the arrow keys have a meaning of their own elsewhere.
pub(super) fn intercept(cx: &mut Context<TerminalPanel>) -> Subscription {
    let owner = cx.entity().downgrade();
    cx.intercept_keystrokes(move |event, window, cx| {
        let taken = owner.update(cx, |this, cx| {
            // While characters are being composed, every key belongs to the input method
            this.is_focused(window) && this.composing.is_none() && this.on_key(&event.keystroke, cx)
        });
        if matches!(taken, Ok(true)) {
            cx.stop_propagation();
        }
    })
}

impl TerminalPanel {
    fn on_key(&mut self, stroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let mac = cfg!(target_os = "macos");
        let meaning = meaning(stroke, mac, settings(cx));
        let Some(session) = self.session(cx) else {
            return false;
        };
        match meaning {
            Meaning::Leave => return false,
            Meaning::Copy => self.copy(cx),
            Meaning::Paste => self.paste(cx),
            Meaning::SelectAll => self.select_all(cx),
            Meaning::PageUp | Meaning::PageDown => {
                session.scroll_page(meaning == Meaning::PageUp);
                cx.notify();
            }
            Meaning::Send => {
                let modifiers = stroke.modifiers;
                let encoded = gitxium_terminal::encode(key(&stroke.key, modifiers), session.mode());
                // On macOS the option key types special characters instead
                let meta = !mac && modifiers.alt && !modifiers.control;
                let bytes = encoded.or_else(|| {
                    let typed = stroke.key_char.as_ref().unwrap_or(&stroke.key);
                    let single = typed.chars().count() == 1;
                    (meta && single).then(|| format!("\x1b{typed}").into_bytes())
                });
                let Some(bytes) = bytes else {
                    return false;
                };
                session.type_in(bytes);
                cx.notify();
            }
        }
        true
    }

    /// Text that is being composed, painted at the cursor.
    pub(super) fn composing(&self) -> Option<&str> {
        self.composing.as_deref()
    }
}

/// The terminal cannot be edited in place, so the input method only ever sees the text it is composing itself.
impl EntityInputHandler for TerminalPanel {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self
            .composing
            .as_ref()
            .map_or(0, |text| text.encode_utf16().count());
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let text = self.composing.as_ref()?;
        Some(0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composing = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing = None;
        if let Some(session) = self.session(cx) {
            session.type_in(text.to_owned().into_bytes());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing = Some(text.to_owned()).filter(|text| !text.is_empty());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(self.cursor)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(keys: &str) -> Keystroke {
        keymap::parse(keys).unwrap()
    }

    #[test]
    fn the_shell_keeps_its_keys_and_the_application_its_own() {
        let settings = Settings::default();
        let mac = |keys| meaning(&stroke(keys), true, &settings);
        assert_eq!(mac("cmd-c"), Meaning::Copy);
        assert_eq!(mac("cmd-k"), Meaning::Leave);
        assert_eq!(mac("cmd-shift-v"), Meaning::Leave);
        assert_eq!(mac("ctrl-c"), Meaning::Send);
        assert_eq!(mac("escape"), Meaning::Send);
        assert_eq!(mac("tab"), Meaning::Send);
        assert_eq!(mac("ctrl-tab"), Meaning::Leave);
        assert_eq!(mac("ctrl-`"), Meaning::Leave);
        assert_eq!(mac("shift-pageup"), Meaning::PageUp);
        let other = |keys| meaning(&stroke(keys), false, &settings);
        // Interrupting a program must never copy instead
        assert_eq!(other("ctrl-c"), Meaning::Send);
        assert_eq!(other("ctrl-r"), Meaning::Send);
        assert_eq!(other("ctrl-shift-c"), Meaning::Copy);
        assert_eq!(other("ctrl-shift-v"), Meaning::Paste);
        assert_eq!(other("ctrl-shift-t"), Meaning::Leave);
        let at = Keystroke {
            key_char: Some("@".into()),
            ..stroke("ctrl-alt-q")
        };
        assert_eq!(meaning(&at, false, &settings), Meaning::Leave);
    }

    #[test]
    fn a_key_the_user_chose_still_leads_out() {
        let mut settings = Settings::default();
        let id = registry::TOGGLE_TERMINAL.id.to_owned();
        settings.keymap.insert(id, vec!["f12".into()]);
        assert_eq!(meaning(&stroke("f12"), true, &settings), Meaning::Leave);
        assert_eq!(meaning(&stroke("ctrl-`"), true, &settings), Meaning::Send);
    }
}
