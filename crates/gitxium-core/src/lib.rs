//! GitXium 的 Git 内核。界面、命令行与 MCP 共用这里的全部能力。

pub mod blame;
pub mod commit;
pub mod conflict;
pub mod diff;
pub mod error;
pub mod graph;
pub mod history;
pub mod index;
pub mod integrate;
pub mod journal;
pub mod model;
pub mod refs;
pub mod remote;
pub mod repo;
pub mod runner;
pub mod safety;
pub mod stash;
pub mod status;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod watch;
pub mod worktree;

pub use error::{ErrorCode, GitError, Result};
pub use repo::Repository;

/// 尚未实现的接口占位，P1 结束时应全部移除。
pub(crate) fn pending(name: &str) -> GitError {
    GitError::new(ErrorCode::CommandFailed, format!("{name} is not implemented yet"))
}
