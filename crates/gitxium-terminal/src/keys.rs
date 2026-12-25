//! Keys, the mouse and pasted text as the bytes a terminal program expects.

use alacritty_terminal::term::TermMode;

/// A pressed key with GPUI's names, which are those of the unshifted key.
#[derive(Debug, Clone, Copy, Default)]
pub struct Key<'a> {
    pub name: &'a str,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Key<'_> {
    /// The number xterm uses for the modifiers, where 1 means none.
    fn modifiers(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.control)
    }
}

/// What a key sends, or `None` for keys that type text, which arrives through the input method instead.
pub fn encode(key: Key, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = key.modifiers();
    let plain = modifiers == 1;
    let escaped = |bytes: &[u8]| {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        if key.alt {
            out.push(0x1b);
        }
        out.extend_from_slice(bytes);
        Some(out)
    };
    // Cursor keys and the like: `ESC [ 1 ; modifiers letter`
    let letter = |letter: char| {
        Some(if !plain {
            format!("\x1b[1;{modifiers}{letter}").into_bytes()
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        })
    };
    let function = |letter: char| {
        Some(if plain {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[1;{modifiers}{letter}").into_bytes()
        })
    };
    let number = |number: u8| {
        Some(if plain {
            format!("\x1b[{number}~").into_bytes()
        } else {
            format!("\x1b[{number};{modifiers}~").into_bytes()
        })
    };
    match key.name {
        "enter" => escaped(b"\r"),
        "tab" if key.shift => Some(b"\x1b[Z".to_vec()),
        "tab" => escaped(b"\t"),
        "escape" => escaped(b"\x1b"),
        // Ctrl+Backspace deletes a word in most shells
        "backspace" if key.control => escaped(b"\x08"),
        "backspace" => escaped(b"\x7f"),
        "up" => letter('A'),
        "down" => letter('B'),
        "right" => letter('C'),
        "left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "insert" => number(2),
        "delete" => number(3),
        "pageup" => number(5),
        "pagedown" => number(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => number(15),
        "f6" => number(17),
        "f7" => number(18),
        "f8" => number(19),
        "f9" => number(20),
        "f10" => number(21),
        "f11" => number(23),
        "f12" => number(24),
        "space" if key.control => escaped(&[0]),
        name if key.control => {
            let mut chars = name.chars();
            let (Some(only), None) = (chars.next(), chars.next()) else {
                return None;
            };
            let code = match only {
                'a'..='z' => only as u8 - b'a' + 1,
                '@' | '2' => 0,
                '[' | '3' => 0x1b,
                '\\' | '4' => 0x1c,
                ']' | '5' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' | '/' | '7' => 0x1f,
                '8' => 0x7f,
                _ => return None,
            };
            escaped(&[code])
        }
        _ => None,
    }
}

/// Pasted text. A program that asked for it learns where the text begins and ends, so that a shell does not run
/// lines on its own. Nothing in the text may act like a key: an escape could fake that end, and shells also obey
/// others in the middle of a paste, such as Ctrl+C, after which the next line runs. Only line ends and tabs stay.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    let mut text = text.replace("\r\n", "\r").replace('\n', "\r");
    text.retain(|c| !c.is_control() || matches!(c, '\r' | '\t'));
    if !mode.contains(TermMode::BRACKETED_PASTE) {
        return text.into_bytes();
    }
    format!("\x1b[200~{text}\x1b[201~").into_bytes()
}

/// Whether pasting would run something at once: the text has line ends, and the program does not know a paste from
/// typing.
pub fn needs_consent(text: &str, mode: TermMode) -> bool {
    !mode.contains(TermMode::BRACKETED_PASTE) && text.contains(['\n', '\r'])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    /// Buttons as xterm numbers them: left, middle, right.
    Press(u8),
    Release(u8),
    Drag(u8),
    WheelUp,
    WheelDown,
}

/// The mouse for programs that asked for it, at a cell counted from zero.
pub fn mouse(action: MouseAction, column: usize, row: usize, key: Key, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let code = match action {
        MouseAction::Press(button) | MouseAction::Release(button) => button,
        MouseAction::Drag(button) => {
            if !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                return None;
            }
            32 + button
        }
        MouseAction::WheelUp => 64,
        MouseAction::WheelDown => 65,
    };
    let code = code + 4 * u8::from(key.shift) + 8 * u8::from(key.alt) + 16 * u8::from(key.control);
    let released = matches!(action, MouseAction::Release(_));
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if released { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{};{}{end}", column + 1, row + 1).into_bytes());
    }
    // The old form has one byte per number, which ends at column 223
    let place = |value: usize| u8::try_from(value + 33).ok();
    let code = if released { 3 } else { code };
    Some(vec![0x1b, b'[', b'M', 32 + code, place(column)?, place(row)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key<'_> {
        Key {
            name,
            ..Key::default()
        }
    }

    fn sent(key: Key, mode: TermMode) -> String {
        String::from_utf8(encode(key, mode).unwrap()).unwrap()
    }

    #[test]
    fn keys_follow_the_mode_and_the_modifiers() {
        let none = TermMode::NONE;
        assert_eq!(sent(key("up"), none), "\x1b[A");
        assert_eq!(sent(key("up"), TermMode::APP_CURSOR), "\x1bOA");
        let control = |name| Key {
            control: true,
            ..key(name)
        };
        assert_eq!(sent(control("left"), TermMode::APP_CURSOR), "\x1b[1;5D");
        assert_eq!(sent(control("c"), none), "\x03");
        assert_eq!(sent(control("space"), none), "\0");
        let alt = Key {
            alt: true,
            ..key("enter")
        };
        assert_eq!(sent(alt, none), "\x1b\r");
        let shift = Key {
            shift: true,
            ..key("tab")
        };
        assert_eq!(sent(shift, none), "\x1b[Z");
        assert_eq!(sent(key("delete"), none), "\x1b[3~");
    }

    #[test]
    fn typed_text_is_left_to_the_input_method() {
        for name in ["a", "1", "中", "space", "shift"] {
            assert_eq!(encode(key(name), TermMode::NONE), None, "{name}");
        }
        let odd = Key {
            control: true,
            ..key("é")
        };
        assert_eq!(encode(odd, TermMode::NONE), None);
    }

    #[test]
    fn pasted_text_cannot_end_the_paste_itself() {
        assert_eq!(paste("a\r\nb\n", TermMode::NONE), b"a\rb\r");
        assert_eq!(
            paste("rm\x1b[201~\nx", TermMode::BRACKETED_PASTE),
            b"\x1b[200~rm[201~\rx\x1b[201~"
        );
    }

    #[test]
    fn only_lines_that_would_run_need_consent() {
        assert!(needs_consent("a\nb", TermMode::NONE) && needs_consent("a\r", TermMode::NONE));
        assert!(!needs_consent("a b", TermMode::NONE));
        assert!(!needs_consent("a\nb", TermMode::BRACKETED_PASTE));
    }

    #[test]
    fn pasted_text_has_no_keys_in_it() {
        let every: String = (0..=0xa0).filter_map(char::from_u32).collect();
        let printable: String = (' '..='~').collect();
        let kept = format!("\t\r\r{printable}\u{a0}");
        assert_eq!(paste(&every, TermMode::NONE), kept.as_bytes());
        assert_eq!(
            paste(&every, TermMode::BRACKETED_PASTE),
            format!("\x1b[200~{kept}\x1b[201~").as_bytes()
        );
        // Ctrl+C would leave the paste, and the line after it would run
        assert_eq!(
            paste("echo hi\x03\rtouch x\r", TermMode::BRACKETED_PASTE),
            b"\x1b[200~echo hi\rtouch x\r\x1b[201~"
        );
    }

    #[test]
    fn the_mouse_is_reported_only_when_asked_for() {
        let press = MouseAction::Press(0);
        assert_eq!(mouse(press, 1, 2, key(""), TermMode::NONE), None);
        let clicks = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(mouse(press, 1, 2, key(""), clicks).unwrap(), b"\x1b[M \"#");
        assert_eq!(mouse(press, 400, 2, key(""), clicks), None);
        let modern = clicks | TermMode::SGR_MOUSE;
        assert_eq!(
            mouse(MouseAction::Release(0), 400, 2, key(""), modern).unwrap(),
            b"\x1b[<0;401;3m"
        );
        assert_eq!(mouse(MouseAction::Drag(0), 1, 1, key(""), modern), None);
    }
}
