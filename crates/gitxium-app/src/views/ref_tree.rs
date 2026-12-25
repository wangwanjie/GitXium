//! Turns names with slashes into folders.

use std::collections::HashMap;

/// A line of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Folder {
        /// The part of the names all entries share, with a slash at the end.
        path: String,
        /// What is left of it below the parent folder.
        label: String,
        depth: usize,
        /// Positions of the entries inside, also in folders below.
        members: Vec<usize>,
        open: bool,
    },
    /// Position in the list of names.
    Leaf { ix: usize, label: String, depth: usize },
}

/// Builds the visible lines. Folders with one entry only would add a line and explain nothing, so there are none, and a
/// chain of folders with nothing else in them becomes one. Entries keep the order of `names`, at the place of the first.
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
        let folder = folder_of(ix);
        // Shown together with the first one, which has taken them out already
        if folder.is_some_and(|folder| !folders.contains_key(folder)) {
            continue;
        }
        let inside = folder.and_then(|folder| folders.remove(folder));
        let Some(inside) = inside.filter(|inside| inside.len() > 1) else {
            nodes.push(Node::Leaf {
                ix,
                label: names[ix][parent.len()..].to_owned(),
                depth,
            });
            continue;
        };
        let path = shared_folder(names, &inside);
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

/// The longest folder that contains all of them.
fn shared_folder<'a>(names: &[&'a str], members: &[usize]) -> &'a str {
    let first = names[members[0]];
    let mut end = first.rfind('/').map_or(0, |slash| slash + 1);
    for ix in members {
        while !names[*ix].starts_with(&first[..end]) {
            end = first[..end - 1].rfind('/').map_or(0, |slash| slash + 1);
        }
    }
    &first[..end]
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
            ["▾feature 3", " ▾ui 2", "  a", "  b", " 登录", "fix/only", "main"]
        );
        assert_eq!(
            show(&names, &["feature/ui/"]),
            ["▾feature 3", " ▸ui 2", " 登录", "fix/only", "main"]
        );
        assert_eq!(show(&names, &["feature/"]), ["▸feature 3", "fix/only", "main"]);
    }

    #[test]
    fn joins_chains_and_keeps_entries_together() {
        assert_eq!(
            show(&["a/b/c/1", "x", "a/b/c/2"], &[]),
            ["▾a/b/c 2", " 1", " 2", "x"]
        );
        // A name that merely starts alike is no neighbour
        assert_eq!(show(&["ab/1", "a/1", "abc/1"], &[]), ["ab/1", "a/1", "abc/1"]);
        assert!(show(&[], &[]).is_empty());
    }
}
