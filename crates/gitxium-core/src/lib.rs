//! Git engine for GitXium. The UI, command line and MCP server share everything here.

pub mod ai;
pub mod bisect;
pub mod blame;
pub mod candidate;
pub mod commit;
pub mod compare;
pub mod conflict;
pub mod content;
pub mod diff;
pub mod edit_commit;
pub mod error;
pub mod fingerprint;
pub mod graph;
pub mod handover;
pub mod history;
pub mod identity;
pub mod ignore;
pub mod impact;
pub mod index;
pub mod integrate;
pub mod integration;
pub mod journal;
pub mod message;
pub mod model;
pub mod patch;
#[cfg(test)]
mod processes;
pub mod publish;
pub mod rebuild;
pub mod refs;
pub mod remote;
pub mod repo;
pub mod rescue;
pub mod rewrite;
pub mod runner;
pub mod safety;
pub mod search;
pub mod sequence;
pub mod stash;
pub mod status;
pub mod storage;
pub mod sync;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod topology;
pub mod tree;
pub mod watch;
pub mod worktree;

pub use error::{ErrorCode, GitError, Result};
pub use repo::Repository;
