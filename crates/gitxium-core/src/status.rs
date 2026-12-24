//! Worktree status.

use std::{collections::HashMap, path::Path};

use crate::{
    diff::{change_kind, join, lossy},
    error::Result,
    model::{ChangeKind, DiffSource, FileChange, Ongoing, Status},
    repo::Repository,
};

impl Repository {
    /// Returns branch, files and ongoing operation in one call (`git status --porcelain=v2 -z`), with line counts.
    /// Bare repositories only report the branch.
    pub fn status(&self) -> Result<Status> {
        if self.is_bare() {
            return self.bare_status();
        }
        let output = self
            .git()
            .args([
                // A copy would otherwise name its source like a rename does, although the source stays as it is
                "-c",
                "status.renames=true",
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--untracked-files=all",
                "--find-renames",
            ])
            .run()?;
        let (mut status, untracked) = parse_status(&output.stdout);
        // Clean worktrees are the common case and need no further processes
        let (staged, unstaged) = join(
            || self.count_changes(&DiffSource::Staged, &mut status.staged),
            || self.count_changes(&DiffSource::Unstaged, &mut status.unstaged),
        );
        staged?;
        unstaged?;
        status.unstaged.extend(self.untracked_changes(untracked));
        status.ongoing = self.ongoing()?;
        Ok(status)
    }

    fn bare_status(&self) -> Result<Status> {
        let branch = self
            .git()
            .args(["symbolic-ref", "--short", "-q", "HEAD"])
            .output()?;
        Ok(Status {
            branch: (branch.code == 0).then(|| branch.line()),
            head: self.head_commit()?,
            ..Status::default()
        })
    }

    fn count_changes(&self, source: &DiffSource, changes: &mut [FileChange]) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let counts: HashMap<_, _> = self
            .tracked_changes(source, &[])?
            .into_iter()
            .map(|change| (change.path, (change.additions, change.deletions)))
            .collect();
        for change in changes {
            if let Some((additions, deletions)) = counts.get(&change.path) {
                change.additions = *additions;
                change.deletions = *deletions;
            }
        }
        Ok(())
    }

    /// Reads the state files git keeps in this worktree's git directory.
    pub(crate) fn ongoing(&self) -> Result<Option<Ongoing>> {
        let dir = self.git_dir();
        // Rebase goes first: it also leaves CHERRY_PICK_HEAD behind while stopped.
        // `rebase-apply/applying` belongs to `git am`, which rebase commands cannot continue
        if dir.join("rebase-merge").is_dir()
            || (dir.join("rebase-apply").is_dir() && !dir.join("rebase-apply/applying").exists())
        {
            return Ok(Some(Ongoing::Rebase));
        }
        if dir.join("MERGE_HEAD").exists() {
            return Ok(Some(Ongoing::Merge));
        }
        for (name, ongoing) in [
            ("CHERRY_PICK_HEAD", Ongoing::CherryPick),
            ("REVERT_HEAD", Ongoing::Revert),
        ] {
            if self.has_pseudo_ref(name)? {
                return Ok(Some(ongoing));
            }
        }
        // Between two commits of a sequence, only the todo list tells what is going on
        if let Some(ongoing) = sequencer_action(dir) {
            return Ok(Some(ongoing));
        }
        if dir.join("BISECT_LOG").exists() {
            return Ok(Some(Ongoing::Bisect));
        }
        Ok(None)
    }

    fn has_pseudo_ref(&self, name: &str) -> Result<bool> {
        if self.git_dir().join(name).exists() {
            return Ok(true);
        }
        // Reftable repositories keep these refs in the table instead of files
        if !self.common_dir().join("reftable").is_dir() {
            return Ok(false);
        }
        let output = self.git().args(["rev-parse", "-q", "--verify", name]).output()?;
        Ok(output.code == 0)
    }
}

fn sequencer_action(git_dir: &Path) -> Option<Ongoing> {
    let todo = std::fs::read_to_string(git_dir.join("sequencer/todo")).ok()?;
    match todo.split_whitespace().next()? {
        "pick" | "p" => Some(Ongoing::CherryPick),
        "revert" => Some(Ongoing::Revert),
        _ => None,
    }
}

/// Returns the status and the untracked paths.
fn parse_status(data: &[u8]) -> (Status, Vec<String>) {
    let mut status = Status::default();
    let mut untracked = vec![];
    let mut records = data.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        match record.first() {
            Some(b'#') => parse_header(&lossy(record), &mut status),
            // 1 XY sub mH mI mW hH hI path
            Some(b'1') => parse_change(record, 9, None, &mut status),
            // 2 XY sub mH mI mW hH hI score path NUL original path
            Some(b'2') => parse_change(record, 10, records.next(), &mut status),
            // u XY sub m1 m2 m3 mW h1 h2 h3 path
            Some(b'u') => {
                if let Some(path) = record.splitn(11, |byte| *byte == b' ').nth(10) {
                    status
                        .conflicts
                        .push(file_change(ChangeKind::Conflicted, path, None, submodule(record)));
                }
            }
            Some(b'?') => untracked.push(lossy(record.get(2..).unwrap_or_default())),
            _ => {}
        }
    }
    (status, untracked)
}

fn parse_header(line: &str, status: &mut Status) {
    let mut parts = line.splitn(3, ' ').skip(1);
    let (Some(key), Some(value)) = (parts.next(), parts.next()) else {
        return;
    };
    match key {
        "branch.oid" if value != "(initial)" => status.head = Some(value.to_owned()),
        "branch.head" if value != "(detached)" => status.branch = Some(value.to_owned()),
        "branch.upstream" => status.upstream = Some(value.to_owned()),
        // Missing when the upstream branch has been deleted
        "branch.ab" => {
            for part in value.split(' ') {
                if let Some(ahead) = part.strip_prefix('+') {
                    status.ahead = ahead.parse().unwrap_or(0);
                } else if let Some(behind) = part.strip_prefix('-') {
                    status.behind = behind.parse().unwrap_or(0);
                }
            }
        }
        _ => {}
    }
}

fn submodule(record: &[u8]) -> bool {
    record.get(5) == Some(&b'S')
}

fn parse_change(record: &[u8], fields: usize, original: Option<&[u8]>, status: &mut Status) {
    let Some(path) = record.splitn(fields, |byte| *byte == b' ').nth(fields - 1) else {
        return;
    };
    let is_submodule = submodule(record);
    for (state, list) in [(record[2], &mut status.staged), (record[3], &mut status.unstaged)] {
        if state != b'.' {
            // The original path belongs to the side that was renamed
            let original = original.filter(|_| matches!(state, b'R' | b'C'));
            list.push(file_change(change_kind(state), path, original, is_submodule));
        }
    }
}

fn file_change(kind: ChangeKind, path: &[u8], original: Option<&[u8]>, is_submodule: bool) -> FileChange {
    FileChange {
        path: lossy(path),
        old_path: original.map(lossy),
        kind,
        additions: None,
        deletions: None,
        is_submodule,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runner::Git, testing::TestRepo};

    fn paths(changes: &[FileChange]) -> Vec<(&str, ChangeKind)> {
        changes
            .iter()
            .map(|change| (change.path.as_str(), change.kind))
            .collect()
    }

    /// `main` and `side` both changed `f`.
    fn diverged() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("f", "base\n", "base");
        repo.git(&["checkout", "-qb", "side"]);
        repo.commit("f", "theirs\n", "theirs");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("f", "ours\n", "ours");
        repo
    }

    fn fails(repo: &TestRepo, args: &[&str]) {
        assert!(repo.repo.git().writes().args(args).run().is_err(), "{args:?}");
    }

    #[test]
    fn new_repository() {
        let repo = TestRepo::new();
        let status = repo.repo.status().unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.head, None);
        assert!(status.is_clean());
        repo.write("a", "1\n2\n");
        repo.git(&["add", "a"]);
        let status = repo.repo.status().unwrap();
        assert_eq!(paths(&status.staged), [("a", ChangeKind::Added)]);
        assert_eq!(status.staged[0].additions, Some(2));
    }

    #[test]
    fn every_kind_of_change() {
        let repo = TestRepo::new();
        for name in ["both", "deleted", "removed", "old name 中"] {
            repo.write(name, format!("{name}\n1\n2\n3\n4\n"));
        }
        repo.write(".gitignore", "ignored\n");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "one"]);
        repo.write("both", "staged\n");
        repo.git(&["add", "both"]);
        repo.write("both", "staged\nmore\n");
        std::fs::remove_file(repo.path().join("deleted")).unwrap();
        repo.git(&["rm", "-q", "removed"]);
        repo.git(&["mv", "old name 中", "new name 文"]);
        repo.write("dir/un tracked", "1\n2");
        repo.write("ignored", "x");
        repo.write("intent", "x\n");
        repo.git(&["add", "-N", "intent"]);

        let status = repo.repo.status().unwrap();
        assert_eq!(
            paths(&status.staged),
            [
                ("both", ChangeKind::Modified),
                ("new name 文", ChangeKind::Renamed),
                ("removed", ChangeKind::Deleted),
            ]
        );
        assert_eq!(status.staged[1].old_path.as_deref(), Some("old name 中"));
        assert_eq!(
            (status.staged[0].additions, status.staged[0].deletions),
            (Some(1), Some(5))
        );
        assert_eq!(
            paths(&status.unstaged),
            [
                ("both", ChangeKind::Modified),
                ("deleted", ChangeKind::Deleted),
                ("intent", ChangeKind::Added),
                ("dir/un tracked", ChangeKind::Untracked),
            ]
        );
        let additions: Vec<_> = status.unstaged.iter().map(|change| change.additions).collect();
        assert_eq!(additions, [Some(1), Some(0), Some(1), Some(2)]);
        assert_eq!(status.head, Some(repo.git(&["rev-parse", "HEAD"])));
    }

    #[test]
    fn upstream_and_detached_head() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        repo.add_origin();
        repo.commit("a", "2", "two");
        repo.commit("a", "3", "three");
        let status = repo.repo.status().unwrap();
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!((status.ahead, status.behind), (2, 0));
        repo.git(&["branch", "-q", "keep"]);
        repo.git(&["push", "-q", "origin", "main"]);
        repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
        let status = repo.repo.status().unwrap();
        assert_eq!((status.ahead, status.behind), (0, 1));
        repo.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
        let status = repo.repo.status().unwrap();
        assert_eq!((status.ahead, status.behind), (0, 0));
        repo.git(&["checkout", "-q", "--detach"]);
        assert_eq!(repo.repo.status().unwrap().branch, None);
    }

    #[test]
    fn merge_and_rebase_conflicts() {
        let repo = diverged();
        fails(&repo, &["merge", "side"]);
        let status = repo.repo.status().unwrap();
        assert_eq!(status.ongoing, Some(Ongoing::Merge));
        assert_eq!(paths(&status.conflicts), [("f", ChangeKind::Conflicted)]);
        assert!(status.staged.is_empty() && status.unstaged.is_empty());
        repo.git(&["merge", "--abort"]);
        for backend in ["--merge", "--apply"] {
            fails(&repo, &["rebase", backend, "side"]);
            assert_eq!(repo.repo.status().unwrap().ongoing, Some(Ongoing::Rebase));
            repo.git(&["rebase", "--abort"]);
        }
        assert_eq!(repo.repo.status().unwrap().ongoing, None);
    }

    #[test]
    fn cherry_pick_revert_and_bisect() {
        let repo = diverged();
        repo.git(&["checkout", "-q", "side"]);
        repo.commit("g", "g\n", "extra");
        repo.git(&["checkout", "-q", "main"]);
        fails(&repo, &["cherry-pick", "side~1", "side"]);
        assert_eq!(repo.repo.status().unwrap().ongoing, Some(Ongoing::CherryPick));
        // Committing by hand removes CHERRY_PICK_HEAD while more commits are waiting
        repo.write("f", "both\n");
        repo.git(&["commit", "-qam", "resolved"]);
        assert!(!repo.path().join(".git/CHERRY_PICK_HEAD").exists());
        assert_eq!(repo.repo.status().unwrap().ongoing, Some(Ongoing::CherryPick));
        repo.git(&["cherry-pick", "--quit"]);
        fails(&repo, &["revert", "--no-edit", "HEAD~1"]);
        assert_eq!(repo.repo.status().unwrap().ongoing, Some(Ongoing::Revert));
        repo.git(&["revert", "--abort"]);
        repo.git(&["bisect", "start"]);
        assert_eq!(repo.repo.status().unwrap().ongoing, Some(Ongoing::Bisect));
    }

    #[test]
    fn linked_worktrees_have_their_own_state() {
        let repo = diverged();
        let path = repo.sibling("linked");
        repo.git(&["worktree", "add", "-q", "-b", "topic", &path.to_string_lossy()]);
        assert!(Git::at(&path).writes().args(["merge", "side"]).run().is_err());
        let linked = Repository::open(&path).unwrap().status().unwrap();
        assert_eq!(linked.ongoing, Some(Ongoing::Merge));
        assert_eq!(linked.branch.as_deref(), Some("topic"));
        assert_eq!(repo.repo.status().unwrap().ongoing, None);
    }

    #[test]
    fn bare_repository_reports_its_branch() {
        let repo = TestRepo::new();
        let head = repo.commit("a", "1", "one");
        let bare = Repository::open(repo.add_origin()).unwrap();
        let status = bare.status().unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.head, Some(head));
    }

    #[test]
    fn user_configuration_does_not_hide_changes() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n2\n3\n", "one");
        repo.git(&["config", "status.showUntrackedFiles", "no"]);
        repo.git(&["config", "status.renames", "false"]);
        repo.git(&["config", "status.showStash", "true"]);
        repo.write("dir/new", "");
        repo.git(&["mv", "a", "b"]);
        let status = repo.repo.status().unwrap();
        assert_eq!(paths(&status.staged), [("b", ChangeKind::Renamed)]);
        assert_eq!(paths(&status.unstaged), [("dir/new", ChangeKind::Untracked)]);
    }
}
