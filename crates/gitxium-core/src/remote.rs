//! 远端与同步。

use std::path::Path;

use crate::{error::Result, model::Remote, repo::Repository, runner::Cancel};

/// 进度；`percent` 未知时为 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub stage: String,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PullMode {
    /// 仅快进；有分叉时报 `NonFastForward`。
    #[default]
    FastForward,
    Merge,
    Rebase,
}

#[derive(Debug, Clone, Default)]
pub struct PushOptions {
    /// 为空时推送当前分支到其上游；没有上游时推到首个远端的同名分支并建立跟踪。
    pub remote: Option<String>,
    pub branch: Option<String>,
    /// 使用 `--force-with-lease`；不提供无保护的强推。
    pub force: bool,
    pub tags: bool,
}

/// 克隆并打开仓库。失败或取消时只清理本次新建的目录。
pub fn clone(
    url: &str,
    path: &Path,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Result<Repository> {
    let _ = (url, path, cancel, on_progress);
    Err(crate::pending("clone"))
}

impl Repository {
    /// 远端列表。
    pub fn remotes(&self) -> Result<Vec<Remote>> {
        Err(crate::pending("remotes"))
    }

    /// 添加远端。
    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        let _ = (name, url);
        Err(crate::pending("add_remote"))
    }

    /// 修改远端地址。
    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<()> {
        let _ = (name, url);
        Err(crate::pending("set_remote_url"))
    }

    /// 删除远端。
    pub fn remove_remote(&self, name: &str) -> Result<()> {
        let _ = (name,);
        Err(crate::pending("remove_remote"))
    }

    /// 获取；`remote` 为空时获取全部，并清理已删除的远端分支。
    pub fn fetch(
        &self,
        remote: Option<&str>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let _ = (remote, cancel, on_progress);
        Err(crate::pending("fetch"))
    }

    /// 拉取当前分支。
    pub fn pull(
        &self,
        mode: PullMode,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let _ = (mode, cancel, on_progress);
        Err(crate::pending("pull"))
    }

    /// 推送。
    pub fn push(
        &self,
        options: &PushOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let _ = (options, cancel, on_progress);
        Err(crate::pending("push"))
    }

    /// 删除远端分支。
    pub fn delete_remote_branch(&self, remote: &str, branch: &str) -> Result<()> {
        let _ = (remote, branch);
        Err(crate::pending("delete_remote_branch"))
    }
}
