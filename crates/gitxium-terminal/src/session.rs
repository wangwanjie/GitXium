//! One shell with its screen, from start to the moment nothing of it is left.

use std::{
    borrow::Cow,
    io,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::WindowSize,
    event_loop::{EventLoop, Msg},
    grid::{Dimensions, Scroll},
    sync::FairMutex,
    term::{Config, Osc52, Term},
    tty::{self, Shell},
    vte::ansi::{CursorShape, CursorStyle, Rgb},
};

use crate::{
    guard::Guarded,
    news::{Event, Listener, News, Shared, lock},
    process::Process,
    prompt,
    search::Needle,
    shell,
};

/// How long a shell has to say goodbye before it is ended by force.
const GRACE: Duration = Duration::from_millis(800);
/// A window can be large, but the system counts pixels in 16 bits.
const MAX_COLUMNS: u16 = 1000;
const MAX_ROWS: u16 = 500;
const MAX_CELL: u16 = 64;
/// A row takes 24 bytes for each of its columns, so this many can already fill half a gigabyte in a wide window.
const MAX_HISTORY: usize = 100_000;
/// Fitting this many lines to another width takes no longer than painting them.
const FEW_LINES: usize = 1000;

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

    pub(crate) fn window(self) -> WindowSize {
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

/// What the user can change while the shell runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preferences {
    /// Lines that can be scrolled back to.
    pub history: usize,
    /// For as long as the program does not choose one.
    pub cursor: CursorShape,
    /// Whether programs may put text into the clipboard. They can never read it.
    pub may_copy: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            history: 10_000,
            cursor: CursorShape::Block,
            may_copy: false,
        }
    }
}

impl Preferences {
    fn config(&self) -> Config {
        Config {
            scrolling_history: self.history.min(MAX_HISTORY),
            default_cursor_style: CursorStyle {
                shape: self.cursor,
                blinking: false,
            },
            osc52: if self.may_copy {
                Osc52::OnlyCopy
            } else {
                Osc52::Disabled
            },
            ..Config::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Path of the shell; `None` starts the user's own.
    pub shell: Option<String>,
    /// Runs this program with these arguments instead of a shell.
    pub program: Option<(String, Vec<String>)>,
    pub folder: PathBuf,
    pub size: Size,
    pub palette: Palette,
    pub preferences: Preferences,
}

impl Options {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            shell: None,
            program: None,
            folder: folder.into(),
            size: Size::default(),
            palette: Palette::default(),
            preferences: Preferences::default(),
        }
    }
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

pub(crate) struct Inner {
    pub term: Arc<FairMutex<Term<Listener>>>,
    pub shared: Arc<Shared>,
    process: Process,
    finished: Finished,
    ending: AtomicBool,
    /// Counts searches, so that a new one stops the one before.
    pub search: AtomicU64,
    /// Marked wherever it is in view.
    pub needle: Mutex<Option<Needle>>,
    /// Threads that fit the lines to another width, which keeps the screen locked for a while.
    pub fitting: AtomicUsize,
}

/// Ends its shell when dropped.
pub struct Session(pub(crate) Arc<Inner>);

/// What can take long with a large history. For other threads than the one that paints; does not keep the shell
/// running.
pub struct Background(pub(crate) Arc<Inner>);

/// Every session that may still have processes, so that quitting can wait for them.
static OPEN: Mutex<Vec<Weak<Inner>>> = Mutex::new(Vec::new());

/// Held while a terminal is taken from the system. On macOS that goes through a buffer all threads share (`ptsname`),
/// so sessions that start at the same time could get the name of each other's terminal, or none.
static TAKING: Mutex<()> = Mutex::new(());

impl Session {
    /// Starts a shell. Events come from other threads.
    pub fn open(options: Options, on_event: impl Fn(Event) + Send + Sync + 'static) -> io::Result<Self> {
        let size = options.size.within_limits();
        let shared = Arc::new(Shared::new(size, options.palette, on_event));
        let config = options.preferences.config();
        if !options.folder.is_dir() {
            // The library would start the shell somewhere else without a word
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("folder not found: {}", options.folder.display()),
            ));
        }
        let listener = Listener(shared.clone());
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let (program, arguments) = options.program.unwrap_or_else(|| shell::command(options.shell));
        let taking = lock(&TAKING);
        let pty = tty::new(
            &tty::Options {
                shell: Some(Shell::new(program, arguments)),
                env: shell::environment(&options.folder),
                working_directory: Some(options.folder),
                drain_on_exit: true,
                #[cfg(windows)]
                escape_args: true,
            },
            size.window(),
            0,
        )?;
        drop(taking);
        let process = Process::new(&pty)?;
        let reader = EventLoop::new(term.clone(), listener, Guarded::new(pty), true, false)?;
        let _ = shared.input.set(reader.channel());
        let reading = reader.spawn();
        let inner = Arc::new(Inner {
            term,
            shared,
            process,
            finished: Finished::default(),
            ending: AtomicBool::new(false),
            search: AtomicU64::new(0),
            needle: Mutex::default(),
            fitting: AtomicUsize::new(0),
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

    /// What happened since the last time.
    pub fn news(&self) -> News {
        self.0.shared.take_news()
    }

    pub fn background(&self) -> Background {
        Background(self.0.clone())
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

    /// Gives the program another size. Returns whether [`Background::fit`] has to follow, because there are too many
    /// lines to fit them to the new width right away.
    #[must_use]
    pub fn resize(&self, size: Size) -> bool {
        let size = size.within_limits();
        {
            let mut known = lock(&self.0.shared.size);
            if *known == size {
                return false;
            }
            *known = size;
        }
        // While another thread is at it, the screen is locked
        if self.is_fitting() || self.0.term.lock().grid().history_size() > FEW_LINES {
            self.0.fitting.fetch_add(1, Ordering::AcqRel);
            return true;
        }
        self.0.fit();
        false
    }

    pub(crate) fn is_fitting(&self) -> bool {
        self.0.fitting.load(Ordering::Acquire) > 0
    }

    pub fn size(&self) -> Size {
        *lock(&self.0.shared.size)
    }

    pub fn set_palette(&self, palette: Palette) {
        *lock(&self.0.shared.palette) = palette;
    }

    pub fn set_preferences(&self, preferences: &Preferences) {
        self.0.term.lock().set_options(preferences.config());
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

impl Background {
    /// Where the shell is now, for opening another one there. `None` where the system does not tell. Reads the disk.
    pub fn folder(&self) -> Option<PathBuf> {
        if self.0.shared.exited.load(Ordering::Acquire) {
            return None;
        }
        self.0.process.folder().filter(|folder| folder.is_dir())
    }

    /// Completes [`Session::resize`]. Of several sizes in a row only the latest counts.
    pub fn fit(&self) {
        self.0.fit();
        self.0.fitting.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Inner {
    fn fit(&self) {
        let mut term = self.term.lock();
        let size = *lock(&self.shared.size);
        if (term.columns(), term.screen_lines()) != (size.columns(), size.screen_lines()) {
            prompt::cut_rules(&mut term, size.columns());
            term.resize(size);
        }
        drop(term);
        if let Some(input) = self.shared.input.get() {
            let _ = input.send(Msg::Resize(size.window()));
        }
    }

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
