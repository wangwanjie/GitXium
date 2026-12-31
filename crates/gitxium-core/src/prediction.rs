//! Which files would conflict, found out in a temporary object store before anything is changed.

use crate::{
    error::{ErrorCode, GitError, Result},
    integration::{IntegrationPlan, Strategy},
    model::Oid,
    repo::Repository,
    rewrite::CommitTitle,
    runner::{Cancel, git_version},
};

/// Commits that are tried one after the other; more would keep the user waiting.
const MAX_TRIED: usize = 100;
/// `git merge-tree --write-tree`.
const FOR_MERGE: (u32, u32) = (2, 38);
/// `git merge-tree --merge-base`.
const FOR_REPLAY: (u32, u32) = (2, 40);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prediction {
    Clean,
    Conflicts {
        files: Vec<String>,
        /// The commit at which a rebase would stop first; later ones may conflict as well.
        at: Option<CommitTitle>,
    },
    Unknown(Unpredictable),
}

/// Why nothing can be said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unpredictable {
    /// The installed Git is older than this version.
    OldGit(u32, u32),
    TooManyCommits,
    /// Merges are made again, which cannot be tried in advance.
    Merges,
    /// There is nothing to compare with, for example for the first commit.
    NoBase,
}

/// Whether this version of Git can try `needed`. An unknown version is asked and may say no itself.
fn supports(version: Option<(u32, u32)>, needed: (u32, u32)) -> bool {
    version.is_none_or(|version| version >= needed)
}

/// Whether `try_merge` can take the common ancestor from the caller.
pub(crate) fn can_replay() -> bool {
    supports(git_version(), FOR_REPLAY)
}

pub(crate) enum Tried {
    Tree(Oid),
    Conflicts(Vec<String>),
}

impl Repository {
    /// Tries what `integrate` would do. Changes nothing, not even the object store.
    pub fn predict(
        &self,
        plan: &IntegrationPlan,
        strategy: Strategy,
        keep_merges: bool,
        cancel: &Cancel,
    ) -> Result<Prediction> {
        match strategy {
            Strategy::FastForward => Ok(Prediction::Clean),
            // Moving forward never conflicts, and a merge commit then has the content of the other side
            _ if plan.own_count == 0 => Ok(Prediction::Clean),
            Strategy::Rebase if keep_merges && plan.own_merges > 0 => {
                Ok(Prediction::Unknown(Unpredictable::Merges))
            }
            Strategy::Rebase => {
                let output = self
                    .git()
                    // Git leaves out what the other side already has in the same form
                    .args(["rev-list", "--reverse", "--topo-order", "--no-merges"])
                    .args(["--cherry-pick", "--right-only"])
                    .arg(format!("{}...{}", plan.source_head, plan.head))
                    .run()?
                    .text();
                let commits: Vec<Oid> = output.lines().map(str::to_owned).collect();
                self.predict_replay(&plan.source_head, &commits, cancel)
            }
            Strategy::Merge | Strategy::MergeCommit | Strategy::Squash => {
                if !supports(git_version(), FOR_MERGE) {
                    return Ok(old_git(FOR_MERGE));
                }
                let view = self.scratch_view()?;
                Ok(
                    match view.try_merge(None, &plan.head, &plan.source_head, cancel)? {
                        Tried::Tree(_) => Prediction::Clean,
                        Tried::Conflicts(files) => Prediction::Conflicts { files, at: None },
                    },
                )
            }
        }
    }

    /// Tries putting `commits`, oldest first, on top of `onto`.
    pub fn predict_replay(&self, onto: &str, commits: &[Oid], cancel: &Cancel) -> Result<Prediction> {
        if !supports(git_version(), FOR_REPLAY) {
            return Ok(old_git(FOR_REPLAY));
        }
        if commits.len() > MAX_TRIED {
            return Ok(Prediction::Unknown(Unpredictable::TooManyCommits));
        }
        let view = self.scratch_view()?;
        let mut tip = self.resolve(onto)?;
        for commit in commits {
            let parents = self
                .git()
                .args(["rev-list", "-1", "--parents", commit])
                .run()?
                .line();
            let parents: Vec<&str> = parents.split(' ').skip(1).collect();
            let [parent] = parents[..] else {
                return Ok(Prediction::Unknown(if parents.is_empty() {
                    Unpredictable::NoBase
                } else {
                    Unpredictable::Merges
                }));
            };
            if parent == tip {
                tip = commit.clone();
                continue;
            }
            match view.try_merge(Some(parent), &tip, commit, cancel)? {
                Tried::Tree(tree) => tip = view.stand_in(&tree, &tip)?,
                Tried::Conflicts(files) => {
                    return Ok(Prediction::Conflicts {
                        files,
                        at: Some(self.title(commit)?),
                    });
                }
            }
        }
        Ok(Prediction::Clean)
    }

    /// Merges into the object store, without touching index or worktree.
    pub(crate) fn try_merge(
        &self,
        base: Option<&str>,
        ours: &str,
        theirs: &str,
        cancel: &Cancel,
    ) -> Result<Tried> {
        let output = self
            .git()
            .writes()
            .cancel(cancel)
            .args(["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z"])
            .args(base.map(|base| format!("--merge-base={base}")))
            .args([ours, theirs])
            .output()?;
        if cancel.is_cancelled() {
            return Err(GitError::new(ErrorCode::Cancelled, "cancelled"));
        }
        if !matches!(output.code, 0 | 1) {
            return Err(GitError::from_output(
                "git merge-tree",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        let text = output.text();
        let mut fields = text.split('\0').filter(|field| !field.is_empty());
        let tree = fields
            .next()
            .ok_or_else(|| GitError::invalid("unexpected merge-tree output"))?
            .trim()
            .to_owned();
        if output.code == 0 {
            return Ok(Tried::Tree(tree));
        }
        let mut files: Vec<String> = vec![];
        for file in fields {
            if files.last().is_none_or(|last| last != file) {
                files.push(file.to_owned());
            }
        }
        Ok(Tried::Conflicts(files))
    }

    /// A commit for the next step to build on. It disappears with the temporary object store.
    fn stand_in(&self, tree: &str, parent: &str) -> Result<Oid> {
        let mut git = self.git().writes();
        for role in ["AUTHOR", "COMMITTER"] {
            git = git
                .env(format!("GIT_{role}_NAME"), "preview")
                .env(format!("GIT_{role}_EMAIL"), "preview");
        }
        Ok(git
            .args([
                "commit-tree",
                "--no-gpg-sign",
                tree,
                "-p",
                parent,
                "-m",
                "preview",
            ])
            .run()?
            .line())
    }
}

fn old_git((major, minor): (u32, u32)) -> Prediction {
    Prediction::Unknown(Unpredictable::OldGit(major, minor))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{integration::RebaseOptions, testing::TestRepo};

    fn predict(repo: &TestRepo, strategy: Strategy) -> Prediction {
        let plan = repo.repo.integration_plan("topic").unwrap();
        repo.repo.predict(&plan, strategy, false, &Cancel::new()).unwrap()
    }

    /// `main` and `topic` have two commits each; the second ones conflict in `目录/f` when `text` differs.
    fn diverged(text: &str) -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("目录/f", "base\n", "base");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("t", "t", "topic one");
        repo.commit("目录/f", "topic\n", "topic two");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main one");
        repo.commit("目录/f", text, "main two");
        repo.commit("n", "n", "main three");
        repo
    }

    #[test]
    fn what_was_predicted_is_what_happens() {
        let merges = [Strategy::Merge, Strategy::MergeCommit, Strategy::Squash];
        for text in ["main\n", "topic\n"] {
            for strategy in merges.into_iter().chain([Strategy::Rebase]) {
                let repo = diverged(text);
                let before = (
                    repo.git(&["count-objects", "-v"]),
                    repo.git(&["for-each-ref"]),
                    repo.git(&["status", "--porcelain"]),
                );
                let prediction = predict(&repo, strategy);
                let after = (
                    repo.git(&["count-objects", "-v"]),
                    repo.git(&["for-each-ref"]),
                    repo.git(&["status", "--porcelain"]),
                );
                assert_eq!(before, after);
                let plan = repo.repo.integration_plan("topic").unwrap();
                let result = repo.repo.integrate(&plan, strategy);
                if text == "topic\n" {
                    assert_eq!(prediction, Prediction::Clean, "{strategy:?}");
                    result.unwrap();
                    continue;
                }
                assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
                let Prediction::Conflicts { files, at } = prediction else {
                    panic!("{strategy:?}: {prediction:?}");
                };
                assert_eq!(files, ["目录/f"]);
                let stopped = (strategy == Strategy::Rebase).then_some("main two");
                assert_eq!(at.as_ref().map(|title| title.subject.as_str()), stopped);
            }
        }
    }

    #[test]
    fn moving_forward_and_kept_merges() {
        let repo = diverged("main\n");
        assert_eq!(predict(&repo, Strategy::FastForward), Prediction::Clean);
        repo.git(&["switch", "-qc", "side", "HEAD~2"]);
        repo.commit("s", "s", "side");
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["merge", "-q", "--no-edit", "side"]);
        let plan = repo.repo.integration_plan("topic").unwrap();
        let kept = repo.repo.predict(&plan, Strategy::Rebase, true, &Cancel::new());
        assert_eq!(kept.unwrap(), Prediction::Unknown(Unpredictable::Merges));
        // Flattened, the commits are tried one by one
        assert!(matches!(
            predict(&repo, Strategy::Rebase),
            Prediction::Conflicts { .. }
        ));
        let options = RebaseOptions::default();
        assert!(
            repo.repo
                .integrate_with(&plan, Strategy::Rebase, options)
                .is_err()
        );
    }

    #[test]
    fn an_older_git_is_named_instead_of_guessed_around() {
        assert!(!supports(Some((2, 37)), FOR_MERGE));
        assert!(supports(Some((2, 38)), FOR_MERGE) && !supports(Some((2, 38)), FOR_REPLAY));
        assert!(supports(None, FOR_REPLAY));
        let cancel = Cancel::new();
        cancel.cancel();
        let repo = diverged("main\n");
        let plan = repo.repo.integration_plan("topic").unwrap();
        let error = repo
            .repo
            .predict(&plan, Strategy::Merge, false, &cancel)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
    }
}
