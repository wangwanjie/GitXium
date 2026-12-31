//! The files of a version as a tree, together with what its commit changed.

use std::collections::{BTreeMap, HashMap, HashSet};

use gitxium_core::{
    model::{ChangeKind, FileChange},
    tree::{Tree, TreeKind},
};

#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub path: String,
    pub kind: TreeKind,
    pub change: Option<FileChange>,
}

impl File {
    /// The version does not have it any more.
    pub fn is_gone(&self) -> bool {
        self.change
            .as_ref()
            .is_some_and(|change| change.kind == ChangeKind::Deleted)
    }
}

#[derive(Debug, Default)]
struct Folder {
    folders: BTreeMap<String, Folder>,
    files: Vec<usize>,
    changed: usize,
}

/// Made in the background whenever the files or the changes are others.
#[derive(Debug, Default)]
pub struct Outline {
    pub files: Vec<File>,
    root: Folder,
    pub changed: usize,
    /// How many files were changed in which way, in a fixed order.
    pub kinds: Vec<(ChangeKind, usize)>,
    /// Added and removed lines of all changes.
    pub lines: (u32, u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Folder {
        /// Without a slash at the end.
        path: String,
        depth: usize,
        open: bool,
        /// Changed files anywhere in it.
        changed: usize,
    },
    File {
        /// Position in `Outline::files`.
        ix: usize,
        depth: usize,
    },
}

/// Which rows to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shape {
    /// Only what the commit changed.
    pub only_changed: bool,
    /// Folders that are not as they are by default: opened among all files, closed among the changed ones.
    pub toggled: HashSet<String>,
    /// In lower case. Whatever matches is shown, wherever it is.
    pub filter: String,
    /// Among the changed files only those that were changed in this way.
    pub kind: Option<ChangeKind>,
}

impl Shape {
    /// Only some files are wanted, which are shown wherever they are.
    pub fn narrows(&self) -> bool {
        !self.filter.is_empty() || (self.only_changed && self.kind.is_some())
    }

    pub fn shows(&self, file: &File) -> bool {
        let is_wanted = match (&file.change, self.kind) {
            (Some(change), Some(kind)) => change.kind == kind,
            (change, _) => change.is_some(),
        };
        (is_wanted || !self.only_changed)
            && (self.filter.is_empty() || file.path.to_lowercase().contains(&self.filter))
    }

    pub fn is_open(&self, folder: &str) -> bool {
        self.narrows() || self.toggled.contains(folder) != self.only_changed
    }

    pub fn set_open(&mut self, folder: &str, open: bool) {
        if open == self.only_changed {
            self.toggled.remove(folder);
        } else {
            self.toggled.insert(folder.to_owned());
        }
    }

    /// Opens every folder on the way to a file.
    pub fn reveal(&mut self, path: &str) {
        for (at, _) in path.match_indices('/') {
            self.set_open(&path[..at], true);
        }
    }
}

impl Outline {
    pub fn new(tree: &Tree, changes: &[FileChange]) -> Self {
        let mut by_path: HashMap<&str, &FileChange> = changes
            .iter()
            .map(|change| (change.path.as_str(), change))
            .collect();
        let mut files: Vec<File> = tree
            .files
            .iter()
            .map(|file| File {
                path: file.path.clone(),
                kind: file.kind,
                change: by_path.remove(file.path.as_str()).cloned(),
            })
            .collect();
        // Deleted ones are not in the tree but belong to what happened
        files.extend(by_path.into_values().map(|change| File {
            path: change.path.clone(),
            kind: if change.is_submodule {
                TreeKind::Submodule
            } else {
                TreeKind::File
            },
            change: Some(change.clone()),
        }));
        files.sort_by(|one, other| one.path.cmp(&other.path));
        let mut root = Folder::default();
        for (ix, file) in files.iter().enumerate() {
            let is_changed = usize::from(file.change.is_some());
            let mut folder = &mut root;
            folder.changed += is_changed;
            let mut names = file.path.split('/').peekable();
            while let Some(name) = names.next() {
                if names.peek().is_none() {
                    folder.files.push(ix);
                    break;
                }
                folder = folder.folders.entry(name.to_owned()).or_default();
                folder.changed += is_changed;
            }
        }
        Self {
            kinds: kinds(&files),
            lines: lines(&files),
            files,
            changed: root.changed,
            root,
        }
    }

    pub fn rows(&self, shape: &Shape) -> Vec<Row> {
        let mut rows = vec![];
        self.collect(&self.root, "", 0, shape, &mut rows);
        rows
    }

    /// Adds what a folder holds, folders first. Returns whether anything of it is shown.
    fn collect(&self, folder: &Folder, above: &str, depth: usize, shape: &Shape, rows: &mut Vec<Row>) {
        for (name, inner) in &folder.folders {
            if shape.only_changed && inner.changed == 0 {
                continue;
            }
            let path = if above.is_empty() {
                name.clone()
            } else {
                format!("{above}/{name}")
            };
            let open = shape.is_open(&path);
            let at = rows.len();
            rows.push(Row::Folder {
                path: path.clone(),
                depth,
                open,
                changed: inner.changed,
            });
            if open {
                self.collect(inner, &path, depth + 1, shape, rows);
                if shape.narrows() && rows.len() == at + 1 {
                    rows.pop();
                }
            }
        }
        rows.extend(folder.files.iter().filter_map(|ix| {
            let file = &self.files[*ix];
            let is_shown = shape.shows(file);
            is_shown.then_some(Row::File { ix: *ix, depth })
        }));
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        self.files
            .binary_search_by(|file| file.path.as_str().cmp(path))
            .ok()
    }

    /// What to show first: a changed file that still exists, as the changes are why one looks at a commit.
    pub fn first(&self) -> Option<&str> {
        let changed = || self.files.iter().filter(|file| file.change.is_some());
        let file = changed()
            .find(|file| !file.is_gone())
            .or_else(|| changed().next())
            .or_else(|| self.files.iter().find(|file| !file.path.contains('/')))
            .or_else(|| self.files.first());
        file.map(|file| file.path.as_str())
    }

    /// All folders that hold something, for closing them at once.
    pub fn folders(&self) -> Vec<String> {
        fn collect(folder: &Folder, above: &str, all: &mut Vec<String>) {
            for (name, inner) in &folder.folders {
                let path = if above.is_empty() {
                    name.clone()
                } else {
                    format!("{above}/{name}")
                };
                collect(inner, &path, all);
                all.push(path);
            }
        }
        let mut all = vec![];
        collect(&self.root, "", &mut all);
        all
    }

    /// The changed files in a folder.
    pub fn changes_in(&self, folder: &str) -> Vec<FileChange> {
        let prefix = format!("{folder}/");
        let start = self
            .files
            .partition_point(|file| file.path.as_str() < prefix.as_str());
        self.files[start..]
            .iter()
            .take_while(|file| file.path.starts_with(&prefix))
            .filter_map(|file| file.change.clone())
            .collect()
    }
}

fn kinds(files: &[File]) -> Vec<(ChangeKind, usize)> {
    let order = [
        ChangeKind::Modified,
        ChangeKind::Added,
        ChangeKind::Deleted,
        ChangeKind::Renamed,
        ChangeKind::Copied,
        ChangeKind::TypeChanged,
    ];
    let changes = || files.iter().filter_map(|file| file.change.as_ref());
    order
        .into_iter()
        .map(|kind| (kind, changes().filter(|change| change.kind == kind).count()))
        .filter(|(_, count)| *count > 0)
        .collect()
}

fn lines(files: &[File]) -> (u32, u32) {
    let changes = files.iter().filter_map(|file| file.change.as_ref());
    changes.fold((0, 0), |(added, removed), change| {
        (
            added + change.additions.unwrap_or(0),
            removed + change.deletions.unwrap_or(0),
        )
    })
}

#[cfg(test)]
mod tests {
    use gitxium_core::tree::TreeFile;

    use super::*;

    fn change(path: &str, kind: ChangeKind) -> FileChange {
        FileChange {
            path: path.into(),
            old_path: None,
            kind,
            additions: Some(1),
            deletions: Some(0),
            is_submodule: false,
        }
    }

    fn outline() -> Outline {
        let paths = ["README.md", "src-old/x", "src/a/deep.rs", "src/b.rs", "src/c.rs"];
        let tree = Tree {
            commit: "c".into(),
            files: paths
                .iter()
                .map(|path| TreeFile {
                    path: (*path).into(),
                    kind: TreeKind::File,
                    oid: "o".into(),
                })
                .collect(),
        };
        let changes = [
            change("src/a/deep.rs", ChangeKind::Modified),
            change("src/a/gone.rs", ChangeKind::Deleted),
        ];
        Outline::new(&tree, &changes)
    }

    fn shown(outline: &Outline, shape: &Shape) -> Vec<String> {
        let rows = outline.rows(shape);
        rows.iter()
            .map(|row| match row {
                Row::Folder {
                    path, depth, changed, ..
                } => format!("{depth} {path}/ {changed}"),
                Row::File { ix, depth } => format!("{depth} {}", outline.files[*ix].path),
            })
            .collect()
    }

    #[test]
    fn folders_come_first_and_open_one_by_one() {
        let outline = outline();
        let mut shape = Shape::default();
        assert_eq!(
            shown(&outline, &shape),
            ["0 src/ 2", "0 src-old/ 0", "0 README.md"]
        );
        shape.reveal("src/a/deep.rs");
        assert_eq!(
            shown(&outline, &shape),
            [
                "0 src/ 2",
                "1 src/a/ 2",
                "2 src/a/deep.rs",
                "2 src/a/gone.rs",
                "1 src/b.rs",
                "1 src/c.rs",
                "0 src-old/ 0",
                "0 README.md"
            ]
        );
        shape.set_open("src", false);
        assert_eq!(shown(&outline, &shape).len(), 3);
    }

    #[test]
    fn changed_files_are_shown_with_their_folders_open() {
        let outline = outline();
        let mut shape = Shape {
            only_changed: true,
            ..Shape::default()
        };
        let all = ["0 src/ 2", "1 src/a/ 2", "2 src/a/deep.rs", "2 src/a/gone.rs"];
        assert_eq!(shown(&outline, &shape), all);
        shape.set_open("src/a", false);
        assert_eq!(shown(&outline, &shape), all[..2]);
        shape.reveal("src/a/gone.rs");
        assert!(shape.toggled.is_empty());
        assert_eq!(outline.changes_in("src/a").len(), 2);
        assert!(outline.changes_in("src-old").is_empty());
    }

    #[test]
    fn changes_are_counted_and_narrowed_down_by_kind() {
        let outline = outline();
        assert_eq!(
            outline.kinds,
            [(ChangeKind::Modified, 1), (ChangeKind::Deleted, 1)]
        );
        assert_eq!(outline.lines, (2, 0));
        let mut shape = Shape {
            only_changed: true,
            kind: Some(ChangeKind::Deleted),
            ..Shape::default()
        };
        assert_eq!(
            shown(&outline, &shape),
            ["0 src/ 2", "1 src/a/ 2", "2 src/a/gone.rs"]
        );
        shape.kind = Some(ChangeKind::Added);
        assert!(shown(&outline, &shape).is_empty());
        // Among all files it does not count
        shape.only_changed = false;
        assert_eq!(shown(&outline, &shape).len(), 3);
    }

    #[test]
    fn a_filter_looks_everywhere() {
        let outline = outline();
        let filter = |text: &str| Shape {
            filter: text.into(),
            ..Shape::default()
        };
        assert_eq!(
            shown(&outline, &filter("deep")),
            ["0 src/ 2", "1 src/a/ 2", "2 src/a/deep.rs"]
        );
        assert!(shown(&outline, &filter("nowhere")).is_empty());
        assert_eq!(
            shown(&outline, &filter("src-old/x")),
            ["0 src-old/ 0", "1 src-old/x"]
        );
    }

    #[test]
    fn begins_with_a_changed_file_that_exists() {
        assert_eq!(outline().first(), Some("src/a/deep.rs"));
        let empty = Tree {
            commit: "c".into(),
            files: vec![],
        };
        assert_eq!(Outline::new(&empty, &[]).first(), None);
        let deleted = [change("only", ChangeKind::Deleted)];
        assert_eq!(Outline::new(&empty, &deleted).first(), Some("only"));
        assert_eq!(outline().folders(), ["src/a", "src", "src-old"]);
        assert_eq!(
            outline()
                .find("src/b.rs")
                .map(|ix| outline().files[ix].path.clone()),
            Some("src/b.rs".into())
        );
    }
}
