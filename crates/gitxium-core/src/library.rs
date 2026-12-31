//! How the user arranges repositories on the home page: groups, favorites, names and notes. Repositories that are
//! not arranged are only listed as recent ones and drop out of that list by themselves.

pub mod shelf;

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

pub use shelf::{Edit, RecentRepo, Removed, Shelf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    /// In the order they are shown.
    pub groups: Vec<Group>,
    /// Within a group in the order they are shown.
    pub entries: Vec<Entry>,
    /// Repositories whose other worktrees are not listed. Kept when one is taken off the page, as it may come back.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub folded: BTreeSet<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub name: String,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub path: PathBuf,
    pub group: Option<String>,
    pub favorite: bool,
    pub alias: Option<String>,
    /// One line.
    pub note: Option<String>,
}

impl Entry {
    pub fn at(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            ..Self::default()
        }
    }

    /// Nothing is left that would keep it on the home page.
    fn is_plain(&self) -> bool {
        self.group.is_none() && !self.favorite && self.alias.is_none() && self.note.is_none()
    }
}

/// A name as it is stored: on one line, without spaces around it.
pub fn line(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

impl Library {
    pub fn find(&self, path: &Path) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    pub fn alias(&self, path: &Path) -> Option<&str> {
        self.find(path)?.alias.as_deref()
    }

    /// Repositories of a group, or with `None` those that are arranged without one.
    pub fn of_group<'a>(&'a self, group: Option<&'a str>) -> impl Iterator<Item = &'a Entry> {
        self.entries
            .iter()
            .filter(move |entry| entry.group.as_deref() == group)
    }

    fn edit(&mut self, path: &Path, edit: impl FnOnce(&mut Entry)) {
        let ix = self.entries.iter().position(|entry| entry.path == path);
        let ix = ix.unwrap_or_else(|| {
            self.entries.push(Entry::at(path));
            self.entries.len() - 1
        });
        edit(&mut self.entries[ix]);
        if self.entries[ix].is_plain() {
            self.entries.remove(ix);
        }
    }

    /// New favorites come last; the others keep their place.
    pub fn set_favorites(&mut self, paths: &[PathBuf], favorite: bool) {
        let mut missing: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        for entry in &mut self.entries {
            if missing.remove(entry.path.as_path()) {
                entry.favorite = favorite;
            }
        }
        if favorite {
            let new = paths.iter().filter(|path| missing.remove(path.as_path()));
            let new = new.map(|path| Entry {
                favorite: true,
                ..Entry::at(path)
            });
            self.entries.extend(new);
        }
        self.entries.retain(|entry| !entry.is_plain());
    }

    pub fn are_favorites(&self, paths: &[PathBuf]) -> bool {
        let favorites = self.entries.iter().filter(|entry| entry.favorite);
        let favorites: HashSet<&Path> = favorites.map(|entry| entry.path.as_path()).collect();
        paths.iter().all(|path| favorites.contains(path.as_path()))
    }

    /// How many of them have a group, a name or anything else that would be lost with them.
    pub fn count_arranged(&self, paths: &[PathBuf]) -> usize {
        let paths: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let known = self.entries.iter();
        known.filter(|entry| paths.contains(entry.path.as_path())).count()
    }

    pub fn describe(&mut self, path: &Path, alias: &str, note: &str) {
        self.edit(path, |entry| {
            entry.alias = line(alias);
            entry.note = line(note);
        });
    }

    /// Creates the group unless it exists. Returns its name as stored.
    pub fn add_group(&mut self, name: &str) -> Option<String> {
        let name = line(name)?;
        if !self.groups.iter().any(|group| group.name == name) {
            self.groups.push(Group {
                name: name.clone(),
                collapsed: false,
            });
        }
        Some(name)
    }

    /// Returns `false` when another group has that name already.
    pub fn rename_group(&mut self, from: &str, to: &str) -> bool {
        let Some(to) = line(to) else {
            return false;
        };
        if to != from && self.groups.iter().any(|group| group.name == to) {
            return false;
        }
        for group in self.groups.iter_mut().filter(|group| group.name == from) {
            group.name = to.clone();
        }
        for entry in &mut self.entries {
            if entry.group.as_deref() == Some(from) {
                entry.group = Some(to.clone());
            }
        }
        true
    }

    /// The repositories stay, without a group.
    pub fn remove_group(&mut self, name: &str) {
        self.groups.retain(|group| group.name != name);
        for entry in &mut self.entries {
            if entry.group.as_deref() == Some(name) {
                entry.group = None;
            }
        }
        self.entries.retain(|entry| !entry.is_plain());
    }

    pub fn is_collapsed(&self, name: &str) -> bool {
        self.groups
            .iter()
            .any(|group| group.name == name && group.collapsed)
    }

    pub fn toggle_group(&mut self, name: &str) {
        for group in self.groups.iter_mut().filter(|group| group.name == name) {
            group.collapsed ^= true;
        }
    }

    pub fn set_all_collapsed(&mut self, collapsed: bool) {
        for group in &mut self.groups {
            group.collapsed = collapsed;
        }
    }

    /// Lists the other worktrees of a repository, or only the repository.
    pub fn set_folded(&mut self, path: &Path, folded: bool) {
        if folded {
            self.folded.insert(path.to_owned());
        } else {
            self.folded.remove(path);
        }
    }

    /// Puts a group in front of another one, or last.
    pub fn move_group(&mut self, name: &str, before: Option<&str>) {
        if before == Some(name) {
            return;
        }
        let Some(ix) = self.groups.iter().position(|group| group.name == name) else {
            return;
        };
        let group = self.groups.remove(ix);
        let to = before.and_then(|before| self.groups.iter().position(|group| group.name == before));
        self.groups.insert(to.unwrap_or(self.groups.len()), group);
    }

    /// Puts repositories into a group in the order given, in front of another one or at the end. `None` takes them out
    /// of their groups.
    pub fn place(&mut self, paths: &[PathBuf], group: Option<&str>, before: Option<&Path>) {
        let group = group.filter(|group| self.groups.iter().any(|known| known.name == *group));
        self.shift(
            paths,
            before,
            |entry| entry.group.as_deref() == group,
            |entry| entry.group = group.map(str::to_owned),
        );
    }

    /// Adds repositories that are arranged already, each at the end of its group. Those that are known stay as they
    /// are, so that nothing changes when the same ones are added again. Returns how many are new.
    pub fn adopt(&mut self, entries: Vec<Entry>) -> usize {
        let before = self.entries.len();
        let mut known: HashSet<PathBuf> = self.entries.iter().map(|entry| entry.path.clone()).collect();
        for mut entry in entries {
            entry.group = entry.group.as_deref().and_then(line);
            entry.alias = entry.alias.as_deref().and_then(line);
            if entry.is_plain() || !known.insert(entry.path.clone()) {
                continue;
            }
            if let Some(group) = &entry.group {
                self.add_group(group);
            }
            self.entries.push(entry);
        }
        self.entries.len() - before
    }

    /// Makes repositories favorites and puts them in front of another one. They stay in their groups.
    pub fn place_favorites(&mut self, paths: &[PathBuf], before: Option<&Path>) {
        self.shift(
            paths,
            before,
            |entry| entry.favorite,
            |entry| entry.favorite = true,
        );
    }

    /// Changes entries and moves them. `is_listed` tells which entries are in the list they are moved in.
    fn shift(
        &mut self,
        paths: &[PathBuf],
        before: Option<&Path>,
        is_listed: impl Fn(&Entry) -> bool,
        change: impl Fn(&mut Entry),
    ) {
        let moved: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        // What is moved cannot mark the place, so the next one that stays does
        let next = before
            .and_then(|before| self.entries.iter().position(|entry| entry.path == before))
            .and_then(|from| {
                let mut rest = self.entries[from..].iter();
                rest.find(|entry| is_listed(entry) && !moved.contains(entry.path.as_path()))
            })
            .map(|entry| entry.path.clone());
        let (taken, mut kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|entry| moved.contains(entry.path.as_path()));
        let mut taken: HashMap<PathBuf, Entry> = taken
            .into_iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect();
        let mut seen = HashSet::new();
        let placed: Vec<Entry> = paths
            .iter()
            .filter(|path| seen.insert(path.as_path()))
            .map(|path| {
                let mut entry = taken.remove(path).unwrap_or_else(|| Entry::at(path));
                change(&mut entry);
                entry
            })
            .filter(|entry| !entry.is_plain())
            .collect();
        let to = next.and_then(|next| kept.iter().position(|entry| entry.path == next));
        let to = to.unwrap_or(kept.len());
        kept.splice(to..to, placed);
        self.entries = kept;
    }

    /// One step up or down among its neighbours, for those who do not drag.
    pub fn step(&mut self, path: &Path, up: bool) {
        let Some(from) = self.entries.iter().position(|entry| entry.path == path) else {
            return;
        };
        let group = self.entries[from].group.clone();
        let is_neighbour = |entry: &Entry| entry.group == group;
        let to = if up {
            self.entries[..from].iter().rposition(is_neighbour)
        } else {
            self.entries[from + 1..]
                .iter()
                .position(is_neighbour)
                .map(|ix| from + 1 + ix)
        };
        if let Some(to) = to {
            self.entries.swap(from, to);
        }
    }

    pub fn forget(&mut self, paths: &[PathBuf]) {
        let paths: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        self.entries.retain(|entry| !paths.contains(entry.path.as_path()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn library() -> Library {
        let mut library = Library::default();
        for group in ["Work", "Home"] {
            library.add_group(group);
        }
        for (path, group) in [("/a", "Work"), ("/x", "Home"), ("/b", "Work"), ("/c", "Work")] {
            library.place(&paths(&[path]), Some(group), None);
        }
        library
    }

    #[test]
    fn folded_worktrees_are_kept_and_unknown_to_older_files() {
        let mut library = library();
        let plain = serde_json::to_value(&library).unwrap();
        assert!(plain.get("folded").is_none());
        library.set_folded(Path::new("/a"), true);
        library.forget(&paths(&["/a"]));
        let text = serde_json::to_string(&library).unwrap();
        assert_eq!(serde_json::from_str::<Library>(&text).unwrap(), library);
        assert!(library.folded.contains(Path::new("/a")));
        library.set_folded(Path::new("/a"), false);
        assert!(library.folded.is_empty());
        assert!(
            serde_json::from_value::<Library>(plain)
                .unwrap()
                .folded
                .is_empty()
        );
    }

    fn work(library: &Library) -> Vec<&str> {
        let paths = library.of_group(Some("Work"));
        paths.filter_map(|entry| entry.path.to_str()).collect()
    }

    #[test]
    fn repositories_are_moved_within_and_between_groups() {
        let mut library = library();
        library.place(&paths(&["/c"]), Some("Work"), Some(Path::new("/a")));
        assert_eq!(work(&library), ["/c", "/a", "/b"]);
        library.place(&paths(&["/x"]), Some("Work"), Some(Path::new("/b")));
        assert_eq!(work(&library), ["/c", "/a", "/x", "/b"]);
        library.place(&paths(&["/a"]), Some("Work"), Some(Path::new("/a")));
        library.step(Path::new("/a"), true);
        library.step(Path::new("/a"), true);
        assert_eq!(work(&library), ["/a", "/c", "/x", "/b"]);
        library.step(Path::new("/b"), false);
        library.step(Path::new("/c"), false);
        assert_eq!(work(&library), ["/a", "/x", "/c", "/b"]);
        // A group that is gone in the meantime
        library.place(&paths(&["/b"]), Some("Gone"), None);
        assert!(library.find(Path::new("/b")).is_none());
    }

    #[test]
    fn groups_keep_their_repositories_when_renamed_and_let_go_when_removed() {
        let mut library = library();
        library.set_favorites(&paths(&["/b"]), true);
        assert!(library.rename_group("Work", " Day  job "));
        assert!(!library.rename_group("Day job", "Home"));
        assert!(!library.rename_group("Day job", "  "));
        assert_eq!(library.of_group(Some("Day job")).count(), 3);
        library.move_group("Home", Some("Day job"));
        assert_eq!(library.groups[0].name, "Home");
        library.move_group("Home", None);
        assert_eq!(library.groups[1].name, "Home");
        library.remove_group("Day job");
        // Only what has another reason to be kept
        assert_eq!(library.entries.len(), 2);
        assert!(library.find(Path::new("/b")).is_some_and(|entry| entry.favorite));
    }

    #[test]
    fn all_groups_are_opened_and_closed_at_once() {
        let mut library = library();
        library.toggle_group("Work");
        library.set_all_collapsed(true);
        assert!(library.groups.iter().all(|group| group.collapsed));
        library.set_all_collapsed(false);
        assert!(library.groups.iter().all(|group| !group.collapsed));
        assert_eq!(library.entries.len(), 4);
        let mut empty = Library::default();
        empty.set_all_collapsed(true);
        assert_eq!(empty, Library::default());
    }

    #[test]
    fn plain_repositories_are_not_kept() {
        let mut library = Library::default();
        let path = Path::new("/a");
        library.describe(path, "  My\napp ", "");
        assert_eq!(library.alias(path), Some("My app"));
        library.describe(path, "", " ");
        assert!(library.entries.is_empty());
        library.set_favorites(&paths(&["/a"]), true);
        library.set_favorites(&paths(&["/a"]), false);
        assert!(library.entries.is_empty());
        assert_eq!(library.add_group(" "), None);
    }

    #[test]
    fn several_repositories_keep_their_order_when_they_move() {
        let mut library = library();
        library.place(
            &paths(&["/d", "/x", "/a", "/d"]),
            Some("Work"),
            Some(Path::new("/c")),
        );
        assert_eq!(work(&library), ["/b", "/d", "/x", "/a", "/c"]);
        // Dropped on one of them: they gather in front of the next one that stays
        library.place(&paths(&["/b", "/x", "/a"]), Some("Work"), Some(Path::new("/x")));
        assert_eq!(work(&library), ["/d", "/b", "/x", "/a", "/c"]);
        library.place(&paths(&["/d", "/c"]), Some("Work"), Some(Path::new("/c")));
        assert_eq!(work(&library), ["/b", "/x", "/a", "/d", "/c"]);
        library.place(&paths(&["/b", "/x"]), None, None);
        assert_eq!(work(&library), ["/a", "/d", "/c"]);
        assert_eq!(library.entries.len(), 3);
        library.place(&[], Some("Work"), None);
        assert_eq!(work(&library), ["/a", "/d", "/c"]);
    }

    #[test]
    fn adopting_twice_changes_nothing() {
        let mut library = library();
        let entry = |path: &str, group: Option<&str>, alias: Option<&str>| Entry {
            group: group.map(str::to_owned),
            alias: alias.map(str::to_owned),
            ..Entry::at(Path::new(path))
        };
        let entries = vec![
            entry("/a", Some("New"), Some("Other")),
            entry("/n", Some(" New  group "), Some("N")),
            entry("/m", Some("Work"), None),
            entry("/n", Some("Work"), None),
            entry("/plain", None, Some(" ")),
        ];
        assert_eq!(library.adopt(entries.clone()), 2);
        // What was arranged by the user stays
        assert_eq!(work(&library), ["/a", "/b", "/c", "/m"]);
        assert_eq!(library.alias(Path::new("/a")), None);
        assert_eq!(
            library.find(Path::new("/n")).unwrap().group.as_deref(),
            Some("New group")
        );
        assert_eq!(library.groups.len(), 3);
        let after = library.clone();
        assert_eq!(library.adopt(entries), 0);
        assert_eq!(library, after);
    }

    #[test]
    fn several_repositories_become_favorites_and_are_forgotten() {
        let mut library = library();
        let some = paths(&["/new", "/b", "/new"]);
        library.set_favorites(&some, true);
        assert!(library.are_favorites(&some));
        assert!(!library.are_favorites(&paths(&["/b", "/a"])));
        assert_eq!(library.entries.len(), 5);
        library.place_favorites(&paths(&["/x", "/new"]), Some(Path::new("/b")));
        let favorites = library.entries.iter().filter(|entry| entry.favorite);
        let favorites: Vec<_> = favorites.filter_map(|entry| entry.path.to_str()).collect();
        assert_eq!(favorites, ["/x", "/new", "/b"]);
        assert_eq!(
            library.find(Path::new("/x")).unwrap().group.as_deref(),
            Some("Home")
        );
        assert_eq!(library.count_arranged(&paths(&["/a", "/x", "/gone"])), 2);
        library.set_favorites(&some, false);
        assert!(library.find(Path::new("/new")).is_none());
        library.forget(&paths(&["/a", "/b", "/gone"]));
        assert_eq!(work(&library), ["/c"]);
    }
}
