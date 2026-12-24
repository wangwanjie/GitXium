//! 合并、变基、拣选与还原。冲突时返回 `Conflict`，仓库停在进行中状态。

use crate::{error::Result, model::Oid, repo::Repository};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MergeMode {
    #[default]
    Auto,
    FastForwardOnly,
    NoFastForward,
    /// 压缩为暂存区改动，不产生提交。
    Squash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebaseAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

/// 交互式变基的一步，按从旧到新排列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseStep {
    pub action: RebaseAction,
    pub commit: Oid,
    /// `Reword` 与 `Squash` 的新说明。
    pub message: Option<String>,
}

impl Repository {
    /// 合并到当前分支。
    pub fn merge(&self, revision: &str, mode: MergeMode) -> Result<()> {
        let _ = (revision, mode);
        Err(crate::pending("merge"))
    }

    /// 把当前分支变基到 `onto`。
    pub fn rebase(&self, onto: &str) -> Result<()> {
        let _ = (onto,);
        Err(crate::pending("rebase"))
    }

    /// 按步骤交互式变基，不弹出编辑器。`base` 不参与改写。
    pub fn rebase_interactive(&self, base: &str, steps: &[RebaseStep]) -> Result<()> {
        let _ = (base, steps);
        Err(crate::pending("rebase_interactive"))
    }

    /// 拣选提交，从旧到新。
    pub fn cherry_pick(&self, commits: &[String]) -> Result<()> {
        let _ = (commits,);
        Err(crate::pending("cherry_pick"))
    }

    /// 还原提交；合并提交按第一父提交还原。
    pub fn revert(&self, commits: &[String]) -> Result<()> {
        let _ = (commits,);
        Err(crate::pending("revert"))
    }

    /// 继续进行中的操作，不弹出编辑器。
    pub fn continue_ongoing(&self) -> Result<()> {
        Err(crate::pending("continue_ongoing"))
    }

    /// 跳过当前提交（变基、拣选）。
    pub fn skip_ongoing(&self) -> Result<()> {
        Err(crate::pending("skip_ongoing"))
    }

    /// 中止进行中的操作。
    pub fn abort_ongoing(&self) -> Result<()> {
        Err(crate::pending("abort_ongoing"))
    }
}
