//! Which branches and tags a commit is part of.

use serde::Serialize;

use crate::{error::Result, model::RefKind, repo::Repository, runner::Cancel};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContainingRef {
    /// Short name, such as `main`, `origin/main` or `v1.0`.
    pub name: String,
    pub full_name: String,
    pub kind: RefKind,
}

impl Repository {
    /// The given full ref names that exist.
    pub fn existing_refs(&self, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            // Without a pattern, git would list everything
            return Ok(vec![]);
        }
        let git = self.git().args(["for-each-ref", "--format=%(refname)", "--"]);
        let output = git.args(names).run()?.text();
        // A pattern also matches everything below a folder of that name
        Ok(output
            .lines()
            .filter(|found| names.iter().any(|name| name == found))
            .map(str::to_owned)
            .collect())
    }

    /// Branches and tags that contain a commit: local branches first, then remote ones, then tags from new to old.
    /// Walks much of the history in a repository with many branches, so ask only when somebody wants to know.
    pub fn refs_containing(&self, revision: &str, cancel: &Cancel) -> Result<Vec<ContainingRef>> {
        let commit = self.resolve(revision)?;
        let mut found = vec![];
        self.git()
            .args([
                "for-each-ref",
                "--sort=-creatordate",
                "--format=%(refname)%00%(symref)",
            ])
            .args(["--contains", &commit])
            .args(["refs/heads", "refs/remotes", "refs/tags"])
            .cancel(cancel)
            .stream(b'\n', |line| {
                let line = String::from_utf8_lossy(line);
                let (full_name, symbolic) = line.split_once('\0').unwrap_or((&line, ""));
                let kinds = [
                    ("refs/heads/", RefKind::LocalBranch),
                    ("refs/remotes/", RefKind::RemoteBranch),
                    ("refs/tags/", RefKind::Tag),
                ];
                // `origin/HEAD` only repeats another branch
                if symbolic.is_empty()
                    && let Some((name, kind)) = kinds
                        .into_iter()
                        .find_map(|(prefix, kind)| Some((full_name.strip_prefix(prefix)?, kind)))
                {
                    found.push(ContainingRef {
                        name: name.to_owned(),
                        full_name: full_name.to_owned(),
                        kind,
                    });
                }
                true
            })?;
        found.sort_by_key(|found| match found.kind {
            RefKind::LocalBranch => 0,
            RefKind::RemoteBranch => 1,
            RefKind::Tag => 2,
        });
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorCode, testing::TestRepo};

    #[test]
    fn branches_and_tags_with_a_commit_are_listed() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "1\n", "one");
        repo.git(&["tag", "-am", "note", "v1"]);
        repo.add_origin();
        repo.git(&["remote", "set-head", "origin", "main"]);
        repo.git(&["branch", "old"]);
        let second = repo.commit("a", "2\n", "two");
        let names = |revision: &str| -> Vec<String> {
            let found = repo.repo.refs_containing(revision, &Cancel::new()).unwrap();
            found.into_iter().map(|found| found.name).collect()
        };
        let mut all = names(&first);
        all[..2].sort();
        assert_eq!(all, ["main", "old", "origin/main", "v1"]);
        assert_eq!(names(&second), ["main"]);
        repo.git(&["checkout", "-q", "--detach"]);
        let loose = repo.commit("a", "3\n", "three");
        assert!(names(&loose).is_empty());
    }

    #[test]
    fn refs_that_are_gone_are_left_out() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.git(&["branch", "group/one"]);
        let names = ["refs/heads/main", "refs/heads/group", "refs/heads/gone", "--all"];
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(repo.repo.existing_refs(&names).unwrap(), ["refs/heads/main"]);
        assert!(repo.repo.existing_refs(&[]).unwrap().is_empty());
    }

    #[test]
    fn failures_are_reported() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        let run = |revision: &str, cancel: &Cancel| {
            repo.repo
                .refs_containing(revision, cancel)
                .map_err(|error| error.code)
        };
        assert_eq!(run("gone", &Cancel::new()), Err(ErrorCode::NotFound));
        assert_eq!(run("--all", &Cancel::new()), Err(ErrorCode::InvalidArgument));
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(run("HEAD", &cancel), Err(ErrorCode::Cancelled));
    }
}
