//! 分支与标签。

use crate::{error::Result, model::RefInfo, repo::Repository};

impl Repository {
    /// 全部分支与标签，不含内部快照引用。
    pub fn refs(&self) -> Result<Vec<RefInfo>> {
        Err(crate::pending("refs"))
    }

    /// 创建分支；`start` 为空时从 HEAD 开始。
    pub fn create_branch(&self, name: &str, start: Option<&str>, checkout: bool) -> Result<()> {
        let _ = (name, start, checkout);
        Err(crate::pending("create_branch"))
    }

    /// 切换分支；传远端分支名时创建同名跟踪分支。
    pub fn switch(&self, name: &str) -> Result<()> {
        let _ = (name,);
        Err(crate::pending("switch"))
    }

    /// 以分离头指针检出提交。
    pub fn checkout_detached(&self, revision: &str) -> Result<()> {
        let _ = (revision,);
        Err(crate::pending("checkout_detached"))
    }

    /// 重命名分支。
    pub fn rename_branch(&self, from: &str, to: &str) -> Result<()> {
        let _ = (from, to);
        Err(crate::pending("rename_branch"))
    }

    /// 删除本地分支；未合并且 `force` 为假时报错。
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        let _ = (name, force);
        Err(crate::pending("delete_branch"))
    }

    /// 设置上游；`None` 表示取消。
    pub fn set_upstream(&self, branch: &str, upstream: Option<&str>) -> Result<()> {
        let _ = (branch, upstream);
        Err(crate::pending("set_upstream"))
    }

    /// 创建标签；`message` 非空时为附注标签。
    pub fn create_tag(&self, name: &str, target: &str, message: Option<&str>) -> Result<()> {
        let _ = (name, target, message);
        Err(crate::pending("create_tag"))
    }

    /// 删除本地标签。
    pub fn delete_tag(&self, name: &str) -> Result<()> {
        let _ = (name,);
        Err(crate::pending("delete_tag"))
    }
}
