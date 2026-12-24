//! The only entry point for git subprocesses: environment, input, cancellation, streaming and error classification.

use std::{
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

use crate::error::{ErrorCode, GitError, Result};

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
        // along with a push, or other branches that move with a rebase
        for setting in [
            "color.diff=false",
            "push.followTags=false",
            "rebase.updateRefs=false",
        ] {
            command.args(["-c", setting]);
        }
        // Never guess an identity from the machine: it would publish the account and host name in the history
        command.args(["-c", "user.useConfigOnly=true"]);
        command.args(&self.args);
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        // Inheriting these would target the wrong repository, for example when launched from a git hook
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_PREFIX",
            "GIT_OBJECT_DIRECTORY",
        ] {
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
        let mut stdout = Vec::new();
        let (code, stderr) = self.drive(|reader| {
            reader.read_to_end(&mut stdout)?;
            Ok(())
        })?;
        Ok(Output { code, stdout, stderr })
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
        let mut stopped = false;
        let (code, stderr) = self.drive(|reader| {
            let mut record = Vec::new();
            loop {
                record.clear();
                if reader.read_until(delimiter, &mut record)? == 0 {
                    return Ok(());
                }
                if record.last() == Some(&delimiter) {
                    record.pop();
                }
                if !on_record(&record) {
                    stopped = true;
                    return Ok(());
                }
            }
        })?;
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
        let (code, stderr) = self.drive(|reader| {
            reader.take(limit + 1).read_to_end(&mut data)?;
            Ok(())
        })?;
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
        let (code, stderr) = self.drive(|reader| std::io::copy(reader, target).map(drop))?;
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
        self,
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
}
