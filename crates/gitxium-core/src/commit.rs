//! 提交与改写。

use crate::{error::Result, model::Oid, repo::Repository};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    /// 只移动分支，保留暂存区与工作区。
    Soft,
    /// 移动分支并重置暂存区。
    Mixed,
    /// 全部还原。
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
    /// 提交暂存区，返回新提交 ID。`amend` 且说明为空时沿用原说明。
    pub fn commit(&self, message: &str, options: &CommitOptions) -> Result<Oid> {
        let _ = (message, options);
        Err(crate::pending("commit"))
    }

    /// 把当前分支移动到指定提交。
    pub fn reset(&self, revision: &str, mode: ResetMode) -> Result<()> {
        let _ = (revision, mode);
        Err(crate::pending("reset"))
    }

    /// 「回到这个版本」：让工作区与暂存区内容等于该版本，历史不变，由用户确认后提交。
    pub fn restore_version(&self, revision: &str) -> Result<()> {
        let _ = (revision,);
        Err(crate::pending("restore_version"))
    }

    /// 读取 `(user.name, user.email)`。
    pub fn identity(&self) -> Result<(Option<String>, Option<String>)> {
        Err(crate::pending("identity"))
    }

    /// 设置提交身份。
    pub fn set_identity(&self, name: &str, email: &str, global: bool) -> Result<()> {
        let _ = (name, email, global);
        Err(crate::pending("set_identity"))
    }
}
