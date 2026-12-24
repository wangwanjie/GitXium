//! How the user arranges repositories on the home page: groups, favorites, names and notes. Repositories that are
//! not arranged are only listed as recent ones and drop out of that list by themselves.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    /// In the order they are shown.
    pub groups: Vec<Group>,
    /// Within a group in the order they are shown.
    pub entries: Vec<Entry>,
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
    /// Nothing is left that would keep it on the home page.
    fn is_plain(&self) -> bool {
        self.group.is_none() && !self.favorite && self.alias.is_none() && self.note.is_none()
    }
}

fn line(text: &str) -> Option<String> {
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
            self.entries.push(Entry {
                path: path.to_owned(),
                ..Entry::default()
            });
            self.entries.len() - 1
        });
        edit(&mut self.entries[ix]);
        if self.entries[ix].is_plain() {
            self.entries.remove(ix);
        }
    }

    pub fn set_favorite(&mut self, path: &Path, favorite: bool) {
        self.edit(path, |entry| entry.favorite = favorite);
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

    pub fn toggle_group(&mut self, name: &str) {
        for group in self.groups.iter_mut().filter(|group| group.name == name) {
            group.collapsed ^= true;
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

    /// Puts a repository into a group, in front of another one or at the end.
    pub fn place(&mut self, path: &Path, group: Option<&str>, before: Option<&Path>) {
        if before == Some(path) {
            return;
        }
        let ix = self.entries.iter().position(|entry| entry.path == path);
        let mut entry = ix.map_or_else(
            || Entry {
                path: path.to_owned(),
                ..Entry::default()
            },
            |ix| self.entries.remove(ix),
        );
        entry.group = group
            .filter(|group| self.groups.iter().any(|known| known.name == *group))
            .map(str::to_owned);
        if entry.is_plain() {
            return;
        }
        let to = before.and_then(|before| self.entries.iter().position(|entry| entry.path == before));
        self.entries.insert(to.unwrap_or(self.entries.len()), entry);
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

    pub fn forget(&mut self, path: &Path) {
        self.entries.retain(|entry| entry.path != path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> Library {
        let mut library = Library::default();
        for group in ["Work", "Home"] {
            library.add_group(group);
        }
        for (path, group) in [("/a", "Work"), ("/x", "Home"), ("/b", "Work"), ("/c", "Work")] {
            library.place(Path::new(path), Some(group), None);
        }
        library
    }

    fn work(library: &Library) -> Vec<&str> {
        let paths = library.of_group(Some("Work"));
        paths.filter_map(|entry| entry.path.to_str()).collect()
    }

    #[test]
    fn repositories_are_moved_within_and_between_groups() {
        let mut library = library();
        library.place(Path::new("/c"), Some("Work"), Some(Path::new("/a")));
        assert_eq!(work(&library), ["/c", "/a", "/b"]);
        library.place(Path::new("/x"), Some("Work"), Some(Path::new("/b")));
        assert_eq!(work(&library), ["/c", "/a", "/x", "/b"]);
        library.place(Path::new("/a"), Some("Work"), Some(Path::new("/a")));
        library.step(Path::new("/a"), true);
        library.step(Path::new("/a"), true);
        assert_eq!(work(&library), ["/a", "/c", "/x", "/b"]);
        library.step(Path::new("/b"), false);
        library.step(Path::new("/c"), false);
        assert_eq!(work(&library), ["/a", "/x", "/c", "/b"]);
        // A group that is gone in the meantime
        library.place(Path::new("/b"), Some("Gone"), None);
        assert!(library.find(Path::new("/b")).is_none());
    }

    #[test]
    fn groups_keep_their_repositories_when_renamed_and_let_go_when_removed() {
        let mut library = library();
        library.set_favorite(Path::new("/b"), true);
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
    fn plain_repositories_are_not_kept() {
        let mut library = Library::default();
        let path = Path::new("/a");
        library.describe(path, "  My\napp ", "");
        assert_eq!(library.alias(path), Some("My app"));
        library.describe(path, "", " ");
        assert!(library.entries.is_empty());
        library.set_favorite(path, true);
        library.set_favorite(path, false);
        assert!(library.entries.is_empty());
        assert_eq!(library.add_group(" "), None);
    }
}
