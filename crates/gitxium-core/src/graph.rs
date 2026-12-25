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

    /// Puts a commit into its lane and appends the lines that start at it to `links`.
    fn place(&mut self, id: &str, parents: &[String], links: &mut Vec<Link>) -> Node {
        let awaited = self.awaited.remove(id);
        let has_child = awaited.is_some();
        let lane = awaited.unwrap_or_else(|| self.open_lane());
        let color = self.lanes[usize::from(lane)].take().unwrap_or(0);
        for (index, parent) in parents.iter().enumerate() {
            if parents[..index].contains(parent) {
                continue;
            }
            let link = match self.awaited.get(parent) {
                Some(to) => Link {
                    to: *to,
                    color: if index == 0 {
                        color
                    } else {
                        self.lanes[usize::from(*to)].unwrap_or(color)
                    },
                    opens: false,
                },
                None => {
                    let to = if index == 0 {
                        // The first parent continues the line, which keeps branches straight
                        self.lanes[usize::from(lane)] = Some(color);
                        lane
                    } else {
                        self.open_lane()
                    };
                    self.awaited.insert(parent.clone(), to);
                    Link {
                        to,
                        color: self.lanes[usize::from(to)].unwrap_or(color),
                        opens: true,
                    }
                }
            };
            links.push(link);
        }
        self.lanes.truncate(used_lanes(&self.lanes).into());
        Node {
            lane,
            color,
            has_child,
            links_end: links.len() as u32,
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
}

/// Number of lanes up to the last one in use.
fn used_lanes(lanes: &[Option<u16>]) -> u16 {
    lanes
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |last| last as u16 + 1)
}

/// Rows between two copies of the lanes. More of them save memory, fewer make a row quicker to rebuild.
const CHECKPOINT: usize = 128;

/// What only this row knows. The lines passing through it follow from the rows above.
#[derive(Debug, Clone, Copy)]
struct Node {
    lane: u16,
    color: u16,
    has_child: bool,
    /// Where its lines end in `GraphRows::links`.
    links_end: u32,
}

/// A line from a commit to one of its parents.
#[derive(Debug, Clone, Copy)]
struct Link {
    to: u16,
    color: u16,
    /// Takes a free lane; otherwise it joins a line that is already there.
    opens: bool,
}

/// The layout of successive rows.
///
/// A repository with hundreds of parallel branches has hundreds of lines passing through every row, which would
/// take far more memory than the commits themselves. Only what changes from row to row is kept, with a copy of the
/// lanes now and then, and the few rows on screen are put together when they are needed.
#[derive(Debug, Clone, Default)]
pub struct GraphRows {
    nodes: Vec<Node>,
    links: Vec<Link>,
    /// The lanes above every `CHECKPOINT`th row.
    checkpoints: Vec<Box<[Option<u16>]>>,
}

impl GraphRows {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes room for this many rows at once.
    pub fn with_capacity(rows: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(rows),
            links: Vec::with_capacity(rows + rows / 4),
            checkpoints: Vec::with_capacity(rows.div_ceil(CHECKPOINT)),
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Lays out the next commit. The builder carries the lanes on, also from one `GraphRows` to the next.
    pub fn push(&mut self, builder: &mut GraphBuilder, id: &str, parents: &[String]) {
        if self.nodes.len().is_multiple_of(CHECKPOINT) {
            self.checkpoints.push(builder.lanes.as_slice().into());
        }
        self.nodes.push(builder.place(id, parents, &mut self.links));
    }

    /// Gives back spare room once nothing more is added.
    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.links.shrink_to_fit();
        self.checkpoints.shrink_to_fit();
    }

    /// Approximate heap usage in bytes.
    pub fn memory_usage(&self) -> usize {
        let lanes: usize = self.checkpoints.iter().map(|lanes| size_of_val(&**lanes)).sum();
        self.nodes.capacity() * size_of::<Node>()
            + self.links.capacity() * size_of::<Link>()
            + self.checkpoints.capacity() * size_of::<Box<[Option<u16>]>>()
            + lanes
    }

    pub fn get(&self, row: usize) -> Option<GraphRow> {
        let node = *self.nodes.get(row)?;
        let mut lanes = self.checkpoints[row / CHECKPOINT].to_vec();
        for above in row / CHECKPOINT * CHECKPOINT..row {
            self.follow(above, &mut lanes);
        }
        free(&mut lanes, node.lane);

        // Everything still in place passes straight through
        let mut edges: Vec<Edge> = lanes
            .iter()
            .zip(0..)
            .filter_map(|(color, lane)| {
                color.map(|color| Edge {
                    from: lane,
                    to: lane,
                    color,
                    from_node: false,
                })
            })
            .collect();
        let mut width = used_lanes(&lanes).max(node.lane + 1);
        for link in self.links(row) {
            width = width.max(link.to + 1);
            edges.push(Edge {
                from: node.lane,
                to: link.to,
                color: link.color,
                from_node: true,
            });
        }
        Some(GraphRow {
            lane: node.lane,
            color: node.color,
            has_child: node.has_child,
            edges,
            width,
        })
    }

    fn links(&self, row: usize) -> &[Link] {
        let start = row.checked_sub(1).map_or(0, |above| self.nodes[above].links_end);
        &self.links[start as usize..self.nodes[row].links_end as usize]
    }

    /// Turns the lanes above a row into those below it.
    fn follow(&self, row: usize, lanes: &mut Vec<Option<u16>>) {
        free(lanes, self.nodes[row].lane);
        for link in self.links(row).iter().filter(|link| link.opens) {
            let to = usize::from(link.to);
            if to >= lanes.len() {
                lanes.resize(to + 1, None);
            }
            lanes[to] = Some(link.color);
        }
    }
}

fn free(lanes: &mut [Option<u16>], lane: u16) {
    if let Some(lane) = lanes.get_mut(usize::from(lane)) {
        *lane = None;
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

    fn push(rows: &mut GraphRows, builder: &mut GraphBuilder, id: usize, parents: &[usize]) {
        let parents: Vec<_> = parents.iter().map(usize::to_string).collect();
        rows.push(builder, &id.to_string(), &parents);
    }

    fn layout(commits: &[(usize, Vec<usize>)]) -> Vec<GraphRow> {
        let (mut builder, mut rows) = (GraphBuilder::new(), GraphRows::new());
        for (id, parents) in commits {
            push(&mut rows, &mut builder, *id, parents);
        }
        (0..rows.len()).filter_map(|row| rows.get(row)).collect()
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

    /// Batches end anywhere, also between two copies of the lanes.
    #[test]
    fn batches_continue_each_other() {
        let commits = random_dag(11, 3 * CHECKPOINT + 50);
        let mut builder = GraphBuilder::new();
        let mut rows = vec![];
        for batch in commits.chunks(CHECKPOINT + 7) {
            let mut part = GraphRows::new();
            for (id, parents) in batch {
                push(&mut part, &mut builder, *id, parents);
            }
            part.shrink_to_fit();
            assert!(part.get(batch.len()).is_none());
            rows.extend((0..batch.len()).filter_map(|row| part.get(row)));
        }
        assert_eq!(rows, layout(&commits));
    }

    /// Hundreds of open branches must not be stored again for every row they pass.
    #[test]
    fn parallel_branches_cost_little_memory() {
        let (branches, count) = (400, 4000);
        let mut builder = GraphBuilder::new();
        let mut rows = GraphRows::new();
        for id in 0..count {
            push(&mut rows, &mut builder, id, &[id + branches]);
        }
        let last = rows.get(count - 1).expect("row");
        assert_eq!((last.width, last.edges.len()), (400, 400));
        let lanes: usize = rows.checkpoints.iter().map(|lanes| lanes.len()).sum();
        assert_eq!(rows.links.len(), count);
        assert!(lanes < 4 * count, "{lanes}");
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
