//! The only entry point for git subprocesses: environment, input, cancellation, streaming and error classification.

use std::{
    cell::Cell,
    ffi::{OsStr, OsString},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use crate::error::{ErrorCode, GitError, Result, was_repacked};

/// Where Git tells hooks and aliases which repository they are for. Whoever is started from one of them inherits
/// these, and any Git command would then work on that repository instead of its own.
pub const PLACE_VARIABLES: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
];

/// Cancellation flag shared across threads.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone)]
pub struct Output {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Single-line output without the trailing newline.
    pub fn line(&self) -> String {
        self.text().trim_end_matches(['\r', '\n']).to_owned()
    }
}

/// Builder for one git invocation.
#[derive(Debug, Clone)]
pub struct Git {
    dir: Option<PathBuf>,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    stdin: Option<Vec<u8>>,
    writes: bool,
    once: bool,
    cancel: Option<Cancel>,
}

impl Git {
    /// Runs in the given directory.
    pub fn at(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: Some(dir.as_ref().to_owned()),
            ..Self::bare()
        }
    }

    /// Not bound to a directory; for `clone` and `version`.
    pub fn bare() -> Self {
        Self {
            dir: None,
            args: vec![],
            envs: vec![],
            stdin: None,
            writes: false,
            once: false,
            cancel: None,
        }
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.envs
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }

    /// Marks a write. Reads set `GIT_OPTIONAL_LOCKS=0` so they never compete with the user's terminal for index.lock.
    pub fn writes(mut self) -> Self {
        self.writes = true;
        self
    }

    /// For callers that repeat a failed read themselves, see `may_repeat`.
    pub(crate) fn once(mut self) -> Self {
        self.once = true;
        self
    }

    /// A read that met a repack in the background is repeated once, as long as nobody has seen any of its output.
    /// Writes never are: they may have done a part.
    fn may_repeat(&self, code: i32, stderr: &[u8]) -> bool {
        code != 0 && !self.writes && !self.once && was_repacked(&String::from_utf8_lossy(stderr))
    }

    pub fn cancel(mut self, cancel: &Cancel) -> Self {
        self.cancel = Some(cancel.clone());
        self
    }

    fn describe(&self) -> String {
        let args: Vec<_> = self.args.iter().map(|arg| arg.to_string_lossy()).collect();
        format!("git {}", args.join(" "))
    }

    /// Exposes the underlying command for callers that manage a long-lived process, such as `cat-file --batch`.
    pub fn command(&self) -> Command {
        let mut command = Command::new(git_program());
        // Print paths verbatim without octal escapes; disable paging and color so output is easy to parse
        command.args(["-c", "core.quotePath=false", "-c", "color.ui=false", "--no-pager"]);
        // The user's settings must not widen what was asked for: colors that hide text from the checks, tags that travel
        // along with a push, other branches that move with a rebase, or remembered resolutions nobody has looked at
        for setting in [
            "color.diff=false",
            "push.followTags=false",
            "rebase.updateRefs=false",
            "rerere.autoUpdate=false",
        ] {
            command.args(["-c", setting]);
        }
        // Git 2.54 was seen to lose new commits when it tidies up in the background while more are being written, and a
        // snapshot follows right after every operation. So its housekeeping ends before the command does.
        for setting in ["maintenance.autoDetach=false", "gc.autoDetach=false"] {
            command.args(["-c", setting]);
        }
        // Never guess an identity from the machine: it would publish the account and host name in the history
        command.args(["-c", "user.useConfigOnly=true"]);
        command.args(&self.args);
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        // Inheriting these would target the wrong repository, for example when launched from a git hook
        for key in PLACE_VARIABLES {
            command.env_remove(key);
        }
        if let Some(path) = search_path() {
            command.env("PATH", path);
        }
        command.env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0");
        if !self.writes {
            command.env("GIT_OPTIONAL_LOCKS", "0");
        }
        command.envs(self.envs.iter().map(|(key, value)| (key, value)));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: avoid flashing a console window on every call
            command.creation_flags(0x0800_0000);
        }
        command
    }

    fn spawn(&self) -> Result<Child> {
        let mut command = self.command();
        command
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(any(test, feature = "testing"))]
        trace::note(self);
        command.spawn().map_err(|error| {
            // A missing directory also reports NotFound; distinguish it from git not being installed
            if let Some(dir) = self.dir.as_ref().filter(|dir| !dir.is_dir()) {
                return GitError::new(
                    ErrorCode::NotFound,
                    format!("folder not found: {}", dir.display()),
                );
            }
            if error.kind() == std::io::ErrorKind::NotFound {
                return GitError::new(ErrorCode::GitNotFound, "git is not installed")
                    .with_hint("Install Git from https://git-scm.com/downloads and restart GitXium.");
            }
            error.into()
        })
    }

    /// Runs and returns the result; a non-zero exit code is not an error.
    pub fn output(self) -> Result<Output> {
        let attempt = || -> Result<Output> {
            let mut stdout = Vec::new();
            let (code, stderr) = self.drive(|reader| {
                reader.read_to_end(&mut stdout)?;
                Ok(())
            })?;
            Ok(Output { code, stdout, stderr })
        };
        let output = attempt()?;
        if self.may_repeat(output.code, &output.stderr) {
            return attempt();
        }
        Ok(output)
    }

    /// Runs and requires success.
    pub fn run(self) -> Result<Output> {
        let describe = self.describe();
        let output = self.output()?;
        if output.code != 0 {
            // Some errors (merge conflicts, empty commits) are written to stdout
            let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
            text.push('\n');
            text.push_str(&String::from_utf8_lossy(&output.stdout));
            return Err(GitError::from_output(&describe, &text));
        }
        Ok(output)
    }

    /// Streams records separated by `delimiter`; returning `false` from the callback stops early and counts as success.
    pub fn stream(self, delimiter: u8, mut on_record: impl FnMut(&[u8]) -> bool) -> Result<()> {
        let describe = self.describe();
        let started = Cell::new(false);
        let mut stopped = false;
        let mut attempt = || {
            self.drive(|reader| {
                let mut record = Vec::new();
                loop {
                    record.clear();
                    if reader.read_until(delimiter, &mut record)? == 0 {
                        return Ok(());
                    }
                    started.set(true);
                    if record.last() == Some(&delimiter) {
                        record.pop();
                    }
                    if !on_record(&record) {
                        stopped = true;
                        return Ok(());
                    }
                }
            })
        };
        let (mut code, mut stderr) = attempt()?;
        // A record that was passed on cannot be taken back
        if !started.get() && self.may_repeat(code, &stderr) {
            (code, stderr) = attempt()?;
        }
        if code != 0 && !stopped {
            return Err(GitError::from_output(
                &describe,
                &String::from_utf8_lossy(&stderr),
            ));
        }
        Ok(())
    }

    /// Reads at most `limit` bytes of output; the flag tells whether there was more.
    pub fn read_prefix(self, limit: u64) -> Result<(Vec<u8>, bool)> {
        let describe = self.describe();
        let mut data = Vec::new();
        let mut attempt = || {
            self.drive(|reader| {
                data.clear();
                reader.take(limit + 1).read_to_end(&mut data)?;
                Ok(())
            })
        };
        let (mut code, mut stderr) = attempt()?;
        if self.may_repeat(code, &stderr) {
            (code, stderr) = attempt()?;
        }
        let truncated = data.len() as u64 > limit;
        // Git fails to write the rest once enough was read
        if code != 0 && !truncated {
            return Err(GitError::from_output(
                &describe,
                &String::from_utf8_lossy(&stderr),
            ));
        }
        if truncated {
            data.pop();
        }
        Ok((data, truncated))
    }

    /// Copies the output without holding it in memory.
    pub fn copy_to(self, target: &mut dyn Write) -> Result<()> {
        let describe = self.describe();
        let copied = Cell::new(0);
        let mut attempt = || {
            self.drive(|reader| {
                copied.set(copied.get() + std::io::copy(reader, target)?);
                Ok(())
            })
        };
        let (mut code, mut stderr) = attempt()?;
        if copied.get() == 0 && self.may_repeat(code, &stderr) {
            (code, stderr) = attempt()?;
        }
        if code != 0 {
            return Err(GitError::from_output(
                &describe,
                &String::from_utf8_lossy(&stderr),
            ));
        }
        Ok(())
    }

    /// Reports stderr progress lines (split on `\r` or `\n`), for clone, fetch and push.
    pub fn run_with_progress(self, mut on_line: impl FnMut(&str) + Send) -> Result<Output> {
        let describe = self.describe();
        let cancel = self.cancel.clone();
        let mut child = self.spawn()?;
        let input = self.feed(&mut child);
        let mut stdout_pipe = child.stdout.take();
        let stdout_thread = thread::spawn(move || {
            let mut data = Vec::new();
            if let Some(pipe) = stdout_pipe.as_mut() {
                let _ = pipe.read_to_end(&mut data);
            }
            data
        });
        let stderr_pipe = child.stderr.take();
        let guard = Watchdog::start(child, cancel.clone());
        let mut stderr = Vec::new();
        if let Some(pipe) = stderr_pipe {
            let mut line = Vec::new();
            for byte in BufReader::new(pipe).bytes() {
                let byte = byte?;
                stderr.push(byte);
                if byte == b'\r' || byte == b'\n' {
                    if !line.is_empty() {
                        on_line(&crate::error::redact(&String::from_utf8_lossy(&line)));
                        line.clear();
                    }
                } else {
                    line.push(byte);
                }
            }
        }
        let stdout = stdout_thread.join().unwrap_or_default();
        let code = guard.finish()?;
        join_input(input);
        check_cancelled(&cancel)?;
        if code != 0 {
            let mut text = String::from_utf8_lossy(&stderr).into_owned();
            text.push_str(&String::from_utf8_lossy(&stdout));
            return Err(GitError::from_output(&describe, &text));
        }
        Ok(Output { code, stdout, stderr })
    }

    fn feed(&self, child: &mut Child) -> Option<thread::JoinHandle<()>> {
        // Write from a separate thread so the input and output pipes cannot deadlock
        let data = self.stdin.clone()?;
        let mut pipe = child.stdin.take()?;
        Some(thread::spawn(move || {
            let _ = pipe.write_all(&data);
        }))
    }

    fn drive(
        &self,
        read: impl FnOnce(&mut BufReader<std::process::ChildStdout>) -> std::io::Result<()>,
    ) -> Result<(i32, Vec<u8>)> {
        let mut child = self.spawn()?;
        let input = self.feed(&mut child);
        let stderr_pipe = child.stderr.take();
        let stderr_thread = thread::spawn(move || {
            let mut data = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut data);
            }
            data
        });
        let stdout = child.stdout.take();
        let guard = Watchdog::start(child, self.cancel.clone());
        let read_result = match stdout {
            Some(pipe) => read(&mut BufReader::with_capacity(256 * 1024, pipe)),
            None => Ok(()),
        };
        // The read end is closed by now; after an early stop, git fails to write and exits by itself
        let code = guard.finish()?;
        let stderr = stderr_thread.join().unwrap_or_default();
        join_input(input);
        check_cancelled(&self.cancel)?;
        read_result?;
        Ok((code, stderr))
    }
}

/// Lists the processes started for one repository, for tests that limit their number.
#[cfg(any(test, feature = "testing"))]
pub mod trace {
    use std::{
        path::{Path, PathBuf},
        sync::{Mutex, MutexGuard, PoisonError},
    };

    use super::Git;

    static WATCHED: Mutex<Vec<(PathBuf, Vec<String>)>> = Mutex::new(Vec::new());

    fn watched() -> MutexGuard<'static, Vec<(PathBuf, Vec<String>)>> {
        WATCHED.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn note(git: &Git) {
        let Some(dir) = &git.dir else {
            return;
        };
        for (root, commands) in watched().iter_mut() {
            if dir.starts_with(&root) {
                commands.push(git.describe());
            }
        }
    }

    /// Runs `work` and returns the commands started at or below `root` meanwhile, by any thread. Tests run side by
    /// side in one process, so everything outside `root` is left out.
    pub fn during<T>(root: &Path, work: impl FnOnce() -> T) -> (T, Vec<String>) {
        watched().push((root.to_owned(), vec![]));
        let result = work();
        let mut watched = watched();
        let commands = watched
            .iter()
            .position(|(path, _)| path == root)
            .map(|ix| watched.remove(ix).1)
            .unwrap_or_default();
        (result, commands)
    }
}

fn join_input(input: Option<thread::JoinHandle<()>>) {
    if let Some(handle) = input {
        let _ = handle.join();
    }
}

fn check_cancelled(cancel: &Option<Cancel>) -> Result<()> {
    if cancel.as_ref().is_some_and(Cancel::is_cancelled) {
        return Err(GitError::new(ErrorCode::Cancelled, "operation cancelled"));
    }
    Ok(())
}

/// Waits for the child; when a cancel flag is given, a separate thread watches it and kills the process.
struct Watchdog {
    child: Arc<std::sync::Mutex<Child>>,
    done: Arc<AtomicBool>,
    watcher: Option<thread::JoinHandle<()>>,
}

impl Watchdog {
    fn start(child: Child, cancel: Option<Cancel>) -> Self {
        let child = Arc::new(std::sync::Mutex::new(child));
        let done = Arc::new(AtomicBool::new(false));
        let watcher = cancel.map(|cancel| {
            let (child, done) = (child.clone(), done.clone());
            thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    if cancel.is_cancelled() {
                        if let Ok(mut child) = child.lock() {
                            let _ = child.kill();
                        }
                        return;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            })
        });
        Self { child, done, watcher }
    }

    fn finish(self) -> Result<i32> {
        let status = if self.watcher.is_none() {
            // Block without polling when cancellation is not needed
            lock(&self.child).wait()?
        } else {
            loop {
                // Hold the lock only briefly so the watcher can kill the process
                if let Some(status) = lock(&self.child).try_wait()? {
                    break status;
                }
                thread::sleep(Duration::from_millis(1));
            }
        };
        self.done.store(true, Ordering::Relaxed);
        Ok(status.code().unwrap_or(-1))
    }
}

fn lock(child: &std::sync::Mutex<Child>) -> std::sync::MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Apps launched from Finder or a desktop get a short PATH, so also check common install locations.
fn git_program() -> &'static OsStr {
    static PROGRAM: std::sync::OnceLock<OsString> = std::sync::OnceLock::new();
    PROGRAM.get_or_init(|| {
        if let Some(custom) = std::env::var_os("GITXIUM_GIT") {
            return custom;
        }
        let name = if cfg!(windows) { "git.exe" } else { "git" };
        let in_path = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
        });
        if let Some(found) = in_path {
            return behind_shim(&found).unwrap_or_else(|| name.into());
        }
        let fallbacks: &[&str] = if cfg!(windows) {
            &[
                "C:\\Program Files\\Git\\cmd\\git.exe",
                "C:\\Program Files (x86)\\Git\\cmd\\git.exe",
            ]
        } else {
            &["/opt/homebrew/bin/git", "/usr/local/bin/git", "/usr/bin/git"]
        };
        fallbacks
            .iter()
            .find(|path| Path::new(path).is_file())
            .map_or_else(|| name.into(), |path| (*path).into())
    })
}

/// The search path for what git starts itself, such as `git-lfs` or a credential helper. Apps launched from Finder or a
/// desktop miss the folders of package managers; they are added at the end, so nothing changes its meaning.
fn search_path() -> Option<&'static OsStr> {
    static PATH: std::sync::OnceLock<Option<OsString>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        if cfg!(windows) {
            return None;
        }
        let known = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs: Vec<PathBuf> = std::env::split_paths(&known).collect();
        let before = dirs.len();
        for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
            let extra = PathBuf::from(extra);
            if !dirs.contains(&extra) && extra.is_dir() {
                dirs.push(extra);
            }
        }
        (dirs.len() > before)
            .then(|| std::env::join_paths(dirs).ok())
            .flatten()
    })
    .as_deref()
}

/// `/usr/bin/git` on macOS only looks up the selected developer tools and starts the real git, which adds about 10 ms to
/// every call. This follows the same lookup order once.
fn behind_shim(found: &Path) -> Option<OsString> {
    if !cfg!(target_os = "macos") || found != Path::new("/usr/bin/git") {
        return None;
    }
    let selected = std::env::var_os("DEVELOPER_DIR").map(PathBuf::from);
    let known = [
        "/var/db/xcode_select_link",
        "/Applications/Xcode.app/Contents/Developer",
        "/Library/Developer/CommandLineTools",
    ];
    selected
        .into_iter()
        .chain(known.map(PathBuf::from))
        .map(|dir| dir.join("usr/bin/git"))
        .find(|path| path.is_file())
        .map(PathBuf::into_os_string)
}

/// The oldest Git with everything GitXium relies on.
pub const OLDEST_GIT: (u32, u32) = (2, 30);

/// Checks that Git is installed and recent enough, and returns its version.
pub fn check_git() -> Result<String> {
    let text = Git::bare().args(["--version"]).run()?.line();
    let version = text.strip_prefix("git version ").unwrap_or(&text).trim();
    match parse_version(version) {
        Some(found) if found < OLDEST_GIT => Err(GitError::new(
            ErrorCode::GitTooOld,
            format!(
                "git {version} is too old; {}.{} is needed",
                OLDEST_GIT.0, OLDEST_GIT.1
            ),
        )
        .with_hint("Update Git from https://git-scm.com/downloads and restart GitXium.")),
        // An unknown format is more likely a special build than an old one
        _ => Ok(version.to_owned()),
    }
}

/// Major and minor version of the installed Git, asked once; `None` for a format nobody knows.
pub fn git_version() -> Option<(u32, u32)> {
    static VERSION: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *VERSION.get_or_init(|| {
        let text = Git::bare().args(["--version"]).run().ok()?.line();
        parse_version(text.strip_prefix("git version ").unwrap_or(&text).trim())
    })
}

fn parse_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_failure_with_code() {
        let error = Git::bare().args(["rev-parse", "--no-such"]).run();
        assert!(error.is_err() || error.is_ok_and(|output| !output.stdout.is_empty()));
        let missing = Git::at("/definitely/not/here").arg("status").run().unwrap_err();
        assert_eq!(missing.code, ErrorCode::NotFound);
    }

    #[test]
    fn large_stdin_does_not_deadlock() {
        let data = vec![b'a'; 4 * 1024 * 1024];
        let dir = tempfile::tempdir().unwrap();
        let output = Git::at(dir.path())
            .args(["hash-object", "--stdin"])
            .stdin(data)
            .run()
            .unwrap();
        assert_eq!(output.line().len(), 40);
    }

    #[test]
    fn stream_can_stop_early() {
        let mut count = 0;
        Git::bare()
            .args(["help", "-a"])
            .stream(b'\n', |_| {
                count += 1;
                count < 3
            })
            .unwrap();
        assert_eq!(count, 3);
    }

    #[test]
    fn cancelled_command_returns_quickly() {
        let cancel = Cancel::new();
        cancel.cancel();
        let error = Git::bare().arg("version").cancel(&cancel).output().unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
    }

    #[test]
    fn reads_the_version_of_every_build() {
        assert_eq!(parse_version("2.54.0 (Apple Git-157)"), Some((2, 54)));
        assert_eq!(parse_version("2.30.0.windows.1"), Some((2, 30)));
        assert_eq!(parse_version("next"), None);
        assert!(check_git().is_ok());
    }

    /// Runs the ignored test of this name in a process of its own, where a script stands in for git: it is the first
    /// one in PATH, and the runner looks the program up only once.
    #[cfg(unix)]
    fn with_unreliable_git(name: &str) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("git");
        let real = git_program().to_string_lossy();
        // The first call that contains the text in `fail` prints as many bytes as `after` says, then fails
        let text = format!(
            r#"#!/bin/sh
here="{here}"
real="{real}"
if [ -f "${{here}}/fail" ]; then
    case "$*" in
        *"$(cat "${{here}}/fail")"*)
            echo x >> "${{here}}/calls"
            if [ "$(wc -l < "${{here}}/calls")" -le "$(cat "${{here}}/times")" ]; then
                "${{real}}" "$@" 2> /dev/null | head -c "$(cat "${{here}}/after")"
                echo "error: Could not read 1234567890123456789012345678901234567890" >&2
                echo "fatal: Failed to traverse parents of commit 1234567890123456789012345678901234567890" >&2
                exit 128
            fi
            ;;
    esac
fi
exec "${{real}}" "$@"
"#,
            here = dir.path().display(),
            real = if real.contains('/') {
                real.into_owned()
            } else {
                which(&real)
            },
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(dir.path().to_owned()).chain(std::env::split_paths(&path));
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", &format!("runner::tests::{name}")])
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("UNRELIABLE_GIT", dir.path())
            .env_remove("GITXIUM_GIT")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && text.contains("1 passed"), "{text}");
    }

    #[cfg(unix)]
    fn which(name: &str) -> String {
        let dirs = std::env::var_os("PATH").unwrap();
        let found = std::env::split_paths(&dirs)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file());
        found.unwrap().to_string_lossy().into_owned()
    }

    /// Makes the next `times` commands that contain `text` fail after `after` bytes; returns the number of calls.
    #[cfg(unix)]
    fn failing<T>(text: &str, times: usize, after: usize, work: impl FnOnce() -> T) -> (T, usize) {
        let dir = PathBuf::from(std::env::var_os("UNRELIABLE_GIT").unwrap());
        let _ = std::fs::remove_file(dir.join("calls"));
        std::fs::write(dir.join("times"), times.to_string()).unwrap();
        std::fs::write(dir.join("after"), after.to_string()).unwrap();
        std::fs::write(dir.join("fail"), text).unwrap();
        let result = work();
        std::fs::remove_file(dir.join("fail")).unwrap();
        let calls = std::fs::read_to_string(dir.join("calls")).unwrap_or_default();
        (result, calls.lines().count())
    }

    #[cfg(unix)]
    #[test]
    fn repeats_a_read_that_met_a_repack() {
        with_unreliable_git("unreliable_reads");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "needs the git of the test above"]
    fn unreliable_reads() {
        let repo = crate::testing::TestRepo::new();
        repo.commit("a", "text\n", "one");
        let git = |args: &[&str]| repo.repo.git().args(args);
        let (result, calls) = failing("rev-parse", 1, 0, || git(&["rev-parse", "HEAD"]).run());
        assert_eq!((result.unwrap().line().len(), calls), (40, 2));
        // What the first attempt printed must not be mixed in
        let (result, calls) = failing("cat-file", 1, 3, || git(&["cat-file", "blob", "HEAD:a"]).run());
        assert_eq!((result.unwrap().text(), calls), ("text\n".to_owned(), 2));
        let (result, calls) = failing("cat-file", 1, 3, || {
            git(&["cat-file", "blob", "HEAD:a"]).read_prefix(9)
        });
        assert_eq!((result.unwrap(), calls), ((b"text\n".to_vec(), false), 2));
        // Real damage fails again, and only once more
        let (result, calls) = failing("rev-parse", 9, 0, || git(&["rev-parse", "HEAD"]).run());
        assert!(result.unwrap_err().message.contains("Could not read"));
        assert_eq!(calls, 2);
        // Another kind of failure is an answer
        let (result, calls) = failing("rev-parse", 0, 0, || {
            git(&["rev-parse", "--verify", "none"]).run()
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
        // A write may have done a part
        let tag = || git(&["tag", "x"]).writes().run();
        let (result, calls) = failing("tag", 1, 0, tag);
        assert!(result.is_err());
        assert_eq!(calls, 1);
        // Records that were passed on cannot be taken back
        let mut seen = vec![];
        let list = |seen: &mut Vec<String>| {
            git(&["cat-file", "blob", "HEAD:a"]).stream(b'e', |record| {
                seen.push(String::from_utf8_lossy(record).into_owned());
                true
            })
        };
        let (result, calls) = failing("cat-file", 1, 2, || list(&mut seen));
        assert!(result.is_err());
        assert_eq!((seen.len(), calls), (1, 1));
        seen.clear();
        let (result, calls) = failing("cat-file", 1, 0, || list(&mut seen));
        result.unwrap();
        assert_eq!((seen.len(), calls), (2, 2));
        let mut copy = vec![];
        let (result, calls) = failing("cat-file", 1, 2, || {
            git(&["cat-file", "blob", "HEAD:a"]).copy_to(&mut copy)
        });
        assert!(result.is_err());
        assert_eq!((copy.len(), calls), (2, 1));
    }

    #[cfg(unix)]
    #[test]
    fn repeats_reading_history_that_nobody_has_seen() {
        with_unreliable_git("unreliable_history");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "needs the git of the test above"]
    fn unreliable_history() {
        use crate::history::HistoryQuery;

        /// More than two batches, so that some are out before the reading fails
        const COUNT: usize = 20_000;

        let repo = crate::testing::TestRepo::new();
        let mut input = String::new();
        for ix in 0..COUNT {
            input.push_str(&format!(
                "commit refs/heads/main\ncommitter n <n@example.com> {} +0000\ndata 1\nx\n",
                1_700_000_000 + ix
            ));
        }
        let import = repo.repo.git().writes().args(["fast-import", "--quiet"]);
        import.stdin(input).run().unwrap();
        let read = |path: Option<&str>| {
            let query = HistoryQuery {
                path: path.map(str::to_owned),
                ..HistoryQuery::default()
            };
            let mut ids = vec![];
            let result = repo.repo.history(&query, &Cancel::new(), &mut |batch| {
                ids.extend(batch.into_iter().map(|commit| commit.id));
                true
            });
            let count = ids.len();
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), count, "a commit was delivered twice");
            (result, count)
        };
        // Before the first commit, and after some that were only collected
        for after in [0, 1000] {
            let ((result, count), calls) = failing(" log ", 1, after, || read(None));
            result.unwrap();
            // The first screen is read twice, then the rest
            assert_eq!((count, calls), (COUNT, 3), "after {after}");
        }
        // The rest starts with what is on screen already; until something new was delivered it can be repeated
        for after in [0, 1000] {
            let ((result, count), calls) = failing("--topo-order", 1, after, || read(None));
            result.unwrap();
            assert_eq!((count, calls), (COUNT, 2), "after {after}");
        }
        let ((result, count), calls) = failing("--topo-order", 1, 1_200_000, || read(None));
        assert!(result.is_err());
        assert!(count > 0 && count < COUNT);
        assert_eq!(calls, 1);
        // Permanent damage is reported
        let ((result, count), calls) = failing(" log ", 9, 0, || read(None));
        assert!(result.is_err());
        assert_eq!((count, calls), (0, 2));
    }

    #[test]
    fn housekeeping_does_not_go_on_in_the_background() {
        let repo = crate::testing::TestRepo::new();
        repo.git(&["config", "maintenance.autoDetach", "true"]);
        for key in ["maintenance.autoDetach", "gc.autoDetach"] {
            assert_eq!(
                repo.repo
                    .git()
                    .args(["config", "--get", key])
                    .run()
                    .unwrap()
                    .line(),
                "false"
            );
        }
    }
}
