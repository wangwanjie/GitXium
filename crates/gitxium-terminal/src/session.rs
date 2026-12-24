//! One shell with its screen, from start to the moment nothing of it is left.

use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{self, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{Config, Osc52, Term, TermMode},
    tty::{self, Shell},
    vte::ansi::{NamedColor, Rgb},
};

use crate::{
    frame::{self, Frame},
    process::Process,
};

/// How long a shell has to say goodbye before it is ended by force.
const GRACE: Duration = Duration::from_millis(800);
/// A window can be large, but the system counts pixels in 16 bits.
const MAX_COLUMNS: u16 = 1000;
const MAX_ROWS: u16 = 500;
const MAX_CELL: u16 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
    /// In pixels, for programs that draw pictures.
    pub cell: (u16, u16),
}

impl Default for Size {
    fn default() -> Self {
        Self {
            columns: 80,
            rows: 24,
            cell: (8, 16),
        }
    }
}

impl Size {
    fn within_limits(self) -> Self {
        Self {
            columns: self.columns.clamp(2, MAX_COLUMNS),
            rows: self.rows.clamp(1, MAX_ROWS),
            cell: (self.cell.0.clamp(1, MAX_CELL), self.cell.1.clamp(1, MAX_CELL)),
        }
    }

    fn window(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows,
            num_cols: self.columns,
            cell_width: self.cell.0,
            cell_height: self.cell.1,
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows.into()
    }

    fn screen_lines(&self) -> usize {
        self.rows.into()
    }

    fn columns(&self) -> usize {
        self.columns.into()
    }
}

/// Colors for programs that ask what the terminal looks like, for example to choose a light or a dark scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub classic: [Rgb; 16],
}

impl Default for Palette {
    fn default() -> Self {
        let (black, white) = (
            Rgb { r: 0, g: 0, b: 0 },
            Rgb {
                r: 255,
                g: 255,
                b: 255,
            },
        );
        Self {
            foreground: white,
            background: black,
            cursor: white,
            classic: [white; 16],
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Program and arguments; `None` starts the user's shell.
    pub program: Option<(String, Vec<String>)>,
    pub folder: PathBuf,
    pub size: Size,
    /// Lines that can be scrolled back to.
    pub history: usize,
    pub palette: Palette,
}

impl Options {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            program: None,
            folder: folder.into(),
            size: Size::default(),
            history: 10_000,
            palette: Palette::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// There is something new to paint. Comes once until the next [`Session::frame`].
    Changed,
    /// `None` returns to the usual title.
    Title(Option<String>),
    Bell,
    /// The shell ended, with its exit code where there is one.
    Exited(Option<i32>),
}

/// Whether everything of a session is gone: the process reaped and its terminal closed.
#[derive(Default)]
struct Finished {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Finished {
    fn set(&self) {
        *lock(&self.done) = true;
        self.changed.notify_all();
    }

    fn wait(&self, limit: Duration) -> bool {
        let (done, _) = self
            .changed
            .wait_timeout_while(lock(&self.done), limit, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
        *done
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Shared {
    on_event: Box<dyn Fn(Event) + Send + Sync>,
    /// Set once the reading thread exists.
    input: OnceLock<EventLoopSender>,
    changed: AtomicBool,
    exited: AtomicBool,
    size: Mutex<Size>,
    palette: Mutex<Palette>,
}

impl Shared {
    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if let Some(input) = self.input.get().filter(|_| !bytes.is_empty()) {
            // Fails only once the shell is gone
            let _ = input.send(Msg::Input(bytes));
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
struct Listener(Arc<Shared>);

impl EventListener for Listener {
    fn send_event(&self, event: event::Event) {
        let shared = &self.0;
        match event {
            event::Event::Wakeup => {
                if !shared.changed.swap(true, Ordering::AcqRel) {
                    (shared.on_event)(Event::Changed);
                }
            }
            event::Event::Title(title) => (shared.on_event)(Event::Title(Some(title))),
            event::Event::ResetTitle => (shared.on_event)(Event::Title(None)),
            event::Event::Bell => (shared.on_event)(Event::Bell),
            event::Event::PtyWrite(text) => shared.write(text.into_bytes()),
            event::Event::ColorRequest(index, answer) => {
                if let Some(color) = shared.color(index) {
                    shared.write(answer(color).into_bytes());
                }
            }
            event::Event::TextAreaSizeRequest(answer) => {
                let size = *lock(&shared.size);
                shared.write(answer(size.window()).into_bytes());
            }
            event::Event::ChildExit(status) => {
                shared.exited.store(true, Ordering::Release);
                (shared.on_event)(Event::Exited(status.code()));
            }
            // The clipboard stays out of reach: any output, even of a file being shown, could replace its content
            event::Event::ClipboardStore(..) | event::Event::ClipboardLoad(..) => {}
            event::Event::MouseCursorDirty | event::Event::CursorBlinkingChange | event::Event::Exit => {}
        }
    }
}

/// How a selection grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grab {
    Characters,
    Words,
    Lines,
}

/// A place on the screen: a cell and which half of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spot {
    pub column: usize,
    pub row: usize,
    pub right_half: bool,
}

struct Inner {
    term: Arc<FairMutex<Term<Listener>>>,
    shared: Arc<Shared>,
    process: Process,
    finished: Finished,
    ending: AtomicBool,
}

/// Ends its shell when dropped.
pub struct Session(Arc<Inner>);

/// Every session that may still have processes, so that quitting can wait for them.
static OPEN: Mutex<Vec<Weak<Inner>>> = Mutex::new(Vec::new());

impl Session {
    /// Starts a shell. Events come from other threads.
    pub fn open(options: Options, on_event: impl Fn(Event) + Send + Sync + 'static) -> io::Result<Self> {
        let size = options.size.within_limits();
        let shared = Arc::new(Shared {
            on_event: Box::new(on_event),
            input: OnceLock::new(),
            changed: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            size: Mutex::new(size),
            palette: Mutex::new(options.palette),
        });
        let config = Config {
            scrolling_history: options.history,
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        if !options.folder.is_dir() {
            // The library would start the shell somewhere else without a word
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("folder not found: {}", options.folder.display()),
            ));
        }
        let listener = Listener(shared.clone());
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let (program, arguments) = options.program.unwrap_or_else(shell);
        let pty = tty::new(
            &tty::Options {
                shell: Some(Shell::new(program, arguments)),
                env: environment(&options.folder),
                working_directory: Some(options.folder),
                drain_on_exit: true,
                #[cfg(windows)]
                escape_args: true,
            },
            size.window(),
            0,
        )?;
        let process = Process::new(&pty)?;
        let reader = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let _ = shared.input.set(reader.channel());
        let reading = reader.spawn();
        let inner = Arc::new(Inner {
            term,
            shared,
            process,
            finished: Finished::default(),
            ending: AtomicBool::new(false),
        });
        {
            let mut open = lock(&OPEN);
            open.retain(|session| session.strong_count() > 0);
            open.push(Arc::downgrade(&inner));
        }
        // Waits for the shell right when it ends, not only when its tab is closed: until then it would be a zombie
        let waiting = inner.clone();
        thread::Builder::new()
            .name("gitxium-terminal".into())
            .spawn(move || {
                let ended = reading.join();
                waiting.process.release();
                // Closes the terminal and collects the exit status
                drop(ended);
                waiting.finished.set();
            })?;
        Ok(Self(inner))
    }

    pub fn process_id(&self) -> u32 {
        self.0.process.id()
    }

    pub fn has_exited(&self) -> bool {
        self.0.shared.exited.load(Ordering::Acquire)
    }

    /// The program that would be interrupted by closing, or `None` while the shell only waits for input.
    pub fn job(&self) -> Option<String> {
        if self.has_exited() {
            return None;
        }
        self.0.process.job()
    }

    // ---- Input ----

    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.0.shared.write(bytes);
    }

    /// Typed or pasted input returns to the newest line and drops the selection.
    pub fn type_in(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        {
            let mut term = self.0.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        self.write(bytes);
    }

    pub fn resize(&self, size: Size) {
        let size = size.within_limits();
        {
            let mut known = lock(&self.0.shared.size);
            if *known == size {
                return;
            }
            *known = size;
        }
        self.0.term.lock().resize(size);
        if let Some(input) = self.0.shared.input.get() {
            let _ = input.send(Msg::Resize(size.window()));
        }
    }

    pub fn size(&self) -> Size {
        *lock(&self.0.shared.size)
    }

    pub fn set_palette(&self, palette: Palette) {
        *lock(&self.0.shared.palette) = palette;
    }

    // ---- The screen ----

    pub fn frame(&self) -> Frame {
        // Before reading: what arrives meanwhile has to be reported again
        self.0.shared.changed.store(false, Ordering::Release);
        frame::frame(&self.0.term.lock())
    }

    pub fn mode(&self) -> TermMode {
        *self.0.term.lock().mode()
    }

    /// Scrolls towards older lines with a positive number.
    pub fn scroll(&self, lines: i32) {
        self.0.term.lock().scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_page(&self, up: bool) {
        let scroll = if up { Scroll::PageUp } else { Scroll::PageDown };
        self.0.term.lock().scroll_display(scroll);
    }

    /// Forgets the lines above the screen and moves the prompt to the top.
    pub fn clear(&self) {
        self.0.term.lock().grid_mut().clear_history();
        // The shell draws its prompt again
        self.write(&b"\x0c"[..]);
    }

    // ---- Selection ----

    fn point(term: &Term<Listener>, spot: Spot) -> (Point, Side) {
        let grid = term.grid();
        let row = spot.row.min(grid.screen_lines().saturating_sub(1));
        let line = Line(row as i32 - grid.display_offset() as i32);
        let column = Column(spot.column.min(grid.columns().saturating_sub(1)));
        let side = if spot.right_half { Side::Right } else { Side::Left };
        (Point::new(line, column), side)
    }

    pub fn select(&self, from: Spot, grab: Grab) {
        let mut term = self.0.term.lock();
        let (point, side) = Self::point(&term, from);
        let kind = match grab {
            Grab::Characters => SelectionType::Simple,
            Grab::Words => SelectionType::Semantic,
            Grab::Lines => SelectionType::Lines,
        };
        term.selection = Some(Selection::new(kind, point, side));
    }

    pub fn extend_selection(&self, to: Spot) {
        let mut term = self.0.term.lock();
        let (point, side) = Self::point(&term, to);
        if let Some(selection) = &mut term.selection {
            selection.update(point, side);
        }
    }

    pub fn select_all(&self) {
        let mut term = self.0.term.lock();
        let first = Point::new(Line(-(term.grid().history_size() as i32)), Column(0));
        let last = Point::new(
            Line(term.grid().screen_lines() as i32 - 1),
            Column(term.grid().columns() - 1),
        );
        let mut selection = Selection::new(SelectionType::Simple, first, Side::Left);
        selection.update(last, Side::Right);
        term.selection = Some(selection);
    }

    pub fn clear_selection(&self) {
        self.0.term.lock().selection = None;
    }

    pub fn selected_text(&self) -> Option<String> {
        let text = self.0.term.lock().selection_to_string()?;
        Some(text).filter(|text| !text.is_empty())
    }

    // ---- The end ----

    /// Ends the shell and what runs in it, without waiting.
    pub fn end(&self) {
        self.0.clone().end();
    }

    /// Whether nothing is left within the time given.
    pub fn wait_gone(&self, limit: Duration) -> bool {
        self.0.finished.wait(limit)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.end();
    }
}

impl Inner {
    fn end(self: Arc<Self>) {
        if self.ending.swap(true, Ordering::AcqRel) || self.finished.wait(Duration::ZERO) {
            return;
        }
        if !self.shared.exited.load(Ordering::Acquire) {
            self.process.hang_up();
        }
        let ending = self.clone();
        let spawned = thread::Builder::new()
            .name("gitxium-terminal-end".into())
            .spawn(move || ending.make_sure());
        if spawned.is_err() {
            self.make_sure();
        }
    }

    fn make_sure(&self) {
        if self.finished.wait(GRACE) {
            return;
        }
        if !self.shared.exited.load(Ordering::Acquire) {
            self.process.kill();
        }
        if let Some(input) = self.shared.input.get() {
            let _ = input.send(Msg::Shutdown);
        }
    }
}

/// Ends every shell and waits until all are gone, at most for the time given. For quitting: what is not ended then
/// would go on without anyone seeing it. Returns whether nothing is left.
pub fn shutdown_all(limit: Duration) -> bool {
    let sessions: Vec<Arc<Inner>> = lock(&OPEN).drain(..).filter_map(|open| open.upgrade()).collect();
    for session in &sessions {
        session.clone().end();
    }
    let until = Instant::now() + limit;
    sessions.iter().all(|session| {
        session
            .finished
            .wait(until.saturating_duration_since(Instant::now()))
    })
}

/// The user's shell. As a login shell on macOS, where only those read the profile that sets the PATH.
fn shell() -> (String, Vec<String>) {
    if cfg!(windows) {
        let found = |name: &str| {
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .map(|folder| folder.join(name))
                .find(|path| path.is_file())
        };
        // The current PowerShell where it is installed, else the one that comes with the system
        let program = found("pwsh.exe").map_or_else(
            || "powershell.exe".to_owned(),
            // The library does not quote the program itself
            |path| format!("\"{}\"", path.display()),
        );
        return (program, vec!["-NoLogo".into()]);
    }
    let known = std::env::var("SHELL").ok().filter(|shell| !shell.is_empty());
    let fallback = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/sh"
    };
    let login = cfg!(target_os = "macos").then(|| "-l".to_owned());
    (
        known.unwrap_or_else(|| fallback.into()),
        login.into_iter().collect(),
    )
}

fn environment(folder: &std::path::Path) -> HashMap<String, String> {
    let mut variables = HashMap::from(
        [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "GitXium"),
            ("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION")),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    if cfg!(unix) {
        if let Some(folder) = folder.to_str() {
            // Keeps the path the user knows where it leads through a link
            variables.insert("PWD".into(), folder.to_owned());
        }
        let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        if !["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(is_set) {
            // Applications started from the Dock have none, and then anything but ASCII is shown as question marks
            let locale = if cfg!(target_os = "macos") {
                "en_US.UTF-8"
            } else {
                "C.UTF-8"
            };
            variables.insert("LANG".into(), locale.into());
        }
    }
    variables
}
