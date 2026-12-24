//! Copying or reverting several commits: what would happen, in which order, and how far a stopped sequence got.

use std::collections::{HashMap, HashSet};

use crate::{
    error::{GitError, Result},
    integrate::OngoingKind,
    journal::nul_split,
    model::{Oid, Ongoing},
    repo::Repository,
    rewrite::CommitTitle,
};

/// More commits than this are not copied one by one.
pub const MAX_SEQUENCE: usize = 200;
/// More paths than this are not passed to git; the search for copies then covers all files.
const MAX_PATHS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayAction {
    CherryPick,
    Revert,
}

/// Why a commit probably needs no replay. A user may still insist, for example after a revert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayNote {
    /// The current branch already contains this very commit.
    AlreadyIncluded,
    /// The current branch has a commit that makes the same change.
    SameChange,
    /// It changes no files.
    Empty,
    /// It is to be reverted but never was part of the current branch.
    NotIncluded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayCommit {
    pub title: CommitTitle,
    /// The parents of a merge commit; empty for all others.
    pub merge_parents: Vec<CommitTitle>,
    pub note: Option<ReplayNote>,
    /// Files with uncommitted changes, or untracked ones, that this commit would write to.
    pub in_the_way: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayPlan {
    pub action: ReplayAction,
    /// The branch that gets the new commits; `None` when HEAD is detached.
    pub branch: Option<String>,
    pub head: Oid,
    /// In the order they are replayed: dependencies first when copying, the latest change first when reverting.
    pub commits: Vec<ReplayCommit>,
    /// The commits come from separate lines of history, so their order is only a guess.
    pub order_unclear: bool,
    /// Something else is unfinished.
    pub ongoing: bool,
    /// Git refuses to start while something is staged.
    pub staged: bool,
}

/// Why a stopped operation is not going on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Conflict,
    /// Nothing of the commit is left to apply.
    Empty,
    /// Conflicts are resolved; the commit is still to be made.
    Ready,
    /// The commit could not even be started, for example because an untracked file is in the way.
    NotStarted,
}

/// How far a stopped rebase, cherry-pick or revert got. Read from the repository alone, so it does not matter who
/// started the operation or whether the program was restarted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceProgress {
    pub kind: Ongoing,
    /// The branch being changed.
    pub branch: Option<String>,
    /// Where the branch was before the operation.
    pub original: Oid,
    /// A rebase puts the commits on top of this one.
    pub onto: Option<Oid>,
    pub done: Vec<CommitTitle>,
    pub current: Option<(CommitTitle, Stop)>,
    /// Files changed by the current commit.
    pub current_files: usize,
    pub remaining: Vec<CommitTitle>,
}

impl Repository {
    /// Works out how the given commits would be copied or reverted. Changes nothing.
    pub fn replay_plan(&self, action: ReplayAction, commits: &[String]) -> Result<ReplayPlan> {
        if commits.is_empty() {
            return Err(GitError::invalid("no commits are selected"));
        }
        if commits.len() > MAX_SEQUENCE {
            return Err(
                GitError::invalid(format!("more than {MAX_SEQUENCE} commits are selected"))
                    .with_hint("Merge or rebase the branch instead, or take fewer commits."),
            );
        }
        let ids = commits
            .iter()
            .map(|commit| self.resolve(commit))
            .collect::<Result<HashSet<Oid>>>()?;
        let head = self.resolve("HEAD")?;
        // Newest first, never a commit before the ones built on it
        let mut sorted = vec![];
        self.git()
            .args(["rev-list", "--topo-order"])
            .args(&ids)
            .stream(b'\n', |line| {
                let id = String::from_utf8_lossy(line);
                if ids.contains(id.as_ref()) {
                    sorted.push(id.into_owned());
                }
                sorted.len() < ids.len()
            })?;
        let mut order_unclear = false;
        for pair in sorted.windows(2) {
            order_unclear |= !self.is_ancestor(&pair[1], &pair[0])?;
        }
        let status = self.status()?;
        let changed: HashSet<&str> = status
            .staged
            .iter()
            .chain(&status.unstaged)
            .chain(&status.conflicts)
            .flat_map(|file| file.old_path.iter().chain([&file.path]))
            .map(String::as_str)
            .collect();
        let output = self
            .git()
            .args(["rev-list", "--stdin"])
            .stdin(format!("{}\n^{head}\n", sorted.join("\n")))
            .run()?
            .text();
        let missing: HashSet<&str> = output.lines().collect();
        let mut found = vec![];
        let mut touched = HashSet::new();
        for title in self.titles(&sorted)? {
            let parents = self.parents(&title.id)?;
            let paths = self.touched(&title.id, parents.first().map(String::as_str))?;
            let note = match action {
                _ if paths.is_empty() => Some(ReplayNote::Empty),
                ReplayAction::CherryPick if !missing.contains(title.id.as_str()) => {
                    Some(ReplayNote::AlreadyIncluded)
                }
                ReplayAction::Revert if missing.contains(title.id.as_str()) => Some(ReplayNote::NotIncluded),
                _ => None,
            };
            let mut in_the_way: Vec<String> = paths
                .iter()
                .filter(|path| changed.contains(path.as_str()))
                .cloned()
                .collect();
            in_the_way.sort();
            touched.extend(paths);
            found.push(ReplayCommit {
                title,
                merge_parents: match parents.len() {
                    0 | 1 => vec![],
                    _ => self.titles(&parents)?,
                },
                note,
                in_the_way,
            });
        }
        if action == ReplayAction::CherryPick {
            let copied = self.already_copied(&head, &found, &touched)?;
            for commit in &mut found {
                if commit.note.is_none() && copied.contains(&commit.title.id) {
                    commit.note = Some(ReplayNote::SameChange);
                }
            }
            found.reverse();
        }
        Ok(ReplayPlan {
            action,
            branch: status.branch,
            head,
            commits: found,
            order_unclear,
            ongoing: self.ongoing_blocks(),
            staged: !status.staged.is_empty(),
        })
    }

    /// Replays some of the planned commits in the given order, if the repository still looks exactly as in `plan`.
    ///
    /// A merge commit has to be replayed alone, with `mainline` naming the parent it is compared with (from 1).
    pub fn replay_planned(&self, plan: &ReplayPlan, commits: &[Oid], mainline: Option<usize>) -> Result<()> {
        let mut chosen = vec![];
        for id in commits {
            let commit = plan
                .commits
                .iter()
                .find(|commit| commit.title.id == *id)
                .ok_or_else(|| GitError::invalid(format!("{id} is not part of the plan")))?;
            if chosen.contains(&commit) {
                return Err(GitError::invalid(format!("{id} appears twice")));
            }
            chosen.push(commit);
        }
        let merge = chosen.iter().find(|commit| !commit.merge_parents.is_empty());
        let mainline = match (merge, mainline) {
            (None, _) => 1,
            (Some(_), _) if chosen.len() > 1 => {
                return Err(GitError::invalid("a merge commit can only be replayed alone")
                    .with_hint("Take the merge commit and the others one after the other."));
            }
            (Some(merge), Some(parent)) if (1..=merge.merge_parents.len()).contains(&parent) => parent,
            (Some(_), _) => {
                return Err(GitError::invalid("a merge commit needs a parent to compare with")
                    .with_hint("Choose which side of the merge to keep."));
            }
        };
        let all: Vec<String> = plan
            .commits
            .iter()
            .map(|commit| commit.title.id.clone())
            .collect();
        let recheck = || {
            if self.replay_plan(plan.action, &all)? == *plan {
                return Ok(());
            }
            Err(GitError::stale("the current branch or the files in the worktree"))
        };
        // Refused before anything is recorded
        recheck()?;
        if plan.ongoing || plan.staged || chosen.iter().any(|commit| !commit.in_the_way.is_empty()) {
            return Err(GitError::invalid("something is in the way of these commits")
                .with_hint("Finish the operation in progress, and commit or stash your changes first."));
        }
        let kind = match plan.action {
            ReplayAction::CherryPick => OngoingKind::CherryPick,
            ReplayAction::Revert => OngoingKind::Revert,
        };
        self.replay(kind, commits, mainline, &recheck)
    }

    fn parents(&self, commit: &str) -> Result<Vec<Oid>> {
        let output = self
            .git()
            .args(["rev-list", "--parents", "--no-walk", commit])
            .run()?;
        Ok(output.line().split(' ').skip(1).map(str::to_owned).collect())
    }

    /// Paths that differ between a commit and its parent.
    fn touched(&self, commit: &str, parent: Option<&str>) -> Result<Vec<String>> {
        let git = self.git().args([
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--no-commit-id",
        ]);
        let output = match parent {
            Some(parent) => git.args([parent, commit]),
            None => git.args(["--root", commit]),
        }
        .run()?;
        Ok(nul_split(&output.stdout).map(|path| path.text()).collect())
    }

    /// Commits whose change is already in the history of `head` under another ID.
    fn already_copied(
        &self,
        head: &str,
        commits: &[ReplayCommit],
        touched: &HashSet<String>,
    ) -> Result<HashSet<Oid>> {
        let mut seen: HashMap<Oid, bool> = HashMap::new();
        // Newest first, so one walk usually covers all of them
        for commit in commits {
            if commit.note.is_some()
                || !commit.merge_parents.is_empty()
                || seen.contains_key(&commit.title.id)
            {
                continue;
            }
            let range = format!("{head}...{}", commit.title.id);
            let mut git = self.git().env("GIT_LITERAL_PATHSPECS", "1").args([
                "rev-list",
                "--cherry-mark",
                "--right-only",
                "--no-merges",
                &range,
                "--",
            ]);
            // Comparing changes reads every diff, so other files are left out of it
            if touched.len() <= MAX_PATHS {
                git = git.args(touched);
            }
            for line in git.run()?.text().lines() {
                let id = line.trim_start_matches(['=', '+']);
                seen.insert(id.to_owned(), line.starts_with('='));
            }
        }
        Ok(seen
            .into_iter()
            .filter(|(_, copied)| *copied)
            .map(|(id, _)| id)
            .collect())
    }

    /// How far a stopped rebase, cherry-pick or revert got; `None` when there is none, or when it is of a kind that
    /// does not keep a list of commits.
    pub fn sequence_progress(&self) -> Result<Option<SequenceProgress>> {
        match self.ongoing_kind() {
            Some(OngoingKind::Rebase) => self.rebase_progress(),
            Some(kind @ (OngoingKind::CherryPick | OngoingKind::Revert)) => {
                self.replay_progress(kind).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn rebase_progress(&self) -> Result<Option<SequenceProgress>> {
        let dir = self.git_dir().join("rebase-merge");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        // Missing for the older `apply` backend, and while the operation is just being finished
        let (Some(original), Some(onto)) = (read("orig-head"), read("onto")) else {
            return Ok(None);
        };
        let mut done = listed(&read("done").unwrap_or_default());
        let stopped = read("stopped-sha").and_then(|_| done.pop());
        let current = match stopped {
            Some(id) => Some((self.title(&id)?, self.stop_reason()?)),
            None => None,
        };
        let head_name = read("head-name").unwrap_or_default();
        Ok(Some(SequenceProgress {
            kind: Ongoing::Rebase,
            branch: head_name.trim().strip_prefix("refs/heads/").map(str::to_owned),
            original: original.trim().to_owned(),
            onto: Some(onto.trim().to_owned()),
            done: self.titles(&done)?,
            current_files: self.count_files(&current)?,
            current,
            remaining: self.titles(&listed(&read("git-rebase-todo").unwrap_or_default()))?,
        }))
    }

    fn replay_progress(&self, kind: OngoingKind) -> Result<SequenceProgress> {
        let dir = self.git_dir().join("sequencer");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        let head = self.resolve("HEAD")?;
        // A single commit is replayed without such a list
        let original = read("head").map_or(head.clone(), |id| id.trim().to_owned());
        let current = if let Some(id) = self.stopped_at()? {
            Some((self.title(&id)?, self.stop_reason()?))
        } else if let Some(id) = self.unstarted_replay()? {
            Some((self.title(&id)?, Stop::NotStarted))
        } else {
            None
        };
        // The first entry is the one in progress, or was finished by hand
        let remaining: Vec<String> = listed(&read("todo").unwrap_or_default())
            .into_iter()
            .skip(1)
            .collect();
        Ok(SequenceProgress {
            kind: if kind == OngoingKind::Revert {
                Ongoing::Revert
            } else {
                Ongoing::CherryPick
            },
            branch: self.current_branch()?,
            // Git keeps no list of what is finished, but the new commits themselves tell
            done: self.titles_between(&original, &head, MAX_SEQUENCE)?,
            original,
            onto: None,
            current_files: self.count_files(&current)?,
            current,
            remaining: self.titles(&remaining)?,
        })
    }

    fn count_files(&self, current: &Option<(CommitTitle, Stop)>) -> Result<usize> {
        let Some((title, _)) = current else {
            return Ok(0);
        };
        let parents = self.parents(&title.id)?;
        Ok(self
            .touched(&title.id, parents.first().map(String::as_str))?
            .len())
    }

    fn stop_reason(&self) -> Result<Stop> {
        if !self.git().args(["ls-files", "-u"]).run()?.stdout.is_empty() {
            return Ok(Stop::Conflict);
        }
        let output = self
            .git()
            .args(["diff-index", "--cached", "--quiet", "HEAD", "--"])
            .output()?;
        Ok(if output.code == 0 {
            Stop::Empty
        } else {
            Stop::Ready
        })
    }
}

/// The commits named by a todo list, without the dropped ones.
fn listed(todo: &str) -> Vec<String> {
    todo.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let verb = words.next()?;
            let commit = words.find(|word| !word.starts_with('-'))?;
            let known = [
                "pick", "p", "reword", "r", "edit", "e", "squash", "s", "fixup", "f", "revert",
            ];
            known.contains(&verb).then(|| commit.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conflict::Resolution, error::ErrorCode, testing::TestRepo};

    fn subjects(commits: &[CommitTitle]) -> Vec<&str> {
        commits.iter().map(|title| title.subject.as_str()).collect()
    }

    fn planned(plan: &ReplayPlan) -> Vec<&str> {
        plan.commits
            .iter()
            .map(|commit| commit.title.subject.as_str())
            .collect()
    }

    fn ids(plan: &ReplayPlan) -> Vec<Oid> {
        plan.commits
            .iter()
            .map(|commit| commit.title.id.clone())
            .collect()
    }

    /// `main` is the maintenance branch; `dev` has three fixes with other work in between. The second fix conflicts.
    fn fixes() -> (TestRepo, Vec<Oid>) {
        let repo = TestRepo::new();
        repo.commit("app", "1\n", "release");
        repo.git(&["switch", "-qc", "dev"]);
        let first = repo.commit("one", "fixed", "fix one");
        repo.commit("feature", "x", "feature");
        let second = repo.commit("app", "2\n", "fix two");
        let third = repo.commit("three", "fixed", "fix three");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("app", "maintenance\n", "maintenance");
        // In the wrong order on purpose
        (repo, vec![third, first, second])
    }

    #[test]
    fn three_fixes_continue_after_a_conflict_and_a_restart() {
        let (repo, picked) = fixes();
        let plan = repo.repo.replay_plan(ReplayAction::CherryPick, &picked).unwrap();
        assert_eq!(planned(&plan), ["fix one", "fix two", "fix three"]);
        assert_eq!(plan.branch.as_deref(), Some("main"));
        assert!(!plan.order_unclear && plan.commits.iter().all(|commit| commit.note.is_none()));
        assert_eq!(repo.repo.journal(10).unwrap(), vec![]);
        let error = repo.repo.replay_planned(&plan, &ids(&plan), None).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);

        let again = Repository::open(repo.path()).unwrap();
        let progress = again.sequence_progress().unwrap().unwrap();
        assert_eq!(progress.kind, Ongoing::CherryPick);
        assert_eq!(subjects(&progress.done), ["fix one"]);
        let (current, stop) = progress.current.unwrap();
        assert_eq!((current.subject.as_str(), stop), ("fix two", Stop::Conflict));
        assert_eq!(progress.current_files, 1);
        assert_eq!(subjects(&progress.remaining), ["fix three"]);
        // Starting over would copy the first fix twice
        let error = again.replay_planned(&plan, &ids(&plan), None).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);

        again.resolve_conflict("app", &Resolution::Theirs).unwrap();
        let progress = again.sequence_progress().unwrap().unwrap();
        assert_eq!(progress.current.unwrap().1, Stop::Ready);
        again.continue_ongoing().unwrap();
        assert_eq!(again.sequence_progress().unwrap(), None);
        assert_eq!(
            repo.git(&["log", "--reverse", "--format=%s"]),
            "release\nmaintenance\nfix one\nfix two\nfix three"
        );
        let error = again.replay_planned(&plan, &ids(&plan), None).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
    }

    #[test]
    fn aborting_restores_the_branch_and_unrelated_changes() {
        let (repo, picked) = fixes();
        let head = repo.git(&["rev-parse", "HEAD"]);
        repo.write("notes", "mine");
        let plan = repo.repo.replay_plan(ReplayAction::CherryPick, &picked).unwrap();
        assert!(repo.repo.replay_planned(&plan, &ids(&plan), None).is_err());
        assert_ne!(repo.git(&["rev-parse", "HEAD"]), head);
        repo.repo.abort_ongoing().unwrap();
        assert_eq!(repo.git(&["rev-parse", "main"]), head);
        assert_eq!(repo.git(&["status", "--porcelain"]), "?? notes");
        assert_eq!(repo.read("notes"), "mine");
    }

    #[test]
    fn marks_what_the_branch_already_has() {
        let (repo, picked) = fixes();
        repo.git(&["cherry-pick", &picked[1]]);
        repo.git(&["switch", "-q", "dev"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "nothing"]);
        repo.git(&["switch", "-q", "main"]);
        let list = ["dev".into(), "main".into(), picked[0].clone(), picked[1].clone()];
        let plan = repo.repo.replay_plan(ReplayAction::CherryPick, &list).unwrap();
        let note = |subject: &str, id: &str| {
            let commit = plan
                .commits
                .iter()
                .find(|commit| commit.title.id == repo.repo.resolve(id).unwrap());
            let commit = commit.unwrap_or_else(|| panic!("{subject}"));
            assert_eq!(commit.title.subject, subject);
            commit.note
        };
        assert_eq!(note("nothing", "dev"), Some(ReplayNote::Empty));
        assert_eq!(note("fix one", "main"), Some(ReplayNote::AlreadyIncluded));
        assert_eq!(note("fix one", &picked[1]), Some(ReplayNote::SameChange));
        assert_eq!(note("fix three", &picked[0]), None);
        assert!(plan.order_unclear, "two separate lines");
        let plan = repo.repo.replay_plan(ReplayAction::Revert, &picked[..1]).unwrap();
        assert_eq!(plan.commits[0].note, Some(ReplayNote::NotIncluded));
    }

    #[test]
    fn a_redundant_commit_stops_as_empty_and_is_skipped() {
        let (repo, picked) = fixes();
        // The same content with other changes, so the comparison cannot tell in advance
        repo.write("one", "fixed");
        repo.write("other", "x");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "by hand"]);
        let list = [picked[1].clone(), picked[0].clone()];
        let plan = repo.repo.replay_plan(ReplayAction::CherryPick, &list).unwrap();
        assert!(repo.repo.replay_planned(&plan, &ids(&plan), None).is_err());
        let progress = repo.repo.sequence_progress().unwrap().unwrap();
        assert_eq!(progress.current.unwrap().1, Stop::Empty);
        repo.repo.skip_ongoing().unwrap();
        assert_eq!(repo.git(&["log", "-2", "--format=%s"]), "fix three\nby hand");
        assert_eq!(repo.repo.sequence_progress().unwrap(), None);
    }

    #[test]
    fn reverts_the_latest_change_first_and_leaves_the_remote_alone() {
        let repo = TestRepo::new();
        repo.commit("f", "1\n", "one");
        let two = repo.commit("f", "2\n", "two");
        let three = repo.commit("f", "3\n", "three");
        repo.add_origin();
        let plan = repo
            .repo
            .replay_plan(ReplayAction::Revert, &[two, three])
            .unwrap();
        assert_eq!(planned(&plan), ["three", "two"]);
        repo.repo.replay_planned(&plan, &ids(&plan), None).unwrap();
        assert_eq!(repo.read("f"), "1\n");
        assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "5");
        assert_eq!(
            repo.git(&["ls-remote", "origin", "refs/heads/main"])[..40],
            plan.head[..40]
        );
        // The same request again does not revert the reverts
        let error = repo.repo.replay_planned(&plan, &ids(&plan), None).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
    }

    #[test]
    fn merges_need_a_parent_and_come_alone() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("t", "t", "topic");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main");
        repo.git(&["merge", "-q", "--no-edit", "topic"]);
        let both = ["HEAD".to_owned(), "HEAD~1".to_owned()];
        let plan = repo.repo.replay_plan(ReplayAction::Revert, &both).unwrap();
        assert_eq!(subjects(&plan.commits[0].merge_parents), ["main", "topic"]);
        let refused = |plan: &ReplayPlan, ids: &[Oid], mainline| {
            let error = repo.repo.replay_planned(plan, ids, mainline).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument);
        };
        refused(&plan, &ids(&plan), Some(1));
        let plan = repo.repo.replay_plan(ReplayAction::Revert, &both[..1]).unwrap();
        refused(&plan, &ids(&plan), None);
        refused(&plan, &ids(&plan), Some(3));
        refused(&plan, &["0".repeat(40)], Some(1));
        repo.repo.replay_planned(&plan, &ids(&plan), Some(2)).unwrap();
        assert_eq!(repo.git(&["ls-files"]), "a\nt");
    }

    #[test]
    fn files_in_the_way_are_named_and_nothing_is_left_out() {
        let (repo, picked) = fixes();
        let list = [picked[1].clone(), picked[0].clone()];
        repo.write("three", "mine");
        let plan = repo.repo.replay_plan(ReplayAction::CherryPick, &list).unwrap();
        assert_eq!(plan.commits[1].in_the_way, ["three"]);
        let error = repo.repo.replay_planned(&plan, &ids(&plan), None).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        // Even without the preview nothing stays half done
        let head = repo.git(&["rev-parse", "HEAD"]);
        let error = repo.repo.cherry_pick(&ids(&plan)).unwrap_err();
        assert_eq!(error.code, ErrorCode::DirtyWorktree);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.repo.sequence_progress().unwrap(), None);
        assert_eq!(repo.read("three"), "mine");
    }

    #[test]
    fn continuing_retries_a_commit_that_could_not_start() {
        let (repo, picked) = fixes();
        let order = [&picked[1], &picked[2], &picked[0]].map(|id| id.clone());
        assert!(repo.repo.cherry_pick(&order).is_err());
        repo.repo.resolve_conflict("app", &Resolution::Theirs).unwrap();
        repo.write("three", "mine");
        let error = repo.repo.continue_ongoing().unwrap_err();
        assert_eq!(error.code, ErrorCode::DirtyWorktree);
        let progress = repo.repo.sequence_progress().unwrap().unwrap();
        assert_eq!(subjects(&progress.done), ["fix one", "fix two"]);
        assert_eq!(progress.current.unwrap().1, Stop::NotStarted);
        assert!(repo.repo.continue_ongoing().is_err(), "the file is still there");
        std::fs::remove_file(repo.path().join("three")).unwrap();
        repo.repo.continue_ongoing().unwrap();
        assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "fix three");
        assert_eq!(repo.repo.sequence_progress().unwrap(), None);
    }

    #[test]
    fn a_commit_finished_in_the_terminal_counts_as_done() {
        let (repo, picked) = fixes();
        let order = [&picked[2], &picked[0]].map(|id| id.clone());
        assert!(repo.repo.cherry_pick(&order).is_err());
        repo.write("app", "by hand");
        repo.git(&["commit", "-qam", "by hand"]);
        let progress = repo.repo.sequence_progress().unwrap().unwrap();
        assert_eq!(subjects(&progress.done), ["by hand"]);
        assert_eq!(progress.current, None);
        assert_eq!(subjects(&progress.remaining), ["fix three"]);
        repo.repo.continue_ongoing().unwrap();
        assert_eq!(repo.git(&["log", "-2", "--format=%s"]), "fix three\nby hand");
    }

    #[test]
    fn reports_a_rebase() {
        let (repo, _) = fixes();
        repo.git(&["switch", "-q", "dev"]);
        let head = repo.git(&["rev-parse", "HEAD"]);
        assert!(repo.repo.rebase("main").is_err());
        let progress = repo.repo.sequence_progress().unwrap().unwrap();
        assert_eq!(progress.branch.as_deref(), Some("dev"));
        assert_eq!(progress.original, head);
        assert_eq!(progress.onto, Some(repo.git(&["rev-parse", "main"])));
        assert_eq!(subjects(&progress.done), ["fix one", "feature"]);
        assert_eq!(progress.current.unwrap().0.subject, "fix two");
        assert_eq!(subjects(&progress.remaining), ["fix three"]);
    }
}
