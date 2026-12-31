//! Turns names with slashes into folders.

use std::collections::HashMap;

/// A line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Folder {
        /// Everything up to and including this folder, with a slash at the end.
        path: String,
        /// Its own name, without the folders around it.
        label: String,
        depth: usize,
        /// Positions of the entries inside, also in folders below.
        members: Vec<usize>,
        open: bool,
    },
    /// Position in the list of names.
    Leaf { ix: usize, label: String, depth: usize },
}

/// Builds the visible lines. Every part of a name before a slash is a folder of its own, even with a single entry in it, so
/// that no label has a slash and a branch does not move when it gets a neighbour. Entries keep the order of `names`, at the
/// place of the first.
pub fn build(names: &[&str], is_closed: &dyn Fn(&str) -> bool) -> Vec<Node> {
    let mut nodes = vec![];
    let all: Vec<usize> = (0..names.len()).collect();
    add(names, &all, "", 0, is_closed, &mut nodes);
    nodes
}

fn add(
    names: &[&str],
    members: &[usize],
    parent: &str,
    depth: usize,
    is_closed: &dyn Fn(&str) -> bool,
    nodes: &mut Vec<Node>,
) {
    // One pass per level: a repository may have tens of thousands of branches
    let mut folders: HashMap<&str, Vec<usize>> = HashMap::new();
    let folder_of = |ix: usize| {
        let slash = names[ix][parent.len()..].find('/')?;
        Some(&names[ix][..parent.len() + slash + 1])
    };
    for &ix in members {
        if let Some(folder) = folder_of(ix) {
            folders.entry(folder).or_default().push(ix);
        }
    }
    for &ix in members {
        let Some(path) = folder_of(ix) else {
            nodes.push(Node::Leaf {
                ix,
                label: names[ix][parent.len()..].to_owned(),
                depth,
            });
            continue;
        };
        // Shown together with the first one, which has taken them out already
        let Some(inside) = folders.remove(path) else {
            continue;
        };
        let open = !is_closed(path);
        let place = nodes.len();
        nodes.push(Node::Folder {
            path: path.to_owned(),
            label: path[parent.len()..].trim_end_matches('/').to_owned(),
            depth,
            members: vec![],
            open,
        });
        if open {
            add(names, &inside, path, depth + 1, is_closed, nodes);
        }
        if let Node::Folder { members, .. } = &mut nodes[place] {
            *members = inside;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(names: &[&str], closed: &[&str]) -> Vec<String> {
        build(names, &|path| closed.contains(&path))
            .into_iter()
            .map(|node| match node {
                Node::Folder {
                    label,
                    depth,
                    members,
                    open,
                    ..
                } => format!(
                    "{}{}{label} {}",
                    " ".repeat(depth),
                    if open { "▾" } else { "▸" },
                    members.len()
                ),
                Node::Leaf { label, depth, .. } => format!("{}{label}", " ".repeat(depth)),
            })
            .collect()
    }

    #[test]
    fn groups_names_by_folder() {
        let names = ["feature/ui/a", "feature/ui/b", "feature/登录", "fix/only", "main"];
        assert_eq!(
            show(&names, &[]),
            [
                "▾feature 3",
                " ▾ui 2",
                "  a",
                "  b",
                " 登录",
                "▾fix 1",
                " only",
                "main"
            ]
        );
        assert_eq!(
            show(&names, &["feature/ui/", "fix/"]),
            ["▾feature 3", " ▸ui 2", " 登录", "▸fix 1", "main"]
        );
        assert_eq!(
            show(&names, &["feature/"]),
            ["▸feature 3", "▾fix 1", " only", "main"]
        );
    }

    #[test]
    fn a_single_entry_has_all_its_folders() {
        let names = ["feature/someone/201612/develop", "feature/ui"];
        assert_eq!(
            show(&names, &[]),
            ["▾feature 2", " ▾someone 1", "  ▾201612 1", "   develop", " ui"]
        );
        assert_eq!(
            show(&names, &["feature/someone/"]),
            ["▾feature 2", " ▸someone 1", " ui"]
        );
    }

    #[test]
    fn keeps_entries_together() {
        assert_eq!(
            show(&["a/b/1", "x", "a/b/2"], &[]),
            ["▾a 2", " ▾b 2", "  1", "  2", "x"]
        );
        // A name that merely starts alike is no neighbour
        assert_eq!(
            show(&["ab/1", "a/1", "abc/1"], &[]),
            ["▾ab 1", " 1", "▾a 1", " 1", "▾abc 1", " 1"]
        );
        assert!(show(&[], &[]).is_empty());
    }
}
