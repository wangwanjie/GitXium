//! 储藏。

use crate::{error::Result, model::Stash, repo::Repository};

impl Repository {
    /// 储藏列表。
    pub fn stashes(&self) -> Result<Vec<Stash>> {
        Err(crate::pending("stashes"))
    }

    /// 储藏当前改动。
    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<()> {
        let _ = (message, include_untracked);
        Err(crate::pending("stash_push"))
    }

    /// 应用储藏；`pop` 为真时成功后删除。
    pub fn stash_apply(&self, index: usize, pop: bool) -> Result<()> {
        let _ = (index, pop);
        Err(crate::pending("stash_apply"))
    }

    /// 删除储藏。
    pub fn stash_drop(&self, index: usize) -> Result<()> {
        let _ = (index,);
        Err(crate::pending("stash_drop"))
    }
}
