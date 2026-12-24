//! 操作日志、存档点与撤销。

use crate::{error::Result, model::JournalEntry, repo::Repository};

/// 操作开始时的句柄。
pub struct Pending {}

/// 记录操作前快照。由 `Repository::mutate` 调用。
pub(crate) fn begin(repo: &Repository, action: &str, target: &str) -> Result<Pending> {
    let _ = (repo, action, target);
    Ok(Pending {})
}

/// 写入操作结果。
pub(crate) fn finish(repo: &Repository, pending: Pending, success: bool) -> Result<()> {
    let _ = (repo, pending, success);
    Ok(())
}

impl Repository {
    /// 最近的操作，新的在前。
    pub fn journal(&self, limit: usize) -> Result<Vec<JournalEntry>> {
        let _ = limit;
        Err(crate::pending("journal"))
    }

    /// 手动存档点：保存当前全部状态（含未提交与未跟踪文件），不影响工作区与历史。
    pub fn checkpoint(&self, name: &str) -> Result<JournalEntry> {
        let _ = name;
        Err(crate::pending("checkpoint"))
    }

    /// 恢复到某条记录执行之前的状态；对存档点则恢复到存档内容。恢复本身会写入新记录，因此可再次撤销。
    pub fn restore_snapshot(&self, id: &str) -> Result<JournalEntry> {
        let _ = id;
        Err(crate::pending("restore_snapshot"))
    }

    /// 撤销最近一次尚未撤销的操作。
    pub fn undo(&self) -> Result<JournalEntry> {
        Err(crate::pending("undo"))
    }

    /// 重做最近一次撤销。
    pub fn redo(&self) -> Result<JournalEntry> {
        Err(crate::pending("redo"))
    }

    /// 清理旧快照，只保留最近 `keep` 条；返回清理数量。
    pub fn prune_journal(&self, keep: usize) -> Result<usize> {
        let _ = keep;
        Err(crate::pending("prune_journal"))
    }
}
