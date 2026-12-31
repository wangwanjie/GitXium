//! Lock files that stop everything with "Unable to create '….lock': File exists". They belong to a running Git process,
//! or were left behind by one that crashed or was killed. This finds out which, and removes the latter.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    journal,
    repo::Repository,
};

/// Programs that write the index themselves, without a Git process, hold the lock for a moment only.
const SETTLED: Duration = Duration::from_secs(10);

/// By how much the start of a process and the time of a file may be off.
const EXACT: Duration = Duration::from_secs(5);

/// Commands of Git that never take a lock which others run into. GitXium and editors keep some of them running.
const HARMLESS: [&str; 12] = [
    "cat-file",
    "check-ignore",
    "config",
    "credential",
    "credential-osxkeychain",
    "for-each-ref",
    "fsmonitor--daemon",
    "log",
    "ls-files",
    "ls-tree",
    "rev-list",
    "rev-parse",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockState {
    /// A Git process is at work in this repository.
    InUse,
    /// Created just now, so whoever did it may still need it.
    Fresh,
    /// Git processes are running, but this system does not tell where.
    Unclear,
    /// No Git process on this computer is using this repository.
    LeftOver,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LockFile {
    pub path: PathBuf,
    pub state: LockState,
    /// How long ago it was created, in seconds.
    pub age: u64,
    /// The commands that may be using it.
    pub commands: Vec<String>,
    #[serde(skip)]
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Running {
    pid: u32,
    parent: u32,
    command: String,
    /// The folder it works in, where the system tells.
    folder: Option<PathBuf>,
    /// How long it has been running, where the folder is not known.
    age: Option<Duration>,
}

/// The lock file an error names, for example `Unable to create '/x/.git/index.lock': File exists.`
fn named(message: &str) -> Option<PathBuf> {
    let (_, rest) = message.split_once("Unable to create '")?;
    let (path, _) = rest.split_once(".lock'")?;
    Some(PathBuf::from(format!("{path}.lock")))
}

/// Resolves links in the folder, since the same place can have several names.
fn plain(path: &Path) -> PathBuf {
    let folder = path.parent().unwrap_or(path);
    let folder = dunce::canonicalize(folder).unwrap_or_else(|_| folder.to_owned());
    match path.file_name() {
        Some(name) => folder.join(name),
        None => folder,
    }
}

impl Repository {
    /// Looks at the lock behind an error of the kind `Locked`, or at the one of the index. `None` when it is gone, so
    /// that trying again is enough. Waits for GitXium's own operations first.
    pub fn lock_file(&self, error: Option<&GitError>) -> Result<Option<LockFile>> {
        let path = match error {
            Some(error) => match named(&error.message) {
                Some(path) => path,
                // Another GitXium at work, or a branch that moved meanwhile
                None if error.code != ErrorCode::Locked || !error.message.contains("index.lock") => {
                    return Ok(None);
                }
                None => self.git_dir().join("index.lock"),
            },
            None => self.git_dir().join("index.lock"),
        };
        let path = plain(&path);
        let ours = [self.git_dir(), self.common_dir()]
            .iter()
            .any(|dir| path.starts_with(plain(&dir.join("x")).parent().unwrap_or(dir)));
        if !ours {
            return Ok(None);
        }
        let _guard = self.exclusive();
        let _lock = journal::lock(self)?;
        self.judge(&path)
    }

    /// The journal lock must be held, so that none of the Git processes started here is a writer.
    fn judge(&self, path: &Path) -> Result<Option<LockFile>> {
        let modified = match fs::symlink_metadata(path) {
            Ok(file) if file.is_file() => file.modified().ok(),
            Ok(_) => return Err(GitError::invalid(format!("{} is not a file", path.display()))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let age = modified.and_then(|time| time.elapsed().ok()).unwrap_or_default();
        let mut folders = vec![self.root().to_owned(), self.common_dir().to_owned()];
        folders.extend(journal::linked_worktrees(self).into_iter().map(|(_, path)| path));
        if let Some(main) = self.common_dir().parent().filter(|_| !self.is_bare()) {
            folders.push(main.to_owned());
        }
        let folders: Vec<PathBuf> = folders
            .iter()
            .map(|folder| dunce::canonicalize(folder).unwrap_or_else(|_| folder.clone()))
            .collect();
        let (state, commands) = if is_open(path) {
            (LockState::InUse, vec![])
        } else {
            verdict(running(), &folders, age)
        };
        Ok(Some(LockFile {
            path: path.to_owned(),
            state,
            age: age.as_secs(),
            commands,
            modified,
        }))
    }

    /// Deletes a lock that was looked at with `lock_file`, provided it still is the same one and still left over. With
    /// `unclear`, one that may be in use goes as well; the user has to be told before.
    pub fn remove_lock(&self, seen: &LockFile, unclear: bool) -> Result<()> {
        let name = seen
            .path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        self.mutate("lock.remove", &name, |_| {
            let Some(now) = self.judge(&seen.path)? else {
                return Ok(());
            };
            if now.modified != seen.modified {
                return Err(GitError::new(
                    ErrorCode::Locked,
                    "another Git process has locked the repository since",
                )
                .with_hint("Wait for it to finish and retry."));
            }
            match now.state {
                LockState::LeftOver => {}
                LockState::Unclear if unclear => {}
                _ => {
                    return Err(
                        GitError::new(ErrorCode::Locked, format!("{name} may still be in use"))
                            .with_hint("Wait for the other Git process to finish and retry."),
                    );
                }
            }
            fs::remove_file(&seen.path)?;
            Ok(())
        })
    }
}

/// `running` is `None` when the system could not be asked.
fn verdict(running: Option<Vec<Running>>, folders: &[PathBuf], age: Duration) -> (LockState, Vec<String>) {
    let Some(running) = running else {
        return (LockState::Unclear, vec![]);
    };
    let ours = descendants(std::process::id(), &running);
    let folders: Vec<(&PathBuf, String)> = folders
        .iter()
        .map(|folder| (folder, comparable(&folder.to_string_lossy())))
        .collect();
    let mut here = vec![];
    let mut elsewhere = vec![];
    for process in running {
        // Ours only read: writers wait for the lock that is held right now
        if ours.contains(&process.pid) || is_harmless(&process.command) {
            continue;
        }
        let command = comparable(&process.command);
        let named = folders.iter().any(|(_, name)| command.contains(name.as_str()));
        match &process.folder {
            _ if named => here.push(process.command),
            Some(folder) if folders.iter().any(|(known, _)| folder.starts_with(known)) => {
                here.push(process.command);
            }
            // It works for another repository
            Some(_) => {}
            // Whoever holds the lock was there before it. The rest is for times that are not exact
            None if process.age.is_some_and(|running| running + EXACT < age) => {}
            None => elsewhere.push(process.command),
        }
    }
    if !here.is_empty() {
        (LockState::InUse, here)
    } else if age < SETTLED {
        (LockState::Fresh, elsewhere)
    } else if !elsewhere.is_empty() {
        (LockState::Unclear, elsewhere)
    } else {
        (LockState::LeftOver, vec![])
    }
}

/// The Git processes `me` has started, also through another one: on Windows, `git.exe` only starts the real one. A shell
/// in between ends the chain, since the user decides what runs in there.
fn descendants(me: u32, running: &[Running]) -> HashSet<u32> {
    let mut found = HashSet::from([me]);
    loop {
        let before = found.len();
        for process in running {
            if found.contains(&process.parent) {
                found.insert(process.pid);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

/// Windows takes both slashes and does not tell upper from lower case.
fn comparable(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/").to_lowercase()
    } else {
        path.to_owned()
    }
}

fn is_harmless(command: &str) -> bool {
    // The first word that is no option and no value of one is the command. Values of options hold a `=` or a path
    let mut words = command.split_whitespace().skip_while(|word| {
        let name = word.rsplit(['/', '\\']).next().unwrap_or(word).trim_matches('"');
        name != "git" && name != "git.exe"
    });
    words.next();
    words
        .find(|word| !word.starts_with('-') && !word.contains(['=', '/', '\\', '"']))
        .is_some_and(|word| HARMLESS.contains(&word))
}

/// Whether a program has the file open right now. Only Windows tells without being asked about every process.
#[cfg(windows)]
fn is_open(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    /// `ERROR_SHARING_VIOLATION`
    const SHARED: i32 = 32;
    let opened = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path);
    opened.is_err_and(|error| error.raw_os_error() == Some(SHARED))
}

#[cfg(not(windows))]
fn is_open(_: &Path) -> bool {
    false
}

/// What a system program prints; `None` when it cannot be run.
fn ask(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        // In the plain C locale, names that are not ASCII would come out mangled
        .env(
            "LC_ALL",
            if cfg!(target_os = "macos") {
                "en_US.UTF-8"
            } else {
                "C.UTF-8"
            },
        )
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// All Git processes on this computer that belong to anybody.
#[cfg(unix)]
fn running() -> Option<Vec<Running>> {
    let text = ask("ps", &["-A", "-o", "pid=,ppid=,args="])?;
    let mut found = parse_ps(&text);
    if text.trim().is_empty() {
        return None;
    }
    if found.is_empty() {
        return Some(found);
    }
    #[cfg(target_os = "linux")]
    for process in &mut found {
        process.folder = fs::read_link(format!("/proc/{}/cwd", process.pid)).ok();
    }
    #[cfg(not(target_os = "linux"))]
    {
        let ids: Vec<String> = found.iter().map(|process| process.pid.to_string()).collect();
        let text = ask("lsof", &["-a", "-d", "cwd", "-p", &ids.join(","), "-F", "pn"]);
        let folders = parse_lsof(&text.unwrap_or_default());
        for process in &mut found {
            process.folder = folders.get(&process.pid).cloned();
        }
    }
    // One that has ended since it was listed has no folder, and holds nothing any more
    let lost: Vec<String> = found
        .iter()
        .filter(|process| process.folder.is_none())
        .map(|process| process.pid.to_string())
        .collect();
    if !lost.is_empty() {
        let text = ask("ps", &["-o", "pid=", "-p", &lost.join(",")])?;
        let alive: Vec<u32> = text.lines().filter_map(|line| line.trim().parse().ok()).collect();
        found.retain(|process| process.folder.is_some() || alive.contains(&process.pid));
    }
    Some(found)
}

/// Lines of `pid ppid command`. Kept are those whose program is called `git` or `git-something`.
#[cfg(unix)]
fn parse_ps(text: &str) -> Vec<Running> {
    text.lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(' ')?;
            let (parent, command) = rest.trim_start().split_once(' ')?;
            let command = command.trim_start();
            // The path of the program may contain blanks, so every beginning of the line that ends at one counts
            let is_git = command
                .match_indices(' ')
                .map(|(end, _)| end)
                .chain([command.len()])
                .map(|end| &command[..end])
                .take_while(|start| !start.contains(" -"))
                .any(|start| {
                    let name = start.rsplit('/').next().unwrap_or(start);
                    name == "git" || (name.starts_with("git-") && !name.contains(' '))
                });
            if !is_git {
                return None;
            }
            Some(Running {
                pid: pid.parse().ok()?,
                parent: parent.parse().ok()?,
                command: command.to_owned(),
                folder: None,
                age: None,
            })
        })
        .collect()
}

/// Lines with `p` and the process, then `n` and the folder.
#[cfg(all(unix, not(target_os = "linux")))]
fn parse_lsof(text: &str) -> std::collections::HashMap<u32, PathBuf> {
    let mut folders = std::collections::HashMap::new();
    let mut process = None;
    for line in text.lines() {
        if let Some(pid) = line.strip_prefix('p') {
            process = pid.parse().ok();
        } else if let (Some(folder), Some(pid)) = (line.strip_prefix('n'), process)
            && folder.starts_with('/')
        {
            folders.insert(pid, PathBuf::from(unescaped(folder)));
        }
    }
    folders
}

/// `lsof` writes bytes it takes for unprintable as `\xe4`, depending on the locale.
#[cfg(all(unix, not(target_os = "linux")))]
fn unescaped(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut plain = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = text
            .get(at..at + 4)
            .and_then(|part| part.strip_prefix("\\x"))
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match code {
            Some(byte) => {
                plain.push(byte);
                at += 4;
            }
            None => {
                plain.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&plain).into_owned()
}

/// Windows does not tell the folder of another process, only its command and when it began.
#[cfg(windows)]
fn running() -> Option<Vec<Running>> {
    const SCRIPT: &str = "[Console]::OutputEncoding=[Text.Encoding]::UTF8;\
        Get-CimInstance Win32_Process -Filter \"Name='git.exe'\" | \
        ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId) \
        $([int]((Get-Date) - $_.CreationDate).TotalSeconds) $($_.CommandLine)\" }; 'done'";
    let text = ask(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", SCRIPT],
    )?;
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    // Without the last word the script did not run to its end
    let (last, lines) = lines.split_last()?;
    if *last != "done" {
        return None;
    }
    let parse = |line: &&str| {
        let mut fields = line.splitn(4, ' ');
        Some(Running {
            pid: fields.next()?.parse().ok()?,
            parent: fields.next()?.parse().ok()?,
            age: fields.next()?.parse().ok().map(Duration::from_secs),
            command: fields.next().unwrap_or_default().to_owned(),
            folder: None,
        })
    };
    Some(lines.iter().filter_map(parse).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn process(command: &str, folder: Option<&str>) -> Running {
        Running {
            pid: 7,
            parent: 1,
            command: command.into(),
            folder: folder.map(PathBuf::from),
            age: None,
        }
    }

    fn judged(running: Vec<Running>, age: u64) -> LockState {
        verdict(
            Some(running),
            &[PathBuf::from("/work/app")],
            Duration::from_secs(age),
        )
        .0
    }

    #[test]
    fn only_a_process_in_this_repository_counts() {
        assert_eq!(judged(vec![], 60), LockState::LeftOver);
        assert_eq!(judged(vec![], 2), LockState::Fresh);
        let here = || process("git commit", Some("/work/app/src"));
        assert_eq!(judged(vec![here()], 60), LockState::InUse);
        assert_eq!(judged(vec![here()], 2), LockState::InUse);
        let named = process("git -C /work/app commit", Some("/"));
        assert_eq!(judged(vec![named], 60), LockState::InUse);
        let other = process("git commit", Some("/work/application"));
        assert_eq!(judged(vec![other], 60), LockState::LeftOver);
        let nowhere = process("git commit", None);
        assert_eq!(judged(vec![nowhere.clone()], 60), LockState::Unclear);
        // One that began after the lock was made cannot have made it
        let running = |seconds| Running {
            age: Some(Duration::from_secs(seconds)),
            ..nowhere.clone()
        };
        assert_eq!(judged(vec![running(20)], 60), LockState::LeftOver);
        assert_eq!(judged(vec![running(58)], 60), LockState::Unclear);
        assert_eq!(judged(vec![running(90)], 60), LockState::Unclear);
        assert_eq!(verdict(None, &[], Duration::from_secs(60)).0, LockState::Unclear);
    }

    #[test]
    fn helpers_that_never_lock_do_not_count() {
        for command in [
            "git cat-file --batch",
            "/usr/bin/git -c core.quotePath=false --no-pager cat-file --batch",
            "/A B/git fsmonitor--daemon run",
            "\"C:\\Program Files\\Git\\cmd\\git.exe\" -c a=b log -z",
        ] {
            assert_eq!(
                judged(vec![process(command, Some("/work/app"))], 60),
                LockState::LeftOver
            );
        }
        for command in ["git rebase main", "git -c a=b commit -m log", "git"] {
            assert!(!is_harmless(command), "{command}");
        }
    }

    #[test]
    fn own_processes_are_told_apart_through_a_wrapper() {
        let me = std::process::id();
        let git = |pid, parent| Running {
            pid,
            parent,
            ..process("git status", Some("/work/app"))
        };
        // Listed in any order
        assert_eq!(judged(vec![git(3, 2), git(2, me)], 60), LockState::LeftOver);
        assert_eq!(judged(vec![git(3, 9), git(2, me)], 60), LockState::InUse);
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_is_recognized_however_it_is_written() {
        let named = process("git -C \"c:/Work/App\" commit", None);
        let folders = [PathBuf::from("C:\\work\\app")];
        let state = verdict(Some(vec![named]), &folders, Duration::from_secs(60)).0;
        assert_eq!(state, LockState::InUse);
    }

    #[cfg(unix)]
    #[test]
    fn finds_git_in_the_list_of_processes() {
        let text = "  12   1 /usr/bin/git commit -m x\n 13 12 /A B/libexec/git-core/git merge\n\
             14 1 vim /home/git\n 15 1 gitk\n 16 1 git-lfs filter-process\n 17 1 less -R git\n";
        let ids: Vec<u32> = parse_ps(text).iter().map(|process| process.pid).collect();
        assert!([12, 13, 16].iter().all(|id| ids.contains(id)), "{ids:?}");
        assert!(![15, 17].iter().any(|id| ids.contains(id)), "{ids:?}");
        assert!(running().is_some());
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn folders_are_read_whatever_their_name() {
        let folders = parse_lsof("p7\nfcwd\nn/a/\\xe4\\xbb\\x93 b\np8\nfcwd\nn/库\n");
        assert_eq!(folders[&7], PathBuf::from("/a/仓 b"));
        assert_eq!(folders[&8], PathBuf::from("/库"));
    }

    #[test]
    fn a_lock_left_behind_is_recognized_and_removed() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let lock = repo.path().join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        repo.write("a", "2");
        let error = repo.repo.stage(&["a".into()]).unwrap_err();
        assert_eq!(error.code, ErrorCode::Locked);
        let touch = |time: SystemTime| {
            let file = fs::File::options().write(true).open(&lock).unwrap();
            file.set_modified(time).unwrap();
        };
        // On a slow machine the lines above take longer than a lock counts as fresh
        touch(SystemTime::now() + Duration::from_secs(600));
        let fresh = repo.repo.lock_file(Some(&error)).unwrap().unwrap();
        assert_eq!(fresh.state, LockState::Fresh);
        assert_eq!(
            repo.repo.remove_lock(&fresh, true).unwrap_err().code,
            ErrorCode::Locked
        );
        assert!(lock.exists());

        touch(SystemTime::now() - Duration::from_secs(3600));
        // It is another one now, or so it looks
        assert_eq!(
            repo.repo.remove_lock(&fresh, false).unwrap_err().code,
            ErrorCode::Locked
        );
        let seen = repo.repo.lock_file(Some(&error)).unwrap().unwrap();
        assert_eq!(seen.state, LockState::LeftOver, "{seen:?}");
        assert!(seen.age >= 3600);
        repo.repo.remove_lock(&seen, true).unwrap();
        assert!(!lock.exists());
        assert_eq!(repo.repo.lock_file(Some(&error)).unwrap(), None);
        repo.repo.stage(&["a".into()]).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_running_process_is_noticed() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let lock = repo.path().join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let file = fs::File::options().write(true).open(&lock).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        // Waits for input, below a shell so that it does not belong to this process
        let mut shell = Command::new("sh")
            .args(["-c", "git hash-object --stdin; true"])
            .current_dir(repo.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut state = None;
        for _ in 0..50 {
            state = repo.repo.lock_file(None).unwrap().map(|lock| lock.state);
            if state == Some(LockState::InUse) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let seen = repo.repo.lock_file(None).unwrap().unwrap();
        let refused = repo.repo.remove_lock(&seen, true).unwrap_err();
        drop(shell.stdin.take());
        shell.wait().unwrap();
        assert_eq!(state, Some(LockState::InUse));
        assert_eq!(refused.code, ErrorCode::Locked);
        assert!(lock.exists());
    }

    #[cfg(windows)]
    #[test]
    fn what_windows_tells_about_a_lock() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let lock = repo.path().join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let file = fs::File::options().write(true).open(&lock).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        // A program that has the file open needs no further proof
        assert_eq!(
            repo.repo.lock_file(None).unwrap().unwrap().state,
            LockState::InUse
        );
        drop(file);
        // Below another program, so that it does not belong to this process
        let start = |options: &[&str]| {
            Command::new("cmd")
                .args(["/c", "git"])
                .args(options)
                .args(["hash-object", "--stdin"])
                .current_dir(repo.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        let made = |seconds: u64| {
            let file = fs::File::options().write(true).open(&lock).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
                .unwrap();
            drop(file);
            repo.repo.lock_file(None).unwrap().unwrap()
        };
        let mut shell = start(&[]);
        std::thread::sleep(Duration::from_secs(40));
        let unclear = made(15);
        assert!(
            unclear
                .commands
                .iter()
                .any(|command| command.contains("hash-object"))
        );
        assert_eq!(unclear.state, LockState::Unclear);
        assert!(repo.repo.remove_lock(&unclear, false).is_err() && lock.exists());
        drop(shell.stdin.take());
        shell.wait().unwrap();

        let root = repo.path().to_string_lossy().into_owned();
        let mut shell = start(&["-C", &root]);
        std::thread::sleep(Duration::from_secs(5));
        let used = made(3600);
        assert_eq!(used.state, LockState::InUse, "{used:?}");
        assert!(repo.repo.remove_lock(&used, true).is_err() && lock.exists());
        drop(shell.stdin.take());
        shell.wait().unwrap();
        // Processes of other tests are younger than this lock
        let old = made(24 * 3600);
        assert_eq!(old.state, LockState::LeftOver, "{old:?}");
        repo.repo.remove_lock(&old, false).unwrap();
        assert!(!lock.exists());
    }

    #[test]
    fn other_errors_and_other_places_are_none_of_its_business() {
        let repo = TestRepo::new();
        let locked = |text: &str| GitError::new(ErrorCode::Locked, text);
        let busy = locked("another GitXium process is still changing this repository");
        assert_eq!(repo.repo.lock_file(Some(&busy)).unwrap(), None);
        let outside = repo.sibling("x.lock");
        fs::write(&outside, "").unwrap();
        let text = format!("Unable to create '{}': File exists.", outside.display());
        assert_eq!(repo.repo.lock_file(Some(&locked(&text))).unwrap(), None);
        let head = repo.path().join(".git/HEAD.lock");
        fs::write(&head, "").unwrap();
        let text = format!("fatal: Unable to create '{}': File exists.", head.display());
        assert_eq!(GitError::from_output("x", &text).code, ErrorCode::Locked);
        let found = repo.repo.lock_file(Some(&locked(&text))).unwrap().unwrap();
        assert!(found.path.ends_with("HEAD.lock"));
    }
}
