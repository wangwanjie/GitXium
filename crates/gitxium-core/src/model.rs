//! Public data model. The CLI and MCP server serialize these types directly: add fields only, never change them.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Full hexadecimal object ID (SHA-1 or SHA-256).
pub type Oid = String;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Signature {
    pub name: String,
    pub email: String,
    /// Unix seconds.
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
    /// `None` for binary files or when not counted.
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub is_submodule: bool,
}

/// A multi-step operation that has not finished.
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
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// `None` before the first commit.
    pub head: Option<Oid>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: Vec<FileChange>,
    /// Includes untracked files.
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
    /// Short name, such as `main`, `origin/main` or `v1.0`.
    pub name: String,
    pub full_name: String,
    pub kind: RefKind,
    /// Target commit; annotated tags are peeled.
    pub target: Oid,
    pub is_head: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// The upstream has been deleted.
    pub upstream_gone: bool,
    /// Path of another worktree that has it checked out.
    pub worktree: Option<PathBuf>,
    /// Time of the target commit, in Unix seconds.
    pub time: i64,
    /// When an annotated tag was made. Others have no time of their own.
    pub tagged: Option<i64>,
}

impl RefInfo {
    /// When this came to be, as far as is known: the time of the tag itself, or else that of its commit.
    pub fn made(&self) -> i64 {
        self.tagged.unwrap_or(self.time)
    }
}

/// A branch that was checked out lately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecentBranch {
    pub name: String,
    /// When it was checked out the last time, in Unix seconds. Where the record does not go back that far, when it was
    /// left.
    pub time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Remote {
    pub name: String,
    /// Credentials are redacted.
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

/// The two sides of a diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum DiffSource {
    /// Index to worktree; untracked files count as added.
    Unstaged,
    /// HEAD to index.
    Staged,
    /// HEAD to worktree.
    Worktree,
    /// First parent to this commit; root commits compare with the empty tree.
    Commit { id: String },
    /// Any two revisions; `three_dot` compares from their merge base.
    Range {
        from: String,
        to: String,
        three_dot: bool,
    },
    /// A commit to the index or the worktree, without untracked files. Without a commit, the index to the worktree.
    Local {
        commit: Option<String>,
        staged: bool,
        /// Swaps both sides.
        reverse: bool,
    },
    /// Worktree to a revision: what going back to that version would change. Untracked files are left out.
    Restoring { id: String },
}

/// Which differences in spaces and tabs do not count as changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whitespace {
    /// Every difference counts.
    #[default]
    Exact,
    /// Spaces at the end of a line do not count, and neither does the kind of line ending.
    AtLineEnd,
    /// More or fewer spaces do not count, but a space where there was none does.
    Amount,
    /// No space counts at all.
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffOptions {
    pub context: u32,
    /// The same as `Whitespace::All`, whatever `whitespace` says.
    pub ignore_whitespace: bool,
    pub whitespace: Whitespace,
    /// Maximum lines per file; beyond it the diff is cut and `truncated` is set. 0 means unlimited.
    pub max_lines: usize,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            context: 3,
            ignore_whitespace: false,
            whitespace: Whitespace::Exact,
            max_lines: 0,
        }
    }
}

impl DiffOptions {
    pub fn whitespace(&self) -> Whitespace {
        if self.ignore_whitespace {
            Whitespace::All
        } else {
            self.whitespace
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
    /// Excludes the line marker and newline; keeps `\r` so exact patches can be generated.
    pub text: String,
    /// This is the last line of the file and has no newline.
    pub no_newline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    /// Function context after `@@ ... @@`.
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
    /// Content is not valid UTF-8; line staging must be refused to avoid corrupting the file.
    pub lossy: bool,
    pub hunks: Vec<Hunk>,
}

/// Selected lines as `(hunk index, line index)`, for staging, unstaging and discarding.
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
    /// Commit and name of the file before `commit` changed it; `None` when that commit added the file.
    #[serde(skip)]
    pub previous: Option<(Oid, String)>,
    /// Line number in the version of `commit`.
    #[serde(skip)]
    pub original_line: u32,
}

/// A section of a conflicted file.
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
    /// One side deleted the file.
    pub ours_deleted: bool,
    pub theirs_deleted: bool,
    pub parts: Vec<ConflictPart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Read-only, or only adds content.
    Safe,
    /// Rewrites local state; can be undone from a snapshot.
    Caution,
    /// Affects a remote or cannot be fully undone.
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    /// The user, from the UI.
    User,
    Cli,
    /// An agent connected through MCP.
    Agent,
}

/// One journal entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    /// Monotonically increasing, sortable ID.
    pub id: String,
    pub time: i64,
    pub actor: Actor,
    /// Stable operation identifier, such as `commit`, `branch.delete` or `checkpoint`; the UI localizes it.
    pub action: String,
    /// Object acted on, such as a branch name or commit subject.
    pub target: String,
    pub success: bool,
    /// The entry that undid this one.
    pub undone_by: Option<String>,
    /// Whether undo can restore the complete previous state.
    pub undoable: bool,
    /// Whether anything is different afterwards; a failed operation may still have changed something.
    #[serde(default)]
    pub changed: bool,
    /// The previewed plan this carried out; nothing it depended on had changed in between.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    /// What the caller named the request. A text of theirs, checked by nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}
