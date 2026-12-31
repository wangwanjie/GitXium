//! Branches and tags, arranged so that views can look them up while they draw. A repository may have tens of thousands.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::Range,
    sync::Arc,
};

use gitxium_core::model::{Oid, RefInfo, RefKind};

/// Made in the background and never changed, so that everyone can share it.
#[derive(Debug, Default)]
pub struct RefIndex {
    /// Sorted by full name, which also puts each kind in one piece.
    pub refs: Vec<Arc<RefInfo>>,
    branches: Range<usize>,
    remote_branches: Range<usize>,
    tags: Range<usize>,
    /// The branch that is checked out. Asked for in every frame, so it is not searched for.
    head: Option<usize>,
    by_commit: HashMap<Oid, Vec<usize>>,
    commits: u64,
}

/// Everything else follows from the refs.
impl PartialEq for RefIndex {
    fn eq(&self, other: &Self) -> bool {
        self.refs == other.refs
    }
}

impl RefIndex {
    pub fn new(mut refs: Vec<RefInfo>) -> Self {
        // Git lists them in this order already
        refs.sort_by(|one, other| one.full_name.cmp(&other.full_name));
        let refs: Vec<Arc<RefInfo>> = refs.into_iter().map(Arc::new).collect();
        let mut by_commit: HashMap<Oid, Vec<usize>> = HashMap::new();
        for (ix, info) in refs.iter().enumerate() {
            by_commit.entry(info.target.clone()).or_default().push(ix);
        }
        let mut commits: Vec<&Oid> = by_commit.keys().collect();
        commits.sort_unstable();
        let mut hasher = DefaultHasher::new();
        commits.hash(&mut hasher);
        let below = |prefix: &str| {
            let start = refs.partition_point(|info| info.full_name.as_str() < prefix);
            let count = refs[start..].partition_point(|info| info.full_name.starts_with(prefix));
            start..start + count
        };
        let branches = below("refs/heads/");
        Self {
            head: branches.clone().find(|ix| refs[*ix].is_head),
            branches,
            remote_branches: below("refs/remotes/"),
            tags: below("refs/tags/"),
            commits: hasher.finish(),
            by_commit,
            refs,
        }
    }

    pub fn at(&self, commit: &str) -> impl Iterator<Item = &RefInfo> {
        self.by_commit
            .get(commit)
            .into_iter()
            .flatten()
            .map(|ix| &*self.refs[*ix])
    }

    pub fn find(&self, full_name: &str) -> Option<&Arc<RefInfo>> {
        let ix = self
            .refs
            .binary_search_by(|info| info.full_name.as_str().cmp(full_name));
        Some(&self.refs[ix.ok()?])
    }

    /// Whether this branch or tag is still there and has not moved.
    pub fn contains(&self, info: &RefInfo) -> bool {
        self.find(&info.full_name)
            .is_some_and(|now| now.target == info.target)
    }

    pub fn shared(&self, kind: RefKind) -> &[Arc<RefInfo>] {
        let range = match kind {
            RefKind::LocalBranch => &self.branches,
            RefKind::RemoteBranch => &self.remote_branches,
            RefKind::Tag => &self.tags,
        };
        &self.refs[range.clone()]
    }

    pub fn of_kind(&self, kind: RefKind) -> impl Iterator<Item = &RefInfo> {
        self.shared(kind).iter().map(|info| &**info)
    }

    pub fn head(&self) -> Option<&Arc<RefInfo>> {
        self.refs.get(self.head?)
    }

    /// Identifies the commits all of them lead to, whatever their names. A history of everything starts there.
    pub fn commits(&self) -> u64 {
        self.commits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(full_name: &str, target: &str) -> RefInfo {
        let (kind, name) = ["refs/heads/", "refs/remotes/", "refs/tags/"]
            .into_iter()
            .zip([RefKind::LocalBranch, RefKind::RemoteBranch, RefKind::Tag])
            .find_map(|(prefix, kind)| Some((kind, full_name.strip_prefix(prefix)?)))
            .expect("a known kind");
        RefInfo {
            name: name.into(),
            full_name: full_name.into(),
            kind,
            target: target.into(),
            is_head: name == "main",
            upstream: None,
            ahead: 0,
            behind: 0,
            upstream_gone: false,
            worktree: None,
            time: 0,
            tagged: None,
        }
    }

    #[test]
    fn finds_by_name_kind_and_commit() {
        let refs = RefIndex::new(vec![
            info("refs/tags/v1", "1"),
            info("refs/heads/topic", "2"),
            info("refs/remotes/origin/main", "1"),
            info("refs/heads/main", "1"),
            info("refs/heads/分支", "3"),
        ]);
        let names = |kind| {
            refs.of_kind(kind)
                .map(|info| info.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(RefKind::LocalBranch), ["main", "topic", "分支"]);
        assert_eq!(names(RefKind::RemoteBranch), ["origin/main"]);
        assert_eq!(names(RefKind::Tag), ["v1"]);
        assert_eq!(refs.head().map(|info| info.name.as_str()), Some("main"));
        assert_eq!(refs.at("1").count(), 3);
        assert_eq!(refs.at("4").count(), 0);
        for known in &refs.refs {
            assert!(refs.contains(known));
        }
        assert!(!refs.contains(&info("refs/heads/topic", "1")), "it has moved");
        for missing in ["refs/heads/", "refs/heads/mai", "refs/heads/main2", "main", ""] {
            assert!(refs.find(missing).is_none(), "{missing}");
        }
        let empty = RefIndex::new(vec![]);
        assert!(empty.head().is_none() && empty.find("refs/heads/main").is_none());
        assert_eq!(empty.of_kind(RefKind::Tag).count(), 0);
    }

    #[test]
    fn the_same_commits_under_other_names_are_the_same_start() {
        let of = |refs: &[(&str, &str)]| {
            let refs = refs.iter().map(|(name, target)| info(name, target));
            RefIndex::new(refs.collect()).commits()
        };
        let both = of(&[
            ("refs/heads/a", "1"),
            ("refs/remotes/o/a", "1"),
            ("refs/tags/t", "2"),
        ]);
        assert_eq!(both, of(&[("refs/remotes/o/a", "1"), ("refs/tags/t", "2")]));
        assert_ne!(both, of(&[("refs/heads/a", "1")]));
        assert_ne!(both, of(&[("refs/heads/a", "3"), ("refs/tags/t", "2")]));
    }
}
