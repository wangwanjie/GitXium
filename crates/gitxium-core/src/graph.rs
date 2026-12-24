//! Commit graph layout: turns history order into lanes and edges per row. Can be appended in batches.

use std::collections::HashMap;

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
///
/// Every lane leads to exactly one commit that has not been pushed yet, and every awaited commit has exactly one
/// lane. Children of the same parent therefore join its lane right below their own row, and lines passing through
/// a row always stay in their lane. Commits must be pushed before their parents; a parent that never arrives
/// (shallow clone, filtered history) keeps its line open to the end.
#[derive(Debug, Clone, Default)]
pub struct GraphBuilder {
    /// Color of the line in each lane; `None` marks a free lane.
    lanes: Vec<Option<u16>>,
    /// Lane leading to each awaited commit.
    awaited: HashMap<String, u16>,
    next_color: u16,
}

impl GraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a commit and returns the layout of its row.
    pub fn push(&mut self, id: &str, parents: &[String]) -> GraphRow {
        let awaited = self.awaited.remove(id);
        let has_child = awaited.is_some();
        let lane = awaited.unwrap_or_else(|| self.open_lane());
        let color = self.lanes[usize::from(lane)].take().unwrap_or(0);

        // Everything still in place passes straight through
        let mut edges = Vec::with_capacity(self.awaited.len() + parents.len());
        edges.extend(self.lanes.iter().zip(0..).filter_map(|(color, lane)| {
            color.map(|color| Edge {
                from: lane,
                to: lane,
                color,
                from_node: false,
            })
        }));

        let mut width = self.used_lanes().max(lane + 1);
        for (index, parent) in parents.iter().enumerate() {
            if parents[..index].contains(parent) {
                continue;
            }
            let (to, edge_color) = match self.awaited.get(parent) {
                Some(to) if index == 0 => (*to, color),
                Some(to) => (*to, self.lanes[usize::from(*to)].unwrap_or(color)),
                None => {
                    let to = if index == 0 {
                        // The first parent continues the line, which keeps branches straight
                        self.lanes[usize::from(lane)] = Some(color);
                        lane
                    } else {
                        self.open_lane()
                    };
                    self.awaited.insert(parent.clone(), to);
                    (to, self.lanes[usize::from(to)].unwrap_or(color))
                }
            };
            width = width.max(to + 1);
            edges.push(Edge {
                from: lane,
                to,
                color: edge_color,
                from_node: true,
            });
        }
        let used = usize::from(self.used_lanes());
        self.lanes.truncate(used);
        GraphRow {
            lane,
            color,
            has_child,
            edges,
            width,
        }
    }

    /// Takes the leftmost free lane and gives it a new color.
    fn open_lane(&mut self) -> u16 {
        let color = self.next_color;
        self.next_color = self.next_color.wrapping_add(1);
        let index = self
            .lanes
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.lanes.len());
        // Lanes are 16 bits wide; the last one is shared in the absurd case of more parallel lines
        let index = index.min(usize::from(u16::MAX) - 1);
        if index == self.lanes.len() {
            self.lanes.push(None);
        }
        self.lanes[index] = Some(color);
        index as u16
    }

    fn used_lanes(&self) -> u16 {
        self.lanes
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |last| last as u16 + 1)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Deterministic pseudo-random numbers below the given bound (xorshift), so failures can be reproduced from the seed.
    pub(crate) fn random(seed: u64) -> impl FnMut(usize) -> usize {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        move |bound| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 16) as usize % bound.max(1)
        }
    }

    fn layout(commits: &[(usize, Vec<usize>)]) -> Vec<GraphRow> {
        let mut builder = GraphBuilder::new();
        commits
            .iter()
            .map(|(id, parents)| {
                let parents: Vec<_> = parents.iter().map(usize::to_string).collect();
                builder.push(&id.to_string(), &parents)
            })
            .collect()
    }

    /// Follows every line down to its commit and checks that rows fit together.
    fn check(commits: &[(usize, Vec<usize>)]) {
        let rows = layout(commits);
        let row_of: HashMap<usize, usize> = commits
            .iter()
            .enumerate()
            .map(|(row, (id, _))| (*id, row))
            .collect();
        // Commit each lane leads to at the boundary above the current row
        let mut above: HashMap<u16, usize> = HashMap::new();
        for (row, (id, parents)) in commits.iter().enumerate() {
            let layout = &rows[row];
            let mut below: HashMap<u16, usize> = HashMap::new();
            // The line into the node, if any, is the one leading here, and no line passes through the node
            let entering = above.remove(&layout.lane);
            assert_eq!(entering.is_some(), layout.has_child);
            assert!(entering.is_none_or(|target| target == *id));
            for edge in layout.edges.iter().filter(|edge| !edge.from_node) {
                assert_eq!(
                    edge.from, edge.to,
                    "lines passing through must stay in their lane"
                );
                let target = above.remove(&edge.from).expect("line starts out of nowhere");
                assert_ne!(target, *id);
                assert!(below.insert(edge.to, target).is_none(), "lines overlap");
            }
            assert!(above.is_empty(), "line lost at row {row}: {above:?}");
            let mut unique = parents.clone();
            unique.sort_unstable();
            unique.dedup();
            let own: Vec<_> = layout.edges.iter().filter(|edge| edge.from_node).collect();
            assert_eq!(own.len(), unique.len());
            let mut ordered: Vec<usize> = vec![];
            for parent in parents {
                if !ordered.contains(parent) {
                    ordered.push(*parent);
                }
            }
            for (edge, parent) in own.iter().zip(ordered) {
                assert_eq!(edge.from, layout.lane);
                let target = *below.entry(edge.to).or_insert(parent);
                assert_eq!(target, parent, "different lines share a lane");
            }
            // Children of one parent share its lane, so lanes and awaited commits match one to one
            let targets: std::collections::HashSet<_> = below.values().collect();
            assert_eq!(targets.len(), below.len());
            let used = layout.edges.iter().map(|edge| edge.to).chain([layout.lane]).max();
            assert_eq!(layout.width, used.unwrap() + 1);
            above = below;
        }
        assert!(above.values().all(|target| !row_of.contains_key(target)));
    }

    /// Commit `n` only has parents with larger numbers, so the order is topological.
    fn random_dag(seed: u64, size: usize) -> Vec<(usize, Vec<usize>)> {
        let mut next = random(seed);
        (0..size)
            .map(|id| {
                let count = match next(20) {
                    0 => 0,
                    1..=13 => 1,
                    14..=17 => 2,
                    18 => 3,
                    _ => 6,
                };
                let parents = (0..count)
                    .map(|_| id + 1 + next(if count == 1 { 4 } else { 30 }))
                    // Numbers beyond the end are parents that never arrive, as in shallow clones
                    .collect();
                (id, parents)
            })
            .collect()
    }

    #[test]
    fn random_graphs_are_continuous() {
        for seed in 1..=300 {
            check(&random_dag(seed, 200));
        }
        check(&random_dag(7, 5000));
    }

    #[test]
    fn linear_history_uses_one_lane() {
        let rows = layout(&[(0, vec![1]), (1, vec![2]), (2, vec![])]);
        assert!(
            rows.iter()
                .all(|row| row.lane == 0 && row.width == 1 && row.color == 0)
        );
        assert!(!rows[0].has_child && rows[2].has_child);
        assert!(rows[2].edges.is_empty());
    }

    #[test]
    fn merged_branch_frees_its_lane_for_reuse() {
        let rows = layout(&[
            (0, vec![2, 1]),
            (1, vec![2]),
            (2, vec![4, 3]),
            (3, vec![4]),
            (4, vec![]),
            (5, vec![]),
        ]);
        assert_eq!(
            rows.iter().map(|row| row.lane).collect::<Vec<_>>(),
            [0, 1, 0, 1, 0, 0]
        );
        assert_eq!(rows.iter().map(|row| row.width).max(), Some(2));
        // The side branch has its own color and keeps it on the way back
        assert_ne!(rows[1].color, rows[0].color);
        let back = rows[1].edges.iter().find(|edge| edge.from_node).unwrap();
        assert_eq!((back.to, back.color), (0, rows[1].color));
        assert_ne!(rows[5].color, rows[4].color);
    }

    #[test]
    fn repeated_parents_draw_one_line() {
        check(&[(0, vec![1, 1, 2]), (1, vec![2]), (2, vec![])]);
    }
}
