//! Simple mode: changes, timeline and journal, without the graph and the index.

pub mod changes;
pub mod timeline;

pub use changes::SimpleChanges;
pub use timeline::TimelineView;
