//! Committing and rewriting.

use crate::{error::Result, model::Oid, repo::Repository};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    /// Only move the branch; keep the index and worktree.
    Soft,
    /// Move the branch and reset the index.
    Mixed,
    /// Reset everything.
    Hard,
}

#[derive(Debug, Clone, Default)]
pub struct CommitOptions {
    pub amend: bool,
    pub allow_empty: bool,
    pub sign_off: bool,
    pub skip_hooks: bool,
}

impl Repository {
    /// Commits the index and returns the new commit ID. With `amend` and an empty message, keeps the old message.
    pub fn commit(&self, message: &str, options: &CommitOptions) -> Result<Oid> {
        let _ = (message, options);
        Err(crate::pending("commit"))
    }

    /// Moves the current branch to the given commit.
    pub fn reset(&self, revision: &str, mode: ResetMode) -> Result<()> {
        let _ = (revision, mode);
        Err(crate::pending("reset"))
    }

    /// "Back to this version": makes the worktree and index match that version without changing history; the user then commits.
    pub fn restore_version(&self, revision: &str) -> Result<()> {
        let _ = (revision,);
        Err(crate::pending("restore_version"))
    }

    /// Reads `(user.name, user.email)`.
    pub fn identity(&self) -> Result<(Option<String>, Option<String>)> {
        Err(crate::pending("identity"))
    }

    /// Sets the commit identity.
    pub fn set_identity(&self, name: &str, email: &str, global: bool) -> Result<()> {
        let _ = (name, email, global);
        Err(crate::pending("set_identity"))
    }
}
