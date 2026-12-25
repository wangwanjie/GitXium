//! Merging versions of a text: which lines belong together, what was chosen where, and the text that comes out.
//!
//! A `Plan` holds the versions cut into sections and never changes. A `Draft` follows a result while it is edited:
//! the text itself is the only truth, the draft just knows where each section is in it. The conflict page and the merge
//! window both work with these two. Nothing here knows about the screen or, apart from `files` and `tool`, the disk.

mod draft;
pub mod files;
mod lines;
mod plan;
pub mod tool;

pub use draft::{Draft, HunkState, Place, Replacement};
pub(crate) use lines::{LineEdit, line_edits};
pub use plan::{Choice, Kind, Plan, Section, Side, Span};
