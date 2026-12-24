//! Data layer: one entity per repository. Views read it and never call git themselves.

pub mod auto_fetch;
pub mod file_draft;
pub mod filter;
pub mod history;
pub mod load;
pub mod patch;
pub mod rebase_draft;
pub mod repo;
pub mod resolution;
pub mod split_draft;

pub use file_draft::FileDraft;
pub use history::{CommitList, HistoryRow};
pub use load::Load;
#[cfg(test)]
pub use repo::TEST_WATCHERS;
pub use repo::{Completion, FlowState, Op, RepoEvent, RepoState, WATCHING};
pub use resolution::ConflictDraft;
