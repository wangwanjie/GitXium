//! Data layer: one entity per repository. Views read it and never call git themselves.

pub mod filter;
pub mod history;
pub mod history_layout;
pub mod load;
pub mod patch;
pub mod rebase_draft;
pub mod repo;
pub mod resolution;
pub mod scope;

pub use history::{CommitList, HistoryRow};
pub use load::Load;
#[cfg(test)]
pub use repo::TEST_WATCHERS;
pub use repo::{Completion, Op, RepoEvent, RepoState, WATCHING};
pub use resolution::ConflictDraft;
pub use scope::{HistoryScope, ScopeRefs};
