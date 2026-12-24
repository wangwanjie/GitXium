//! Merge, rebase, cherry-pick and revert. Conflicts return `Conflict` and leave the operation in progress.

use std::collections::{HashMap, HashSet};

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
    runner::Git,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MergeMode {
    #[default]
    Auto,
    FastForwardOnly,
    NoFastForward,
    /// Squash into staged changes without creating a commit.
    Squash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebaseAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

/// One step of an interactive rebase, ordered oldest to newest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseStep {
    pub action: RebaseAction,
    pub commit: Oid,
    /// New message for `Reword` and `Squash`.
    pub message: Option<String>,
}

/// The git command that owns the unfinished operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OngoingKind {
    Merge,
    Rebase,
    /// `git am`, only ever started outside GitXium.
    Mailbox,
    CherryPick,
    Revert,
    Bisect,
}

/// Runs without ever opening an editor. `:` is git's built-in no-op, so no shell tool is needed on Windows.
fn quiet(git: Git) -> Git {
    git.env("GIT_EDITOR", ":").env("GIT_SEQUENCE_EDITOR", ":")
}

impl Repository {
    /// Merges into the current branch.
    pub fn merge(&self, revision: &str, mode: MergeMode) -> Result<()> {
        self.guard_ignored(&self.resolve(revision)?)?;
        self.mutate("merge", revision, |git| {
            self.refuse_ongoing()?;
            let git = quiet(git).args(["merge", "--no-edit", "--no-overwrite-ignore"]);
            // Explicit options, so `merge.ff` in the user's configuration cannot change the meaning
            let git = match mode {
                MergeMode::Auto => git.arg("--ff"),
                MergeMode::FastForwardOnly => git.arg("--ff-only"),
                MergeMode::NoFastForward => git.arg("--no-ff"),
                MergeMode::Squash => git.args(["--ff", "--squash"]),
            };
            git.arg(revision).run().map_err(explain_fast_forward)?;
            Ok(())
        })
    }

    /// Rebases the current branch onto `onto`.
    pub fn rebase(&self, onto: &str) -> Result<()> {
        self.guard_ignored(&self.resolve(onto)?)?;
        self.mutate("rebase", onto, |git| {
            self.refuse_ongoing()?;
            quiet(git).args(["rebase", onto]).run()?;
            Ok(())
        })
    }

    /// Runs an interactive rebase from steps without opening an editor. `base` itself is not rewritten.
    ///
    /// Every commit after `base` must appear in `steps`, so nothing is dropped by accident.
    pub fn rebase_interactive(&self, base: &str, steps: &[RebaseStep]) -> Result<()> {
        let base_id = self.resolve(base)?;
        self.guard_ignored(&base_id)?;
        let steps = self.check_steps(&base_id, steps)?;
        self.mutate("rebase.interactive", base, |git| {
            self.refuse_ongoing()?;
            let todo = self.build_todo(&steps)?;
            // The todo list travels as a git object, so no path ever needs quoting for the shell
            let blob = self
                .git()
                .writes()
                .args(["hash-object", "-w", "--stdin"])
                .stdin(todo)
                .run()?
                .line();
            git.env("GIT_EDITOR", ":")
                .env("GIT_SEQUENCE_EDITOR", format!("git cat-file blob {blob} >"))
                .args(["-c", "rebase.updateRefs=false"])
                .args(["-c", "rebase.missingCommitsCheck=ignore"])
                .args(["rebase", "-i", "--no-autosquash", "--no-rebase-merges", &base_id])
                .run()?;
            Ok(())
        })
    }

    /// Resolves the steps and makes sure they cover exactly the commits after `base`.
    fn check_steps(&self, base: &str, steps: &[RebaseStep]) -> Result<Vec<RebaseStep>> {
        let mut resolved = vec![];
        for step in steps {
            resolved.push(RebaseStep {
                commit: self.resolve(&step.commit)?,
                ..step.clone()
            });
        }
        let output = self
            .git()
            .args(["rev-list", "--parents", &format!("{base}..HEAD")])
            .run()?
            .text();
        // Commit ID mapped to whether it is a merge
        let range: HashMap<&str, bool> = output
            .lines()
            .filter_map(|line| {
                let mut ids = line.split(' ');
                Some((ids.next()?, ids.count() > 1))
            })
            .collect();
        let mut seen = HashSet::new();
        for step in &resolved {
            let short = &step.commit[..10];
            match range.get(step.commit.as_str()) {
                None => {
                    return Err(GitError::invalid(format!(
                        "{short} is not between the base and the current branch"
                    )));
                }
                Some(true) if step.action != RebaseAction::Drop => {
                    return Err(GitError::invalid(format!("{short} is a merge commit"))
                        .with_hint("Interactive rebase flattens history; leave merge commits out."));
                }
                _ => {}
            }
            if !seen.insert(step.commit.as_str()) {
                return Err(GitError::invalid(format!("{short} appears twice")));
            }
        }
        if let Some(missing) = range
            .iter()
            .find(|(id, merge)| !**merge && !seen.contains(**id))
            .map(|(id, _)| &id[..10])
        {
            return Err(GitError::invalid(format!("{missing} is missing from the steps"))
                .with_hint("List every commit, and mark the ones to remove as dropped."));
        }
        let first = resolved.iter().find(|step| step.action != RebaseAction::Drop);
        if first.is_some_and(|step| matches!(step.action, RebaseAction::Squash | RebaseAction::Fixup)) {
            return Err(GitError::invalid(
                "the first kept commit has nothing to be combined with",
            ));
        }
        if resolved.is_empty() {
            return Err(GitError::invalid("there are no commits to rebase"));
        }
        Ok(resolved)
    }

    /// Writes the todo list. New messages are applied beforehand by copying the commit with another message, which
    /// leaves only `pick` and `fixup`: nothing depends on an editor, and skipping a conflicting step later cannot
    /// attach a message to the wrong commit.
    fn build_todo(&self, steps: &[RebaseStep]) -> Result<String> {
        let mut todo = String::new();
        let mut index = 0;
        while index < steps.len() {
            let lead = &steps[index];
            index += 1;
            if lead.action == RebaseAction::Drop {
                todo.push_str(&format!("drop {}\n", lead.commit));
                continue;
            }
            let own = lead
                .message
                .clone()
                .filter(|text| lead.action == RebaseAction::Reword && !text.trim().is_empty());
            let mut message = own;
            let mut followers = String::new();
            while let Some(step) = steps.get(index) {
                match step.action {
                    RebaseAction::Fixup => {}
                    RebaseAction::Squash => {
                        message = Some(
                            match step.message.as_ref().filter(|text| !text.trim().is_empty()) {
                                Some(text) => text.clone(),
                                None => {
                                    let previous = match message {
                                        Some(text) => text,
                                        None => self.message_of(&lead.commit)?,
                                    };
                                    let added = self.message_of(&step.commit)?;
                                    format!("{}\n\n{added}", previous.trim_end())
                                }
                            },
                        );
                    }
                    RebaseAction::Drop => {
                        followers.push_str(&format!("drop {}\n", step.commit));
                        index += 1;
                        continue;
                    }
                    RebaseAction::Pick | RebaseAction::Reword => break,
                }
                followers.push_str(&format!("fixup {}\n", step.commit));
                index += 1;
            }
            let commit = match message {
                Some(message) => self.with_message(&lead.commit, &message)?,
                None => lead.commit.clone(),
            };
            todo.push_str(&format!("pick {commit}\n{followers}"));
        }
        Ok(todo)
    }

    fn message_of(&self, commit: &str) -> Result<String> {
        Ok(self
            .git()
            .args([
                "log",
                "-1",
                "--no-show-signature",
                "--encoding=UTF-8",
                "--format=%B",
                commit,
            ])
            .run()?
            .line())
    }

    /// Copies a commit with a new message, keeping author and dates.
    fn with_message(&self, commit: &str, message: &str) -> Result<Oid> {
        let data = self.git().args(["cat-file", "commit", commit]).run()?.stdout;
        let end = data
            .windows(2)
            .position(|pair| pair == b"\n\n")
            .unwrap_or(data.len());
        let mut copy = vec![];
        let mut skipping = false;
        for line in data[..end].split(|byte| *byte == b'\n') {
            // Continuation lines start with a space. A signature no longer matches, and the new message is UTF-8
            if !line.starts_with(b" ") {
                skipping = line.starts_with(b"gpgsig") || line.starts_with(b"encoding ");
            }
            if !skipping {
                copy.extend_from_slice(line);
                copy.push(b'\n');
            }
        }
        copy.push(b'\n');
        copy.extend_from_slice(message.trim_end().as_bytes());
        copy.push(b'\n');
        Ok(self
            .git()
            .writes()
            .args(["hash-object", "-t", "commit", "-w", "--stdin"])
            .stdin(copy)
            .run()?
            .line())
    }

    /// Cherry-picks commits, oldest to newest.
    pub fn cherry_pick(&self, commits: &[String]) -> Result<()> {
        self.replay("cherry_pick", commits, &["cherry-pick", "--allow-empty"])
    }

    /// Reverts commits; merge commits are reverted against their first parent.
    pub fn revert(&self, commits: &[String]) -> Result<()> {
        self.replay("revert", commits, &["revert", "--no-edit"])
    }

    fn replay(&self, action: &str, commits: &[String], command: &[&str]) -> Result<()> {
        if commits.is_empty() {
            return Err(GitError::invalid("no commits are selected"));
        }
        let mut ids = vec![];
        for commit in commits {
            let id = self.resolve(commit)?;
            if action == "cherry_pick" {
                self.guard_ignored_changes(&id)?;
            }
            ids.push(id);
        }
        let target = match commits {
            [only] => self.subject(&ids[0]).unwrap_or_else(|_| only.clone()),
            _ => format!("{} +{}", self.subject(&ids[0])?, ids.len() - 1),
        };
        self.mutate(action, &target, |git| {
            self.refuse_ongoing()?;
            // Git ignores the mainline for commits with a single parent
            quiet(git).args(command).args(["-m", "1"]).args(&ids).run()?;
            Ok(())
        })
    }

    fn subject(&self, commit: &str) -> Result<String> {
        Ok(self
            .git()
            .args(["log", "-1", "--no-show-signature", "--format=%s", commit])
            .run()?
            .line())
    }

    /// Only files the commit adds can collide with ignored files; the rest of its tree is irrelevant.
    fn guard_ignored_changes(&self, commit: &str) -> Result<()> {
        let added = self
            .git()
            .args([
                "diff-tree",
                "-r",
                "-z",
                "--root",
                "-m",
                "--first-parent",
                "--no-commit-id",
            ])
            .args(["--name-only", "--no-renames", "--diff-filter=A", commit])
            .run()?;
        if added.stdout.is_empty() {
            return Ok(());
        }
        self.guard_ignored(commit)
    }

    /// Continues the ongoing operation without opening an editor.
    pub fn continue_ongoing(&self) -> Result<()> {
        let kind = self.require_ongoing()?;
        self.mutate("continue", kind.label(), |git| {
            let unresolved = self.git().args(["ls-files", "-u"]).run()?;
            if !unresolved.stdout.is_empty() {
                return Err(
                    GitError::new(ErrorCode::Conflict, "some files still have conflicts")
                        .with_hint("Resolve every conflicted file, then continue."),
                );
            }
            let git = quiet(git);
            match kind {
                OngoingKind::Merge => git.args(["commit", "--no-edit"]),
                OngoingKind::Bisect => return Err(kind.unsupported("continue")),
                _ => git.args([kind.command(), "--continue"]),
            }
            .run()?;
            Ok(())
        })
    }

    /// Skips the current commit (rebase, cherry-pick).
    pub fn skip_ongoing(&self) -> Result<()> {
        let kind = self.require_ongoing()?;
        if matches!(kind, OngoingKind::Merge | OngoingKind::Bisect) {
            return Err(kind.unsupported("skip"));
        }
        self.mutate("skip", kind.label(), |git| {
            quiet(git).args([kind.command(), "--skip"]).run()?;
            Ok(())
        })
    }

    /// Aborts the ongoing operation.
    pub fn abort_ongoing(&self) -> Result<()> {
        let kind = self.require_ongoing()?;
        self.mutate("abort", kind.label(), |git| {
            let git = quiet(git);
            match kind {
                OngoingKind::Bisect => git.args(["bisect", "reset"]),
                _ => git.args([kind.command(), "--abort"]),
            }
            .run()?;
            Ok(())
        })
    }

    /// Detects an unfinished operation. A rebase also leaves cherry-pick files behind, so it is checked first.
    pub(crate) fn ongoing_kind(&self) -> Option<OngoingKind> {
        let has = |name: &str| self.git_dir().join(name).exists();
        if has("rebase-merge") {
            return Some(OngoingKind::Rebase);
        }
        if has("rebase-apply") {
            return Some(if has("rebase-apply/applying") {
                OngoingKind::Mailbox
            } else {
                OngoingKind::Rebase
            });
        }
        if has("MERGE_HEAD") {
            return Some(OngoingKind::Merge);
        }
        let set = |name: &str| {
            // Reftable keeps these in the ref database, where only git can look
            has(name)
                || self
                    .git()
                    .args(["rev-parse", "-q", "--verify", name])
                    .output()
                    .is_ok_and(|output| output.code == 0)
        };
        if set("CHERRY_PICK_HEAD") {
            return Some(OngoingKind::CherryPick);
        }
        if set("REVERT_HEAD") {
            return Some(OngoingKind::Revert);
        }
        // Between two commits of a sequence only the todo list remains
        if let Ok(todo) = std::fs::read_to_string(self.git_dir().join("sequencer").join("todo")) {
            return Some(if todo.trim_start().starts_with("revert") {
                OngoingKind::Revert
            } else {
                OngoingKind::CherryPick
            });
        }
        has("BISECT_LOG").then_some(OngoingKind::Bisect)
    }

    fn require_ongoing(&self) -> Result<OngoingKind> {
        self.ongoing_kind().ok_or_else(|| {
            GitError::new(
                ErrorCode::NotFound,
                "no merge, rebase or similar operation is in progress",
            )
            .with_hint("It may have been finished elsewhere. Refresh the status.")
        })
    }

    fn refuse_ongoing(&self) -> Result<()> {
        match self.ongoing_kind() {
            // A bisect allows other operations in between
            None | Some(OngoingKind::Bisect) => Ok(()),
            Some(kind) => Err(GitError::new(
                ErrorCode::Conflict,
                format!("a {} is still in progress", kind.label()),
            )
            .with_hint("Continue or abort it first.")),
        }
    }
}

impl OngoingKind {
    fn command(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::Mailbox => "am",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Bisect => "bisect",
        }
    }

    /// Matches the serialized form of `model::Ongoing`.
    fn label(self) -> &'static str {
        match self {
            Self::CherryPick => "cherry_pick",
            Self::Mailbox => "rebase",
            _ => self.command(),
        }
    }

    fn unsupported(self, verb: &str) -> GitError {
        GitError::invalid(format!("cannot {verb} a {}", self.command()))
    }
}

/// The generic advice talks about pushing, which does not fit local merges.
pub(crate) fn explain_fast_forward(mut error: GitError) -> GitError {
    if error.code == ErrorCode::NonFastForward {
        error.hint = Some("Both sides have new commits. Choose merge or rebase instead.".into());
    }
    error
}
