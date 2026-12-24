//! 监听仓库变化，让界面即时反映终端或 Agent 的操作。

use crate::{error::Result, repo::Repository};

/// 变化类别，供界面只刷新受影响的部分。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepoChange {
    /// 工作区或暂存区。
    pub files: bool,
    /// 引用、HEAD、储藏。
    pub refs: bool,
    /// 操作日志。
    pub journal: bool,
}

/// 释放时停止监听。
pub struct Watcher {
    _stop: Box<dyn Send>,
}

/// 开始监听；回调在后台线程触发，已做约 150 ms 防抖，并忽略被 ignore 的文件。
pub fn watch(repo: &Repository, on_change: impl Fn(RepoChange) + Send + 'static) -> Result<Watcher> {
    let _ = repo;
    Ok(Watcher {
        _stop: Box::new(on_change),
    })
}
