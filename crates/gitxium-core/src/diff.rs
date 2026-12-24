//! Structured diffs.

use crate::{
    error::Result,
    model::{DiffOptions, DiffSource, FileChange, FileDiff},
    repo::Repository,
};

impl Repository {
    /// Changed files with line counts.
    pub fn changed_files(&self, source: &DiffSource) -> Result<Vec<FileChange>> {
        let _ = (source,);
        Err(crate::pending("changed_files"))
    }

    /// Diff of one file; pass the new path for renames.
    pub fn file_diff(&self, source: &DiffSource, path: &str, options: DiffOptions) -> Result<FileDiff> {
        let _ = (source, path, options);
        Err(crate::pending("file_diff"))
    }

    /// Diffs of all files.
    pub fn diff(&self, source: &DiffSource, options: DiffOptions) -> Result<Vec<FileDiff>> {
        let _ = (source, options);
        Err(crate::pending("diff"))
    }

    /// Unified diff text for copying patches and for AI; cut at a line boundary beyond `max_bytes`.
    pub fn patch_text(&self, source: &DiffSource, paths: &[String], max_bytes: usize) -> Result<String> {
        let _ = (source, paths, max_bytes);
        Err(crate::pending("patch_text"))
    }
}
