//! Comparing two places: commits, branches and tags with each other, or with the index and the worktree.
//!
//! Two questions look alike and have different answers: how the final contents differ, and what one side changed since
//! both split. The second needs a common ancestor. When there is none, or more than one, nothing is guessed.

use serde::{Deserialize, Serialize};

use crate::{
    error::{GitError, Result},
    model::{DiffSource, FileChange, Oid},
    repo::Repository,
};

/// One end of a comparison.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum CompareSide {
    /// A commit ID, or preferably the full name of a branch or tag.
    Revision {
        name: String,
    },
    /// The last commit; before the first one, nothing at all.
    Head,
    Index,
    /// Files Git does not track yet are counted but not compared.
    Worktree,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareMode {
    /// The final content of both sides.
    #[default]
    Contents,
    /// What the second side changed since the common ancestor.
    SinceBase,
}

/// Two places as they were when the comparison was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comparison {
    /// The commits both ends were resolved to; `None` for the index and the worktree.
    pub from: Option<Oid>,
    pub to: Option<Oid>,
    /// Commits only reachable from one side. The index and the worktree count as HEAD.
    pub only_from: usize,
    pub only_to: usize,
    /// All best common ancestors. More than one means that the user has to choose.
    pub bases: Vec<Oid>,
    /// The ancestor used, when comparing since it.
    pub base: Option<Oid>,
    /// Part of the history was not downloaded, so ancestors and counts may be incomplete.
    pub shallow: bool,
    /// Where to read the diffs, pinned to commit IDs. `None` when no ancestor can be chosen without guessing.
    pub source: Option<DiffSource>,
    pub files: Vec<FileChange>,
    /// New files that are left out because Git does not track them.
    pub untracked: usize,
}

impl Repository {
    /// `base` is the user's choice when there are several common ancestors.
    pub fn compare(
        &self,
        from: &CompareSide,
        to: &CompareSide,
        mode: CompareMode,
        base: Option<&str>,
    ) -> Result<Comparison> {
        let commit = |side: &CompareSide| match side {
            CompareSide::Revision { name } => self.resolve(name).map(Some),
            _ => Ok(None),
        };
        let (mut from_commit, mut to_commit) = (commit(from)?, commit(to)?);
        // The history of uncommitted content ends at HEAD, which a new repository does not have
        let head = if from_commit.is_none() || to_commit.is_none() {
            self.head_commit()?
        } else {
            None
        };
        if *from == CompareSide::Head {
            from_commit.clone_from(&head);
        }
        if *to == CompareSide::Head {
            to_commit.clone_from(&head);
        }
        let tips = (
            from_commit.clone().or_else(|| head.clone()),
            to_commit.clone().or(head),
        );
        let mut comparison = Comparison {
            from: from_commit.clone(),
            to: to_commit.clone(),
            only_from: 0,
            only_to: 0,
            bases: vec![],
            base: None,
            shallow: self.is_shallow()?,
            source: None,
            files: vec![],
            untracked: 0,
        };
        if let (Some(from), Some(to)) = &tips {
            (comparison.only_from, comparison.only_to) = self.count_apart(from, to)?;
            comparison.bases = self.merge_bases(from, to)?;
        }
        // Compared from here on; the commits above stay unknown for what is not one
        if head_is_missing(from, &from_commit) {
            from_commit = Some(self.empty_tree()?);
        }
        if head_is_missing(to, &to_commit) {
            to_commit = Some(self.empty_tree()?);
        }
        comparison.source = match mode {
            CompareMode::Contents => Some(source_between(from_commit, from, to_commit, to)?),
            CompareMode::SinceBase => {
                comparison.base = match base {
                    Some(base) => {
                        let base = self.resolve(base)?;
                        if !comparison.bases.contains(&base) {
                            // A branch has moved since the choice was offered
                            return Err(GitError::stale(&base));
                        }
                        Some(base)
                    }
                    None => match comparison.bases.as_slice() {
                        [only] => Some(only.clone()),
                        _ => None,
                    },
                };
                match comparison.base.clone() {
                    Some(base) => {
                        let side = CompareSide::Revision { name: base.clone() };
                        Some(source_between(Some(base), &side, to_commit, to)?)
                    }
                    None => None,
                }
            }
        };
        if let Some(source) = &comparison.source {
            comparison.files = self.changed_files(source)?;
            if matches!(source, DiffSource::Local { staged: false, .. }) {
                comparison.untracked = self.untracked(&[])?.len();
            }
        }
        Ok(comparison)
    }

    /// Whether older history was left out when cloning.
    pub fn is_shallow(&self) -> Result<bool> {
        let output = self.git().args(["rev-parse", "--is-shallow-repository"]).run()?;
        Ok(output.line() == "true")
    }

    /// All best common ancestors; empty for unrelated histories.
    pub fn merge_bases(&self, a: &str, b: &str) -> Result<Vec<Oid>> {
        let output = self.git().args(["merge-base", "--all", a, b]).output()?;
        match output.code {
            0 => Ok(output.text().lines().map(str::to_owned).collect()),
            1 => Ok(vec![]),
            _ => Err(self
                .git()
                .args(["merge-base", "--all", a, b])
                .run()
                .err()
                .unwrap_or_else(|| GitError::stale(a))),
        }
    }

    fn count_apart(&self, from: &str, to: &str) -> Result<(usize, usize)> {
        let output = self
            .git()
            .args(["rev-list", "--count", "--left-right"])
            .arg(format!("{from}...{to}"))
            .arg("--")
            .run()?;
        let line = output.line();
        let mut counts = line.split_whitespace().map(|count| count.parse().unwrap_or(0));
        Ok((counts.next().unwrap_or(0), counts.next().unwrap_or(0)))
    }
}

fn head_is_missing(side: &CompareSide, commit: &Option<Oid>) -> bool {
    *side == CompareSide::Head && commit.is_none()
}

fn source_between(
    from_commit: Option<Oid>,
    from: &CompareSide,
    to_commit: Option<Oid>,
    to: &CompareSide,
) -> Result<DiffSource> {
    let local = |commit, side: &CompareSide, reverse| DiffSource::Local {
        commit,
        staged: *side == CompareSide::Index,
        reverse,
    };
    Ok(match (from_commit, to_commit) {
        (Some(from), Some(to)) => DiffSource::Range {
            from,
            to,
            three_dot: false,
        },
        (Some(commit), None) => local(Some(commit), to, false),
        (None, Some(commit)) => local(Some(commit), from, true),
        (None, None) => match (from, to) {
            (CompareSide::Index, CompareSide::Worktree) => local(None, to, false),
            (CompareSide::Worktree, CompareSide::Index) => local(None, from, true),
            _ => return Err(GitError::invalid("both sides are the same")),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        content::ContentSource,
        error::ErrorCode,
        model::{ChangeKind, DiffOptions},
        runner::{Cancel, Git},
        testing::TestRepo,
    };

    fn revision(name: &str) -> CompareSide {
        CompareSide::Revision { name: name.into() }
    }

    fn names(comparison: &Comparison) -> Vec<(&str, ChangeKind)> {
        let files = comparison.files.iter();
        files.map(|file| (file.path.as_str(), file.kind)).collect()
    }

    /// Both branches have a commit of their own.
    fn diverged() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("base", "base\n", "Base");
        repo.git(&["checkout", "-q", "-b", "topic"]);
        repo.commit("theirs", "theirs\n", "Theirs");
        repo.commit("theirs", "theirs 2\n", "Theirs again");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("ours", "ours\n", "Ours");
        repo
    }

    #[test]
    fn final_contents_and_changes_since_the_ancestor_differ() {
        let repo = diverged();
        let (main, topic) = (revision("refs/heads/main"), revision("refs/heads/topic"));
        let compare = |from, to, mode| repo.repo.compare(from, to, mode, None).unwrap();
        let contents = compare(&main, &topic, CompareMode::Contents);
        assert_eq!(
            names(&contents),
            [("ours", ChangeKind::Deleted), ("theirs", ChangeKind::Added)]
        );
        assert_eq!((contents.only_from, contents.only_to), (1, 2));
        let base = repo.git(&["rev-parse", "main~"]);
        assert_eq!(contents.bases, std::slice::from_ref(&base));
        assert_eq!(contents.from.as_deref(), Some(&*repo.git(&["rev-parse", "main"])));
        assert!(!contents.shallow);

        let since = compare(&main, &topic, CompareMode::SinceBase);
        assert_eq!(names(&since), [("theirs", ChangeKind::Added)]);
        assert_eq!(since.base, Some(base));

        // Swapped, additions become deletions
        let swapped = compare(&topic, &main, CompareMode::Contents);
        assert_eq!(
            names(&swapped),
            [("ours", ChangeKind::Added), ("theirs", ChangeKind::Deleted)]
        );
        assert_eq!(names(&compare(&topic, &main, CompareMode::SinceBase)).len(), 1);
        assert!(compare(&main, &main, CompareMode::Contents).files.is_empty());
    }

    #[test]
    fn the_index_is_compared_with_nothing_before_the_first_commit() {
        let repo = TestRepo::new();
        repo.write("a", "one\n");
        repo.git(&["add", "a"]);
        repo.write("a", "one\ntwo\n");
        let compare = |from: &CompareSide, to: &CompareSide| {
            repo.repo.compare(from, to, CompareMode::Contents, None).unwrap()
        };
        for (from, to, kind) in [
            (CompareSide::Head, CompareSide::Index, ChangeKind::Added),
            (CompareSide::Index, CompareSide::Head, ChangeKind::Deleted),
            (CompareSide::Head, CompareSide::Worktree, ChangeKind::Added),
        ] {
            let comparison = compare(&from, &to);
            assert_eq!(names(&comparison), [("a", kind)]);
            assert_eq!((&comparison.from, &comparison.to), (&None, &None));
            let source = comparison.source.unwrap();
            let diff = repo.repo.file_diff(&source, "a", DiffOptions::default()).unwrap();
            assert_eq!(diff.hunks.len(), 1);
            let change = repo
                .repo
                .change_content(&source, "a", None, 1024, &Cancel::new())
                .unwrap();
            assert_eq!(change.deleted, kind == ChangeKind::Deleted);
            let before = repo
                .repo
                .base_content(&source, "a", None, 1024, &Cancel::new())
                .unwrap();
            assert_eq!(before.is_some(), kind == ChangeKind::Deleted);
        }
        // Afterwards it is the commit
        repo.git(&["commit", "-qm", "One"]);
        let comparison = compare(&CompareSide::Head, &CompareSide::Index);
        assert_eq!(comparison.from, repo.repo.head_commit().unwrap());
        assert!(comparison.files.is_empty());
    }

    #[test]
    fn ancestors_are_never_guessed() {
        let repo = diverged();
        repo.git(&["checkout", "-q", "--orphan", "alone"]);
        repo.commit("alone", "alone\n", "Alone");
        let (main, topic, alone) = (revision("main"), revision("topic"), revision("alone"));
        let unrelated = repo
            .repo
            .compare(&main, &alone, CompareMode::SinceBase, None)
            .unwrap();
        assert!(unrelated.bases.is_empty() && unrelated.source.is_none() && unrelated.files.is_empty());
        let contents = repo
            .repo
            .compare(&main, &alone, CompareMode::Contents, None)
            .unwrap();
        assert!(contents.source.is_some() && !contents.files.is_empty());

        // Merged into each other, both tips before the merges are best common ancestors
        let (a, b) = (
            repo.git(&["rev-parse", "main"]),
            repo.git(&["rev-parse", "topic"]),
        );
        for (branch, other) in [("main", &b), ("topic", &a)] {
            repo.git(&["checkout", "-q", "-f", branch]);
            repo.git(&["merge", "-q", "--no-edit", other]);
        }
        repo.commit("later", "later\n", "Later");
        let compare = |base: Option<&str>| repo.repo.compare(&main, &topic, CompareMode::SinceBase, base);
        let several = compare(None).unwrap();
        assert_eq!(several.bases.len(), 2);
        assert_eq!((several.base, several.source), (None, None));
        let chosen = compare(Some(&a)).unwrap();
        assert_eq!(chosen.base, Some(a));
        assert_eq!(
            names(&chosen),
            [("later", ChangeKind::Added), ("theirs", ChangeKind::Added)]
        );
        let outdated = compare(Some("main")).unwrap_err();
        assert_eq!(outdated.code, ErrorCode::StalePlan);
        assert!(compare(Some("--all")).is_err());
    }

    #[test]
    fn a_shallow_history_is_admitted() {
        let origin = diverged();
        let (plain, path) = (origin.sibling("plain"), origin.sibling("shallow"));
        origin.git(&["clone", "-q", "--bare", ".", &plain.to_string_lossy()]);
        Git::bare()
            .writes()
            .args(["clone", "-q", "--depth=1", "--no-single-branch"])
            .arg(format!("file://{}", plain.display()))
            .arg(&path)
            .run()
            .unwrap();
        let repo = Repository::open(&path).unwrap();
        let (main, topic) = (revision("origin/main"), revision("origin/topic"));
        let since = repo.compare(&main, &topic, CompareMode::SinceBase, None).unwrap();
        assert!(since.shallow && since.source.is_none());
        let contents = repo.compare(&main, &topic, CompareMode::Contents, None).unwrap();
        assert_eq!(contents.files.len(), 2);
    }

    #[test]
    fn commits_compare_with_the_index_and_the_worktree_in_both_directions() {
        let repo = TestRepo::new();
        let old = repo.commit("f", "one\ntwo\n", "One");
        repo.commit("f", "one\n", "Two");
        repo.write("f", "staged\n");
        repo.git(&["add", "f"]);
        repo.write("f", "worktree\n");
        repo.write("untracked", "x\n");
        let old = revision(&old);
        let first_line = |comparison: &Comparison| {
            let source = comparison.source.clone().unwrap();
            assert_eq!(names(comparison), [("f", ChangeKind::Modified)]);
            let diff = repo.repo.file_diff(&source, "f", DiffOptions::default()).unwrap();
            let lines = diff.hunks.iter().flat_map(|hunk| &hunk.lines);
            let (old, new) = repo.repo.content_sides(&source).unwrap();
            assert_ne!(old, Some(new));
            lines
                .map(|line| format!("{:?} {}", line.kind, line.text.trim()))
                .collect::<Vec<_>>()
        };
        let compare = |from: &CompareSide, to: &CompareSide| {
            repo.repo.compare(from, to, CompareMode::Contents, None).unwrap()
        };
        let worktree = compare(&old, &CompareSide::Worktree);
        assert_eq!(worktree.untracked, 1);
        assert_eq!(
            first_line(&worktree),
            ["Removed one", "Removed two", "Added worktree"]
        );
        let back = compare(&CompareSide::Worktree, &old);
        assert_eq!(first_line(&back), ["Removed worktree", "Added one", "Added two"]);
        assert_eq!(back.files[0].additions, Some(2));
        let index = compare(&old, &CompareSide::Index);
        assert_eq!(index.untracked, 0);
        assert_eq!(first_line(&index).last().unwrap(), "Added staged");
        assert_eq!(
            first_line(&compare(&CompareSide::Index, &CompareSide::Worktree)),
            ["Removed staged", "Added worktree"]
        );
        let reversed = compare(&CompareSide::Worktree, &CompareSide::Index);
        assert_eq!(first_line(&reversed), ["Removed worktree", "Added staged"]);
        assert_eq!(
            repo.repo.content_sides(&reversed.source.unwrap()).unwrap(),
            (Some(ContentSource::Worktree), ContentSource::Index)
        );
        let same = repo.repo.compare(
            &CompareSide::Index,
            &CompareSide::Index,
            CompareMode::Contents,
            None,
        );
        assert!(same.is_err());
        // The worktree belongs to HEAD, so its ancestor with an older commit is that commit
        let since = repo
            .repo
            .compare(&old, &CompareSide::Worktree, CompareMode::SinceBase, None)
            .unwrap();
        assert_eq!(first_line(&since).len(), 3);
    }

    #[test]
    fn reversed_renames_keep_both_names() {
        let repo = TestRepo::new();
        let old = repo.commit("old name", &"same\n".repeat(30), "Old");
        repo.git(&["mv", "old name", "new name"]);
        let comparison = repo
            .repo
            .compare(&CompareSide::Index, &revision(&old), CompareMode::Contents, None)
            .unwrap();
        assert_eq!(names(&comparison), [("old name", ChangeKind::Renamed)]);
        assert_eq!(comparison.files[0].old_path.as_deref(), Some("new name"));
        let diff = repo
            .repo
            .file_diff(&comparison.source.unwrap(), "old name", DiffOptions::default())
            .unwrap();
        assert_eq!(diff.change.kind, ChangeKind::Renamed);
    }
}
