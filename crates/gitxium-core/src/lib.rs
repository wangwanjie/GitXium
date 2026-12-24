//! Git engine for GitXium. The UI, command line and MCP server share everything here.

pub mod ai;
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

/// Placeholder for functions not implemented yet; all uses must be gone by the end of P1.
pub(crate) fn pending(name: &str) -> GitError {
    GitError::new(ErrorCode::CommandFailed, format!("{name} is not implemented yet"))
}
