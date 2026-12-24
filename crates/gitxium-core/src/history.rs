//! 提交历史：流式加载、紧凑存储与内存搜索。

use crate::{
    error::Result,
    model::{CommitDetail, DiffSource},
    repo::Repository,
    runner::Cancel,
};

/// 历史查询条件。
#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    /// 起点；为空时使用全部分支、标签与 HEAD（不含内部快照引用）。
    pub revisions: Vec<String>,
    /// 只看某个路径的历史，单文件时跟随重命名。
    pub path: Option<String>,
    pub first_parent: bool,
    pub limit: Option<usize>,
}

/// 历史中的一行。为百万提交设计，正文按需通过 `commit_detail` 读取。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Commit {
    pub id: crate::model::Oid,
    pub parents: Vec<crate::model::Oid>,
    pub author: std::sync::Arc<str>,
    pub email: std::sync::Arc<str>,
    pub time: i64,
    pub subject: String,
}

impl Repository {
    /// 按拓扑顺序分批回调；首批尽快返回（约 200 条），之后每批约 5000 条。回调返回 `false` 时停止。
    pub fn history(
        &self,
        query: &HistoryQuery,
        cancel: &Cancel,
        on_batch: &mut dyn FnMut(Vec<Commit>) -> bool,
    ) -> Result<()> {
        let _ = (query, cancel, on_batch);
        Err(crate::pending("history"))
    }

    /// 提交完整信息与文件列表（相对第一父提交）。
    pub fn commit_detail(&self, revision: &str) -> Result<CommitDetail> {
        let _ = (revision,);
        Err(crate::pending("commit_detail"))
    }

    /// 在提交的改动内容中搜索（`git log -S`），按时间倒序回调提交 ID。
    pub fn search_content(
        &self,
        text: &str,
        cancel: &Cancel,
        on_hit: &mut dyn FnMut(String) -> bool,
    ) -> Result<()> {
        let _ = (text, cancel, on_hit);
        Err(crate::pending("search_content"))
    }

    /// 读取某个版本的文件；`Staged` 读暂存区，`Worktree` 与 `Unstaged` 读磁盘，`Commit` 读该提交，`Range` 读 `to`。
    pub fn read_file(&self, source: &DiffSource, path: &str) -> Result<Vec<u8>> {
        let _ = (source, path);
        Err(crate::pending("read_file"))
    }
}
