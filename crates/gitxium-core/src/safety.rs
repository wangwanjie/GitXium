//! Pre-commit checks: secrets, large files and build output committed by mistake.

use serde::Serialize;

use crate::{error::Result, repo::Repository};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    Secret,
    LargeFile,
    /// Content that usually should not be committed, such as `node_modules`, `target` or `.env`.
    Unwanted,
    ConflictMarker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub path: String,
    pub line: Option<u32>,
    /// Rule identifier, such as `aws_access_key`.
    pub rule: String,
    /// Masked excerpt; never contains a complete secret.
    pub excerpt: String,
}

impl Repository {
    /// Checks only content added in the index.
    pub fn check_staged(&self) -> Result<Vec<Finding>> {
        Err(crate::pending("check_staged"))
    }
}
