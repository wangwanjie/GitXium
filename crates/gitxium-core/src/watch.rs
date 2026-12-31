//! Watches a repository so the UI reflects changes made by the terminal or agents.

use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    thread,
    time::{Duration, Instant},
};

use notify::{
    Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher as _,
    event::ModifyKind,
};

use crate::{
    error::{ErrorCode, GitError, Result},
    repo::Repository,
};

/// Reports once nothing has happened for this long.
const QUIET: Duration = Duration::from_millis(150);
/// Reports at the latest after this long, so continuous writes such as a build still show up.
const MAX_DELAY: Duration = Duration::from_millis(600);
/// With more changed paths than this, asking git which ones are ignored costs more than a refresh.
const MAX_PATHS: usize = 20_000;

/// What changed, so the UI refreshes only the affected parts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepoChange {
    /// Worktree or index.
    pub files: bool,
    /// Refs, HEAD or stashes.
    pub refs: bool,
    /// Operation journal.
    pub journal: bool,
}

impl RepoChange {
    const ALL: Self = Self {
        files: true,
        refs: true,
        journal: true,
    };

    /// Both changes in one.
    pub fn and(self, other: Self) -> Self {
        Self {
            files: self.files || other.files,
            refs: self.refs || other.refs,
            journal: self.journal || other.journal,
        }
    }

    fn is_empty(self) -> bool {
        self == Self::default()
    }
}

/// Stops watching when dropped.
pub struct Watcher {
    stopped: Arc<AtomicBool>,
    // Dropping it closes the channel, which ends the background thread
    _watcher: RecommendedWatcher,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

/// Starts watching. The callback runs on a background thread, debounced by about 150 ms, and ignored files are skipped.
///
/// Reading the repository from the callback is safe: read commands neither write files nor take locks, and events
/// that only concern access times, lock files or objects are dropped.
pub fn watch(repo: &Repository, on_change: impl Fn(RepoChange) + Send + 'static) -> Result<Watcher> {
    let layout = Layout::new(repo)?;
    let (sender, receiver) = channel();
    let config = Config::default()
        .with_event_kinds(EventKindMask::CORE)
        .with_follow_symlinks(false);
    let mut watcher = RecommendedWatcher::new(
        move |event| {
            // Fails only when the watcher is being dropped
            let _ = sender.send(event);
        },
        config,
    )
    .map_err(watch_error)?;
    for path in layout.watched() {
        watcher
            .watch(path, RecursiveMode::Recursive)
            .map_err(watch_error)?;
    }
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = stopped.clone();
    let repo = repo.clone();
    thread::Builder::new()
        .name("gitxium-watch".into())
        .spawn(move || {
            while let Some(batch) = next_batch(&receiver) {
                let change = batch.classify(&layout, &repo);
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                if !change.is_empty() {
                    on_change(change);
                }
            }
        })?;
    Ok(Watcher {
        stopped,
        _watcher: watcher,
    })
}

fn watch_error(error: notify::Error) -> GitError {
    /// "Too many open files"; on Linux also the answer when a user has too many watching programs or repositories.
    const TOO_MANY: i32 = 24;
    let hint = match &error.kind {
        notify::ErrorKind::MaxFilesWatch => {
            "Raise the system limit fs.inotify.max_user_watches, then reopen the repository."
        }
        notify::ErrorKind::Io(cause)
            if cfg!(target_os = "linux") && cause.raw_os_error() == Some(TOO_MANY) =>
        {
            "Close some repositories or raise the system limit fs.inotify.max_user_instances, then reopen this one."
        }
        _ => "Automatic refresh is unavailable; refresh manually.",
    };
    GitError::new(ErrorCode::Io, format!("cannot watch the repository: {error}")).with_hint(hint)
}

/// Events collected during one debounce window.
#[derive(Default)]
struct Batch {
    paths: HashSet<PathBuf>,
    /// The system dropped events, so anything may have changed.
    overflow: bool,
}

impl Batch {
    fn add(&mut self, event: notify::Result<Event>) {
        let Ok(event) = event else {
            self.overflow = true;
            return;
        };
        if event.need_rescan() || self.paths.len() > MAX_PATHS {
            self.overflow = true;
            return;
        }
        let modified = matches!(
            event.kind,
            EventKind::Modify(ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_))
        );
        for path in event.paths {
            // A folder counts as modified whenever something inside it changes, which is reported separately
            if !(modified && path.is_dir()) {
                self.paths.insert(path);
            }
        }
    }

    fn classify(self, layout: &Layout, repo: &Repository) -> RepoChange {
        if self.overflow {
            return RepoChange::ALL;
        }
        let mut change = RepoChange::default();
        let mut worktree = vec![];
        for path in &self.paths {
            match layout.locate(path) {
                Location::Git(relative) => classify_git_path(relative, &mut change),
                Location::Worktree(relative) => worktree.push(relative),
                Location::Outside => {}
            }
        }
        if !change.files && !worktree.is_empty() {
            change.files = !all_ignored(repo, &worktree);
        }
        change
    }
}

/// Waits for changes to settle; `None` when the watcher is gone.
fn next_batch(receiver: &Receiver<notify::Result<Event>>) -> Option<Batch> {
    let mut batch = Batch::default();
    batch.add(receiver.recv().ok()?);
    let deadline = Instant::now() + MAX_DELAY;
    loop {
        let wait = QUIET.min(deadline.saturating_duration_since(Instant::now()));
        if wait.is_zero() {
            return Some(batch);
        }
        match receiver.recv_timeout(wait) {
            Ok(event) => batch.add(event),
            Err(RecvTimeoutError::Timeout) => return Some(batch),
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// Canonical locations, because the system reports paths with symbolic links resolved.
struct Layout {
    root: Option<PathBuf>,
    git_dir: PathBuf,
    common_dir: PathBuf,
}

enum Location<'a> {
    Git(&'a Path),
    Worktree(&'a Path),
    Outside,
}

impl Layout {
    fn new(repo: &Repository) -> Result<Self> {
        Ok(Self {
            root: if repo.is_bare() {
                None
            } else {
                Some(repo.root().canonicalize()?)
            },
            git_dir: repo.git_dir().canonicalize()?,
            common_dir: repo.common_dir().canonicalize()?,
        })
    }

    /// The fewest folders that cover everything; linked worktrees and submodules keep their git directory elsewhere.
    fn watched(&self) -> Vec<&Path> {
        let mut paths: Vec<&Path> = vec![];
        for path in self.root.iter().chain([&self.common_dir, &self.git_dir]) {
            if !paths.iter().any(|covered| path.starts_with(covered)) {
                paths.push(path);
            }
        }
        paths
    }

    fn locate<'a>(&self, path: &'a Path) -> Location<'a> {
        // The git directory of a linked worktree lies inside the common one, so it goes first
        for dir in [&self.git_dir, &self.common_dir] {
            if let Ok(relative) = path.strip_prefix(dir) {
                return Location::Git(relative);
            }
        }
        let Some(relative) = self
            .root
            .as_ref()
            .and_then(|root| path.strip_prefix(root).ok())
            .filter(|relative| !relative.as_os_str().is_empty())
        else {
            return Location::Outside;
        };
        Location::Worktree(relative)
    }
}

/// Only known files count: git and its helpers constantly write others, such as objects, logs and caches.
fn classify_git_path(relative: &Path, change: &mut RepoChange) {
    let names: Vec<_> = relative
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    if names.last().is_some_and(|name| name.ends_with(".lock")) {
        return;
    }
    match names.as_slice() {
        // inotify misses files written right after their folder is created, so the new folder counts as well
        ["gitxium"] | ["gitxium", "journal.jsonl"] => change.journal = true,
        // Snapshots are announced by the journal
        ["refs", "gitxium", ..] => {}
        // `config` holds remotes and upstreams; the stash log changes when an older stash is dropped
        [
            "HEAD" | "packed-refs" | "config" | "config.worktree" | "refs" | "reftable" | "shallow",
            ..,
        ]
        | ["logs", "refs", "stash"]
        // A push whose result is unknown shows with the state of the branches
        | ["gitxium", "pushes.json"]
        | ["worktrees", _]
        | ["worktrees", _, "HEAD"] => change.refs = true,
        [
            "index" | "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD" | "BISECT_LOG" | "rebase-merge"
            | "rebase-apply" | "sequencer",
            ..,
        ]
        | ["info", "exclude" | "attributes" | "sparse-checkout"] => change.files = true,
        // A submodule that checks out another commit is a change in this worktree
        ["modules", .., "HEAD"] => change.files = true,
        ["modules", rest @ ..] if rest.contains(&"refs") => change.files = true,
        _ => {}
    }
}

fn all_ignored(repo: &Repository, paths: &[&Path]) -> bool {
    let mut input = Vec::new();
    let mut asked = 0;
    for path in paths {
        let names: Vec<_> = path.iter().map(|name| name.to_string_lossy()).collect();
        // Git directories of nested repositories: only a new HEAD can matter to the outer one
        if let Some(git) = names.iter().position(|name| name == ".git") {
            if names[git + 1..] == ["HEAD"] {
                return false;
            }
            continue;
        }
        input.extend_from_slice(names.join("/").as_bytes());
        input.push(0);
        asked += 1;
    }
    if asked == 0 {
        return true;
    }
    // Tracked files are never reported as ignored, even when a pattern matches them
    let output = repo
        .git()
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(input)
        .output();
    match output {
        // An unnecessary refresh is better than a missed one
        Ok(output) if output.code == 0 => memchr::memchr_iter(0, &output.stdout).count() >= asked,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        history::HistoryQuery,
        model::{DiffOptions, DiffSource},
        runner::Cancel,
        testing::TestRepo,
    };

    struct Probe {
        receiver: Receiver<RepoChange>,
        _watcher: Watcher,
    }

    impl Probe {
        fn new(repo: &Repository) -> Self {
            let (sender, receiver) = channel();
            let watcher = watch(repo, move |change| {
                let _ = sender.send(change);
            })
            .unwrap();
            let probe = Self {
                receiver,
                _watcher: watcher,
            };
            // The system may still deliver events from before the watcher started
            probe.settle();
            probe
        }

        /// Waits until earlier changes are no longer being reported.
        fn settle(&self) {
            while self.collect(Duration::from_millis(900)) != RepoChange::default() {}
        }

        /// Merges everything reported within the given time.
        fn collect(&self, time: Duration) -> RepoChange {
            let deadline = Instant::now() + time;
            let mut all = RepoChange::default();
            while let Ok(change) = self
                .receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                all.files |= change.files;
                all.refs |= change.refs;
                all.journal |= change.journal;
            }
            all
        }

        /// Waits until the expected parts were reported; generous, since loaded machines deliver late.
        fn expect(&self, done: impl Fn(RepoChange) -> bool) -> RepoChange {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut all = RepoChange::default();
            while !done(all) {
                assert!(Instant::now() < deadline, "only saw {all:?}");
                let change = self.collect(Duration::from_millis(200));
                all.files |= change.files;
                all.refs |= change.refs;
                all.journal |= change.journal;
            }
            all
        }

        fn expect_silence(&self) {
            assert_eq!(self.collect(Duration::from_millis(1200)), RepoChange::default());
        }
    }

    #[test]
    fn tells_files_from_refs_and_journal() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let probe = Probe::new(&repo.repo);
        repo.write("dir/新文件", "x");
        let change = probe.expect(|change| change.files);
        assert!(!change.refs && !change.journal);
        probe.settle();
        repo.git(&["update-ref", "refs/heads/topic", "HEAD"]);
        let change = probe.expect(|change| change.refs);
        assert!(!change.files && !change.journal);
        probe.settle();
        repo.write(".git/gitxium/journal.jsonl", "{}\n");
        let change = probe.expect(|change| change.journal);
        assert!(!change.files && !change.refs);
    }

    #[test]
    fn ignored_files_and_reads_stay_silent() {
        let repo = TestRepo::new();
        repo.commit(".gitignore", "target/\n*.log\n", "one");
        repo.commit("a", "1\n", "two");
        repo.write("target/keep", "");
        repo.write("a", "2\n");
        let probe = Probe::new(&repo.repo);
        repo.write("target/debug/out", "x");
        repo.write("x.log", "x");
        probe.expect_silence();
        repo.repo.status().unwrap();
        for source in [DiffSource::Unstaged, DiffSource::Staged, DiffSource::Worktree] {
            repo.repo.diff(&source, DiffOptions::default()).unwrap();
            repo.repo.changed_files(&source).unwrap();
        }
        repo.repo.blame("a", None).unwrap();
        repo.repo.commit_detail("HEAD").unwrap();
        repo.repo
            .history(&HistoryQuery::default(), &Cancel::new(), &mut |_| true)
            .unwrap();
        probe.expect_silence();
    }

    #[test]
    fn linked_worktree_sees_shared_refs() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let path = repo.sibling("linked");
        repo.git(&["worktree", "add", "-q", "-b", "topic", &path.to_string_lossy()]);
        let probe = Probe::new(&Repository::open(&path).unwrap());
        repo.git(&["branch", "another"]);
        probe.expect(|change| change.refs);
        std::fs::write(path.join("new"), "x").unwrap();
        probe.expect(|change| change.files);
    }

    #[test]
    fn dropping_stops_the_callbacks() {
        let repo = TestRepo::new();
        let Probe { receiver, _watcher } = Probe::new(&repo.repo);
        drop(_watcher);
        repo.write("a", "1");
        // The background thread drops its sender when it ends
        let end = receiver.recv_timeout(Duration::from_secs(10));
        assert_eq!(end, Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn classifies_git_paths() {
        let classify = |path: &str| {
            let mut change = RepoChange::default();
            classify_git_path(Path::new(path), &mut change);
            (change.files, change.refs, change.journal)
        };
        for path in [
            "HEAD",
            "refs/heads/a/b",
            "packed-refs",
            "refs/stash",
            "logs/refs/stash",
            "config",
        ] {
            assert_eq!(classify(path), (false, true, false), "{path}");
        }
        for path in [
            "index",
            "MERGE_HEAD",
            "rebase-merge/done",
            "info/exclude",
            "modules/x/HEAD",
        ] {
            assert_eq!(classify(path), (true, false, false), "{path}");
        }
        for path in ["gitxium", "gitxium/journal.jsonl"] {
            assert_eq!(classify(path), (false, false, true), "{path}");
        }
        for path in [
            "index.lock",
            "refs/heads/main.lock",
            "objects/ab/cd",
            "logs/HEAD",
            "refs/gitxium/snapshots/1",
            "FETCH_HEAD",
            "fsmonitor--daemon/cookies/1",
            "gitxium/tmp",
        ] {
            assert_eq!(classify(path), (false, false, false), "{path}");
        }
    }

    #[test]
    fn a_dropped_watcher_is_given_back_to_the_system() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        // More than Linux allows one user at a time
        for round in 0..150 {
            let watcher = watch(&repo.repo, |_| {});
            assert!(watcher.is_ok(), "round {round}: {:?}", watcher.err());
        }
    }
}
