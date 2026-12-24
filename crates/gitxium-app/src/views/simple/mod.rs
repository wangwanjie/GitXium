//! Simple mode: changes, timeline and journal, without the graph and the index.

pub mod changes;
mod compare;
pub mod timeline;

pub use changes::SimpleChanges;
pub use timeline::TimelineView;
