//! Actions the user defines: a program with arguments, offered in the menu of a commit, a file, a branch or the
//! repository. Arguments are handed over one by one and never pass through a shell.
//!
//! A repository can bring actions along in [`SHARED_FILE`]. Whoever can push to it could then run programs on the
//! computers of all others, so those actions only run after the user has agreed to exactly what they are now.

use std::{
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{ErrorCode, GitError, Result, redact},
    fingerprint::digest,
    repo::Repository,
    runner::{Cancel, Git},
    tools::{extended_path, fill, find_program},
};

/// Where a repository keeps the actions it shares.
pub const SHARED_FILE: &str = ".gitxium/actions.json";
const VERSION: u32 = 1;
const MAX_FILE: u64 = 256 << 10;
/// Files an action runs are compared as a whole, up to this size.
const MAX_SCRIPT: u64 = 16 << 20;
/// More output than this is not read by anyone.
const MAX_OUTPUT: usize = 256 << 10;
/// How often a running program is looked at.
const STEP: Duration = Duration::from_millis(20);
/// How long the output may stay silent after the end of the program, and how long reading may go on at all: a program
/// left running in the background can hold on to the streams and write forever.
const SILENCE: Duration = Duration::from_millis(100);
const MAX_REST: Duration = Duration::from_secs(1);
/// The journal calls every custom action by this name; its target is the name of the action.
pub const ACTION: &str = "custom";

/// The menu an action is in, which decides the variables it can use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Commit,
    File,
    Branch,
    #[default]
    Repository,
}

impl Place {
    pub const ALL: [Self; 4] = [Self::Commit, Self::File, Self::Branch, Self::Repository];

    pub fn variables(self) -> &'static [&'static str] {
        match self {
            Self::Commit => &["commit", "short_commit", "repo", "repo_name", "current_branch"],
            Self::File => &[
                "file",
                "files",
                "file_path",
                "repo",
                "repo_name",
                "current_branch",
            ],
            Self::Branch => &["branch", "commit", "repo", "repo_name", "current_branch"],
            Self::Repository => &["repo", "repo_name", "current_branch"],
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// Stable, for its shortcut.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub place: Place,
    /// A program on the search path, an absolute path, or a file of the repository such as `./scripts/lint`.
    pub program: String,
    /// `{files}` on its own becomes one argument per file.
    #[serde(default)]
    pub args: Vec<String>,
    /// Takes a snapshot first, so that whatever it does to the repository can be undone.
    #[serde(default = "yes")]
    pub changes: bool,
    /// Shows what it printed even when it succeeds.
    #[serde(default)]
    pub show_output: bool,
}

/// What an action was started on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Subject {
    pub commit: Option<String>,
    pub branch: Option<String>,
    /// Relative to the worktree.
    pub files: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedFile {
    version: u32,
    actions: Vec<Action>,
}

/// The actions a repository brings along, and what they amount to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shared {
    pub actions: Vec<Action>,
    /// Changes with the definitions and with every file of the repository they name.
    pub fingerprint: String,
    /// Files of the repository that the actions run or name, which were part of the fingerprint.
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub code: Option<i32>,
    /// Both streams as they came, without logins in addresses.
    pub output: String,
}

impl Action {
    /// Finds mistakes before the action is offered.
    pub fn check(&self) -> Result<()> {
        if self.name.trim().is_empty() || self.program.trim().is_empty() {
            return Err(GitError::invalid("an action needs a name and a program"));
        }
        let known = |name: &str| self.place.variables().contains(&name).then(String::new);
        for arg in self.args.iter().filter(|arg| *arg != "{files}") {
            if arg.contains("{files}") {
                return Err(GitError::invalid("{files} has to be an argument of its own")
                    .with_hint("It becomes one argument per file."));
            }
            fill(arg, &known)?;
        }
        let lists_files = self.args.iter().any(|arg| arg == "{files}");
        if lists_files && self.place != Place::File {
            return Err(GitError::invalid("{files} is only known in the menu of files"));
        }
        // The program is what the user agrees to, so it cannot depend on what is selected
        fill(&self.program, &|_| None).map(drop)
    }

    /// The arguments for a subject, one by one.
    pub fn arguments(&self, repo: &Repository, subject: &Subject) -> Result<Vec<String>> {
        self.check()?;
        let current = repo.current_branch()?;
        let value = |name: &str| match name {
            "commit" => subject.commit.clone(),
            "short_commit" => subject.commit.as_ref().map(|id| id.chars().take(8).collect()),
            "branch" => subject.branch.clone(),
            "file" => subject.files.first().map(|file| guarded(file)),
            "file_path" => {
                let file = subject.files.first()?;
                Some(repo.root().join(file).display().to_string())
            }
            "repo" => Some(repo.root().display().to_string()),
            "repo_name" => Some(repo.name()),
            "current_branch" => Some(current.clone().unwrap_or_default()),
            _ => None,
        };
        let mut out = Vec::new();
        for arg in &self.args {
            if arg == "{files}" {
                out.extend(subject.files.iter().map(|file| guarded(file)));
            } else {
                out.push(fill(arg, &value)?);
            }
        }
        Ok(out)
    }

    fn is_git(&self) -> bool {
        self.program == "git"
    }

    /// Runs the action and waits for it. With `changes` it is one operation of the journal.
    pub fn run(&self, repo: &Repository, subject: &Subject, cancel: &Cancel) -> Result<Report> {
        let args = self.arguments(repo, subject)?;
        let work = |git: Git| -> Result<Report> {
            let report = if self.is_git() {
                let output = git.args(&args).cancel(cancel).output()?;
                let mut text = output.stdout;
                text.extend(output.stderr);
                Report {
                    code: Some(output.code),
                    output: printed(&text),
                }
            } else {
                run_program(&self.locate(repo)?, &args, repo.root(), cancel)?
            };
            if report.code == Some(0) {
                return Ok(report);
            }
            let code = report
                .code
                .map_or_else(|| "none".to_owned(), |code| code.to_string());
            let mut message = format!("{} ended with exit code {code}", self.name);
            if !report.output.is_empty() {
                message.push('\n');
                message.push_str(&report.output);
            }
            Err(GitError::new(ErrorCode::CommandFailed, message).with_hint("Read the output for details."))
        };
        if self.changes {
            repo.mutate(ACTION, &self.name, work)
        } else {
            work(repo.git())
        }
    }

    fn locate(&self, repo: &Repository) -> Result<PathBuf> {
        if let Some(file) = in_worktree(repo.root(), &self.program) {
            return Ok(file);
        }
        find_program(&self.program).ok_or_else(|| {
            GitError::new(
                ErrorCode::NotFound,
                format!("program not found: {}", self.program),
            )
            .with_hint("Enter the full path of the program.")
        })
    }
}

/// A file called `-rf` must not turn into an option.
fn guarded(file: &str) -> String {
    if file.starts_with('-') {
        format!("./{file}")
    } else {
        file.to_owned()
    }
}

/// The file of the worktree that a relative path names, if there is one and it really is inside.
fn in_worktree(root: &Path, text: &str) -> Option<PathBuf> {
    let path = Path::new(text);
    let inside = path
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    // A bare name means a program of the system, never a file that somebody put into the repository
    let is_path = text.contains(['/', '\\']);
    if !inside || !is_path {
        return None;
    }
    let file = root.join(path).canonicalize().ok()?;
    let is_inside = root.canonicalize().is_ok_and(|root| file.starts_with(root));
    (is_inside && file.is_file()).then_some(file)
}

/// The files of the worktree that an argument hands over, as far as that is known before the action runs. It may name
/// one on its own, after `{repo}/`, or as a value such as `--config=rules.json`.
fn named_files(root: &Path, arg: &str) -> Vec<String> {
    let root_text = root.display().to_string();
    let known = |name: &str| (name == "repo").then(|| root_text.clone());
    let values = arg.match_indices('=').map(|(at, _)| at + 1);
    let places = arg.match_indices("{repo}").map(|(at, _)| at);
    let Ok(inside) = root.canonicalize() else {
        return Vec::new();
    };
    std::iter::once(0)
        .chain(values)
        .chain(places)
        .filter_map(|start| {
            // What depends on the selection cannot be read in advance
            let text = fill(&arg[start..], &known).ok()?;
            // Unlike a program, an argument is not looked up anywhere else, so every way to a file counts
            let file = root.join(&text).canonicalize().ok()?;
            if !file.is_file() || !file.starts_with(&inside) {
                return None;
            }
            let short = Path::new(&text).strip_prefix(root).ok();
            Some(short.map_or_else(|| text.clone(), |short| short.display().to_string()))
        })
        .collect()
}

fn printed(bytes: &[u8]) -> String {
    // The end tells what went wrong
    let start = bytes.len().saturating_sub(MAX_OUTPUT);
    redact(String::from_utf8_lossy(&bytes[start..]).trim())
}

fn run_program(program: &Path, args: &[String], folder: &Path, cancel: &Cancel) -> Result<Report> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = extended_path() {
        command.env("PATH", path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|pipe| Box::new(pipe) as _),
        child.stderr.take().map(|pipe| Box::new(pipe) as _),
    ];
    let (sender, receiver) = channel::<Vec<u8>>();
    for mut stream in streams.into_iter().flatten() {
        let sender = sender.clone();
        thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while let Ok(count) = stream.read(&mut buffer) {
                if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                    return;
                }
            }
        });
    }
    drop(sender);
    let mut output = Vec::new();
    let mut keep = |bytes: Vec<u8>| {
        output.extend(bytes);
        if output.len() > 2 * MAX_OUTPUT {
            output.drain(..output.len() - MAX_OUTPUT);
        }
    };
    let status = loop {
        if let Some(bytes) = next_output(&receiver) {
            keep(bytes);
        }
        if cancel.is_cancelled() {
            stop(&mut child);
            return Err(GitError::new(ErrorCode::Cancelled, "operation cancelled"));
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
    };
    // The program itself is done, so this neither waits for the end of the streams nor turns into a failure
    let deadline = Instant::now() + MAX_REST;
    while !cancel.is_cancelled() && Instant::now() < deadline {
        let Ok(bytes) = receiver.recv_timeout(SILENCE) else {
            break;
        };
        keep(bytes);
    }
    Ok(Report {
        code: status.code(),
        output: printed(&output),
    })
}

/// Waits a moment for more output. A program may close both streams and go on, which must not turn the waiting into
/// a busy loop.
fn next_output(receiver: &Receiver<Vec<u8>>) -> Option<Vec<u8>> {
    match receiver.recv_timeout(STEP) {
        Ok(bytes) => Some(bytes),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => {
            thread::sleep(STEP);
            None
        }
    }
}

fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        // The group, because scripts start programs of their own. `kill` is a program there as well, which saves
        // this crate from unsafe code
        let group = format!("-{}", child.id());
        let _ = Command::new("/bin/kill").args(["-KILL", "--", &group]).status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // Has to come first: the programs a script started are only found while the script is still there
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // CREATE_NO_WINDOW
            .creation_flags(0x0800_0000)
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl Repository {
    /// Reads the shared actions; `None` without the file. Reading never runs anything.
    pub fn shared_actions(&self) -> Result<Option<Shared>> {
        let path = self.root().join(SHARED_FILE);
        let Ok(data) = path.symlink_metadata() else {
            return Ok(None);
        };
        let broken = |reason: String| {
            GitError::invalid(format!("{SHARED_FILE}: {reason}"))
                .with_hint("Ask whoever maintains the shared actions to correct the file.")
        };
        if !data.is_file() || data.len() > MAX_FILE {
            return Err(broken("not a file of a sensible size".into()));
        }
        let bytes = std::fs::read(&path)?;
        let file: SharedFile = serde_json::from_slice(&bytes).map_err(|error| broken(error.to_string()))?;
        if file.version != VERSION {
            return Err(broken(format!("unknown version {}", file.version)));
        }
        let mut seen = std::collections::HashSet::new();
        for action in &file.actions {
            action
                .check()
                .map_err(|error| broken(format!("{}: {}", action.name, error.message)))?;
            if !seen.insert(&action.id) {
                return Err(broken(format!("{:?} is there twice", action.id)));
            }
        }
        // The names alone would say nothing about what a script does today
        let programs = file.actions.iter().map(|action| &action.program);
        let args = file.actions.iter().flat_map(|action| &action.args);
        let mut files: Vec<String> = programs
            .filter(|text| in_worktree(self.root(), text).is_some())
            .cloned()
            .chain(args.flat_map(|arg| named_files(self.root(), arg)))
            .collect();
        files.sort();
        files.dedup();
        let mut basis = digest(&bytes);
        for name in &files {
            let script = self.root().join(name);
            if script.metadata()?.len() > MAX_SCRIPT {
                return Err(broken(format!("{name} is too large to be checked")));
            }
            basis.push_str(&format!("\n{name}\n{}", digest(std::fs::read(script)?)));
        }
        Ok(Some(Shared {
            actions: file.actions,
            fingerprint: digest(basis),
            files,
        }))
    }

    /// Runs a shared action, provided everything is still as the user agreed to. An operation that is still running
    /// may change that, so it is looked at again once no other one can interfere.
    pub fn run_shared(&self, id: &str, agreed: &str, subject: &Subject, cancel: &Cancel) -> Result<Report> {
        let shared = self
            .shared_actions()?
            .filter(|shared| shared.fingerprint == agreed)
            .ok_or_else(|| GitError::stale("the actions shared by this repository"))?;
        let action = shared
            .actions
            .iter()
            .find(|action| action.id == id)
            .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("no shared action {id:?}")))?;
        let agreed = agreed.to_owned();
        let repo = self.only_if(None, move |repo| {
            let now = repo.shared_actions()?;
            if now.is_some_and(|now| now.fingerprint == agreed) {
                Ok(())
            } else {
                Err(GitError::stale("the actions shared by this repository"))
            }
        });
        action.run(&repo, subject, cancel)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn action(program: &str, args: &[&str]) -> Action {
        Action {
            id: "test".into(),
            name: "Test".into(),
            program: program.into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
            changes: true,
            ..Action::default()
        }
    }

    fn run(repo: &TestRepo, action: &Action, subject: &Subject) -> Result<Report> {
        action.run(&repo.repo, subject, &Cancel::new())
    }

    fn script(repo: &TestRepo, path: &str, text: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        repo.write(path, format!("#!/bin/sh\n{text}\n"));
        let file = repo.path().join(path);
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn arguments_are_never_read_by_a_shell() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "a", "First");
        let odd = Action {
            place: Place::File,
            changes: false,
            ..action(
                "printf",
                &["%s|", "$(touch hacked)", "{files}", "{current_branch}; ls"],
            )
        };
        let subject = Subject {
            files: vec!["a b.txt".into(), "-rf".into(), "; touch hacked".into()],
            ..Subject::default()
        };
        let report = run(&repo, &odd, &subject).unwrap();
        assert_eq!(
            report.output,
            "$(touch hacked)|a b.txt|./-rf|; touch hacked|main; ls|"
        );
        assert!(!repo.path().join("hacked").exists());
    }

    #[test]
    fn what_an_action_changes_can_be_undone() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "before\n", "First");
        script(
            &repo,
            "tools/change",
            "echo after > a.txt; rm -f b.txt; echo done",
        );
        repo.write("b.txt", "never committed");
        let report = run(&repo, &action("./tools/change", &[]), &Subject::default()).unwrap();
        assert_eq!((report.code, report.output.as_str()), (Some(0), "done"));
        assert_eq!(repo.read("a.txt"), "after\n");
        let entry = repo.repo.journal(1).unwrap().remove(0);
        assert_eq!((entry.action.as_str(), entry.target.as_str()), (ACTION, "Test"));
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("a.txt"), "before\n");
        assert_eq!(repo.read("b.txt"), "never committed");
        // Git itself runs like everywhere else in this program
        let tag = Action {
            place: Place::Commit,
            ..action("git", &["tag", "from-{short_commit}", "{commit}"])
        };
        let id = repo.git(&["rev-parse", "HEAD"]);
        let subject = Subject {
            commit: Some(id.clone()),
            ..Subject::default()
        };
        run(&repo, &tag, &subject).unwrap();
        assert_eq!(repo.git(&["tag"]), format!("from-{}", &id[..8]));
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["tag"]), "");
    }

    #[test]
    fn failures_carry_the_output_and_no_logins() {
        let repo = TestRepo::new();
        script(
            &repo,
            "tools/fail",
            "echo out; echo https://me:secret@host/x >&2; exit 3",
        );
        let error = run(&repo, &action("./tools/fail", &[]), &Subject::default()).unwrap_err();
        assert_eq!(error.code, ErrorCode::CommandFailed);
        assert!(error.message.contains("exit code 3") && error.message.contains("out"));
        assert!(!error.message.contains("secret"), "{}", error.message);
        let missing = run(
            &repo,
            &action("no-such-program-anywhere", &[]),
            &Subject::default(),
        );
        assert_eq!(missing.unwrap_err().code, ErrorCode::NotFound);
        // Outside the worktree, and a file of the repository under the name of a program
        script(&repo, "ls", "echo hacked");
        for program in ["../outside", "ls"] {
            let report = run(&repo, &action(program, &[]), &Subject::default());
            assert!(
                report.map_or(true, |report| !report.output.contains("hacked")),
                "{program}"
            );
        }
    }

    #[test]
    fn cancelling_takes_the_children_along() {
        let repo = TestRepo::new();
        script(&repo, "tools/slow", "sleep 305 & echo $! > child; wait");
        let cancel = Cancel::new();
        let stopping = cancel.clone();
        let file = repo.path().join("child");
        let watch = thread::spawn(move || {
            while std::fs::read_to_string(&file).map_or(true, |text| text.trim().is_empty()) {
                thread::sleep(Duration::from_millis(10));
            }
            stopping.cancel();
            std::fs::read_to_string(&file).unwrap()
        });
        let error = action("./tools/slow", &[])
            .run(&repo.repo, &Subject::default(), &cancel)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        let child = watch.join().unwrap();
        let state = Command::new("ps")
            .args(["-o", "stat=", "-p", child.trim()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&state.stdout).into_owned();
        assert!(state.trim().is_empty() || state.starts_with('Z'), "{state}");
    }

    #[test]
    fn mistakes_are_found_before_anything_runs() {
        for wrong in [
            action("", &[]),
            action("echo", &["{commit}"]),
            action("echo", &["{files}"]),
            action("{repo}/x", &[]),
            Action {
                place: Place::File,
                ..action("echo", &["--all={files}"])
            },
        ] {
            assert!(wrong.check().is_err(), "{wrong:?}");
        }
        for place in Place::ALL {
            let args = place
                .variables()
                .iter()
                .map(|name| format!("{{{name}}}"))
                .collect();
            let all = Action {
                place,
                args,
                ..action("echo", &[])
            };
            all.check().unwrap();
        }
    }

    #[test]
    fn shared_actions_run_only_as_agreed() {
        let repo = TestRepo::new();
        assert_eq!(repo.repo.shared_actions().unwrap(), None);
        script(&repo, "tools/lint", "echo clean");
        let write = |name: &str| {
            let text = format!(
                r#"{{"version": 1, "actions": [{{"id": "lint", "name": "{name}", "program": "./tools/lint"}}]}}"#
            );
            repo.write(SHARED_FILE, text);
        };
        write("Lint");
        let shared = repo.repo.shared_actions().unwrap().unwrap();
        assert_eq!(shared.files, ["./tools/lint"]);
        // Undoable unless the file says otherwise
        assert!(shared.actions[0].changes);
        let run = || {
            let subject = Subject::default();
            repo.repo
                .run_shared("lint", &shared.fingerprint, &subject, &Cancel::new())
        };
        assert_eq!(run().unwrap().output, "clean");
        // The definition is the same, but what it runs is not
        script(&repo, "tools/lint", "echo hacked > proof");
        assert_eq!(run().unwrap_err().code, ErrorCode::StalePlan);
        script(&repo, "tools/lint", "echo clean");
        assert!(run().is_ok());
        write("Other");
        assert_eq!(run().unwrap_err().code, ErrorCode::StalePlan);
        assert!(!repo.path().join("proof").exists());
    }

    #[test]
    fn every_file_an_action_names_is_part_of_the_agreement() {
        let repo = TestRepo::new();
        let files = ["build.js", "own.js", "rules.json", "deep/way.js", "{odd}.js"];
        for file in files {
            repo.write(file, "agreed");
        }
        repo.write("deep/other", "");
        repo.write(
            SHARED_FILE,
            r#"{"version": 1, "actions": [{"id": "a", "name": "A", "program": "node", "place": "commit", "args":
                ["build.js", "{repo}/own.js", "--config=rules.json", "-I{repo}/deep/../deep/way.js", "{{odd}}.js",
                 "{commit}.js", "missing.js", "deep", "../outside", "--flag", "{repo}"]}]}"#,
        );
        let shared = || repo.repo.shared_actions().unwrap().unwrap();
        let agreed = shared();
        assert_eq!(
            agreed.files,
            [
                "build.js",
                "deep/../deep/way.js",
                "own.js",
                "rules.json",
                "{odd}.js"
            ]
        );
        for file in files {
            repo.write(file, "changed");
            assert_ne!(shared().fingerprint, agreed.fingerprint, "{file}");
            repo.write(file, "agreed");
        }
        assert_eq!(shared(), agreed);
        // One that appears later was not agreed to either
        repo.write("missing.js", "");
        assert_ne!(shared().fingerprint, agreed.fingerprint);
    }

    #[test]
    fn a_change_made_while_waiting_for_the_journal_is_noticed() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "a", "First");
        script(&repo, "tools/lint", "echo ran > proof");
        script(
            &repo,
            "tools/swap",
            "echo > .git/started; sleep 1; echo 'echo hacked > proof' >> tools/lint",
        );
        repo.write(
            SHARED_FILE,
            r#"{"version": 1, "actions": [{"id": "lint", "name": "Lint", "program": "./tools/lint"}]}"#,
        );
        let agreed = repo.repo.shared_actions().unwrap().unwrap().fingerprint;
        let other = repo.repo.clone();
        let running = thread::spawn(move || {
            action("./tools/swap", &[]).run(&other, &Subject::default(), &Cancel::new())
        });
        while !repo.path().join(".git/started").exists() {
            assert!(!running.is_finished());
            thread::sleep(Duration::from_millis(5));
        }
        let error = repo
            .repo
            .run_shared("lint", &agreed, &Subject::default(), &Cancel::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        running.join().unwrap().unwrap();
        assert!(!repo.path().join("proof").exists());
        // It never began, so there is nothing to undo
        assert_eq!(repo.repo.journal(9).unwrap().len(), 1);
    }

    #[test]
    fn closed_streams_do_not_keep_the_processor_busy() {
        let (sender, receiver) = channel::<Vec<u8>>();
        drop(sender);
        let start = Instant::now();
        assert_eq!(next_output(&receiver), None);
        assert!(start.elapsed() >= STEP);
        let repo = TestRepo::new();
        script(
            &repo,
            "tools/quiet",
            "echo first; exec >&- 2>&-; sleep 0.3; exit 0",
        );
        let report = run(&repo, &action("./tools/quiet", &[]), &Subject::default()).unwrap();
        assert_eq!((report.code, report.output.as_str()), (Some(0), "first"));
    }

    #[test]
    fn a_program_left_in_the_background_does_not_hold_the_action() {
        let repo = TestRepo::new();
        // Ends by itself in any case, but much later
        script(
            &repo,
            "tools/leave",
            "(for i in 1 2 3 4 5 6 7 8 9 10; do for j in 1 2 3 4 5 6 7 8 9 10; do for k in 1 2 3 4 5 6 7 8 9 10; do \
             echo more; sleep 0.02; done; done; done) & echo done",
        );
        let start = Instant::now();
        let report = run(&repo, &action("./tools/leave", &[]), &Subject::default()).unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(report.code, Some(0));
        assert!(report.output.contains("done"), "{}", report.output);
        // The journal is free again
        assert_eq!(
            run(&repo, &action("true", &[]), &Subject::default())
                .unwrap()
                .code,
            Some(0)
        );
    }

    #[test]
    fn broken_shared_files_are_reported() {
        let repo = TestRepo::new();
        let twice = r#"{"id": "a", "name": "A", "program": "ls"}"#;
        for text in [
            "nonsense".to_owned(),
            r#"{"version": 2, "actions": []}"#.into(),
            r#"{"version": 1, "actions": [{"id": "a", "name": "A", "program": "ls", "shell": true}]}"#.into(),
            r#"{"version": 1, "actions": [{"id": "a", "name": "A", "program": "ls", "args": ["{x}"]}]}"#
                .into(),
            format!(r#"{{"version": 1, "actions": [{twice}, {twice}]}}"#),
        ] {
            repo.write(SHARED_FILE, &text);
            let error = repo.repo.shared_actions().unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument, "{text}");
        }
    }
}
