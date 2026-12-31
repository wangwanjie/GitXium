//! Copying only a part of a remote repository.

use crate::{
    error::{GitError, Result},
    remote::Progress,
    repo::Repository,
    runner::Cancel,
    sparse::clean_folders,
};

/// What a partial clone leaves on the remote until it is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneFilter {
    /// The content of old versions; only what is checked out is downloaded.
    Blobs,
    /// Files larger than this many bytes.
    LargeBlobs(u64),
    /// Folder listings of old commits as well.
    Trees,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloneOptions {
    /// Only this many of the latest commits.
    pub depth: Option<u32>,
    /// Checks out this branch or tag instead of the default one.
    pub branch: Option<String>,
    /// Fetches no other branch, now or later.
    pub single_branch: bool,
    pub filter: Option<CloneFilter>,
    /// Checks out only these folders, and the files directly above them. Empty means everything.
    pub folders: Vec<String>,
    /// Also gets the submodules, including nested ones.
    pub submodules: bool,
}

impl CloneOptions {
    pub(crate) fn check(&self) -> Result<()> {
        if self.depth == Some(0) {
            return Err(GitError::invalid("the depth must be at least 1"));
        }
        if self.branch.as_ref().is_some_and(|branch| {
            branch.is_empty() || branch.starts_with('-') || branch.contains(['\0', '\n'])
        }) {
            return Err(GitError::invalid("invalid branch name").with_hint("Use a name such as main."));
        }
        clean_folders(&self.folders).map(drop)
    }

    pub(crate) fn arguments(&self) -> Vec<String> {
        let mut arguments = vec![];
        if let Some(depth) = self.depth {
            arguments.push(format!("--depth={depth}"));
            // A limited depth would otherwise also limit the clone to one branch, which nobody asked for
            if !self.single_branch {
                arguments.push("--no-single-branch".into());
            }
        }
        if self.single_branch {
            arguments.push("--single-branch".into());
        }
        if let Some(branch) = &self.branch {
            arguments.push(format!("--branch={branch}"));
        }
        if let Some(filter) = self.filter {
            arguments.push(match filter {
                CloneFilter::Blobs => "--filter=blob:none".into(),
                CloneFilter::LargeBlobs(limit) => format!("--filter=blob:limit={limit}"),
                CloneFilter::Trees => "--filter=tree:0".into(),
            });
        }
        if !self.folders.is_empty() {
            arguments.push("--sparse".into());
        }
        arguments
    }

    /// The steps that need the new repository.
    pub(crate) fn complete(
        &self,
        repo: &Repository,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        if !self.folders.is_empty() {
            repo.write_sparse_folders(&clean_folders(&self.folders)?, cancel, on_progress)?;
        }
        if self.submodules {
            // Not part of the undo history: before this there was no repository
            repo.check_out_submodules(&[], self.depth, cancel, on_progress)?;
        }
        Ok(())
    }
}

impl Repository {
    /// Gets the history that a limited clone left out.
    pub fn unshallow(
        &self,
        remote: &str,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        self.check_remote(remote)?;
        if !self.is_shallow()? {
            return Err(GitError::invalid("the history is already complete"));
        }
        self.mutate("fetch.unshallow", remote, |git| {
            let git = self
                .keep_snapshots(git)?
                .args(["fetch", "--unshallow", "--progress", "--", remote]);
            crate::remote::run_network(git, cancel, on_progress)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorCode, remote::clone_with, testing::TestRepo};

    fn quiet(_: Progress) {}

    fn source() -> (TestRepo, String) {
        let repo = TestRepo::new();
        repo.commit("top.txt", "1", "one");
        repo.commit("app/main.rs", "2", "two");
        repo.commit("docs/深/read.md", "3", "three");
        let origin = repo.add_origin();
        repo.git(&["push", "-q", "origin", "main:other"]);
        repo.git(&[
            "-C",
            &origin.to_string_lossy(),
            "config",
            "uploadpack.allowFilter",
            "true",
        ]);
        // Plain paths are copied as a whole, whatever the options say
        let url = format!("file://{}", origin.display());
        (repo, url)
    }

    #[test]
    fn clones_part_of_the_history_and_completes_it_later() {
        let (repo, url) = source();
        let options = CloneOptions {
            depth: Some(1),
            single_branch: true,
            ..CloneOptions::default()
        };
        let clone = clone_with(&url, &repo.sibling("浅"), &options, &Cancel::new(), &mut quiet).unwrap();
        let count = || {
            clone
                .git()
                .args(["rev-list", "--count", "HEAD"])
                .run()
                .unwrap()
                .line()
        };
        assert!(clone.is_shallow().unwrap());
        assert_eq!(count(), "1");
        assert!(clone.resolve("origin/other").is_err(), "only one branch");
        clone.unshallow("origin", &Cancel::new(), &mut quiet).unwrap();
        assert!(!clone.is_shallow().unwrap());
        assert_eq!(count(), "3");
        assert!(clone.unshallow("origin", &Cancel::new(), &mut quiet).is_err());

        let options = CloneOptions {
            depth: Some(1),
            branch: Some("other".into()),
            ..CloneOptions::default()
        };
        let clone = clone_with(&url, &repo.sibling("all"), &options, &Cancel::new(), &mut quiet).unwrap();
        assert_eq!(clone.current_branch().unwrap().as_deref(), Some("other"));
        assert!(
            clone.resolve("origin/main").is_ok(),
            "the depth alone hides no branch"
        );
    }

    #[test]
    fn clones_some_folders_without_old_content() {
        let (repo, url) = source();
        let options = CloneOptions {
            filter: Some(CloneFilter::Blobs),
            folders: vec!["docs/深".into()],
            ..CloneOptions::default()
        };
        let path = repo.sibling("part");
        let clone = clone_with(&url, &path, &options, &Cancel::new(), &mut quiet).unwrap();
        assert!(path.join("docs/深/read.md").exists() && path.join("top.txt").exists());
        assert!(!path.join("app").exists());
        assert_eq!(clone.sparse_checkout().unwrap().folders, ["docs/深"]);
        let missing = clone
            .git()
            .args(["rev-list", "--objects", "--missing=print", "HEAD"])
            .run()
            .unwrap();
        assert!(missing.text().lines().any(|line| line.starts_with('?')));
    }

    #[test]
    fn refuses_options_that_make_no_sense_and_leaves_nothing_behind() {
        let (repo, url) = source();
        let path = repo.sibling("bad");
        for options in [
            CloneOptions {
                depth: Some(0),
                ..CloneOptions::default()
            },
            CloneOptions {
                branch: Some("--upload-pack=x".into()),
                ..CloneOptions::default()
            },
            CloneOptions {
                folders: vec!["../out".into()],
                ..CloneOptions::default()
            },
        ] {
            let error = clone_with(&url, &path, &options, &Cancel::new(), &mut quiet).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument);
        }
        let options = CloneOptions {
            branch: Some("missing".into()),
            ..CloneOptions::default()
        };
        assert!(clone_with(&url, &path, &options, &Cancel::new(), &mut quiet).is_err());
        assert!(!path.exists());
    }
}
