//! Seam to the AI provider in core, so the views do not depend on how it is configured.

use gitxium_core::{ErrorCode, GitError, Repository, Result, runner::Cancel};

/// Writes a commit message for the staged changes.
pub fn draft_message(repo: &Repository, cancel: &Cancel) -> Result<String> {
    let _ = (repo, cancel);
    Err(GitError::new(
        ErrorCode::CommandFailed,
        "AI is not available in this build",
    ))
}
