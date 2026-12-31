//! Remotes and synchronization.

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    cloning::CloneOptions,
    error::{ErrorCode, GitError, HIDDEN_LOGIN, Result, redact},
    integrate::explain_fast_forward,
    model::Remote,
    repo::Repository,
    runner::{Cancel, Git},
};

/// Progress; `percent` is `None` when unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub stage: String,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PullMode {
    /// Fast-forward only; reports `NonFastForward` when branches diverged.
    #[default]
    FastForward,
    Merge,
    /// Always records a merge commit, even when moving forward would do.
    NoFastForward,
    Rebase,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PullOptions {
    pub mode: PullMode,
    /// Puts uncommitted changes aside meanwhile and brings them back afterwards.
    pub autostash: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TagFetch {
    /// Tags on the commits that are fetched, which is what Git does by itself.
    #[default]
    Auto,
    All,
    None,
}

#[derive(Debug, Clone, Default)]
pub struct FetchOptions {
    /// `None` fetches all remotes.
    pub remote: Option<String>,
    /// Keeps the local record of branches that were deleted on the remote.
    pub keep_deleted: bool,
    pub tags: TagFetch,
}

#[derive(Debug, Clone, Default)]
pub struct PushOptions {
    /// When empty, pushes the current branch to its upstream; without one, pushes to the same name on the first remote and tracks it.
    pub remote: Option<String>,
    pub branch: Option<String>,
    /// Name of the branch on the remote. The branch tracks it afterwards, whatever it tracked before.
    pub destination: Option<String>,
    /// Uses `--force-with-lease`; unprotected force pushes are not offered.
    pub force: bool,
    /// Sends all tags along with the branch.
    pub tags: bool,
    /// Sends all tags and no branch; `branch` and `force` are ignored.
    pub tags_only: bool,
    /// Sends this one tag and nothing else; every other option except `remote` is ignored.
    pub tag: Option<String>,
    /// Sends exactly these local branches and tags, given by full name. Only `remote` counts besides; it is required.
    pub refs: Vec<String>,
}

/// How fetching one remote ended.
#[derive(Debug, Clone)]
pub struct FetchReport {
    pub remote: String,
    pub error: Option<GitError>,
}

pub(crate) type OnProgress<'a> = &'a mut (dyn FnMut(Progress) + Send);

/// Parses lines such as `Receiving objects:  45% (9/20)` and `remote: Enumerating objects: 5, done.`
fn parse_progress(line: &str) -> Option<Progress> {
    let line = line.strip_prefix("remote: ").unwrap_or(line).trim();
    let (stage, rest) = line.split_once(':')?;
    let rest = rest.trim_start();
    let percent = rest
        .split_once('%')
        .and_then(|(number, _)| number.trim().parse::<u8>().ok())
        .filter(|percent| *percent <= 100);
    let counting = rest.starts_with(|c: char| c.is_ascii_digit());
    // Other lines, such as `From https://host`, are messages rather than progress
    if percent.is_none() && !counting {
        return None;
    }
    Some(Progress {
        stage: stage.to_owned(),
        percent,
    })
}

pub(crate) fn run_network(git: Git, cancel: &Cancel, on_progress: OnProgress<'_>) -> Result<()> {
    git.cancel(cancel).run_with_progress(|line| {
        if let Some(progress) = parse_progress(line) {
            on_progress(progress);
        }
    })?;
    Ok(())
}

pub(crate) fn check_url(url: &str) -> Result<()> {
    if url.trim().is_empty() || url.starts_with('-') || url.contains(['\0', '\n']) {
        return Err(GitError::invalid(format!("invalid address: {:?}", redact(url)))
            .with_hint("Use an address such as https://host/project.git or git@host:project.git."));
    }
    Ok(())
}

/// Clones and opens a repository. On failure or cancellation, removes only directories created by this call.
pub fn clone(
    url: &str,
    path: &Path,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Result<Repository> {
    clone_with(url, path, &CloneOptions::default(), cancel, on_progress)
}

/// Like `clone`, for a part of the history or of the files.
pub fn clone_with(
    url: &str,
    path: &Path,
    options: &CloneOptions,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Result<Repository> {
    clone_as(url, path, options, None, cancel, on_progress)
}

/// Like `clone_with`, signing in with an account of the hosting platform.
pub fn clone_as(
    url: &str,
    path: &Path,
    options: &CloneOptions,
    login: Option<&crate::hosting::GitLogin>,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Result<Repository> {
    check_url(url)?;
    options.check()?;
    // Git runs without a working directory here, so a relative path must be fixed first
    let path = std::path::absolute(path)?;
    let existed = path.exists();
    if existed && (!path.is_dir() || fs::read_dir(&path)?.next().is_some()) {
        return Err(GitError::new(
            ErrorCode::AlreadyExists,
            format!("{} already exists and is not empty", path.display()),
        )
        .with_hint("Choose another folder."));
    }
    let created: Vec<PathBuf> = path
        .ancestors()
        .skip(1)
        .take_while(|parent| !parent.exists())
        .map(Path::to_owned)
        .collect();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let git = Git::bare()
        .writes()
        .args(["clone", "--progress"])
        .args(options.arguments())
        .args(["--", url])
        .arg(&path);
    let git = match login {
        Some(login) => login.apply(git),
        None => git,
    };
    let result = run_network(git, cancel, on_progress)
        .and_then(|()| Repository::open(&path))
        .and_then(|repo| {
            options.complete(&repo, cancel, on_progress)?;
            Ok(repo)
        });
    if result.is_err() {
        clean_up(&path, existed);
        // Only empty folders go away, so anything another program put there survives
        for parent in created {
            if fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
    result
}

/// Removes what a failed clone left behind. Helpers of a killed git may still write for a moment, hence the retries.
fn clean_up(path: &Path, existed: bool) {
    for _ in 0..20 {
        let done = if existed {
            fs::read_dir(path).map_or(true, |entries| {
                entries.flatten().all(|entry| {
                    let target = entry.path();
                    if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        fs::remove_dir_all(target).is_ok()
                    } else {
                        fs::remove_file(target).is_ok()
                    }
                })
            })
        } else {
            !path.exists() || fs::remove_dir_all(path).is_ok()
        };
        if done {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

impl Repository {
    /// Lists remotes.
    pub fn remotes(&self) -> Result<Vec<Remote>> {
        let output = self.git().args(["remote", "-v"]).run()?.text();
        let mut remotes: Vec<Remote> = vec![];
        for line in output.lines() {
            let Some((name, rest)) = line.split_once('\t') else {
                continue;
            };
            // Partial clones append a filter such as `[blob:none]`
            let (url, push) = match rest.rfind(" (push)") {
                Some(end) => (&rest[..end], true),
                None => (rest.rfind(" (fetch)").map_or(rest, |end| &rest[..end]), false),
            };
            let url = redact(url);
            match remotes.iter_mut().find(|remote| remote.name == name) {
                // With several push addresses the first one is shown
                Some(remote) if push && remote.push_url.is_empty() => remote.push_url = url,
                Some(_) => {}
                None => remotes.push(Remote {
                    name: name.to_owned(),
                    fetch_url: url,
                    push_url: String::new(),
                }),
            }
        }
        Ok(remotes)
    }

    /// Adds a remote.
    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        self.check_ref_name("refs/remotes/", name)?;
        check_url(url)?;
        self.mutate("remote.add", name, |git| {
            git.args(["remote", "add", "--", name, url]).run()?;
            Ok(())
        })
    }

    /// Changes a remote URL.
    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<()> {
        self.check_remote(name)?;
        check_url(url)?;
        let url = &self.with_known_login(name, url)?;
        self.mutate("remote.set_url", name, |git| {
            git.args(["remote", "set-url", "--", name, url]).run()?;
            Ok(())
        })
    }

    /// Addresses are shown without their login. One that comes back that way keeps the login it had, but only for the
    /// same host: nobody else may be sent the password.
    fn with_known_login(&self, name: &str, url: &str) -> Result<String> {
        let hidden = format!("://{HIDDEN_LOGIN}@");
        let Some((scheme, rest)) = url.split_once(&hidden) else {
            return Ok(url.to_owned());
        };
        let host = |rest: &str| rest.split('/').next().unwrap_or_default().to_owned();
        let old = self.git().args(["remote", "get-url", "--", name]).run()?.line();
        let known = old.split_once("://").and_then(|(old_scheme, old_rest)| {
            let end = old_rest.find('/').unwrap_or(old_rest.len());
            let (login, old_host) = old_rest[..end].rsplit_once('@')?;
            (old_scheme == scheme && old_host == host(rest)).then(|| login.to_owned())
        });
        match known {
            Some(login) => Ok(format!("{scheme}://{login}@{rest}")),
            None => Err(
                GitError::invalid(format!("the login for {} is not known", redact(url)))
                    .with_hint("Replace *** by the login for this address, or leave it out."),
            ),
        }
    }

    /// Removes a remote.
    pub fn remove_remote(&self, name: &str) -> Result<()> {
        self.check_remote(name)?;
        self.mutate("remote.remove", name, |git| {
            git.args(["remote", "remove", "--", name]).run()?;
            Ok(())
        })
    }

    /// Accepts only configured remotes, so an address or option can never slip in as a name.
    pub(crate) fn check_remote(&self, name: &str) -> Result<()> {
        self.check_remote_in(name, &self.remote_names()?)
    }

    pub(crate) fn remote_names(&self) -> Result<Vec<String>> {
        let names = self.git().arg("remote").run()?.text();
        Ok(names.lines().map(str::to_owned).collect())
    }

    /// For callers that have the names already.
    pub(crate) fn check_remote_in(&self, name: &str, remotes: &[String]) -> Result<()> {
        if remotes.iter().any(|remote| remote == name) {
            return Ok(());
        }
        Err(
            GitError::new(ErrorCode::NotFound, format!("no remote named {name:?}"))
                .with_hint("Add the remote first."),
        )
    }

    /// Fetches; an empty `remote` fetches all. Prunes deleted remote branches.
    ///
    /// A named remote is the only one contacted. With all of them, one unreachable remote does not keep the others
    /// from being updated; the error then tells which ones failed.
    pub fn fetch(
        &self,
        remote: Option<&str>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let options = FetchOptions {
            remote: remote.map(str::to_owned),
            ..FetchOptions::default()
        };
        self.fetch_with(&options, cancel, on_progress)
    }

    /// Like `fetch`, with a say in what happens to deleted branches and to tags.
    pub fn fetch_with(
        &self,
        options: &FetchOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        if let Some(remote) = options.remote.as_deref().filter(|remote| !remote.is_empty()) {
            self.check_remote(remote)?;
            return self.mutate("fetch", remote, |git| {
                self.fetch_one(git, remote, options, cancel, on_progress)
            });
        }
        self.mutate("fetch", "", |git| {
            let remotes = self.fetched_by_default()?;
            summarize(&self.fetch_each(&git, &remotes, options, cancel, on_progress)?)
        })
    }

    /// Fetches remotes one after the other. One that fails does not keep the others from being fetched; only being
    /// cancelled ends it.
    pub(crate) fn fetch_each(
        &self,
        git: &Git,
        remotes: &[String],
        options: &FetchOptions,
        cancel: &Cancel,
        on_progress: OnProgress<'_>,
    ) -> Result<Vec<FetchReport>> {
        let mut reports = vec![];
        for remote in remotes {
            let error = match self.fetch_one(git.clone(), remote, options, cancel, on_progress) {
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                result => result.err(),
            };
            reports.push(FetchReport {
                remote: remote.clone(),
                error,
            });
        }
        Ok(reports)
    }

    pub(crate) fn fetch_one(
        &self,
        git: Git,
        remote: &str,
        options: &FetchOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let git = self
            .keep_snapshots(git)?
            .args(["fetch", "--progress"])
            .args(options.arguments())
            .args(["--", remote]);
        run_network(git, cancel, on_progress)?;
        self.note_check(remote);
        Ok(())
    }

    /// The remotes `git fetch --all` would contact.
    pub(crate) fn fetched_by_default(&self) -> Result<Vec<String>> {
        let output = self
            .git()
            .args(["config", "-z", "--type=bool", "--get-regexp"])
            .arg(r"^remote\..*\.(skipfetchall|skipdefaultupdate)$")
            .output()?
            .text();
        let skipped: Vec<&str> = output
            .split('\0')
            .filter_map(|record| record.split_once('\n'))
            .filter(|(_, value)| *value == "true")
            .filter_map(|(key, _)| Some(key.strip_prefix("remote.")?.rsplit_once('.')?.0))
            .collect();
        let names = self.git().arg("remote").run()?.text();
        Ok(names
            .lines()
            .filter(|name| !skipped.contains(name))
            .map(str::to_owned)
            .collect())
    }

    /// A mirror fetches `refs/*`, so pruning would delete the snapshots, which the remote does not have.
    pub(crate) fn keep_snapshots(&self, mut git: Git) -> Result<Git> {
        let output = self
            .git()
            .args(["config", "-z", "--get-regexp", r"^remote\..*\.fetch$"])
            .output()?
            .text();
        for record in output.split('\0') {
            if let Some((key, value)) = record.split_once('\n')
                && value.ends_with(":refs/*")
            {
                git = git.args(["-c", &format!("{key}=^refs/gitxium/*")]);
            }
        }
        Ok(git)
    }

    /// Pulls the current branch.
    pub fn pull(
        &self,
        mode: PullMode,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let options = PullOptions {
            mode,
            ..PullOptions::default()
        };
        self.pull_with(options, cancel, on_progress)
    }

    /// Like `pull`, optionally with uncommitted changes put aside.
    pub fn pull_with(
        &self,
        PullOptions { mode, autostash }: PullOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let no_upstream = |message: &str| {
            GitError::new(ErrorCode::NoUpstream, message).with_hint("Choose a remote branch to track.")
        };
        let branch = self
            .current_branch()?
            .ok_or_else(|| no_upstream("no branch is checked out"))?;
        let (remote, _) = self
            .upstream_of(&branch)?
            .ok_or_else(|| no_upstream(&format!("{branch} does not track a remote branch")))?;
        self.mutate("pull", &branch, |git| {
            // `.` means the branch tracks another local branch
            if remote != "." {
                self.fetch_one(git, &remote, &FetchOptions::default(), cancel, on_progress)?;
            }
            // Git lengthens the name when a tag or local branch has the short one as well
            let output = self
                .git()
                .args(["rev-parse", "--abbrev-ref", "--verify", "-q", "@{upstream}"])
                .output()?;
            if output.code != 0 {
                return Err(no_upstream(&format!(
                    "the remote branch tracked by {branch} no longer exists"
                )));
            }
            let commit = self.resolve("@{upstream}")?;
            self.integrate_upstream(&output.line(), &commit, PullOptions { mode, autostash })
        })
    }

    /// Brings `commit` into the current branch. Called inside `mutate`. `upstream` has to stand for the same commit
    /// without any doubt: Git takes it over into the message of a merge. A fast-forward has none and does not use it.
    pub(crate) fn integrate_upstream(
        &self,
        upstream: &str,
        commit: &str,
        PullOptions { mode, autostash }: PullOptions,
    ) -> Result<()> {
        let overwrite = match mode {
            PullMode::Rebase => {
                self.guard_replayed(commit, "HEAD")?;
                self.guard_ignored(commit)?
            }
            _ => self.guard_ignored_merge(commit)?,
        };
        let git = self
            .git()
            .writes()
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":");
        let stashes = if autostash { self.stashes()?.len() } else { 0 };
        let git = match mode {
            PullMode::FastForward => git.args(["merge", "--ff-only", overwrite]),
            PullMode::Merge => git.args(["merge", "--no-edit", "--ff", overwrite]),
            PullMode::NoFastForward => git.args(["merge", "--no-edit", "--no-ff", overwrite]),
            PullMode::Rebase => git.arg("rebase"),
        };
        let source = match mode {
            PullMode::FastForward => commit,
            _ => upstream,
        };
        // Said either way, so that the user's configuration cannot decide it unseen
        git.arg(if autostash {
            "--autostash"
        } else {
            "--no-autostash"
        })
        .arg(source)
        .run()
        .map_err(explain_fast_forward)?;
        // Git calls it a success when the changes put aside do not fit any more, and keeps them as a stash
        if autostash && self.stashes()?.len() > stashes {
            return Err(GitError::new(
                ErrorCode::Conflict,
                "the new commits are in, but your uncommitted changes conflict with them",
            )
            .with_hint("Your changes are kept in the latest stash. Resolve the conflicts, then drop it."));
        }
        Ok(())
    }

    /// Remote name and full ref the branch is configured to track.
    pub(crate) fn upstream_of(&self, branch: &str) -> Result<Option<(String, String)>> {
        // Compared here, because the name may contain characters with a meaning in patterns
        let output = self
            .git()
            .args(["config", "-z", "--get-regexp", r"^branch\..*\.(remote|merge)$"])
            .output()?
            .text();
        let (mut remote, mut merge) = (None, None);
        for record in output.split('\0') {
            // Without a line break the key has no value
            let (key, value) = record.split_once('\n').unwrap_or((record, ""));
            let name = key.strip_prefix("branch.").and_then(|key| key.rsplit_once('.'));
            // The last value wins, as with `git config --get`
            match name.filter(|(name, _)| *name == branch) {
                Some((_, "remote")) => remote = Some(value.to_owned()),
                Some((_, "merge")) => merge = Some(value.to_owned()),
                _ => {}
            }
        }
        Ok(remote.zip(merge))
    }

    /// Deletes a remote branch.
    pub fn delete_remote_branch(&self, remote: &str, branch: &str) -> Result<()> {
        self.delete_remote_branch_at(remote, branch, None)
    }

    /// Deletes a remote branch, provided it still points to `expected`; the remote itself checks that.
    pub fn delete_remote_branch_at(&self, remote: &str, branch: &str, expected: Option<&str>) -> Result<()> {
        self.check_remote(remote)?;
        self.check_ref_name("refs/heads/", branch)?;
        self.mutate("remote.branch.delete", &format!("{remote}/{branch}"), |git| {
            let name = format!("refs/heads/{branch}");
            let mut git = git
                .args(["-c", &format!("remote.{remote}.mirror=false")])
                .args(["push", "--delete"]);
            if let Some(expected) = expected {
                git = git.arg(format!("--force-with-lease={name}:{expected}"));
            }
            git.args(["--", remote, &name])
                .run()
                .map_err(|error| match expected {
                    Some(_) if error.message.contains("stale info") => GitError::stale(format!(
                        "{branch} on {remote}"
                    ))
                    .with_hint("Nothing was changed. Fetch, look at the branch, then preview it again."),
                    _ => error,
                })?;
            Ok(())
        })
    }
}

impl FetchOptions {
    fn arguments(&self) -> Vec<&'static str> {
        let prune = if self.keep_deleted {
            "--no-prune"
        } else {
            "--prune"
        };
        let mut arguments = vec![prune];
        match self.tags {
            TagFetch::Auto => {}
            TagFetch::All => arguments.push("--tags"),
            TagFetch::None => arguments.push("--no-tags"),
        }
        arguments
    }
}

/// Turns the outcome per remote into one result that names every remote.
pub(crate) fn summarize(reports: &[FetchReport]) -> Result<()> {
    let failed: Vec<(&str, &GitError)> = reports
        .iter()
        .filter_map(|report| Some((report.remote.as_str(), report.error.as_ref()?)))
        .collect();
    let Some((_, first)) = failed.first() else {
        return Ok(());
    };
    let updated: Vec<&str> = reports
        .iter()
        .filter(|report| report.error.is_none())
        .map(|report| report.remote.as_str())
        .collect();
    let mut message = format!(
        "{} of {} remotes could not be fetched",
        failed.len(),
        reports.len()
    );
    if !updated.is_empty() {
        message.push_str(&format!("\nupdated: {}", updated.join(", ")));
    }
    for (remote, error) in &failed {
        message.push_str(&format!("\n\n{remote}: {}", error.message));
    }
    let mut error = GitError::new(first.code, message);
    error.hint.clone_from(&first.hint);
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{commit::CommitOptions, testing::TestRepo};

    fn quiet(_: Progress) {}

    /// Neither the pull nor the synchronization may take a tag or local branch for the upstream of the same name.
    #[test]
    fn a_pull_brings_in_the_upstream_whatever_else_has_its_name() {
        let modes = [
            PullMode::FastForward,
            PullMode::Merge,
            PullMode::NoFastForward,
            PullMode::Rebase,
        ];
        for namespace in ["refs/tags", "refs/heads"] {
            for mode in modes {
                for sync in [false, true] {
                    let repo = TestRepo::new();
                    let old = repo.commit("a", "1", "one");
                    repo.add_origin();
                    let new = repo.commit("a", "2", "two");
                    repo.git(&["push", "-q"]);
                    repo.git(&["reset", "-q", "--hard", &old]);
                    let other = repo.git(&["commit-tree", "-p", &old, "-m", "Other", "main^{tree}"]);
                    repo.git(&["update-ref", &format!("{namespace}/origin/main"), &other]);
                    if sync {
                        let plan = repo.repo.sync_plan(None).unwrap();
                        repo.repo.sync_integrate(&plan, mode).unwrap();
                    } else {
                        repo.repo.pull(mode, &Cancel::new(), &mut quiet).unwrap();
                    }
                    let tip = if mode == PullMode::NoFastForward {
                        "HEAD^2"
                    } else {
                        "HEAD"
                    };
                    assert_eq!(repo.git(&["rev-parse", tip]), new, "{namespace} {mode:?} {sync}");
                    assert_eq!(repo.read("a"), "2");
                }
            }
        }
    }

    fn push(repo: &TestRepo, options: PushOptions) -> Result<()> {
        repo.repo.push(&options, &Cancel::new(), &mut quiet)
    }

    fn remote_refs(path: &Path) -> String {
        Git::at(path)
            .args(["for-each-ref", "--format=%(refname)"])
            .run()
            .unwrap()
            .line()
    }

    /// Another clone of the same origin, as used by a colleague.
    fn colleague(repo: &TestRepo, origin: &Path) -> Repository {
        let other = clone(
            &origin.to_string_lossy(),
            &repo.sibling("同事"),
            &Cancel::new(),
            &mut quiet,
        )
        .unwrap();
        other.set_identity("o", "o@example.com", false).unwrap();
        other
    }

    fn commit_file(repo: &Repository, name: &str, text: &str) {
        fs::write(repo.root().join(name), text).unwrap();
        repo.stage(&[]).unwrap();
        repo.commit(name, &CommitOptions::default()).unwrap();
    }

    #[test]
    fn upstream_belongs_to_exactly_this_branch() {
        let repo = TestRepo::new();
        for (key, value) in [
            ("branch.a+b.remote", "one"),
            ("branch.a+b.merge", "refs/heads/x"),
            ("branch.aab.remote", "two"),
            ("branch.aab.merge", "refs/heads/y"),
            ("branch.v1.0.remote", "three"),
            ("branch.v1.0.merge", "refs/heads/z"),
            ("branch.v1.remote", "four"),
        ] {
            repo.git(&["config", key, value]);
        }
        // With several values the last one counts
        repo.git(&["config", "--add", "branch.v1.0.merge", "refs/heads/last"]);
        let upstream = |name: &str| repo.repo.upstream_of(name).unwrap();
        let pair = |remote: &str, merge: &str| Some((remote.to_owned(), merge.to_owned()));
        assert_eq!(upstream("a+b"), pair("one", "refs/heads/x"));
        assert_eq!(upstream("aab"), pair("two", "refs/heads/y"));
        assert_eq!(upstream("v1.0"), pair("three", "refs/heads/last"));
        assert_eq!(upstream("v1"), None);
        assert_eq!(upstream("other"), None);
    }

    #[test]
    fn parses_progress_lines() {
        let parse = |line: &str| parse_progress(line).map(|progress| (progress.stage, progress.percent));
        assert_eq!(
            parse("Receiving objects:  45% (9/20), 1.2 MiB | 3 MiB/s"),
            Some(("Receiving objects".into(), Some(45)))
        );
        assert_eq!(
            parse("remote: Enumerating objects: 5, done."),
            Some(("Enumerating objects".into(), None))
        );
        for line in ["From https://example.com/x", " * [new branch] a -> b", "done", ""] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    #[test]
    fn clones_with_progress_and_cleans_up_after_failure() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let target = repo.sibling("new/deep/克隆");
        let mut stages = vec![];
        // A real transport reports progress; plain paths are copied silently
        let url = format!("file://{}", origin.to_string_lossy());
        clone(&url, &target, &Cancel::new(), &mut |progress| {
            stages.push(progress.stage)
        })
        .unwrap();
        assert!(target.join("a").exists());
        assert!(
            stages.iter().any(|stage| stage == "Receiving objects"),
            "{stages:?}"
        );
        let error = clone(&url, &target, &Cancel::new(), &mut quiet).unwrap_err();
        assert_eq!(error.code, ErrorCode::AlreadyExists);
        assert!(target.join("a").exists());

        let missing = repo.sibling("missing.git").to_string_lossy().into_owned();
        let failed = repo.sibling("failed/deep");
        assert!(clone(&missing, &failed, &Cancel::new(), &mut quiet).is_err());
        assert!(!repo.sibling("failed").exists());
        let empty = repo.sibling("empty");
        fs::create_dir(&empty).unwrap();
        assert!(clone(&missing, &empty, &Cancel::new(), &mut quiet).is_err());
        assert!(empty.exists(), "folders that existed before stay");

        let cancel = Cancel::new();
        cancel.cancel();
        let error = clone(&url, &repo.sibling("cancelled/x"), &cancel, &mut quiet).unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(!repo.sibling("cancelled").exists());
        assert!(clone("--upload-pack=x", &empty, &Cancel::new(), &mut quiet).is_err());
    }

    #[test]
    fn manages_remotes_without_showing_credentials() {
        let repo = TestRepo::new();
        repo.repo
            .add_remote("origin", "https://me:token@example.com/a b.git")
            .unwrap();
        repo.git(&["config", "remote.origin.pushurl", "git@example.com:x.git"]);
        let remotes = repo.repo.remotes().unwrap();
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].fetch_url, "https://***@example.com/a b.git");
        assert_eq!(remotes[0].push_url, "git@example.com:x.git");
        assert_eq!(
            repo.repo.add_remote("origin", "x").unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        assert_eq!(
            repo.repo.remove_remote("nope").unwrap_err().code,
            ErrorCode::NotFound
        );
        for (name, url) in [("-x", "u"), ("a b", "u"), ("ok", "--upload-pack=x"), ("ok", "")] {
            assert_eq!(
                repo.repo.add_remote(name, url).unwrap_err().code,
                ErrorCode::InvalidArgument
            );
        }
    }

    #[test]
    fn snapshots_never_reach_the_remote() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.write("secret.txt", "not committed");
        repo.repo.checkpoint("x").unwrap();
        // The most dangerous configurations a repository can have
        repo.git(&["config", "remote.origin.push", "refs/*:refs/*"]);
        repo.git(&["config", "remote.origin.mirror", "true"]);
        repo.git(&["config", "push.default", "matching"]);
        repo.commit("a", "b", "two");
        repo.repo.create_tag("v1", "HEAD", Some("tag")).unwrap();
        push(
            &repo,
            PushOptions {
                tags: true,
                force: true,
                ..PushOptions::default()
            },
        )
        .unwrap();
        assert_eq!(remote_refs(&origin), "refs/heads/main\nrefs/tags/v1");
        let objects = Git::at(&origin)
            .args(["cat-file", "--batch", "--batch-all-objects"])
            .run()
            .unwrap()
            .text();
        assert!(!objects.contains("GitXium") && !objects.contains("not committed"));
    }

    #[test]
    fn pushing_only_tags_leaves_branches_alone() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let published = repo.git(&["rev-parse", "HEAD"]);
        repo.repo.create_tag("v1", "HEAD", Some("tag")).unwrap();
        repo.commit("a", "b", "not published yet");
        let only_tags = || PushOptions {
            tags_only: true,
            ..PushOptions::default()
        };
        let main = || {
            Git::at(&origin)
                .args(["rev-parse", "refs/heads/main"])
                .run()
                .unwrap()
                .line()
        };
        push(&repo, only_tags()).unwrap();
        assert_eq!(remote_refs(&origin), "refs/heads/main\nrefs/tags/v1");
        assert_eq!(main(), published);

        // A branch that was never published stays local and gets no upstream, whatever the configuration says
        repo.repo.create_branch("draft", None, true).unwrap();
        repo.repo.create_tag("v2", "v1", None).unwrap();
        repo.git(&["config", "remote.origin.push", "refs/heads/*:refs/heads/*"]);
        repo.git(&["config", "remote.origin.mirror", "true"]);
        push(
            &repo,
            PushOptions {
                force: true,
                ..only_tags()
            },
        )
        .unwrap();
        assert_eq!(
            remote_refs(&origin),
            "refs/heads/main\nrefs/tags/v1\nrefs/tags/v2"
        );
        assert_eq!(main(), published);
        assert_eq!(repo.repo.upstream_of("draft").unwrap(), None);

        repo.repo.checkout_detached("HEAD").unwrap();
        repo.repo.create_tag("v3", "v1", None).unwrap();
        push(&repo, only_tags()).unwrap();
        assert!(remote_refs(&origin).ends_with("refs/tags/v3"));
        assert_eq!(main(), published);
    }

    #[test]
    fn fetching_one_remote_leaves_the_others_alone() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let upstream = repo.sibling("upstream.git");
        repo.git(&["clone", "-q", "--bare", ".", &upstream.to_string_lossy()]);
        repo.repo
            .add_remote("upstream", &upstream.to_string_lossy())
            .unwrap();
        let fetch = |remote| repo.repo.fetch(remote, &Cancel::new(), &mut quiet);
        fetch(None).unwrap();
        let before = repo.git(&["rev-parse", "HEAD"]);
        let after = repo.commit("a", "b", "two");
        // The remotes fetch the commit themselves: newer git moves the tracking branch even on a push by path
        let local = repo.path().to_string_lossy();
        for path in [&origin, &upstream] {
            let path = path.to_string_lossy();
            repo.git(&["-C", &path, "fetch", "-q", &local, "main:refs/heads/main"]);
        }
        let tracked = |name: &str| repo.git(&["rev-parse", &format!("refs/remotes/{name}/main")]);
        // Everything but the snapshots, which are no part of what was fetched. Newer git adds a symbolic `HEAD` for
        // each remote, which counts by its target: that must stay, while the commit behind it moves along.
        let refs = || {
            repo.git(&[
                "for-each-ref",
                "--format=%(refname) %(if)%(symref)%(then)%(symref)%(else)%(objectname)%(end)",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ])
        };
        let (config, known) = (repo.tracking_config(), refs());
        assert!(
            config.contains("branch.main.remote\norigin") && config.contains("remote.upstream.url"),
            "{config}"
        );
        fetch(Some("upstream")).unwrap();
        assert_eq!(tracked("upstream"), after);
        assert_eq!(tracked("origin"), before);
        assert_eq!(repo.tracking_config(), config);
        let moved = known.replace(
            &format!("refs/remotes/upstream/main {before}"),
            &format!("refs/remotes/upstream/main {after}"),
        );
        assert_ne!(moved, known);
        assert_eq!(refs(), moved);

        // An unreachable remote matters only to those who ask for it
        repo.git(&[
            "remote",
            "set-url",
            "origin",
            &repo.sibling("gone.git").to_string_lossy(),
        ]);
        fetch(Some("upstream")).unwrap();
        let error = fetch(None).unwrap_err();
        assert!(error.message.contains("updated: upstream"), "{}", error.message);
        assert!(error.message.contains("\norigin: "), "{}", error.message);
        repo.git(&["config", "remote.origin.skipFetchAll", "true"]);
        fetch(None).unwrap();
        // A remote that is gone never turns into "all of them"
        assert_eq!(fetch(Some("missing")).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn fetching_into_a_mirror_keeps_snapshots() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let path = repo.sibling("mirror.git");
        Git::bare()
            .writes()
            .args(["clone", "-q", "--mirror"])
            .args([&origin, &path])
            .run()
            .unwrap();
        let mirror = Repository::open(&path).unwrap();
        mirror.create_branch("local", None, false).unwrap();
        repo.git(&["push", "-q", "origin", "main:new"]);
        mirror.fetch(None, &Cancel::new(), &mut quiet).unwrap();
        let refs = remote_refs(&path);
        assert!(refs.contains("refs/heads/new") && !refs.contains("refs/heads/local"));
        assert_eq!(refs.matches("refs/gitxium/snapshots/").count(), 2);
    }

    #[test]
    fn pushes_new_branches_and_tracks_them() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        assert_eq!(
            push(&repo, PushOptions::default()).unwrap_err().code,
            ErrorCode::NoUpstream
        );
        let origin = repo.add_origin();
        repo.repo.create_branch("功能", None, true).unwrap();
        push(&repo, PushOptions::default()).unwrap();
        assert_eq!(repo.git(&["rev-parse", "--abbrev-ref", "@{u}"]), "origin/功能");
        // An upstream with another name is respected
        repo.git(&["push", "-q", "origin", "HEAD:renamed"]);
        repo.repo.set_upstream("功能", Some("origin/renamed")).unwrap();
        let tip = repo.commit("a", "b", "two");
        push(&repo, PushOptions::default()).unwrap();
        let remote = Git::at(&origin).args(["rev-parse", "renamed"]).run().unwrap();
        assert_eq!(remote.line(), tip);
        repo.repo.delete_remote_branch("origin", "renamed").unwrap();
        assert!(!remote_refs(&origin).contains("renamed"));
        assert!(repo.repo.delete_remote_branch("origin", "--all").is_err());
        repo.repo.checkout_detached("HEAD").unwrap();
        assert!(push(&repo, PushOptions::default()).is_err());
    }

    #[test]
    fn forced_pushes_never_overwrite_unseen_work() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.commit("b", "b", "two");
        let origin = repo.add_origin();
        let other = colleague(&repo, &origin);
        commit_file(&other, "theirs", "t");
        other
            .push(&PushOptions::default(), &Cancel::new(), &mut quiet)
            .unwrap();
        let force = || PushOptions {
            force: true,
            ..PushOptions::default()
        };
        repo.git(&["commit", "-q", "--amend", "-m", "rewritten"]);
        assert_eq!(
            push(&repo, PushOptions::default()).unwrap_err().code,
            ErrorCode::NonFastForward
        );
        assert_eq!(push(&repo, force()).unwrap_err().code, ErrorCode::NonFastForward);
        // A background fetch alone must not weaken the protection
        repo.repo.fetch(None, &Cancel::new(), &mut quiet).unwrap();
        assert_eq!(push(&repo, force()).unwrap_err().code, ErrorCode::NonFastForward);
        repo.repo
            .pull(PullMode::Merge, &Cancel::new(), &mut quiet)
            .unwrap();
        push(&repo, force()).unwrap();
        repo.git(&["commit", "-q", "--amend", "-m", "mine again"]);
        push(&repo, force()).unwrap();
    }

    #[test]
    fn pulls_in_every_mode() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        assert_eq!(
            repo.repo
                .pull(PullMode::Merge, &Cancel::new(), &mut quiet)
                .unwrap_err()
                .code,
            ErrorCode::NoUpstream
        );
        let origin = repo.add_origin();
        let other = colleague(&repo, &origin);
        commit_file(&other, "theirs", "t");
        other
            .push(&PushOptions::default(), &Cancel::new(), &mut quiet)
            .unwrap();
        repo.commit("mine", "m", "mine");
        let pull = |mode| repo.repo.pull(mode, &Cancel::new(), &mut quiet);
        assert_eq!(
            pull(PullMode::FastForward).unwrap_err().code,
            ErrorCode::NonFastForward
        );
        pull(PullMode::Merge).unwrap();
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
        repo.repo.undo().unwrap();
        pull(PullMode::Rebase).unwrap();
        assert_eq!(repo.git(&["log", "-2", "--format=%s"]), "mine\ntheirs");
        // Deleted remote branches disappear locally as well
        other.create_branch("temp", None, true).unwrap();
        other
            .push(&PushOptions::default(), &Cancel::new(), &mut quiet)
            .unwrap();
        repo.repo
            .fetch(Some("origin"), &Cancel::new(), &mut quiet)
            .unwrap();
        assert!(repo.repo.resolve("origin/temp").is_ok());
        other.delete_remote_branch("origin", "temp").unwrap();
        repo.repo
            .fetch(Some("origin"), &Cancel::new(), &mut quiet)
            .unwrap();
        assert!(repo.repo.resolve("origin/temp").is_err());
    }

    #[test]
    fn pulls_with_a_merge_commit_and_with_changes_put_aside() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        let origin = repo.add_origin();
        let other = colleague(&repo, &origin);
        let publish = |text: &str| {
            commit_file(&other, "a", text);
            other
                .push(&PushOptions::default(), &Cancel::new(), &mut quiet)
                .unwrap();
        };
        let pull = |mode, autostash| {
            repo.repo
                .pull_with(PullOptions { mode, autostash }, &Cancel::new(), &mut quiet)
        };
        publish("2\n");
        pull(PullMode::NoFastForward, false).unwrap();
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");

        repo.commit("b", "b\n", "mine");
        publish("3\n");
        repo.write("b", "draft\n");
        assert_eq!(
            pull(PullMode::Rebase, false).unwrap_err().code,
            ErrorCode::DirtyWorktree
        );
        // The user's configuration does not decide it silently
        repo.git(&["config", "rebase.autoStash", "true"]);
        assert!(pull(PullMode::Rebase, false).is_err());
        pull(PullMode::Rebase, true).unwrap();
        assert_eq!(
            (repo.read("a").as_str(), repo.read("b").as_str()),
            ("3\n", "draft\n")
        );
        assert!(repo.repo.stashes().unwrap().is_empty());

        // Changes that no longer fit are kept and reported
        repo.write("a", "mine\n");
        publish("4\n");
        for mode in [PullMode::Merge, PullMode::Rebase] {
            let error = pull(mode, true).unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict, "{error}");
            assert_eq!(repo.git(&["show", "HEAD:a"]), "4");
            assert_eq!(repo.git(&["show", "stash@{0}:a"]), "mine");
            repo.repo.undo().unwrap();
            assert_eq!(repo.read("a"), "mine\n");
        }
    }

    #[test]
    fn deleted_branches_and_tags_are_fetched_as_asked() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let there = |args: &[&str]| Git::at(&origin).writes().args(args).run().unwrap();
        there(&["branch", "old"]);
        repo.git(&["fetch", "-q"]);
        there(&["branch", "-D", "old"]);
        // Only `--tags` brings a tag on a commit that no branch has
        let tree = there(&["rev-parse", "main^{tree}"]).line();
        let lonely = there(&[
            "-c",
            "user.name=x",
            "-c",
            "user.email=x@x",
            "commit-tree",
            "-m",
            "x",
            &tree,
        ])
        .line();
        there(&["tag", "lonely", &lonely]);
        there(&["tag", "v1", "main"]);
        let fetch = |keep_deleted, tags| {
            let options = FetchOptions {
                remote: Some("origin".into()),
                keep_deleted,
                tags,
            };
            repo.repo
                .fetch_with(&options, &Cancel::new(), &mut quiet)
                .unwrap();
        };
        let has = |name: &str| repo.repo.resolve(name).is_ok();
        fetch(true, TagFetch::None);
        assert!(has("origin/old") && !has("v1"));
        fetch(false, TagFetch::Auto);
        assert!(!has("origin/old") && has("v1") && !has("lonely"));
        fetch(false, TagFetch::All);
        assert!(has("lonely"));
    }

    #[test]
    fn deleting_a_branch_publishes_nothing() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let origin = repo.add_origin();
        repo.git(&["push", "-q", "origin", "main:old"]);
        repo.git(&["tag", "-a", "-m", "private", "private-note"]);
        repo.git(&["config", "push.followTags", "true"]);
        repo.repo.delete_remote_branch("origin", "old").unwrap();
        let left = Git::at(&origin)
            .args(["for-each-ref", "--format=%(refname)"])
            .run()
            .unwrap()
            .line();
        assert_eq!(left, "refs/heads/main");
    }

    #[test]
    fn a_changed_address_keeps_its_login_for_the_same_host_only() {
        let repo = TestRepo::new();
        repo.repo
            .add_remote("r", "https://me:token@host.example/old.git")
            .unwrap();
        let url = || repo.git(&["remote", "get-url", "r"]);
        repo.repo
            .set_remote_url("r", "https://***@host.example/new.git")
            .unwrap();
        assert_eq!(url(), "https://me:token@host.example/new.git");
        for other in [
            "https://***@other.example/new.git",
            "http://***@host.example/new.git",
        ] {
            let error = repo.repo.set_remote_url("r", other).unwrap_err();
            assert!(!error.to_string().contains("token"));
        }
        assert_eq!(url(), "https://me:token@host.example/new.git");
    }
}
