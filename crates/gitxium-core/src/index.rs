//! 暂存、取消暂存与丢弃。

use crate::{error::Result, model::LineSelection, repo::Repository};

impl Repository {
    /// 暂存路径，含新增与删除；空列表表示全部。
    pub fn stage(&self, paths: &[String]) -> Result<()> {
        let _ = (paths,);
        Err(crate::pending("stage"))
    }

    /// 取消暂存；空列表表示全部。支持尚无提交的仓库。
    pub fn unstage(&self, paths: &[String]) -> Result<()> {
        let _ = (paths,);
        Err(crate::pending("unstage"))
    }

    /// 丢弃未暂存的改动；未跟踪文件会被删除（快照可恢复）。
    pub fn discard(&self, paths: &[String]) -> Result<()> {
        let _ = (paths,);
        Err(crate::pending("discard"))
    }

    /// 按块或按行暂存；下标对应默认选项的 `file_diff(Unstaged, path)`。
    pub fn stage_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        let _ = (path, selection);
        Err(crate::pending("stage_lines"))
    }

    /// 按块或按行取消暂存；下标对应 `file_diff(Staged, path)`。
    pub fn unstage_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        let _ = (path, selection);
        Err(crate::pending("unstage_lines"))
    }

    /// 按块或按行丢弃；下标对应 `file_diff(Unstaged, path)`。
    pub fn discard_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        let _ = (path, selection);
        Err(crate::pending("discard_lines"))
    }
}
