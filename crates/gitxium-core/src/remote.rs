//! Remotes and synchronization.

use std::path::Path;

use crate::{error::Result, model::Remote, repo::Repository, runner::Cancel};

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

/// Clones and opens a repository. On failure or cancellation, removes only directories created by this call.
pub fn clone(
    url: &str,
    path: &Path,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Result<Repository> {
    let _ = (url, path, cancel, on_progress);
    Err(crate::pending("clone"))
}

impl Repository {
    /// Lists remotes.
    pub fn remotes(&self) -> Result<Vec<Remote>> {
        Err(crate::pending("remotes"))
    }

    /// Adds a remote.
    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        let _ = (name, url);
        Err(crate::pending("add_remote"))
    }

    /// Changes a remote URL.
    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<()> {
        let _ = (name, url);
        Err(crate::pending("set_remote_url"))
    }

    /// Removes a remote.
    pub fn remove_remote(&self, name: &str) -> Result<()> {
        let _ = (name,);
        Err(crate::pending("remove_remote"))
    }

    /// Fetches; an empty `remote` fetches all. Prunes deleted remote branches.
    pub fn fetch(
        &self,
        remote: Option<&str>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let _ = (remote, cancel, on_progress);
        Err(crate::pending("fetch"))
    }

    /// Pulls the current branch.
    pub fn pull(
        &self,
        mode: PullMode,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let _ = (mode, cancel, on_progress);
        Err(crate::pending("pull"))
    }

    /// Pushes.
    pub fn push(
        &self,
        options: &PushOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let _ = (options, cancel, on_progress);
        Err(crate::pending("push"))
    }

    /// Deletes a remote branch.
    pub fn delete_remote_branch(&self, remote: &str, branch: &str) -> Result<()> {
        let _ = (remote, branch);
        Err(crate::pending("delete_remote_branch"))
    }
}
