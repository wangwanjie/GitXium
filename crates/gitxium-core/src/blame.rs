//! 逐行追溯。

use crate::{error::Result, model::BlameLine, repo::Repository};

impl Repository {
    /// `revision` 为空时包含工作区未提交的行。
    pub fn blame(&self, path: &str, revision: Option<&str>) -> Result<Vec<BlameLine>> {
        let _ = (path, revision);
        Err(crate::pending("blame"))
    }
}
