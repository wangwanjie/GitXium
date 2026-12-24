//! Commit graph layout: turns history order into lanes and edges per row. Can be appended in batches.

/// A line segment from the top of this row, or its node, to the bottom of this row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    pub from: u16,
    pub to: u16,
    /// Color index; the UI takes it modulo the theme palette.
    pub color: u16,
    /// Starts at this row's commit node; otherwise the line passes through the row.
    pub from_node: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphRow {
    pub lane: u16,
    pub color: u16,
    /// Whether a line enters the node from the row above.
    pub has_child: bool,
    pub edges: Vec<Edge>,
    /// Number of lanes used by this row.
    pub width: u16,
}

/// Incremental layout builder.
#[derive(Debug, Clone, Default)]
pub struct GraphBuilder {}

impl GraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a commit and returns the layout of its row.
    pub fn push(&mut self, id: &str, parents: &[String]) -> GraphRow {
        let _ = (id, parents);
        GraphRow {
            width: 1,
            ..GraphRow::default()
        }
    }
}
