//! 冲突读取与解决。

use crate::{error::Result, model::ConflictFile, repo::Repository};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// 采用当前一侧；该侧删除了文件时即删除。
    Ours,
    Theirs,
    /// 写入编辑后的完整内容。
    Content(String),
    Delete,
}

impl Repository {
    /// 三方内容，由暂存区的三个阶段重新合并得到，不受用户已编辑的标记影响。
    pub fn conflict(&self, path: &str) -> Result<ConflictFile> {
        let _ = (path,);
        Err(crate::pending("conflict"))
    }

    /// 写入结果并标记为已解决。
    pub fn resolve_conflict(&self, path: &str, resolution: &Resolution) -> Result<()> {
        let _ = (path, resolution);
        Err(crate::pending("resolve_conflict"))
    }
}
