//! 提交前检查：敏感信息、大文件与误提交的产物目录。

use serde::Serialize;

use crate::{error::Result, repo::Repository};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    Secret,
    LargeFile,
    /// `node_modules`、`target`、`.env` 等通常不应提交的内容。
    Unwanted,
    ConflictMarker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub path: String,
    pub line: Option<u32>,
    /// 规则标识，如 `aws_access_key`。
    pub rule: String,
    /// 已遮蔽的片段，绝不包含完整密钥。
    pub excerpt: String,
}

impl Repository {
    /// 只检查暂存区新增的内容。
    pub fn check_staged(&self) -> Result<Vec<Finding>> {
        Err(crate::pending("check_staged"))
    }
}
