//! The changed files of a commit as a tree of folders. It is built once in the background with everything open. What is
//! on screen is a list of its nodes, from which closing a folder only takes out the part below it.

use std::{cmp::Ordering, collections::HashSet, ops::Range, sync::Arc};

/// Where a node is in the tree with everything open, from top to bottom.
pub type NodeIx = usize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub depth: usize,
    /// The folder this is in.
    pub parent: Option<NodeIx>,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Folder {
        path: String,
        /// The last part of the path, or several where a folder has nothing but another folder in it.
        label: String,
        /// The files below it, by their place in the tree.
        files: Range<usize>,
        /// The first node that is no longer below it.
        end: NodeIx,
    },
    /// Its place among the files of the tree.
    File(usize),
}

#[derive(Debug, Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    /// From the place in the tree to the position in the list of files.
    pub order: Vec<usize>,
    /// The other way round.
    pub places: Vec<usize>,
    /// The node of a file, by its place.
    pub node_of: Vec<NodeIx>,
    /// All nodes, which is what is shown at first.
    pub all: Arc<Vec<NodeIx>>,
}

/// Folders before files, and otherwise by name, whether in upper or lower case.
fn compare(one: &str, other: &str) -> Ordering {
    let (mut left, mut right) = (one.split('/').peekable(), other.split('/').peekable());
    loop {
        let (Some(a), Some(b)) = (left.next(), right.next()) else {
            return one.cmp(other);
        };
        let is_file = left.peek().is_none().cmp(&right.peek().is_none());
        let lower = |name: &'_ str| name.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
        let by_name = || {
            if a == b {
                Ordering::Equal
            } else {
                lower(a).cmp(&lower(b)).then_with(|| a.cmp(b))
            }
        };
        let order = is_file.then_with(by_name);
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// A folder of the tree before folders with a single one in them are put together.
struct Raw {
    /// Where its path and the last part of that end and begin in the path of its first file.
    label: usize,
    path: usize,
    files: Range<usize>,
    depth: usize,
}

impl Tree {
    pub fn build(paths: &[&str]) -> Self {
        let mut order: Vec<usize> = (0..paths.len()).collect();
        order.sort_by(|one, other| compare(paths[*one], paths[*other]));
        let mut places = vec![0; paths.len()];
        for (place, ix) in order.iter().enumerate() {
            places[*ix] = place;
        }
        let mut tree = Self {
            node_of: vec![0; paths.len()],
            order,
            places,
            ..Self::default()
        };
        tree.add_nodes(paths);
        tree.all = Arc::new((0..tree.nodes.len()).collect());
        tree
    }

    fn add_nodes(&mut self, paths: &[&str]) {
        let folders = self.raw_folders(paths);
        // What is open while going down the files, as positions in the nodes
        let mut open: Vec<NodeIx> = Vec::new();
        let mut folders = folders.into_iter().peekable();
        for place in 0..self.order.len() {
            self.close_before(&mut open, place);
            let path = paths[self.order[place]];
            let mut label_from = None;
            while let Some(folder) = folders.next_if(|folder| folder.files.start == place) {
                let from = *label_from.get_or_insert(folder.label);
                let holds_one_folder = folders
                    .peek()
                    .is_some_and(|next| next.files == folder.files && next.depth == folder.depth + 1);
                if holds_one_folder {
                    continue;
                }
                label_from = None;
                let node = Node {
                    depth: open.len(),
                    parent: open.last().copied(),
                    kind: Kind::Folder {
                        path: path[..folder.path].to_owned(),
                        label: path[from..folder.path].to_owned(),
                        files: folder.files,
                        end: 0,
                    },
                };
                open.push(self.nodes.len());
                self.nodes.push(node);
            }
            self.node_of[place] = self.nodes.len();
            self.nodes.push(Node {
                depth: open.len(),
                parent: open.last().copied(),
                kind: Kind::File(place),
            });
        }
        self.close_before(&mut open, self.order.len());
    }

    /// Ends the folders that have no file at `place` any more.
    fn close_before(&mut self, open: &mut Vec<NodeIx>, place: usize) {
        let count = self.nodes.len();
        while let Some(ix) = open.last().copied() {
            let Kind::Folder { files, end, .. } = &mut self.nodes[ix].kind else {
                return;
            };
            if files.end > place {
                return;
            }
            *end = count;
            open.pop();
        }
    }

    /// Every folder, outer ones first, with the files below it.
    fn raw_folders(&self, paths: &[&str]) -> Vec<Raw> {
        let mut folders: Vec<Raw> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut before = "";
        for (place, ix) in self.order.iter().enumerate() {
            let path = paths[*ix];
            let is_shared = |at: usize| before.get(..=at) == path.get(..=at);
            let slashes: Vec<usize> = path.match_indices('/').map(|(at, _)| at).collect();
            let shared = slashes.iter().take_while(|at| is_shared(**at)).count();
            for closed in open.drain(shared..) {
                folders[closed].files.end = place;
            }
            for depth in shared..slashes.len() {
                open.push(folders.len());
                folders.push(Raw {
                    label: if depth == 0 { 0 } else { slashes[depth - 1] + 1 },
                    path: slashes[depth],
                    files: place..self.order.len(),
                    depth,
                });
            }
            before = path;
        }
        folders
    }

    pub fn has_folders(&self) -> bool {
        self.nodes.len() > self.order.len()
    }

    /// The files at a node: the one it is, or all below it.
    pub fn files(&self, node: NodeIx) -> Range<usize> {
        match self.nodes.get(node).map(|node| &node.kind) {
            Some(Kind::Folder { files, .. }) => files.clone(),
            Some(Kind::File(place)) => *place..*place + 1,
            None => 0..0,
        }
    }

    pub fn end(&self, node: NodeIx) -> NodeIx {
        match self.nodes.get(node).map(|node| &node.kind) {
            Some(Kind::Folder { end, .. }) => *end,
            _ => node + 1,
        }
    }

    pub fn is_folder(&self, node: NodeIx) -> bool {
        self.nodes
            .get(node)
            .is_some_and(|node| matches!(node.kind, Kind::Folder { .. }))
    }
}

/// The nodes on screen.
#[derive(Default)]
pub struct Shown {
    pub rows: Arc<Vec<NodeIx>>,
    closed: HashSet<NodeIx>,
}

impl Shown {
    pub fn all_of(tree: &Tree) -> Self {
        Self {
            rows: tree.all.clone(),
            closed: HashSet::new(),
        }
    }

    pub fn is_closed(&self, node: NodeIx) -> bool {
        self.closed.contains(&node)
    }

    pub fn is_visible(&self, node: NodeIx) -> bool {
        self.rows.binary_search(&node).is_ok()
    }

    /// The row of a node, or of the closed folder it is in.
    pub fn row_of(&self, node: NodeIx) -> usize {
        self.rows
            .binary_search(&node)
            .unwrap_or_else(|after| after.saturating_sub(1))
    }

    /// Closes a folder on screen.
    pub fn close(&mut self, tree: &Tree, node: NodeIx) {
        if !tree.is_folder(node) || !self.closed.insert(node) {
            return;
        }
        if let Ok(row) = self.rows.binary_search(&node) {
            let end = tree.end(node);
            let last = self.rows.partition_point(|shown| *shown < end);
            Arc::make_mut(&mut self.rows).drain(row + 1..last);
        }
    }

    /// Opens a folder. Those in it that were closed stay so. Returns the rows that came in.
    pub fn open(&mut self, tree: &Tree, node: NodeIx) -> Range<usize> {
        if !self.closed.remove(&node) {
            return 0..0;
        }
        let Ok(row) = self.rows.binary_search(&node) else {
            return 0..0;
        };
        let mut inside = Vec::new();
        let mut next = node + 1;
        while next < tree.end(node) {
            inside.push(next);
            next = if self.is_closed(next) {
                tree.end(next)
            } else {
                next + 1
            };
        }
        let added = row + 1..row + 1 + inside.len();
        Arc::make_mut(&mut self.rows).splice(row + 1..row + 1, inside);
        added
    }

    /// Opens every folder a node is in.
    pub fn reveal(&mut self, tree: &Tree, node: NodeIx) {
        let mut folders = Vec::new();
        let mut parent = tree.nodes.get(node).and_then(|node| node.parent);
        while let Some(folder) = parent {
            folders.push(folder);
            parent = tree.nodes[folder].parent;
        }
        for folder in folders.into_iter().rev() {
            self.open(tree, folder);
        }
    }

    pub fn close_all(&mut self, tree: &Tree) {
        self.closed = tree
            .all
            .iter()
            .copied()
            .filter(|node| tree.is_folder(*node))
            .collect();
        let mut rows = Vec::new();
        let mut next = 0;
        while next < tree.nodes.len() {
            rows.push(next);
            next = tree.end(next);
        }
        self.rows = Arc::new(rows);
    }

    pub fn open_all(&mut self, tree: &Tree) {
        *self = Self::all_of(tree);
    }

    /// Whether any folder on screen is open, so that there is something to close.
    pub fn has_open(&self, tree: &Tree) -> bool {
        // Below an open folder there is always a row
        self.closed.is_empty() && tree.has_folders()
            || self
                .rows
                .iter()
                .any(|node| tree.is_folder(*node) && !self.is_closed(*node))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(tree: &Tree, shown: &Shown, paths: &[&str]) -> Vec<String> {
        let line = |ix: &NodeIx| {
            let node = &tree.nodes[*ix];
            let space = " ".repeat(node.depth);
            match &node.kind {
                Kind::Folder { label, files, .. } => format!("{space}{label}/ {}", files.len()),
                Kind::File(place) => {
                    let path = paths[tree.order[*place]];
                    format!("{space}{}", path.rsplit('/').next().unwrap())
                }
            }
        };
        shown.rows.iter().map(line).collect()
    }

    const PATHS: [&str; 7] = [
        "Zebra.md",
        "a/b/c/one.rs",
        "a/b/c/two.rs",
        "a/b/d.rs",
        "apple.md",
        "docs/en/deep/guide.md",
        "src.txt",
    ];

    #[test]
    fn folders_come_first_and_lonely_ones_are_put_together() {
        let tree = Tree::build(&PATHS);
        let shown = Shown::all_of(&tree);
        assert_eq!(
            drawn(&tree, &shown, &PATHS),
            [
                "a/b/ 3",
                " c/ 2",
                "  one.rs",
                "  two.rs",
                " d.rs",
                "docs/en/deep/ 1",
                " guide.md",
                "apple.md",
                "src.txt",
                "Zebra.md",
            ]
        );
        assert!(matches!(&tree.nodes[1].kind, Kind::Folder { path, .. } if path == "a/b/c"));
        for (place, node) in tree.node_of.iter().enumerate() {
            assert_eq!(tree.nodes[*node].kind, Kind::File(place));
            assert_eq!(tree.places[tree.order[place]], place);
        }
    }

    #[test]
    fn folders_open_and_close() {
        let tree = Tree::build(&PATHS);
        let mut shown = Shown::all_of(&tree);
        shown.close(&tree, 1);
        shown.close(&tree, 0);
        assert_eq!(drawn(&tree, &shown, &PATHS)[..2], ["a/b/ 3", "docs/en/deep/ 1"]);
        assert_eq!(shown.row_of(2), 0, "a hidden file is at its closed folder");
        // What was closed inside is closed again
        assert_eq!(shown.open(&tree, 0), 1..3);
        assert_eq!(drawn(&tree, &shown, &PATHS)[..3], ["a/b/ 3", " c/ 2", " d.rs"]);
        shown.close_all(&tree);
        assert_eq!(shown.rows.len(), 5);
        assert!(!shown.has_open(&tree));
        shown.reveal(&tree, 3);
        assert!(shown.is_visible(3) && !shown.is_visible(6));
        assert!(shown.has_open(&tree));
        shown.open_all(&tree);
        assert_eq!(shown.rows.len(), tree.nodes.len());
    }

    #[test]
    fn odd_paths_find_a_place() {
        assert!(Tree::build(&[]).nodes.is_empty());
        let flat = Tree::build(&["b", "a"]);
        assert!(!flat.has_folders() && !Shown::all_of(&flat).has_open(&flat));
        assert_eq!(flat.order, [1, 0]);
        // A file that became a folder, folders that begin alike, and names beyond ASCII
        let paths = ["x", "x/y", "ab/f", "a/f", "文/件", "文档/件"];
        let tree = Tree::build(&paths);
        let shown = Shown::all_of(&tree);
        assert_eq!(
            drawn(&tree, &shown, &paths),
            [
                "a/ 1",
                " f",
                "ab/ 1",
                " f",
                "x/ 1",
                " y",
                "文/ 1",
                " 件",
                "文档/ 1",
                " 件",
                "x"
            ]
        );
    }

    #[test]
    fn thousands_of_files_and_deep_folders_are_fine() {
        let many: Vec<String> = (0..20_000)
            .map(|n| format!("d{}/e{}/f{n}", n % 50, n % 7))
            .collect();
        let paths: Vec<&str> = many.iter().map(String::as_str).collect();
        let tree = Tree::build(&paths);
        assert_eq!(tree.order.len(), 20_000);
        assert_eq!(tree.nodes.len(), 20_000 + 50 + 350);
        let deep = format!("{}end", "d/".repeat(3_000));
        let tree = Tree::build(&[&deep, "other"]);
        assert_eq!(tree.nodes.len(), 3);
    }
}
