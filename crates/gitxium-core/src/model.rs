//! 对外数据模型。CLI 与 MCP 直接序列化这些类型，字段只增不改。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 完整十六进制对象 ID（SHA-1 或 SHA-256）。
pub type Oid = String;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Signature {
    pub name: String,
    pub email: String,
    /// Unix 秒。
    pub time: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CommitDetail {
    pub id: Oid,
    pub parents: Vec<Oid>,
    pub author: Signature,
    pub committer: Signature,
    pub subject: String,
    pub body: String,
    pub files: Vec<FileChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: ChangeKind,
    /// 二进制或未统计时为 `None`。
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub is_submodule: bool,
}

/// 尚未完成的多步操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ongoing {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Bisect,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Status {
    /// 分离头指针时为 `None`。
    pub branch: Option<String>,
    /// 尚无提交时为 `None`。
    pub head: Option<Oid>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: Vec<FileChange>,
    /// 含未跟踪文件。
    pub unstaged: Vec<FileChange>,
    pub conflicts: Vec<FileChange>,
    pub ongoing: Option<Ongoing>,
}

impl Status {
    pub fn is_clean(&self) -> bool {
        self.staged.is_empty() && self.unstaged.is_empty() && self.conflicts.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    LocalBranch,
    RemoteBranch,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefInfo {
    /// 短名，如 `main`、`origin/main`、`v1.0`。
    pub name: String,
    pub full_name: String,
    pub kind: RefKind,
    /// 指向的提交；附注标签已解引用。
    pub target: Oid,
    pub is_head: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// 上游已被删除。
    pub upstream_gone: bool,
    /// 被其他工作树检出时的路径。
    pub worktree: Option<PathBuf>,
    /// 目标提交时间，Unix 秒。
    pub time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Remote {
    pub name: String,
    /// 凭据已脱敏。
    pub fetch_url: String,
    pub push_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stash {
    pub index: usize,
    pub id: Oid,
    pub message: String,
    pub time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Option<Oid>,
    pub branch: Option<String>,
    pub is_main: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// diff 的两端。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum DiffSource {
    /// 暂存区 → 工作区（未跟踪文件按新增处理）。
    Unstaged,
    /// HEAD → 暂存区。
    Staged,
    /// HEAD → 工作区。
    Worktree,
    /// 第一父提交 → 该提交；根提交与空树比较。
    Commit { id: String },
    /// 任意两个版本；`three_dot` 表示从共同祖先开始比较。
    Range {
        from: String,
        to: String,
        three_dot: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffOptions {
    pub context: u32,
    pub ignore_whitespace: bool,
    /// 单文件最大行数，超过时截断并设置 `truncated`；0 表示不限。
    pub max_lines: usize,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            context: 3,
            ignore_whitespace: false,
            max_lines: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    /// 不含行首标记与换行符；保留 `\r`，便于生成精确补丁。
    pub text: String,
    /// 该行是文件最后一行且没有换行符。
    pub no_newline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    /// `@@ ... @@` 之后的函数上下文。
    pub section: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileDiff {
    pub change: FileChange,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub binary: bool,
    pub truncated: bool,
    /// 内容不是合法 UTF-8；此时禁止按行暂存，避免写坏文件。
    pub lossy: bool,
    pub hunks: Vec<Hunk>,
}

/// 选中的行：`(块下标, 行下标)`，用于按块 / 按行暂存、取消暂存与丢弃。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSelection {
    Hunks(Vec<usize>),
    Lines(Vec<(usize, usize)>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlameLine {
    pub line: u32,
    pub commit: Oid,
    pub author: String,
    pub time: i64,
    pub summary: String,
    pub text: String,
}

/// 冲突文件的内容段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ConflictPart {
    Common {
        text: String,
    },
    Conflict {
        ours: String,
        base: Option<String>,
        theirs: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConflictFile {
    pub path: String,
    pub binary: bool,
    pub ours_label: String,
    pub theirs_label: String,
    /// 某一侧删除了文件。
    pub ours_deleted: bool,
    pub theirs_deleted: bool,
    pub parts: Vec<ConflictPart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// 只读或只新增内容。
    Safe,
    /// 改写本地，可用快照撤销。
    Caution,
    /// 影响远端或无法完全撤销。
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    /// 用户在界面操作。
    User,
    Cli,
    /// 通过 MCP 接入的 Agent。
    Agent,
}

/// 操作日志中的一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    /// 单调递增、可排序的 ID。
    pub id: String,
    pub time: i64,
    pub actor: Actor,
    /// 稳定的操作标识，如 `commit`、`branch.delete`、`checkpoint`；界面据此显示本地化名称。
    pub action: String,
    /// 操作对象，如分支名或提交标题。
    pub target: String,
    pub success: bool,
    /// 被哪条记录撤销。
    pub undone_by: Option<String>,
    /// 撤销时能否恢复到操作前的完整状态。
    pub undoable: bool,
}
