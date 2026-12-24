//! Remotes and synchronization.

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    error::{ErrorCode, GitError, Result, redact},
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
    Rebase,
}

#[derive(Debug, Clone, Default)]
pub struct PushOptions {
    /// When empty, pushes the current branch to its upstream; without one, pushes to the same name on the first remote and tracks it.
    pub remote: Option<String>,
    pub branch: Option<String>,
    /// Uses `--force-with-lease`; unprotected force pushes are not offered.
    pub force: bool,
    pub tags: bool,
}

type OnProgress<'a> = &'a mut (dyn FnMut(Progress) + Send);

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

fn run_network(git: Git, cancel: &Cancel, on_progress: OnProgress<'_>) -> Result<()> {
    git.cancel(cancel).run_with_progress(|line| {
        if let Some(progress) = parse_progress(line) {
            on_progress(progress);
        }
    })?;
    Ok(())
}

fn check_url(url: &str) -> Result<()> {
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
    check_url(url)?;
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
        .args(["clone", "--progress", "--", url])
        .arg(&path);
    let result = run_network(git, cancel, on_progress).and_then(|()| Repository::open(&path));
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
        self.mutate("remote.set_url", name, |git| {
            git.args(["remote", "set-url", "--", name, url]).run()?;
            Ok(())
        })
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
    fn check_remote(&self, name: &str) -> Result<()> {
        if self
            .git()
            .arg("remote")
            .run()?
            .text()
            .lines()
            .any(|line| line == name)
        {
            return Ok(());
        }
        Err(
            GitError::new(ErrorCode::NotFound, format!("no remote named {name:?}"))
                .with_hint("Add the remote first."),
        )
    }

    /// Fetches; an empty `remote` fetches all. Prunes deleted remote branches.
    pub fn fetch(
        &self,
        remote: Option<&str>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let remote = remote.filter(|remote| !remote.is_empty());
        if let Some(remote) = remote {
            self.check_remote(remote)?;
        }
        self.mutate("fetch", remote.unwrap_or_default(), |git| {
            let git = git.args(["fetch", "--prune", "--progress"]);
            let git = match remote {
                Some(remote) => git.args(["--", remote]),
                None => git.arg("--all"),
            };
            run_network(git, cancel, on_progress)
        })
    }

    /// Pulls the current branch.
    pub fn pull(
        &self,
        mode: PullMode,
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
                let git = git.args(["fetch", "--prune", "--progress", "--", &remote]);
                run_network(git, cancel, on_progress)?;
            }
            let output = self
                .git()
                .args(["rev-parse", "--abbrev-ref", "--verify", "-q", "@{upstream}"])
                .output()?;
            if output.code != 0 {
                return Err(no_upstream(&format!(
                    "the remote branch tracked by {branch} no longer exists"
                )));
            }
            let upstream = output.line();
            self.guard_ignored("@{upstream}")?;
            let git = self
                .git()
                .writes()
                .env("GIT_EDITOR", ":")
                .env("GIT_SEQUENCE_EDITOR", ":");
            match mode {
                PullMode::FastForward => git.args(["merge", "--ff-only", "--no-overwrite-ignore"]),
                PullMode::Merge => git.args(["merge", "--no-edit", "--ff", "--no-overwrite-ignore"]),
                PullMode::Rebase => git.arg("rebase"),
            }
            .arg(&upstream)
            .run()
            .map_err(explain_fast_forward)?;
            Ok(())
        })
    }

    /// Remote name and full ref the branch is configured to track.
    fn upstream_of(&self, branch: &str) -> Result<Option<(String, String)>> {
        let read = |key: &str| -> Result<Option<String>> {
            let output = self
                .git()
                .args(["config", "--get", &format!("branch.{branch}.{key}")])
                .output()?;
            Ok((output.code == 0).then(|| output.line()))
        };
        Ok(read("remote")?.zip(read("merge")?))
    }

    /// Pushes.
    ///
    /// Always names the refs to send: configuration such as `push = refs/*` or a mirror remote would otherwise
    /// publish the internal snapshots, which contain uncommitted files.
    pub fn push(
        &self,
        options: &PushOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let given = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let branch = match given(&options.branch) {
            Some(branch) => {
                self.check_ref_name("refs/heads/", &branch)?;
                Some(branch)
            }
            None => self.current_branch()?,
        };
        if branch.is_none() && !options.tags {
            return Err(GitError::invalid("no branch is checked out")
                .with_hint("Create a branch here first, or choose which branch to push."));
        }
        let upstream = match &branch {
            Some(branch) => self.upstream_of(branch)?.filter(|(remote, _)| remote != "."),
            None => None,
        };
        let remote = match (given(&options.remote), &upstream) {
            (Some(remote), _) => remote,
            (None, Some((remote, _))) => remote.clone(),
            (None, None) => {
                let remotes = self.git().arg("remote").run()?.text();
                let first = remotes.lines().next().map(str::to_owned);
                first.ok_or_else(|| {
                    GitError::new(ErrorCode::NoUpstream, "this repository has no remote")
                        .with_hint("Add a remote first.")
                })?
            }
        };
        self.check_remote(&remote)?;
        let target = match (&branch, &upstream) {
            (Some(_), Some((tracked, merge))) if *tracked == remote => Some(merge.clone()),
            (Some(branch), _) => Some(format!("refs/heads/{branch}")),
            _ => None,
        };
        let label = branch.as_deref().unwrap_or("tags");
        self.mutate("push", &format!("{label} → {remote}"), |git| {
            let mut git = git
                .args(["-c", &format!("remote.{remote}.mirror=false")])
                .args(["push", "--progress"]);
            if upstream.is_none() && branch.is_some() {
                git = git.arg("--set-upstream");
            }
            if let (true, Some(target)) = (options.force, &target) {
                // The second option also refuses when a background fetch has seen commits this branch never contained
                git = git
                    .arg(format!("--force-with-lease={target}"))
                    .arg("--force-if-includes");
            }
            git = git.args(["--", &remote]);
            if let (Some(branch), Some(target)) = (&branch, &target) {
                git = git.arg(format!("refs/heads/{branch}:{target}"));
            }
            if options.tags {
                git = git.arg("refs/tags/*:refs/tags/*");
            }
            run_network(git, cancel, on_progress).map_err(|mut error| {
                if error.message.contains("remote ref updated since checkout") {
                    error.code = ErrorCode::NonFastForward;
                    error.hint = Some("The remote has commits you have not merged yet. Pull first.".into());
                }
                error
            })
        })
    }

    /// Deletes a remote branch.
    pub fn delete_remote_branch(&self, remote: &str, branch: &str) -> Result<()> {
        self.check_remote(remote)?;
        self.check_ref_name("refs/heads/", branch)?;
        self.mutate("remote.branch.delete", &format!("{remote}/{branch}"), |git| {
            git.args(["-c", &format!("remote.{remote}.mirror=false")])
                .args(["push", "--delete", "--", remote, &format!("refs/heads/{branch}")])
                .run()?;
            Ok(())
        })
    }
}
