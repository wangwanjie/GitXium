//! Stands between a pseudoterminal and the parser and cuts control strings that never end. The parser keeps such a
//! string until it is complete, so a file with one forgotten byte could otherwise fill the memory.

use std::{
    io::{self, Read},
    sync::Arc,
};

use alacritty_terminal::{
    event::{OnResize, WindowSize},
    tty::{ChildEvent, EventedPty, EventedReadWrite, Pty},
};
use polling::{Event, PollMode, Poller};

/// Titles, links and colors are far shorter.
pub(crate) const MAX_STRING: usize = 4096;
/// Text for the clipboard, in its encoded form.
pub(crate) const MAX_COPIED: usize = 1 << 20;
/// Reads that bring nothing but cut text before the reading thread looks after its other duties.
const MAX_EMPTY_READS: usize = 64;

const ESCAPE: u8 = 0x1b;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Text,
    /// Right after an escape.
    Escape,
    /// Within `ESC ] …`, after this many bytes.
    String(usize),
}

/// Follows just enough of the output to know how long the current control string is.
#[derive(Debug)]
struct Guard {
    state: State,
    /// How the string begins, which tells what it is for.
    head: [u8; 3],
}

impl Guard {
    fn new() -> Self {
        Self {
            state: State::Text,
            head: [0; 3],
        }
    }

    fn limit(&self) -> usize {
        if self.head == *b"52;" {
            MAX_COPIED
        } else {
            MAX_STRING
        }
    }

    /// Moves what may pass to the front and returns its length.
    fn filter(&mut self, bytes: &mut [u8]) -> usize {
        let (mut kept, mut at) = (0, 0);
        while at < bytes.len() {
            if self.state == State::Text {
                // Most output is plain and passes in one piece
                let rest = &bytes[at..];
                let length = rest.iter().position(|byte| *byte == ESCAPE).unwrap_or(rest.len());
                bytes.copy_within(at..at + length, kept);
                (kept, at) = (kept + length, at + length);
                if at == bytes.len() {
                    break;
                }
            }
            let byte = bytes[at];
            at += 1;
            if self.passes(byte) {
                bytes[kept] = byte;
                kept += 1;
            }
        }
        kept
    }

    /// Takes one byte that is not plain text, and tells whether the parser may see it.
    fn passes(&mut self, byte: u8) -> bool {
        let (state, passes) = match (self.state, byte) {
            (_, ESCAPE) => (State::Escape, true),
            (State::Escape, b']') => {
                self.head = [0; 3];
                (State::String(0), true)
            }
            // Other control characters act without ending the sequence
            (State::Escape, 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f) => (State::Escape, true),
            (State::Escape | State::Text, _) => (State::Text, true),
            (State::String(_), 0x07 | 0x18 | 0x1a) => (State::Text, true),
            (State::String(length), byte) => {
                if let Some(place) = self.head.get_mut(length) {
                    *place = byte;
                }
                (State::String(length.saturating_add(1)), length < self.limit())
            }
        };
        self.state = state;
        passes
    }
}

pub(crate) struct Guarded {
    pty: Pty,
    guard: Guard,
}

impl Guarded {
    pub fn new(pty: Pty) -> Self {
        Self {
            pty,
            guard: Guard::new(),
        }
    }
}

impl Read for Guarded {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        for _ in 0..MAX_EMPTY_READS {
            let count = self.pty.reader().read(buffer)?;
            let kept = self.guard.filter(&mut buffer[..count]);
            // Nothing at all means the end, which cut text must not be taken for
            if count == 0 || kept > 0 {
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
        let mut out = Vec::new();
        for piece in text.chunks(size) {
            let mut piece = piece.to_vec();
            let kept = guard.filter(&mut piece);
            out.extend_from_slice(&piece[..kept]);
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

    #[test]
    fn text_for_the_clipboard_may_be_longer() {
        let text = format!("\x1b]52;c;{}\x07", "x".repeat(MAX_STRING * 3));
        assert_eq!(filtered(text.as_bytes(), 1000), text.as_bytes());
        let text = format!("\x1b]52;c;{}\x07", "x".repeat(MAX_COPIED * 2));
        assert_eq!(filtered(text.as_bytes(), 4096).len(), MAX_COPIED + 3);
    }
}
