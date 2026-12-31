//! Merge, rebase, cherry-pick and revert. Conflicts return `Conflict` and leave the operation in progress.

use std::collections::{HashMap, HashSet};

use crate::{
    error::{ErrorCode, GitError, Result},
    integration::{RebaseOptions, short_ref},
    model::Oid,
    repo::Repository,
    rework::Draft,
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

/// One commit that comes out of an interactive rebase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combined {
    /// The commits it is made of, oldest first. Never empty.
    pub commits: Vec<Oid>,
    /// `None` keeps the message of the first commit.
    pub message: Option<String>,
}

/// Groups the steps into the commits they produce. A preview and the rebase itself share this, so that what is shown
/// is what happens. Dropped commits are left out.
pub fn combine(
    steps: &[RebaseStep],
    message_of: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<Vec<Combined>> {
    let given = |step: &RebaseStep| step.message.clone().filter(|text| !text.trim().is_empty());
    let mut groups: Vec<Combined> = vec![];
    for step in steps {
        let commit = step.commit.clone();
        match (step.action, groups.last_mut()) {
            (RebaseAction::Drop, _) => {}
            (RebaseAction::Fixup, Some(group)) => group.commits.push(commit),
            (RebaseAction::Squash, Some(group)) => {
                let message = match given(step) {
                    Some(text) => text,
                    None => {
                        let previous = match &group.message {
                            Some(text) => text.clone(),
                            None => message_of(&group.commits[0])?,
                        };
                        format!("{}\n\n{}", previous.trim_end(), message_of(&commit)?)
                    }
                };
                group.message = Some(message);
                group.commits.push(commit);
            }
            _ => groups.push(Combined {
                message: given(step).filter(|_| step.action == RebaseAction::Reword),
                commits: vec![commit],
            }),
        }
    }
    Ok(groups)
}

/// Runs right before the change, while no other writer of this process can interfere.
pub(crate) type Recheck<'a> = &'a dyn Fn() -> Result<()>;

/// The git command that owns the unfinished operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OngoingKind {
    Merge,
    Rebase,
    /// `git am`.
    Mailbox,
    CherryPick,
    Revert,
    Bisect,
}

/// Runs without ever opening an editor. `:` is git's built-in no-op, so no shell tool is needed on Windows.
fn quiet(git: Git) -> Git {
    git.env("GIT_EDITOR", ":").env("GIT_SEQUENCE_EDITOR", ":")
}

fn run_merge(git: Git, revision: &str, mode: MergeMode, overwrite: &str) -> Result<()> {
    let git = quiet(git).args(["merge", "--no-edit", overwrite]);
    // Explicit options, so `merge.ff` in the user's configuration cannot change the meaning
    let git = match mode {
        MergeMode::Auto => git.arg("--ff"),
        MergeMode::FastForwardOnly => git.arg("--ff-only"),
        MergeMode::NoFastForward => git.arg("--no-ff"),
        MergeMode::Squash => git.args(["--ff", "--squash"]),
    };
    git.arg(revision).run().map_err(explain_fast_forward)?;
    Ok(())
}

/// `base` replaces `onto` as the place where the commits go.
fn run_rebase(git: Git, onto: &str, base: Option<&str>, options: RebaseOptions) -> Result<()> {
    let flags = [
        (options.autostash, "--autostash"),
        (options.keep_merges, "--rebase-merges"),
    ];
    quiet(git)
        .arg("rebase")
        .args(flags.iter().filter(|(on, _)| *on).map(|(_, flag)| flag))
        .args(base.into_iter().flat_map(|base| ["--onto", base]))
        .arg(onto)
        .run()?;
    Ok(())
}

impl Repository {
    /// Merges into the current branch.
    pub fn merge(&self, revision: &str, mode: MergeMode) -> Result<()> {
        self.merge_checked(revision, mode, &|| Ok(()))
    }

    pub(crate) fn merge_checked(&self, revision: &str, mode: MergeMode, recheck: Recheck) -> Result<()> {
        let overwrite = self.guard_ignored_merge(&self.resolve(revision)?)?;
        self.mutate("merge", short_ref(revision), |git| {
            self.refuse_ongoing()?;
            recheck()?;
            run_merge(git, revision, mode, overwrite)
        })
    }

    /// Takes back the given reverts and then merges, as one step. When the first part stops at a conflict, that has to
    /// be finished before the merge can be asked for again.
    pub(crate) fn restore_and_merge(
        &self,
        reverts: &[Oid],
        revision: &str,
        mode: MergeMode,
        recheck: Recheck,
    ) -> Result<()> {
        let overwrite = self.guard_ignored_merge(&self.resolve(revision)?)?;
        for revert in reverts {
            self.guard_ignored_since(Some(revert), &self.resolve(&format!("{revert}^1"))?)?;
        }
        self.mutate("merge.restore", short_ref(revision), |git| {
            self.refuse_ongoing()?;
            recheck()?;
            let head = self.resolve("HEAD")?;
            let done = self
                .run_replay(&git, OngoingKind::Revert, 1, reverts)
                .and_then(|()| run_merge(git.clone(), revision, mode, overwrite));
            if done.is_err()
                && !self.ongoing_blocks()
                && self.git().args(["ls-files", "-u"]).run()?.stdout.is_empty()
            {
                // Refused for another reason than a conflict: half of it alone was never asked for. Local changes stay
                git.args(["reset", "-q", "--keep", &head]).run()?;
            }
            done
        })
    }

    /// Rebases the current branch onto `onto`.
    pub fn rebase(&self, onto: &str) -> Result<()> {
        self.rebase_with(onto, RebaseOptions::default())
    }

    pub fn rebase_with(&self, onto: &str, options: RebaseOptions) -> Result<()> {
        self.rebase_checked(onto, options, &|| Ok(()))
    }

    pub(crate) fn rebase_checked(&self, onto: &str, options: RebaseOptions, recheck: Recheck) -> Result<()> {
        let onto_id = self.resolve(onto)?;
        self.guard_ignored(&onto_id)?;
        self.guard_replayed(&onto_id, "HEAD")?;
        self.mutate("rebase", short_ref(onto), |git| {
            self.refuse_ongoing()?;
            recheck()?;
            run_rebase(git, onto, None, options)
        })
    }

    /// Like `rebase_checked`, with commits in between that take back the given reverts.
    pub(crate) fn restore_and_rebase(
        &self,
        reverts: &[Oid],
        onto: &str,
        options: RebaseOptions,
        recheck: Recheck,
    ) -> Result<()> {
        let onto_id = self.resolve(onto)?;
        self.guard_ignored(&onto_id)?;
        self.guard_replayed(&onto_id, "HEAD")?;
        self.mutate("rebase.restore", short_ref(onto), |git| {
            self.refuse_ongoing()?;
            recheck()?;
            // Made beside the worktree, so a conflict here is found before anything changes
            let base = self.with_restored(&self.resolve(onto)?, reverts)?;
            self.guard_ignored(&base)?;
            run_rebase(git, onto, Some(&base), options)
        })
    }

    /// Runs an interactive rebase from steps without opening an editor. `base` itself is not rewritten.
    ///
    /// Every commit after `base` must appear in `steps`, so nothing is dropped by accident.
    pub fn rebase_interactive(&self, base: &str, steps: &[RebaseStep]) -> Result<()> {
        self.rebase_interactive_checked(base, steps, false, &|| Ok(()))
    }

    pub(crate) fn rebase_interactive_checked(
        &self,
        base: &str,
        steps: &[RebaseStep],
        autostash: bool,
        recheck: Recheck,
    ) -> Result<()> {
        let base_id = self.resolve(base)?;
        self.guard_ignored(&base_id)?;
        self.guard_replayed(&base_id, "HEAD")?;
        let steps = self.check_steps(&base_id, steps)?;
        self.mutate("rebase.interactive", base, |git| {
            self.refuse_ongoing()?;
            recheck()?;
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
                .args(["rebase", "-i", "--no-autosquash", "--no-rebase-merges"])
                .args(autostash.then_some("--autostash"))
                .arg(&base_id)
                .run()?;
            Ok(())
        })
    }

    /// Resolves the steps and makes sure they cover exactly the commits after `base`.
    pub(crate) fn check_steps(&self, base: &str, steps: &[RebaseStep]) -> Result<Vec<RebaseStep>> {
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
                        .with_hint("This way of rebasing flattens history; leave merge commits out."));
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
        for group in combine(steps, &mut |id| self.message_of(id))? {
            let lead = &group.commits[0];
            let commit = match group.message {
                Some(message) => self.with_message(lead, &message)?,
                None => lead.clone(),
            };
            todo.push_str(&format!("pick {commit}\n"));
            for follower in &group.commits[1..] {
                todo.push_str(&format!("fixup {follower}\n"));
            }
        }
        for step in steps.iter().filter(|step| step.action == RebaseAction::Drop) {
            todo.push_str(&format!("drop {}\n", step.commit));
        }
        Ok(todo)
    }

    pub(crate) fn message_of(&self, commit: &str) -> Result<String> {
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
    pub(crate) fn with_message(&self, commit: &str, message: &str) -> Result<Oid> {
        let data = self.git().args(["cat-file", "commit", commit]).run()?.stdout;
        self.write_commit(&Draft::of(&data).message(message))
    }

    /// Cherry-picks commits, oldest to newest.
    pub fn cherry_pick(&self, commits: &[String]) -> Result<()> {
        self.replay(OngoingKind::CherryPick, commits, 1, &|| Ok(()))
    }

    /// Reverts commits; merge commits are reverted against their first parent.
    pub fn revert(&self, commits: &[String]) -> Result<()> {
        self.replay(OngoingKind::Revert, commits, 1, &|| Ok(()))
    }

    /// `mainline` is the parent that merge commits are compared with, counted from 1.
    pub(crate) fn replay(
        &self,
        kind: OngoingKind,
        commits: &[String],
        mainline: usize,
        recheck: Recheck,
    ) -> Result<()> {
        if commits.is_empty() {
            return Err(GitError::invalid("no commits are selected"));
        }
        let mut ids = vec![];
        for commit in commits {
            let id = self.resolve(commit)?;
            // Root commits have no parent; picking one brings in its whole tree
            let parent = self
                .resolve(&format!("{id}^{mainline}"))
                .or_else(|_| self.resolve(&format!("{id}^1")))
                .ok();
            match (kind, parent) {
                (OngoingKind::Revert, Some(parent)) => {
                    self.guard_ignored_since(Some(&id), &parent)?;
                }
                (OngoingKind::Revert, None) => {}
                (_, parent) => {
                    self.guard_ignored_since(parent.as_deref(), &id)?;
                }
            }
            ids.push(id);
        }
        let target = match commits {
            [only] => self.subject(&ids[0]).unwrap_or_else(|_| only.clone()),
            _ => format!("{} +{}", self.subject(&ids[0])?, ids.len() - 1),
        };
        self.mutate(kind.label(), &target, |git| {
            self.refuse_ongoing()?;
            recheck()?;
            self.run_replay(&git, kind, mainline, &ids)
        })
    }

    fn run_replay(&self, git: &Git, kind: OngoingKind, mainline: usize, ids: &[Oid]) -> Result<()> {
        let result = quiet(git.clone())
            .args(kind.replay_command())
            // Git ignores mainline 1 for commits with a single parent
            .args(["-m", &mainline.to_string()])
            .args(ids)
            .run();
        if result.is_err() && self.git_dir().join("sequencer").exists() && self.stopped_at()?.is_none() {
            // Git gave up before it started a commit, for example because an untracked file is in the way. Its own
            // `--continue` would leave that commit out without a word, so nothing is left half done
            quiet(git.clone()).args([kind.command(), "--abort"]).run()?;
        }
        result?;
        Ok(())
    }

    /// The commit a cherry-pick or revert is working on.
    pub(crate) fn stopped_at(&self) -> Result<Option<Oid>> {
        for name in ["CHERRY_PICK_HEAD", "REVERT_HEAD"] {
            // Asking git also covers reftable, which has no such files
            let output = self.git().args(["rev-parse", "-q", "--verify", name]).output()?;
            if output.code == 0 {
                return Ok(Some(output.line()));
            }
        }
        Ok(None)
    }

    /// The commit that a stopped cherry-pick or revert should do next but could not even start. `--continue` would
    /// skip it, because git takes the first entry of its list for finished once no commit is in progress.
    pub(crate) fn unstarted_replay(&self) -> Result<Option<Oid>> {
        let dir = self.git_dir().join("sequencer");
        let (Ok(todo), Ok(last)) = (
            std::fs::read_to_string(dir.join("todo")),
            std::fs::read_to_string(dir.join("abort-safety")),
        ) else {
            return Ok(None);
        };
        // HEAD moves when the commit was finished by hand
        if self.stopped_at()?.is_some() || self.resolve("HEAD")? != last.trim() {
            return Ok(None);
        }
        match todo.split_whitespace().nth(1) {
            Some(id) => self.resolve(id).map(Some),
            None => Ok(None),
        }
    }

    fn subject(&self, commit: &str) -> Result<String> {
        Ok(self
            .git()
            .args(["log", "-1", "--no-show-signature", "--format=%s", commit])
            .run()?
            .line())
    }

    /// Protects ignored files from a merge with the given commit. Returns what `guard_ignored` does.
    pub(crate) fn guard_ignored_merge(&self, commit: &str) -> Result<&'static str> {
        let base = self.git().args(["merge-base", "HEAD", commit]).output()?;
        let base = Some(base.line()).filter(|id| base.code == 0 && !id.is_empty());
        self.guard_ignored_since(base.as_deref(), commit)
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
            self.learn_resolutions();
            let git = quiet(git);
            if matches!(kind, OngoingKind::CherryPick | OngoingKind::Revert)
                && let Some(next) = self.unstarted_replay()?
            {
                // Git allows a single commit in the middle of a sequence, and `--continue` then goes on after it
                git.clone()
                    .args(kind.replay_command())
                    .args(["-m", "1", &next])
                    .run()?;
            }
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

    /// Whether an unfinished operation prevents starting another one. A bisect does not.
    pub(crate) fn ongoing_blocks(&self) -> bool {
        self.refuse_ongoing().is_err()
    }

    pub(crate) fn refuse_ongoing(&self) -> Result<()> {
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

    fn replay_command(self) -> &'static [&'static str] {
        match self {
            Self::Revert => &["revert", "--no-edit"],
            _ => &["cherry-pick", "--allow-empty"],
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conflict::Resolution, testing::TestRepo};

    fn step(repo: &TestRepo, action: RebaseAction, revision: &str, message: Option<&str>) -> RebaseStep {
        RebaseStep {
            action,
            commit: repo.repo.resolve(revision).unwrap(),
            message: message.map(str::to_owned),
        }
    }

    fn subjects(repo: &TestRepo) -> Vec<String> {
        let log = repo.git(&["log", "--reverse", "--format=%s"]);
        log.lines().map(str::to_owned).collect()
    }

    /// Commits `base`, then `a` to `e`, each adding a file.
    fn line() -> TestRepo {
        let repo = TestRepo::new();
        for name in ["base", "a", "b", "c", "d", "e"] {
            repo.commit(name, name, name);
        }
        repo
    }

    #[test]
    fn merge_modes_ignore_user_configuration() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.git(&["branch", "main2"]);
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("t", "t", "topic");
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["config", "merge.ff", "only"]);
        repo.repo.merge("topic", MergeMode::NoFastForward).unwrap();
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
        repo.repo.undo().unwrap();
        repo.git(&["config", "merge.ff", "false"]);
        repo.repo.merge("topic", MergeMode::Squash).unwrap();
        assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "t");
        repo.repo.undo().unwrap();
        repo.repo.merge("topic", MergeMode::Auto).unwrap();
        assert_eq!(
            repo.git(&["rev-parse", "HEAD"]),
            repo.git(&["rev-parse", "topic"])
        );
        repo.git(&["switch", "-q", "main2"]);
        repo.commit("m", "m", "diverged");
        let error = repo.repo.merge("topic", MergeMode::FastForwardOnly).unwrap_err();
        assert_eq!(error.code, ErrorCode::NonFastForward);
        assert!(error.hint.unwrap().contains("merge or rebase"));
    }

    #[test]
    fn interactive_rebase_reorders_rewords_and_combines() {
        let repo = line();
        let steps = [
            step(
                &repo,
                RebaseAction::Reword,
                "HEAD~3",
                Some("B 改名 \"quoted\" $HOME `x`\n\n# 正文"),
            ),
            step(&repo, RebaseAction::Pick, "HEAD~4", None),
            step(&repo, RebaseAction::Squash, "HEAD~2", None),
            step(&repo, RebaseAction::Drop, "HEAD~1", None),
            step(&repo, RebaseAction::Fixup, "HEAD", None),
        ];
        repo.repo.rebase_interactive("HEAD~5", &steps).unwrap();
        assert_eq!(subjects(&repo), ["base", "B 改名 \"quoted\" $HOME `x`", "a"]);
        assert_eq!(repo.git(&["log", "-1", "--format=%B"]).trim(), "a\n\nc");
        assert!(
            repo.git(&["log", "-1", "--format=%B", "HEAD~1"])
                .contains("# 正文")
        );
        assert_eq!(repo.git(&["ls-files"]), "a\nb\nbase\nc\ne");
        assert_eq!(repo.git(&["log", "-1", "--format=%an"]), "测试者");
        repo.git(&["fsck", "--strict"]);
        repo.repo.undo().unwrap();
        assert_eq!(subjects(&repo), ["base", "a", "b", "c", "d", "e"]);
    }

    #[test]
    fn interactive_rebase_keeps_messages_across_conflicts() {
        let repo = TestRepo::new();
        repo.commit("f", "0\n", "base");
        repo.commit("f", "1\n", "one");
        repo.commit("f", "2\n", "two");
        repo.commit("g", "g", "three");
        let steps = [
            step(&repo, RebaseAction::Drop, "HEAD~2", None),
            step(&repo, RebaseAction::Reword, "HEAD~1", Some("二")),
            step(&repo, RebaseAction::Reword, "HEAD", Some("三")),
        ];
        let error = repo.repo.rebase_interactive("HEAD~3", &steps).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(repo.repo.ongoing_kind(), Some(OngoingKind::Rebase));
        assert!(repo.repo.conflict("f").unwrap().theirs_label.contains("二"));
        repo.repo.resolve_conflict("f", &Resolution::Theirs).unwrap();
        repo.repo.continue_ongoing().unwrap();
        assert_eq!(subjects(&repo), ["base", "二", "三"]);
        repo.repo.undo().unwrap();
        // Skipping the conflicting commit must not attach its message to another one
        repo.repo.skip_ongoing().unwrap();
        assert_eq!(subjects(&repo), ["base", "三"]);
    }

    #[test]
    fn interactive_rebase_refuses_incomplete_plans() {
        let repo = line();
        let pick = |revision: &str| step(&repo, RebaseAction::Pick, revision, None);
        let plans = [
            vec![pick("HEAD")],
            vec![pick("HEAD~1"), pick("HEAD"), pick("HEAD")],
            vec![pick("HEAD~2"), pick("HEAD~1"), pick("HEAD")],
            vec![step(&repo, RebaseAction::Fixup, "HEAD~1", None), pick("HEAD")],
        ];
        for plan in plans {
            let error = repo.repo.rebase_interactive("HEAD~2", &plan).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument);
        }
        assert_eq!(repo.repo.journal(10).unwrap(), vec![]);
        let all = [
            step(&repo, RebaseAction::Drop, "HEAD~1", None),
            step(&repo, RebaseAction::Drop, "HEAD", None),
        ];
        repo.repo.rebase_interactive("HEAD~2", &all).unwrap();
        assert_eq!(subjects(&repo), ["base", "a", "b", "c"]);
    }

    #[test]
    fn reverts_and_picks_merge_commits() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("t", "t", "topic");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main");
        repo.repo.merge("topic", MergeMode::Auto).unwrap();
        let merge = repo.git(&["rev-parse", "HEAD"]);
        let last = repo.commit("n", "n", "after");
        repo.repo.revert(&[last, merge.clone()]).unwrap();
        assert_eq!(repo.git(&["ls-files"]), "a\nm");
        repo.repo.cherry_pick(&[merge]).unwrap();
        assert_eq!(repo.git(&["ls-files"]), "a\nm\nt");
    }

    #[test]
    fn untracked_leftovers_do_not_block_merges() {
        let repo = TestRepo::new();
        repo.write("local.cfg", "shared");
        repo.commit("a", "a", "one");
        repo.git(&["add", "local.cfg"]);
        repo.git(&["commit", "-qm", "tracked by mistake"]);
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("t", "t", "topic");
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["rm", "-q", "--cached", "local.cfg"]);
        repo.commit(".gitignore", "local.cfg\n", "stop tracking");
        repo.write("local.cfg", "my own");
        repo.repo.merge("topic", MergeMode::Auto).unwrap();
        assert_eq!(repo.read("local.cfg"), "my own");
        // Reverting the removal would write the file again
        let removal = repo.git(&["log", "--format=%H", "--grep=stop tracking"]);
        assert_eq!(
            repo.repo.revert(&[removal]).unwrap_err().code,
            ErrorCode::DirtyWorktree
        );
        assert_eq!(repo.read("local.cfg"), "my own");
    }

    #[test]
    fn needs_an_operation_in_progress() {
        let repo = line();
        for result in [
            repo.repo.continue_ongoing(),
            repo.repo.skip_ongoing(),
            repo.repo.abort_ongoing(),
        ] {
            assert_eq!(result.unwrap_err().code, ErrorCode::NotFound);
        }
        assert!(repo.repo.cherry_pick(&[]).is_err());
        assert!(repo.repo.merge("--abort", MergeMode::Auto).is_err());
        repo.write("a", "dirty");
        assert_eq!(
            repo.repo.rebase("HEAD~1").unwrap_err().code,
            ErrorCode::DirtyWorktree
        );
    }

    #[test]
    fn a_rebase_leaves_other_branches_where_they_are() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        repo.git(&["branch", "onto"]);
        repo.commit("b", "1", "two");
        repo.git(&["switch", "-q", "-c", "topic"]);
        repo.commit("c", "1", "three");
        let main = repo.git(&["rev-parse", "main"]);
        repo.git(&["switch", "-q", "onto"]);
        repo.commit("d", "1", "elsewhere");
        repo.git(&["switch", "-q", "topic"]);
        repo.git(&["config", "rebase.updateRefs", "true"]);
        repo.repo.rebase("onto").unwrap();
        assert_eq!(repo.git(&["rev-parse", "main"]), main);
    }
}
