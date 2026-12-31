//! Works out the rows of the sidebar. A repository may have tens of thousands of branches and tags, so this happens in
//! the background, and only when something that is listed has changed.

use std::{collections::BTreeSet, sync::Arc};

use gitxium_core::{
    carry::waiting_on,
    model::{RefInfo, RefKind, Remote, Stash, Worktree},
    submodule::Submodule,
};
use serde::{Deserialize, Serialize};

use super::{
    super::ref_tree::{self, Node},
    Page, Row, Section,
};
use crate::state::{RefIndex, RepoState};

/// What is listed. Cheap to copy.
#[derive(Clone, Default)]
pub(super) struct Source {
    refs: Arc<RefIndex>,
    recent: Arc<Vec<String>>,
    remotes: Arc<Vec<Remote>>,
    stashes: Arc<Vec<Stash>>,
    worktrees: Arc<Vec<Worktree>>,
    submodules: Arc<Vec<Submodule>>,
}

impl Source {
    pub fn of(state: &RepoState) -> Self {
        Self {
            refs: state.refs.value.clone().unwrap_or_default(),
            recent: state.recent.value.clone().unwrap_or_default(),
            remotes: state.remotes.value.clone().unwrap_or_default(),
            stashes: state.stashes.value.clone().unwrap_or_default(),
            worktrees: state.worktrees.value.clone().unwrap_or_default(),
            submodules: state.submodules.value.clone().unwrap_or_default(),
        }
    }

    /// Whether the rows would be the same. What was read again without a change keeps its place in memory; see
    /// `RepoState::load`. An empty list that is not loaded yet is a new one every time, but there is nothing in it.
    pub fn is_same(&self, other: &Self) -> bool {
        fn same<T>(one: &Arc<Vec<T>>, other: &Arc<Vec<T>>) -> bool {
            Arc::ptr_eq(one, other) || (one.is_empty() && other.is_empty())
        }
        let refs = |source: &Self| source.refs.refs.is_empty();
        (Arc::ptr_eq(&self.refs, &other.refs) || (refs(self) && refs(other)))
            && same(&self.recent, &other.recent)
            && same(&self.remotes, &other.remotes)
            && same(&self.stashes, &other.stashes)
            && same(&self.worktrees, &other.worktrees)
            && same(&self.submodules, &other.submodules)
    }

    /// Whether changes were left on this branch when switching away from it.
    pub fn has_waiting(&self, branch: &str) -> bool {
        waiting_on(&self.stashes, branch).next().is_some()
    }

    /// Whether any names share a folder, listed right now or not. They are sorted, so those that do are neighbours.
    pub fn has_folders(&self) -> bool {
        let below_remote = |name: &str| {
            let prefixes = self.remotes.iter().filter_map(|remote| {
                let rest = name.strip_prefix(&remote.name)?.strip_prefix('/')?;
                Some(name.len() - rest.len())
            });
            prefixes.max().unwrap_or_default()
        };
        [RefKind::LocalBranch, RefKind::RemoteBranch, RefKind::Tag]
            .into_iter()
            .any(|kind| {
                self.refs.shared(kind).windows(2).any(|pair| {
                    let (one, other) = (&pair[0].name, &pair[1].name);
                    let start = if kind == RefKind::RemoteBranch {
                        below_remote(one)
                    } else {
                        0
                    };
                    let slash = one[start..].find('/');
                    slash.is_some_and(|slash| other.starts_with(&one[..=start + slash]))
                })
            })
    }

    pub fn refs(&self) -> &RefIndex {
        &self.refs
    }
}

/// How it is listed. Stored with the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub(super) collapsed: BTreeSet<Section>,
    /// Whether folders are closed unless they were opened, so that new ones follow what was chosen for all.
    pub(super) folded: bool,
    /// Keys of the folders that are the other way round.
    pub(super) toggled: BTreeSet<String>,
    pub(super) query: String,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            collapsed: BTreeSet::from([Section::Tags]),
            folded: false,
            toggled: BTreeSet::new(),
            query: String::new(),
        }
    }
}

impl Look {
    pub fn without_search(&self) -> Self {
        Self {
            query: String::new(),
            ..self.clone()
        }
    }

    pub fn is_closed(&self, key: &str) -> bool {
        self.folded != self.toggled.contains(key)
    }

    /// Closes or opens all folders.
    pub fn fold_all(&mut self, folded: bool) {
        self.folded = folded;
        self.toggled.clear();
    }

    /// Makes sure that a local branch is listed: no search, and everything around it open.
    pub fn uncover(&mut self, branch: &str) {
        self.query.clear();
        self.collapsed.remove(&Section::Branches);
        for (slash, _) in branch.match_indices('/') {
            let key = folder_key(BRANCHES, "", &branch[..=slash]);
            if self.is_closed(&key) && !self.toggled.remove(&key) {
                self.toggled.insert(key);
            }
        }
    }
}

/// Tells folders of local branches from those of remotes and tags.
const BRANCHES: &str = "heads";

fn folder_key(kind: &str, prefix: &str, path: &str) -> String {
    format!("{kind}:{prefix}{path}")
}

pub(super) fn rows(source: &Source, look: &Look) -> Vec<Row> {
    let mut rows = vec![
        Row::Page(Page::Changes),
        Row::Page(Page::History),
        Row::Page(Page::Journal),
        Row::Page(Page::Hosting),
    ];
    let words: Vec<String> = look.query.split_whitespace().map(str::to_lowercase).collect();
    let found = |name: &str| {
        let name = name.to_lowercase();
        words.iter().all(|word| name.contains(word))
    };
    let searching = !words.is_empty();
    // A search looks everywhere, and shows only where it found something
    let mut add = |section: Section, count: usize, optional: bool, entries: &mut dyn FnMut(&mut Vec<Row>)| {
        if count == 0 && (searching || optional) {
            return;
        }
        rows.push(Row::Section(section, count));
        if searching || !look.collapsed.contains(&section) {
            entries(&mut rows);
        }
    };

    if !searching {
        let names = source.recent.iter();
        let recent: Vec<&Arc<RefInfo>> = names
            .filter_map(|name| source.refs.find(&format!("refs/heads/{name}")))
            .filter(|info| !info.is_head)
            .collect();
        add(Section::Recent, recent.len(), true, &mut |rows| {
            rows.extend(recent.iter().map(|info| Row::Ref {
                info: Arc::clone(info),
                label: info.name.clone(),
                depth: 0,
                recent: true,
            }));
        });
    }

    let of = |kind: RefKind| -> Vec<&Arc<RefInfo>> {
        let all = source.refs.shared(kind).iter();
        all.filter(|info| !searching || found(&info.name)).collect()
    };
    let branches = of(RefKind::LocalBranch);
    add(Section::Branches, branches.len(), false, &mut |rows| {
        add_tree(rows, look, BRANCHES, "", &branches, 0);
    });

    let remote_branches = of(RefKind::RemoteBranch);
    let listed: Vec<(&Remote, Vec<&Arc<RefInfo>>)> = source
        .remotes
        .iter()
        .map(|remote| {
            let prefix = format!("{}/", remote.name);
            let own = remote_branches.iter().copied();
            let own = own.filter(|info| info.name.starts_with(&prefix) && !info.name.ends_with("/HEAD"));
            (remote, own.collect::<Vec<_>>())
        })
        .filter(|(remote, own)| !searching || !own.is_empty() || found(&remote.name))
        .collect();
    add(Section::Remotes, listed.len(), false, &mut |rows| {
        for (remote, own) in &listed {
            rows.push(Row::Remote((*remote).clone()));
            // The remote's own row right above already says which remote this is
            add_tree(rows, look, "remotes", &format!("{}/", remote.name), own, 1);
        }
    });

    let tags = of(RefKind::Tag);
    add(Section::Tags, tags.len(), false, &mut |rows| {
        add_tree(rows, look, "tags", "", &tags, 0);
    });

    let stashes = source.stashes.iter();
    let stashes: Vec<&Stash> = stashes.filter(|stash| found(&stash.message)).collect();
    add(Section::Stashes, stashes.len(), false, &mut |rows| {
        rows.extend(stashes.iter().map(|stash| Row::Stash((*stash).clone())));
    });

    let worktrees: Vec<&Worktree> = source
        .worktrees
        .iter()
        .filter(|worktree| {
            found(&worktree.path.to_string_lossy()) || worktree.branch.as_deref().is_some_and(found)
        })
        .collect();
    add(Section::Worktrees, worktrees.len(), false, &mut |rows| {
        rows.extend(
            worktrees
                .iter()
                .map(|worktree| Row::Worktree((*worktree).clone())),
        );
    });

    let modules = source.submodules.iter();
    let modules: Vec<&Submodule> = modules.filter(|module| found(&module.path)).collect();
    add(Section::Submodules, modules.len(), true, &mut |rows| {
        rows.extend(modules.iter().map(|module| Row::Submodule((*module).clone())));
    });
    rows
}

/// Adds branches or tags with their folders. Results of a search are listed as they are.
fn add_tree(
    rows: &mut Vec<Row>,
    look: &Look,
    kind: &str,
    prefix: &str,
    refs: &[&Arc<RefInfo>],
    depth: usize,
) {
    let names: Vec<&str> = refs
        .iter()
        .map(|info| info.name.strip_prefix(prefix).unwrap_or(&info.name))
        .collect();
    if !look.query.trim().is_empty() {
        rows.extend(refs.iter().zip(names).map(|(info, name)| Row::Ref {
            info: Arc::clone(info),
            label: name.to_owned(),
            depth,
            recent: false,
        }));
        return;
    }
    let key = |path: &str| folder_key(kind, prefix, path);
    let nodes = ref_tree::build(&names, &|path| look.is_closed(&key(path)));
    rows.extend(nodes.into_iter().map(|node| match node {
        Node::Leaf {
            ix,
            label,
            depth: below,
        } => Row::Ref {
            info: Arc::clone(refs[ix]),
            label,
            depth: depth + below,
            recent: false,
        },
        Node::Folder {
            path,
            label,
            depth: below,
            open,
            members,
        } => Row::Folder {
            key: key(&path),
            label,
            depth: depth + below,
            open,
            has_head: members.iter().any(|ix| refs[*ix].is_head),
            refs: members.into_iter().map(|ix| Arc::clone(refs[ix])).collect(),
        },
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(kind: RefKind, name: &str) -> RefInfo {
        let prefix = match kind {
            RefKind::LocalBranch => "refs/heads/",
            RefKind::RemoteBranch => "refs/remotes/",
            RefKind::Tag => "refs/tags/",
        };
        RefInfo {
            name: name.into(),
            full_name: format!("{prefix}{name}"),
            kind,
            target: "1".into(),
            is_head: name == "main",
            upstream: None,
            ahead: 0,
            behind: 0,
            upstream_gone: false,
            worktree: None,
            time: 0,
        }
    }

    fn look(query: &str, closed: &[&str]) -> Look {
        Look {
            collapsed: BTreeSet::from([Section::Tags]),
            folded: false,
            toggled: closed.iter().map(|key| (*key).to_owned()).collect(),
            query: query.into(),
        }
    }

    fn source(remote_branches: usize) -> Source {
        let mut refs: Vec<RefInfo> = ["main", "topic/a", "topic/b"]
            .map(|name| info(RefKind::LocalBranch, name))
            .into();
        refs.extend((0..remote_branches).map(|ix| {
            let name = format!("origin/team{}/person{}/{ix}", ix % 7, ix % 50);
            info(RefKind::RemoteBranch, &name)
        }));
        refs.push(info(RefKind::Tag, "v1"));
        Source {
            refs: Arc::new(RefIndex::new(refs)),
            recent: Arc::new(vec!["topic/b".into(), "main".into(), "gone".into()]),
            remotes: Arc::new(vec![Remote {
                name: "origin".into(),
                fetch_url: String::new(),
                push_url: String::new(),
            }]),
            ..Source::default()
        }
    }

    fn keys(rows: &[Row]) -> Vec<String> {
        // Past the pages
        rows.iter().skip(4).map(|row| row.key().to_string()).collect()
    }

    #[test]
    fn lists_recent_branches_folders_and_collapsed_sections() {
        let rows = rows(&source(0), &look("", &[]));
        assert_eq!(
            keys(&rows),
            [
                "section:Recent",
                "recent:refs/heads/topic/b",
                "section:Branches",
                "refs/heads/main",
                "folder:heads:topic/",
                "refs/heads/topic/a",
                "refs/heads/topic/b",
                "section:Remotes",
                "remote:origin",
                "section:Tags",
                "section:Stashes",
                "section:Worktrees",
            ]
        );
        for (ix, row) in rows.iter().enumerate() {
            let key = row.key();
            assert_eq!(rows.iter().position(|row| row.is(&key)), Some(ix), "{key}");
        }
    }

    #[test]
    fn a_search_opens_everything_and_leaves_out_what_is_empty() {
        let found = rows(&source(0), &look("V1", &["heads:topic/"]));
        assert_eq!(keys(&found), ["section:Tags", "refs/tags/v1"]);
        let found = rows(&source(0), &look("topic", &["heads:topic/"]));
        assert_eq!(
            keys(&found),
            ["section:Branches", "refs/heads/topic/a", "refs/heads/topic/b"]
        );
        assert!(keys(&rows(&source(0), &look("missing", &[]))).is_empty());
    }

    #[test]
    fn folders_of_many_branches_know_what_is_in_them() {
        let source = source(20_000);
        let open = rows(&source, &look("", &[]));
        let mut inside = 0;
        for row in &open {
            if let Row::Folder { key, refs, depth, .. } = row {
                let prefix = key.replacen("remotes:", "refs/remotes/", 1);
                let prefix = prefix.replacen("heads:", "refs/heads/", 1);
                assert!(
                    refs.iter().all(|info| info.full_name.starts_with(&prefix)),
                    "{key}"
                );
                // The outermost ones contain all others
                if *depth == 1 {
                    inside += refs.len();
                }
            }
        }
        assert_eq!(inside, 20_000);
        let leaves = |rows: &[Row]| rows.iter().filter(|row| matches!(row, Row::Ref { .. })).count();
        assert_eq!(leaves(&open), 20_000 + 4);
        let closed = rows(&source, &look("", &["remotes:origin/team0/"]));
        assert!(leaves(&closed) < leaves(&open));
    }

    #[test]
    fn all_folders_fold_and_the_way_to_one_branch_opens() {
        let names = ["a/b/one", "a/b/two", "a/c", "main", "z/1", "z/2"];
        let refs = names.map(|name| info(RefKind::LocalBranch, name)).into();
        let source = Source {
            refs: Arc::new(RefIndex::new(refs)),
            ..Source::default()
        };
        let branches = |look: &Look| -> Vec<String> {
            let keys = keys(&rows(&source, look)).into_iter();
            keys.filter(|key| !key.starts_with("section:")).collect()
        };
        let mut look = look("", &["heads:z/"]);
        look.fold_all(true);
        let folded = ["folder:heads:a/", "refs/heads/main", "folder:heads:z/"];
        assert_eq!(branches(&look), folded);
        // Opening one of them still works, and so does closing it again
        look.toggled.insert("heads:z/".into());
        assert_eq!(branches(&look).len(), 5);

        look.fold_all(true);
        look.collapsed.insert(Section::Branches);
        look.query = "nothing".into();
        look.uncover("a/b/two");
        let uncovered = [
            "folder:heads:a/",
            "folder:heads:a/b/",
            "refs/heads/a/b/one",
            "refs/heads/a/b/two",
            "refs/heads/a/c",
            "refs/heads/main",
            "folder:heads:z/",
        ];
        assert_eq!(branches(&look), uncovered);
        // What is open already stays open
        look.uncover("a/b/two");
        assert_eq!(branches(&look), uncovered);

        look.fold_all(false);
        assert_eq!(branches(&look).len(), names.len() + 3);
        look.toggled.insert("heads:a/".into());
        look.uncover("a/b/one");
        assert_eq!(branches(&look).len(), names.len() + 3);
    }

    #[test]
    fn folders_tell_whether_the_current_branch_is_inside() {
        let mut refs = ["a/1", "a/2", "b/1", "b/2"].map(|name| info(RefKind::LocalBranch, name));
        refs[1].is_head = true;
        let source = Source {
            refs: Arc::new(RefIndex::new(refs.into())),
            ..Source::default()
        };
        let mut look = look("", &[]);
        look.fold_all(true);
        let marks: Vec<bool> = rows(&source, &look)
            .iter()
            .filter_map(|row| match row {
                Row::Folder { has_head, .. } => Some(*has_head),
                _ => None,
            })
            .collect();
        assert_eq!(marks, [true, false]);
    }

    #[test]
    fn only_shared_folders_can_be_folded() {
        let has = |kind: RefKind, names: &[&str]| {
            let refs = names.iter().map(|name| info(kind, name)).collect();
            let source = Source {
                refs: Arc::new(RefIndex::new(refs)),
                ..source(0)
            };
            let shown = rows(
                &source,
                &Look {
                    collapsed: BTreeSet::new(),
                    ..look("", &[])
                },
            );
            let any = shown.iter().any(|row| matches!(row, Row::Folder { .. }));
            assert_eq!(source.has_folders(), any, "{names:?}");
            any
        };
        assert!(!has(RefKind::LocalBranch, &["main", "feature/only", "fix/only"]));
        assert!(has(RefKind::LocalBranch, &["main", "feature/a", "feature/b"]));
        // The remote itself is not a folder
        assert!(!has(
            RefKind::RemoteBranch,
            &["origin/a", "origin/b", "origin/x/c"]
        ));
        assert!(has(
            RefKind::RemoteBranch,
            &["origin/a", "origin/x/b", "origin/x/c"]
        ));
        assert!(has(RefKind::Tag, &["v/1", "v/2"]));
        assert!(!has(RefKind::Tag, &[]));
    }

    #[test]
    fn only_new_data_counts_as_a_change() {
        let one = source(3);
        assert!(one.is_same(&one.clone()));
        assert!(Source::default().is_same(&Source::default()));
        assert!(!one.is_same(&Source::default()));
        let mut other = one.clone();
        other.recent = Arc::default();
        assert!(!one.is_same(&other));
    }
}
