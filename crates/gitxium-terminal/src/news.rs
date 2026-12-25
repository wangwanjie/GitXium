//! What the terminal library reports, brought into a form that a flood of output cannot turn into a flood of messages.

use std::{
    borrow::Cow,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{self, EventListener},
    event_loop::{EventLoopSender, Msg},
    term::ClipboardType,
    vte::ansi::{NamedColor, Rgb},
};

use crate::{
    guard::MAX_COPIED,
    session::{Palette, Size},
};

/// Longer titles say nothing more in a tab.
const MAX_TITLE: usize = 120;
/// Questions of programs that are answered within a second. A file full of them would otherwise be answered faster
/// than anybody reads the answers.
const MAX_ANSWERS: u32 = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// There is something new to paint. Comes once until the next [`crate::Session::frame`].
    Changed,
    /// The title changed, the bell rang or a program copied text. Comes once until [`crate::Session::news`].
    News,
    /// The shell ended, with its exit code where there is one.
    Exited(Option<i32>),
}

/// What happened since it was last asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct News {
    /// As it is now; `None` is the usual title.
    pub title: Option<String>,
    pub bell: bool,
    /// Text a program wants in the clipboard, the latest only. Never set unless the options allow it.
    pub copied: Option<String>,
}

/// A title as it can be shown: one line of limited length, without characters that act instead of being seen.
pub fn clean_title(title: &str) -> Option<String> {
    let acts = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let shown: String = title.chars().filter(|c| !acts(*c)).take(MAX_TITLE).collect();
    let shown = shown.trim();
    (!shown.is_empty()).then(|| shown.to_owned())
}

struct Budget {
    left: u32,
    since: Instant,
}

impl Budget {
    fn take(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.since) >= Duration::from_secs(1) {
            *self = Self {
                left: MAX_ANSWERS,
                since: now,
            };
        }
        let any = self.left > 0;
        self.left = self.left.saturating_sub(1);
        any
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Shared {
    on_event: Box<dyn Fn(Event) + Send + Sync>,
    /// Set once the reading thread exists.
    pub input: OnceLock<EventLoopSender>,
    pub changed: AtomicBool,
    pub exited: AtomicBool,
    pub size: Mutex<Size>,
    pub palette: Mutex<Palette>,
    news: Mutex<News>,
    told: AtomicBool,
    budget: Mutex<Budget>,
}

impl Shared {
    pub fn new(size: Size, palette: Palette, on_event: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Self {
            on_event: Box::new(on_event),
            input: OnceLock::new(),
            changed: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            size: Mutex::new(size),
            palette: Mutex::new(palette),
            news: Mutex::default(),
            told: AtomicBool::new(false),
            budget: Mutex::new(Budget {
                left: MAX_ANSWERS,
                since: Instant::now(),
            }),
        }
    }

    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if let Some(input) = self.input.get().filter(|_| !bytes.is_empty()) {
            // Fails only once the shell is gone
            let _ = input.send(Msg::Input(bytes));
        }
    }

    /// Answers a question of a program. The library makes these from numbers alone, never from text of the program.
    fn answer(&self, text: String) {
        if lock(&self.budget).take(Instant::now()) {
            self.write(text.into_bytes());
        }
    }

    pub fn take_news(&self) -> News {
        // Before reading: what arrives meanwhile has to be reported again
        self.told.store(false, Ordering::Release);
        let mut news = lock(&self.news);
        News {
            title: news.title.clone(),
            bell: std::mem::take(&mut news.bell),
            copied: news.copied.take(),
        }
    }

    fn tell(&self, edit: impl FnOnce(&mut News)) {
        edit(&mut lock(&self.news));
        if !self.told.swap(true, Ordering::AcqRel) {
            (self.on_event)(Event::News);
        }
    }

    fn color(&self, index: usize) -> Option<Rgb> {
        let palette = lock(&self.palette);
        const FOREGROUND: usize = NamedColor::Foreground as usize;
        const BACKGROUND: usize = NamedColor::Background as usize;
        const CURSOR: usize = NamedColor::Cursor as usize;
        match index {
            FOREGROUND => Some(palette.foreground),
            BACKGROUND => Some(palette.background),
            CURSOR => Some(palette.cursor),
            index => palette.classic.get(index).copied(),
        }
    }
}

/// Receives what the terminal library reports. The screen is locked meanwhile, so it must not be read here.
#[derive(Clone)]
pub(crate) struct Listener(pub Arc<Shared>);

impl EventListener for Listener {
    fn send_event(&self, event: event::Event) {
        let shared = &self.0;
        match event {
            event::Event::Wakeup => {
                if !shared.changed.swap(true, Ordering::AcqRel) {
                    (shared.on_event)(Event::Changed);
                }
            }
            event::Event::Title(title) => {
                let title = clean_title(&title);
                shared.tell(|news| news.title = title);
            }
            event::Event::ResetTitle => shared.tell(|news| news.title = None),
            event::Event::Bell => shared.tell(|news| news.bell = true),
            event::Event::PtyWrite(text) => shared.answer(text),
            event::Event::ColorRequest(index, answer) => {
                if let Some(color) = shared.color(index) {
                    shared.answer(answer(color));
                }
            }
            event::Event::TextAreaSizeRequest(answer) => {
                let size = *lock(&shared.size);
                shared.answer(answer(size.window()));
            }
            event::Event::ChildExit(status) => {
                shared.exited.store(true, Ordering::Release);
                (shared.on_event)(Event::Exited(status.code()));
            }
            // Only arrives when the options allow it. A text that was cut on the way is worse than none
            event::Event::ClipboardStore(ClipboardType::Clipboard, text) if text.len() < MAX_COPIED / 2 => {
                shared.tell(|news| news.copied = Some(text));
            }
            // Reading stays out of reach whatever the options say: any output could send the clipboard elsewhere
            event::Event::ClipboardStore(..) | event::Event::ClipboardLoad(..) => {}
            event::Event::MouseCursorDirty | event::Event::CursorBlinkingChange | event::Event::Exit => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_one_short_line_of_visible_text() {
        assert_eq!(clean_title("~/src 中文").as_deref(), Some("~/src 中文"));
        assert_eq!(clean_title("a\u{1b}[31m\r\nb\u{9b}c").as_deref(), Some("a[31mbc"));
        // Would show the letters in another order than they are
        assert_eq!(clean_title("\u{202e}txt.exe\u{2066}").as_deref(), Some("txt.exe"));
        assert_eq!(clean_title(&"x".repeat(9999)).unwrap().len(), MAX_TITLE);
        for empty in ["", "  ", "\u{7}\u{200b}"] {
            assert_eq!(clean_title(empty), None);
        }
    }

    #[test]
    fn answers_are_limited_and_go_on_later() {
        let start = Instant::now();
        let mut budget = Budget {
            left: MAX_ANSWERS,
            since: start,
        };
        let given = (0..MAX_ANSWERS * 3).filter(|_| budget.take(start)).count();
        assert_eq!(given, MAX_ANSWERS as usize);
        assert!(budget.take(start + Duration::from_secs(1)));
    }
}
