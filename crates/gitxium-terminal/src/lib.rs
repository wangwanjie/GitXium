//! A shell on a pseudoterminal and the screen it draws. Knows nothing about windows: the desktop client paints
//! what [`Session::frame`] returns and sends keys back.
//!
//! The user drives the shell, so nothing here is a repository operation; the file watcher notices what it changes.

//!
//! Everything a program writes is untrusted: it may be the content of a file somebody else made. It cannot read the
//! clipboard, its titles are cleaned, its questions are answered from numbers alone, and it cannot fill the memory
//! beyond the lines that are kept.

mod frame;
mod guard;
mod keys;
mod lines;
mod links;
mod news;
mod process;
mod prompt;
mod search;
mod session;
mod shell;
mod view;

pub use alacritty_terminal::{
    term::TermMode as Mode,
    vte::ansi::{CursorShape, Rgb},
};

pub use self::{
    frame::{Color, Cursor, Frame, Named, Run, fixed},
    keys::{Key, MouseAction, encode, mouse, needs_consent, paste},
    links::{Link, Target, existing},
    news::{Event, News, clean_title},
    search::{Found, Step},
    session::{Background, Options, Palette, Preferences, Session, Size, shutdown_all},
    shell::shells,
    view::{Grab, Spot},
};
