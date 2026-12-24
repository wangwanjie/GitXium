//! 工作树，常用于让多个 Agent 并行工作。

use std::path::Path;

use crate::{error::Result, model::Worktree, repo::Repository};

impl Repository {
    /// 工作树列表。
    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        Err(crate::pending("worktrees"))
    }

    /// 新建工作树；`create` 为真时创建新分支。
    pub fn add_worktree(&self, path: &Path, branch: &str, create: bool) -> Result<()> {
        let _ = (path, branch, create);
        Err(crate::pending("add_worktree"))
    }

    /// 移除工作树；有未提交改动且 `force` 为假时报错。
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<()> {
        let _ = (path, force);
        Err(crate::pending("remove_worktree"))
    }
}
