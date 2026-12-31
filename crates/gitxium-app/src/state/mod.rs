//! Data layer: one entity per repository. Views read it and never call git themselves.

pub mod auto_fetch;
pub mod file_draft;
pub mod filter;
pub mod history;
pub mod history_layout;
pub mod language;
pub mod load;
pub mod marks;
pub mod merging;
pub mod oddities;
pub mod patch;
pub mod rebase_draft;
pub mod ref_index;
pub mod repo;
pub mod resolution;
pub mod result_text;
pub mod scope;
pub mod split_draft;

pub use file_draft::FileDraft;
pub use history::{CommitList, HistoryRow};
pub use load::Load;
pub use oddities::Retry;
pub use ref_index::RefIndex;
#[cfg(test)]
pub use repo::TEST_WATCHERS;
pub use repo::{Completion, FlowState, Op, RepoEvent, RepoState, Running, WATCHING};
pub use resolution::ConflictDraft;
pub use scope::{HistoryScope, ScopeRefs};

use gpui_kit::{App, AppContext as _};

/// Frees something off the UI thread. Taking apart what consists of many thousands of pieces takes milliseconds.
pub fn discard<T: Send + 'static>(value: T, cx: &App) {
    cx.background_spawn(async move { drop(value) }).detach();
}
