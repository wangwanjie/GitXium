//! 工作区状态。

use crate::{error::Result, model::Status, repo::Repository};

impl Repository {
    /// 一次调用得到分支、文件与进行中的操作（`git status --porcelain=v2 -z`），附带增删行数。
    pub fn status(&self) -> Result<Status> {
        Err(crate::pending("status"))
    }
}
