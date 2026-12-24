//! Branches and tags.

use crate::{error::Result, model::RefInfo, repo::Repository};

impl Repository {
    /// All branches and tags, excluding internal snapshot refs.
    pub fn refs(&self) -> Result<Vec<RefInfo>> {
        Err(crate::pending("refs"))
    }

    /// Creates a branch; starts from HEAD when `start` is empty.
    pub fn create_branch(&self, name: &str, start: Option<&str>, checkout: bool) -> Result<()> {
        let _ = (name, start, checkout);
        Err(crate::pending("create_branch"))
    }

    /// Switches branches; a remote branch name creates a tracking branch with the same name.
    pub fn switch(&self, name: &str) -> Result<()> {
        let _ = (name,);
        Err(crate::pending("switch"))
    }

    /// Checks out a commit with a detached HEAD.
    pub fn checkout_detached(&self, revision: &str) -> Result<()> {
        let _ = (revision,);
        Err(crate::pending("checkout_detached"))
    }

    /// Renames a branch.
    pub fn rename_branch(&self, from: &str, to: &str) -> Result<()> {
        let _ = (from, to);
        Err(crate::pending("rename_branch"))
    }

    /// Deletes a local branch; fails when it is unmerged and `force` is false.
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        let _ = (name, force);
        Err(crate::pending("delete_branch"))
    }

    /// Sets the upstream; `None` removes it.
    pub fn set_upstream(&self, branch: &str, upstream: Option<&str>) -> Result<()> {
        let _ = (branch, upstream);
        Err(crate::pending("set_upstream"))
    }

    /// Creates a tag; annotated when `message` is given.
    pub fn create_tag(&self, name: &str, target: &str, message: Option<&str>) -> Result<()> {
        let _ = (name, target, message);
        Err(crate::pending("create_tag"))
    }

    /// Deletes a local tag.
    pub fn delete_tag(&self, name: &str) -> Result<()> {
        let _ = (name,);
        Err(crate::pending("delete_tag"))
    }
}
