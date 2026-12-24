//! 结构化 diff。

use crate::{
    error::Result,
    model::{DiffOptions, DiffSource, FileChange, FileDiff},
    repo::Repository,
};

impl Repository {
    /// 变更文件列表与增删统计。
    pub fn changed_files(&self, source: &DiffSource) -> Result<Vec<FileChange>> {
        let _ = (source,);
        Err(crate::pending("changed_files"))
    }

    /// 单个文件的 diff；重命名文件传新路径。
    pub fn file_diff(&self, source: &DiffSource, path: &str, options: DiffOptions) -> Result<FileDiff> {
        let _ = (source, path, options);
        Err(crate::pending("file_diff"))
    }

    /// 全部文件的 diff。
    pub fn diff(&self, source: &DiffSource, options: DiffOptions) -> Result<Vec<FileDiff>> {
        let _ = (source, options);
        Err(crate::pending("diff"))
    }

    /// 统一 diff 文本，供复制补丁与 AI 使用；超过 `max_bytes` 时在行边界截断。
    pub fn patch_text(&self, source: &DiffSource, paths: &[String], max_bytes: usize) -> Result<String> {
        let _ = (source, paths, max_bytes);
        Err(crate::pending("patch_text"))
    }
}
