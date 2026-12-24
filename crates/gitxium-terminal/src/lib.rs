//! A shell on a pseudoterminal and the screen it draws. Knows nothing about windows: the desktop client paints
//! what [`Session::frame`] returns and sends keys back.
//!
//! The user drives the shell, so nothing here is a repository operation; the file watcher notices what it changes.

mod frame;
mod keys;
mod process;
mod session;

pub use alacritty_terminal::{
    term::TermMode as Mode,
    vte::ansi::{CursorShape, Rgb},
};

pub use self::{
    frame::{Color, Cursor, Frame, Named, Run},
    keys::{Key, MouseAction, encode, mouse, paste},
    session::{Event, Grab, Options, Palette, Session, Size, Spot, shutdown_all},
};
