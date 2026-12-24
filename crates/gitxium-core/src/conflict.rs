//! Reading and resolving conflicts.

use crate::{error::Result, model::ConflictFile, repo::Repository};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// Take our side; deletes the file when our side deleted it.
    Ours,
    Theirs,
    /// Write the fully edited content.
    Content(String),
    Delete,
}

impl Repository {
    /// Three-way content rebuilt from the three index stages, unaffected by markers the user already edited.
    pub fn conflict(&self, path: &str) -> Result<ConflictFile> {
        let _ = (path,);
        Err(crate::pending("conflict"))
    }

    /// Writes the result and marks the file as resolved.
    pub fn resolve_conflict(&self, path: &str, resolution: &Resolution) -> Result<()> {
        let _ = (path, resolution);
        Err(crate::pending("resolve_conflict"))
    }
}
