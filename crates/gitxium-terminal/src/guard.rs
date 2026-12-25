//! Stands between a pseudoterminal and the parser and stops output that would fill the memory. The parser keeps a
//! control string until it is complete, so a file with one forgotten byte would be kept as a whole. And it adds every
//! combining mark to the character before the cursor, however many there are already.

use std::{
    io::{self, Read},
    ops::Range,
    sync::Arc,
};

use alacritty_terminal::{
    event::{OnResize, WindowSize},
    tty::{ChildEvent, EventedPty, EventedReadWrite, Pty},
};
use polling::{Event, PollMode, Poller};
use unicode_width::UnicodeWidthChar as _;

/// Titles, links and colors are far shorter.
pub(crate) const MAX_STRING: usize = 4096;
/// Text for the clipboard, in its encoded form.
pub(crate) const MAX_COPIED: usize = 1 << 20;
/// More marks on one character are not text any more. Unicode draws the line here as well (UAX #15, stream-safe text).
pub(crate) const MAX_MARKS: usize = 30;
/// The mode that wraps long lines, as in `ESC [ ? 7 h`.
const WRAPPING: u16 = 7;
/// Reads that bring nothing but cut text before the reading thread looks after its other duties.
const MAX_EMPTY_READS: usize = 64;

const ESCAPE: u8 = 0x1b;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Text,
    /// Right after an escape.
    Escape,
    /// Within `ESC ( B` and the like.
    Intermediate,
    /// Within `ESC [ …`.
    Sequence,
    /// Within `ESC ] …`.
    String,
    /// Within a control string that the parser does not keep.
    Skipped,
}

/// Follows just enough of the output to know how long the current control string is, and whether a mark belongs to a
/// character that was just printed.
///
/// Printing replaces a cell with its marks. So as long as marks only pass right after that, no cell ever gets more
/// than one run of them, wherever the cursor goes.
#[derive(Debug)]
struct Guard {
    state: State,
    /// How a string or a sequence begins, which tells what it is for.
    head: [u8; 3],
    /// Bytes of it so far.
    length: usize,
    /// The last number of a sequence, and whether one of them was that of wrapping lines.
    number: u16,
    wraps_named: bool,
    /// Marks the last character can still get. None once the cursor may be elsewhere.
    room: usize,
    /// The last character was a mark, which `ESC [ n b` would repeat.
    ends_in_mark: bool,
    /// Wide characters may be left out at the end of a line, and marks after one would go to another.
    may_lose_wide: bool,
}

impl Guard {
    fn new() -> Self {
        Self {
            state: State::Text,
            head: [0; 3],
            length: 0,
            number: 0,
            wraps_named: false,
            room: 0,
            ends_in_mark: false,
            may_lose_wide: false,
        }
    }

    fn limit(&self) -> usize {
        if self.head == *b"52;" {
            MAX_COPIED
        } else {
            MAX_STRING
        }
    }

    /// Counts a byte of a string or a sequence.
    fn note(&mut self, byte: u8) {
        if let Some(place) = self.head.get_mut(self.length) {
            *place = byte;
        }
        self.length = self.length.saturating_add(1);
    }

    /// Moves what may pass to the front. Returns its length, and the length of a character at the end that is not
    /// complete, which has to come again with the rest of it.
    fn filter(&mut self, bytes: &mut [u8]) -> (usize, usize) {
        let (mut kept, mut at) = (0, 0);
        while at < bytes.len() {
            if self.state == State::Text {
                let rest = &bytes[at..];
                let length = rest.iter().position(|byte| *byte == ESCAPE).unwrap_or(rest.len());
                let end = at + length;
                let (passed, left) = self.text(bytes, at..end, kept);
                kept += passed;
                if end == bytes.len() {
                    return (kept, left);
                }
                // An escape breaks the character off, and the parser has to see that
                bytes.copy_within(end - left..end, kept);
                (kept, at) = (kept + left, end);
            }
            let byte = bytes[at];
            at += 1;
            if let Some(byte) = self.control(byte) {
                bytes[kept] = byte;
                kept += 1;
            }
        }
        (kept, 0)
    }

    /// Moves text without escapes to `to` and leaves out marks that are too many. Returns the same as `filter`.
    fn text(&mut self, bytes: &mut [u8], from: Range<usize>, to: usize) -> (usize, usize) {
        let Range { start: mut at, end } = from;
        let mut kept = to;
        while at < end {
            // Most output is plain and passes in large pieces
            let rest = &bytes[at..end];
            let plain = rest
                .iter()
                .position(|byte| !byte.is_ascii())
                .unwrap_or(rest.len());
            if let Some(last) = plain.checked_sub(1) {
                let is_printed = |byte: &u8| (b' '..=b'~').contains(byte);
                self.room = if is_printed(&rest[last]) { MAX_MARKS } else { 0 };
                self.ends_in_mark &= !rest[..plain].iter().rev().any(is_printed);
                bytes.copy_within(at..at + plain, kept);
                (kept, at) = (kept + plain, at + plain);
                continue;
            }
            // One character at a time, of at most four bytes
            let next = &rest[..rest.len().min(4)];
            let (length, c) = match std::str::from_utf8(next) {
                Ok(text) => first(text),
                Err(error) if error.valid_up_to() > 0 => {
                    first(std::str::from_utf8(&next[..error.valid_up_to()]).unwrap_or_default())
                }
                Err(error) => match error.error_len() {
                    Some(length) => (length, None),
                    None => return (kept - to, rest.len()),
                },
            };
            if self.admits(c) {
                bytes.copy_within(at..at + length, kept);
                kept += length;
            }
            at += length;
        }
        (kept - to, 0)
    }

    /// Takes a character beyond ASCII, or something that is none, and tells whether the parser may see it.
    fn admits(&mut self, c: Option<char>) -> bool {
        let width = c.and_then(|c| c.width());
        match width {
            Some(0) => {
                let any = self.room > 0;
                self.room = self.room.saturating_sub(1);
                self.ends_in_mark |= any;
                return any;
            }
            Some(width) => {
                self.room = if width > 1 && self.may_lose_wide {
                    0
                } else {
                    MAX_MARKS
                };
                self.ends_in_mark = false;
            }
            // Control characters and broken ones
            None => self.room = 0,
        }
        true
    }

    /// Takes one byte that is not text, and returns what the parser gets to see.
    fn control(&mut self, byte: u8) -> Option<u8> {
        let mut passes = Some(byte);
        self.state = match (self.state, byte) {
            (_, ESCAPE) => State::Escape,
            (
                State::Text | State::Escape | State::Intermediate | State::Sequence | State::Skipped,
                0x18 | 0x1a,
            ) => {
                self.room = 0;
                State::Text
            }
            // Other control characters act without ending the sequence
            (State::Escape | State::Intermediate | State::Sequence, 0x00..=0x1f) => {
                self.room = 0;
                self.state
            }
            (State::Escape | State::Intermediate, 0x7f..) => self.state,
            (State::Escape, b']') => {
                (self.head, self.length) = ([0; 3], 0);
                State::String
            }
            (State::Escape, b'[') => {
                (self.head, self.length) = ([0; 3], 0);
                (self.number, self.wraps_named) = (0, false);
                State::Sequence
            }
            // Ends a string and does nothing else
            (State::Escape, b'\\') => State::Text,
            (State::Escape, b'P' | b'X' | b'^' | b'_') => {
                self.room = 0;
                State::Skipped
            }
            (State::Escape | State::Intermediate, _) => {
                self.room = 0;
                if byte < b'0' {
                    State::Intermediate
                } else {
                    State::Text
                }
            }
            (State::Sequence, 0x40..=0x7e) => {
                self.wraps_named |= self.number == WRAPPING;
                match byte {
                    // Colors leave the cursor where it is
                    b'm' => {}
                    b'b' if self.ends_in_mark => {
                        // Ends the sequence without a meaning
                        passes = Some(b'~');
                        self.room = 0;
                    }
                    _ => self.room = 0,
                }
                match byte {
                    b'l' if self.wraps_named => self.may_lose_wide = true,
                    // Only in the usual form: the parser drops some of a long list, and then nothing would change
                    b'h' if self.length == 2 && self.head == *b"?7\0" => self.may_lose_wide = false,
                    _ => {}
                }
                State::Text
            }
            (State::Sequence, _) => {
                if byte.is_ascii_digit() {
                    let digit = u16::from(byte - b'0');
                    self.number = self.number.saturating_mul(10).saturating_add(digit);
                } else {
                    self.wraps_named |= self.number == WRAPPING;
                    self.number = 0;
                }
                self.note(byte);
                State::Sequence
            }
            (State::String, 0x07 | 0x18 | 0x1a) => {
                if byte != 0x07 {
                    self.room = 0;
                }
                State::Text
            }
            (State::String, _) => {
                self.note(byte);
                passes = passes.filter(|_| self.length <= self.limit());
                State::String
            }
            (State::Skipped, _) => State::Skipped,
            (State::Text, _) => State::Text,
        };
        passes
    }
}

fn first(text: &str) -> (usize, Option<char>) {
    let c = text.chars().next();
    (c.map_or(1, char::len_utf8), c)
}

pub(crate) struct Guarded {
    pty: Pty,
    guard: Guard,
    /// The beginning of a character that a read cut in two.
    left: Vec<u8>,
}

impl Guarded {
    pub fn new(pty: Pty) -> Self {
        Self {
            pty,
            guard: Guard::new(),
            left: Vec::new(),
        }
    }
}

impl Read for Guarded {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        for _ in 0..MAX_EMPTY_READS {
            let before = self.left.len();
            if buffer.len() <= before {
                break;
            }
            let count = self.pty.reader().read(&mut buffer[before..])?;
            if count == 0 {
                return Ok(0);
            }
            buffer[..before].copy_from_slice(&self.left);
            let end = before + count;
            let (kept, left) = self.guard.filter(&mut buffer[..end]);
            self.left.clear();
            self.left.extend_from_slice(&buffer[end - left..end]);
            // Nothing at all would mean the end, for which cut text must not be taken
            if kept > 0 {
                return Ok(kept);
            }
        }
        Err(io::ErrorKind::WouldBlock.into())
    }
}

impl EventedReadWrite for Guarded {
    type Reader = Self;
    type Writer = <Pty as EventedReadWrite>::Writer;

    unsafe fn register(&mut self, poller: &Arc<Poller>, event: Event, mode: PollMode) -> io::Result<()> {
        // SAFETY: the pseudoterminal lives as long as this value, for which the caller vouches
        unsafe { self.pty.register(poller, event, mode) }
    }

    fn reregister(&mut self, poller: &Arc<Poller>, event: Event, mode: PollMode) -> io::Result<()> {
        self.pty.reregister(poller, event, mode)
    }

    fn deregister(&mut self, poller: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poller)
    }

    fn reader(&mut self) -> &mut Self {
        self
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl EventedPty for Guarded {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for Guarded {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Passes the text through in pieces of a size, as reads may split it anywhere.
    fn filtered(text: &[u8], size: usize) -> Vec<u8> {
        let mut guard = Guard::new();
        let (mut out, mut before) = (Vec::new(), Vec::new());
        for piece in text.chunks(size) {
            before.extend_from_slice(piece);
            let (kept, left) = guard.filter(&mut before);
            out.extend_from_slice(&before[..kept]);
            before.drain(..before.len() - left);
        }
        out
    }

    #[test]
    fn ordinary_output_passes_unchanged() {
        let text = "plain \x1b[31mred\x1b[0m 中文\r\n\x1b]0;title\x07\x1b]8;;http://a\x1b\\x\x1b]8;;\x1b\\\x1bP1q\x1b\\ end";
        for size in [1, 2, 3, 7, 1000] {
            assert_eq!(filtered(text.as_bytes(), size), text.as_bytes(), "{size}");
        }
    }

    #[test]
    fn endless_strings_are_cut_and_what_follows_is_kept() {
        for (end, name) in [("\x07", "bell"), ("\x1b\\", "terminator"), ("\x18", "cancel")] {
            let text = format!("a\x1b]0;{}{end}b", "x".repeat(MAX_STRING * 3));
            let wanted = format!("a\x1b]0;{}{end}b", "x".repeat(MAX_STRING - 2));
            for size in [1, 100, usize::MAX] {
                assert_eq!(
                    filtered(text.as_bytes(), size),
                    wanted.as_bytes(),
                    "{name} {size}"
                );
            }
        }
        // A control character in between does not hide the beginning
        let hidden = format!("\x1b\n]{}", "x".repeat(MAX_STRING * 2));
        assert_eq!(filtered(hidden.as_bytes(), 512).len(), MAX_STRING + 3);
    }

    const MARK: &str = "\u{301}";

    /// Everything here puts marks on one cell again and again.
    #[test]
    fn marks_cannot_pile_up_on_one_character() {
        let some = MARK.repeat(20);
        for (name, round) in [
            ("one run", MARK.to_owned()),
            ("colors in between", format!("\x1b[31m{some}")),
            ("a title in between", format!("\x1b]0;x\x07{some}")),
            ("back to the same place", format!("\x1b[H{some}")),
            ("printed elsewhere", format!("\x1b[9;9Hx\x1b[H{some}")),
            ("a new line", format!("\r{some}")),
            ("a character set", format!("\x1b(B{some}")),
            ("a control string", format!("\x1bPqx\x1b\\{some}")),
            ("a private string", format!("\x1b_x\x18{some}")),
            ("repeated", "\x1b[9999b".to_owned()),
            ("repeated oddly", "\x1b[9999\nb".to_owned()),
            ("a wide one that finds no room", format!("中{some}")),
            ("a broken character", format!("\u{301}\x1b[H\u{fffd}\x1b[H{some}")),
        ] {
            let text = format!("\x1b[?7h\x1b[?25;007l\x1b[999Cae{MARK}{}", round.repeat(2000));
            let mut seen = Vec::new();
            for size in [1, 5, 4096] {
                let out = filtered(text.as_bytes(), size);
                assert!(
                    most_marks(&out) <= MAX_MARKS,
                    "{name}, {size}: {}",
                    most_marks(&out)
                );
                seen.push(out);
            }
            assert!(seen.windows(2).all(|pair| pair[0] == pair[1]), "{name}");
        }
    }

    /// The marks on the fullest cell of a small screen.
    fn most_marks(bytes: &[u8]) -> usize {
        use alacritty_terminal::{
            event::VoidListener,
            grid::Dimensions as _,
            index::{Column, Line},
            term::{Config, Term},
            vte::ansi::Processor,
        };
        let size = crate::Size::default();
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, bytes);
        let grid = term.grid();
        let lines = (grid.topmost_line().0..=grid.bottommost_line().0).map(Line);
        lines
            .flat_map(|line| (0..grid.columns()).map(move |column| (line, Column(column))))
            .map(|(line, column)| grid[line][column].zerowidth().map_or(0, <[char]>::len))
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn ordinary_marks_stay() {
        let text = concat!(
            "e\u{301}\u{323} ",
            "\u{e01}\u{e33}\u{e49} \u{915}\u{94d}\u{937}\u{93f} ",
            "👨\u{200d}👩\u{200d}👧\u{200d}👦 ❤\u{fe0f} 👍🏽 中\u{fe00} 1\u{fe0f}\u{20e3} ",
            "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f} ",
            // Colors may change between a character and its mark
            "a\x1b[31m\u{301}\x1b[0m\u{302} \x1b]8;;http://a\x07b\x1b]8;;\x07\u{301} ",
            "\x1b[?7l\x1b[?7h\x1b[?25l\x1b[?2004l\x1b[?1049l中\u{fe00} x\x1b[3b end\r\n",
        );
        for size in 1..40 {
            assert_eq!(filtered(text.as_bytes(), size), text.as_bytes(), "{size}");
        }
    }

    #[test]
    fn broken_text_passes_as_it_is() {
        let text = b"a\xffb\xc3\x1b[31mc\xe4\xb8d\xf0\x9f\x91\r\x80\xc0\xafz";
        for size in 1..20 {
            assert_eq!(filtered(text, size), text, "{size}");
        }
    }

    #[test]
    fn text_for_the_clipboard_may_be_longer() {
        let text = format!("\x1b]52;c;{}\x07", "x".repeat(MAX_STRING * 3));
        assert_eq!(filtered(text.as_bytes(), 1000), text.as_bytes());
        let text = format!("\x1b]52;c;{}\x07", "x".repeat(MAX_COPIED * 2));
        assert_eq!(filtered(text.as_bytes(), 4096).len(), MAX_COPIED + 3);
    }
}
