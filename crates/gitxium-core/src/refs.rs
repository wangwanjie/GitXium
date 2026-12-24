//! Branches and tags.

use std::path::PathBuf;

use crate::{
    error::{ErrorCode, GitError, Result},
    model::{RefInfo, RefKind},
    repo::{Repository, check_revision},
};

/// Separates fields; ref names cannot contain it.
const FORMAT: &str = "--format=%(refname)%00%(refname:short)%00%(objectname)%00%(*objectname)%00%(HEAD)%00%(upstream:short)%00%(upstream:track,nobracket)%00%(worktreepath)%00%(committerdate:unix)%00%(*committerdate:unix)%00%(taggerdate:unix)%00%(symref)";

impl Repository {
    /// All branches and tags, excluding internal snapshot refs.
    pub fn refs(&self) -> Result<Vec<RefInfo>> {
        let output = self
            .git()
            .args(["for-each-ref", FORMAT, "refs/heads", "refs/remotes", "refs/tags"])
            .run()?
            .text();
        Ok(output.lines().filter_map(parse_ref).collect())
    }

    /// Creates a branch; starts from HEAD when `start` is empty.
    pub fn create_branch(&self, name: &str, start: Option<&str>, checkout: bool) -> Result<()> {
        self.check_ref_name("refs/heads/", name)?;
        let start = start.filter(|start| !start.is_empty());
        if let Some(start) = start {
            let target = self.resolve(start)?;
            if checkout {
                self.guard_ignored(&target)?;
            }
        }
        self.mutate("branch.create", name, |git| {
            // The name of the start point is passed on, so starting from a remote branch also tracks it
            let git = if checkout {
                git.args(["switch", "-q", "--no-overwrite-ignore", "-c", name])
            } else {
                git.args(["branch", "--", name])
            };
            git.args(start).run()?;
            Ok(())
        })
    }

    /// Switches branches; a remote branch name creates a tracking branch with the same name.
    pub fn switch(&self, name: &str) -> Result<()> {
        check_revision(name)?;
        let exists = |full: &str| -> Result<bool> {
            let output = self
                .git()
                .args(["show-ref", "--verify", "--quiet", full])
                .output()?;
            Ok(output.code == 0)
        };
        let local = |name: &str| format!("refs/heads/{name}");
        let mut args = vec!["switch".to_owned(), "-q".into(), "--no-overwrite-ignore".into()];
        let remote = format!("refs/remotes/{name}");
        let target = if exists(&local(name))? {
            args.extend(["--no-guess".into(), name.to_owned()]);
            local(name)
        } else if exists(&remote)? {
            let short = self.strip_remote(name)?;
            if exists(&local(&short))? {
                args.extend(["--no-guess".into(), short.clone()]);
                local(&short)
            } else {
                args.extend(["--track".into(), "-c".into(), short, remote.clone()]);
                remote
            }
        } else {
            let mut found = vec![];
            for candidate in self.refs()? {
                if candidate.kind == RefKind::RemoteBranch && self.strip_remote(&candidate.name)? == name {
                    found.push(candidate.full_name);
                }
            }
            match &found[..] {
                [only] => {
                    args.extend(["--track".into(), "-c".into(), name.to_owned(), only.clone()]);
                    only.clone()
                }
                [] if self.ongoing_unborn(name)? => return Ok(()),
                [] => {
                    return Err(
                        GitError::new(ErrorCode::NotFound, format!("no branch named {name}"))
                            .with_hint("Fetch the latest branches or create this one."),
                    );
                }
                _ => {
                    return Err(
                        GitError::invalid(format!("several remotes have a branch named {name}"))
                            .with_hint(format!("Use the full name, such as {}.", found.join(" or "))),
                    );
                }
            }
        };
        self.guard_ignored(&target)?;
        self.mutate("switch", name, |git| {
            git.args(&args).run()?;
            Ok(())
        })
    }

    /// The current branch exists only in HEAD until the first commit.
    fn ongoing_unborn(&self, name: &str) -> Result<bool> {
        Ok(self.current_branch()?.as_deref() == Some(name))
    }

    /// `None` when HEAD is detached.
    pub(crate) fn current_branch(&self) -> Result<Option<String>> {
        let output = self.git().args(["symbolic-ref", "-q", "HEAD"]).output()?;
        Ok(output.line().strip_prefix("refs/heads/").map(str::to_owned))
    }

    /// Removes the remote from `origin/topic`. Remote names may contain slashes, so the longest match wins.
    fn strip_remote(&self, name: &str) -> Result<String> {
        let remotes = self.git().arg("remote").run()?.text();
        let branch = remotes
            .lines()
            .filter_map(|remote| name.strip_prefix(remote)?.strip_prefix('/'))
            .min_by_key(|branch| branch.len())
            .or_else(|| name.split_once('/').map(|(_, branch)| branch));
        Ok(branch.unwrap_or(name).to_owned())
    }

    /// Checks out a commit with a detached HEAD.
    pub fn checkout_detached(&self, revision: &str) -> Result<()> {
        let target = self.resolve(revision)?;
        self.guard_ignored(&target)?;
        self.mutate("checkout.detached", revision, |git| {
            git.args(["switch", "-q", "--no-overwrite-ignore", "--detach", &target])
                .run()?;
            Ok(())
        })
    }

    /// Renames a branch.
    pub fn rename_branch(&self, from: &str, to: &str) -> Result<()> {
        self.check_ref_name("refs/heads/", from)?;
        self.check_ref_name("refs/heads/", to)?;
        self.mutate("branch.rename", &format!("{from} → {to}"), |git| {
            git.args(["branch", "-m", "--", from, to]).run()?;
            Ok(())
        })
    }

    /// Deletes a local branch; fails when it is unmerged and `force` is false.
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        self.check_ref_name("refs/heads/", name)?;
        self.mutate("branch.delete", name, |git| {
            let option = if force { "-D" } else { "-d" };
            git.args(["branch", option, "--", name]).run().map_err(|error| {
                if error.message.contains("not fully merged") {
                    return GitError {
                        code: ErrorCode::ConfirmationRequired,
                        hint: Some(
                            "Some commits exist only on this branch. Force the deletion to go ahead.".into(),
                        ),
                        ..error
                    };
                }
                if error.message.contains("not found") {
                    return GitError {
                        code: ErrorCode::NotFound,
                        ..error
                    };
                }
                error
            })?;
            Ok(())
        })
    }

    /// Sets the upstream; `None` removes it.
    pub fn set_upstream(&self, branch: &str, upstream: Option<&str>) -> Result<()> {
        self.check_ref_name("refs/heads/", branch)?;
        if let Some(upstream) = upstream {
            check_revision(upstream)?;
        }
        self.mutate("branch.set_upstream", branch, |git| {
            match upstream {
                Some(upstream) => {
                    git.args([
                        "branch",
                        "-q",
                        &format!("--set-upstream-to={upstream}"),
                        "--",
                        branch,
                    ])
                    .run()?;
                }
                None => {
                    let key = format!("branch.{branch}.merge");
                    // Removing what is not there is fine
                    if self.git().args(["config", "--get", &key]).output()?.code == 0 {
                        git.args(["branch", "--unset-upstream", "--", branch]).run()?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Creates a tag; annotated when `message` is given.
    pub fn create_tag(&self, name: &str, target: &str, message: Option<&str>) -> Result<()> {
        self.check_ref_name("refs/tags/", name)?;
        let target = self.resolve(if target.is_empty() { "HEAD" } else { target })?;
        self.mutate("tag.create", name, |git| {
            let git = git.arg("tag");
            let git = match message.filter(|message| !message.trim().is_empty()) {
                Some(message) => git.args(["-a", "--cleanup=whitespace", "-F", "-"]).stdin(message),
                None => git,
            };
            git.args(["--", name, &target]).run()?;
            Ok(())
        })
    }

    /// Deletes a local tag.
    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.check_ref_name("refs/tags/", name)?;
        self.mutate("tag.delete", name, |git| {
            git.args(["tag", "-d", "--", name]).run().map_err(|error| {
                if error.message.contains("not found") {
                    return GitError {
                        code: ErrorCode::NotFound,
                        ..error
                    };
                }
                error
            })?;
            Ok(())
        })
    }

    /// Validates a name supplied by the user, so it can be neither an option nor special syntax such as `@{-1}`.
    pub(crate) fn check_ref_name(&self, namespace: &str, name: &str) -> Result<()> {
        let invalid = || {
            GitError::invalid(format!("invalid name: {name:?}"))
                .with_hint("Avoid spaces and the characters ~ ^ : ? * [ \\, and do not start with a dash.")
        };
        if name.is_empty() || name.starts_with('-') || name == "HEAD" || name.contains('\0') {
            return Err(invalid());
        }
        let output = self
            .git()
            .args(["check-ref-format", &format!("{namespace}{name}")])
            .output()?;
        if output.code == 0 { Ok(()) } else { Err(invalid()) }
    }
}

fn parse_ref(line: &str) -> Option<RefInfo> {
    let fields: Vec<&str> = line.split('\0').collect();
    let [
        full_name,
        short,
        object,
        peeled,
        head,
        upstream,
        track,
        worktree,
        time,
        peeled_time,
        tag_time,
        symbolic,
    ] = fields[..]
    else {
        return None;
    };
    // `origin/HEAD` only repeats another branch
    if !symbolic.is_empty() {
        return None;
    }
    let (kind, prefix) = if full_name.starts_with("refs/heads/") {
        (RefKind::LocalBranch, "refs/heads/")
    } else if full_name.starts_with("refs/remotes/") {
        (RefKind::RemoteBranch, "refs/remotes/")
    } else {
        (RefKind::Tag, "refs/tags/")
    };
    // Git lengthens ambiguous short names, such as a tag and a branch with the same name
    let name = full_name.strip_prefix(prefix).unwrap_or(short);
    let count = |word: &str| {
        track
            .split(", ")
            .find_map(|part| part.strip_prefix(word)?.trim().parse().ok())
            .unwrap_or(0)
    };
    let is_head = head == "*";
    Some(RefInfo {
        name: name.to_owned(),
        full_name: full_name.to_owned(),
        kind,
        target: if peeled.is_empty() { object } else { peeled }.to_owned(),
        is_head,
        upstream: (!upstream.is_empty()).then(|| upstream.to_owned()),
        ahead: count("ahead"),
        behind: count("behind"),
        upstream_gone: track == "gone",
        worktree: (!is_head && !worktree.is_empty()).then(|| PathBuf::from(worktree)),
        time: [peeled_time, time, tag_time]
            .iter()
            .find_map(|time| time.parse().ok())
            .unwrap_or(0),
    })
}
