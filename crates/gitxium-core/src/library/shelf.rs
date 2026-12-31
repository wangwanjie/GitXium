//! What the home page lists, and changes to it that can be sent to whoever holds the settings.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Entry, Library, line};
use crate::{ErrorCode, GitError, Result, config::write_atomically};

pub const MAX_RECENT: usize = 20;

/// The settings of the application. Only the parts below are known here.
pub const FILE: &str = "settings.json";
/// Set in a file that was written before the application was ever used, which still has its first start ahead.
pub const UNUSED: &str = "unused";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecentRepo {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub dirty: bool,
}

impl RecentRepo {
    pub fn name(&self) -> String {
        folder_name(&self.path)
    }
}

pub fn folder_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// Puts repositories first in the recent list. What is known about them is kept.
pub fn list_first(recent: &mut Vec<RecentRepo>, paths: &[PathBuf]) {
    let (known, others): (Vec<_>, Vec<_>) = std::mem::take(recent)
        .into_iter()
        .partition(|repo| paths.contains(&repo.path));
    let listed = paths.iter().map(|path| {
        let repo = known.iter().find(|repo| repo.path == *path);
        repo.cloned().unwrap_or_else(|| RecentRepo {
            path: path.clone(),
            ..RecentRepo::default()
        })
    });
    *recent = listed.chain(others).collect();
    // All that were added at once are shown, even if they are many
    recent.truncate(MAX_RECENT.max(paths.len()));
}

/// What was taken off the home page, with its places, so that it can be put back as it was.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    recent: Vec<(usize, RecentRepo)>,
    entries: Vec<(usize, Entry)>,
}

impl Removed {
    /// Takes repositories off the page.
    pub fn take(recent: &mut Vec<RecentRepo>, library: &mut Library, paths: &[PathBuf]) -> Self {
        let paths: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        Self {
            recent: take_where(recent, |repo| paths.contains(repo.path.as_path())),
            entries: take_where(&mut library.entries, |entry| paths.contains(entry.path.as_path())),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.recent.is_empty() && self.entries.is_empty()
    }

    /// The repositories, each once.
    pub fn paths(&self) -> Vec<PathBuf> {
        let entries = self.entries.iter().map(|(_, entry)| &entry.path);
        let recent = self.recent.iter().map(|(_, repo)| &repo.path);
        let mut seen = HashSet::new();
        entries
            .chain(recent)
            .filter(|path| seen.insert(*path))
            .cloned()
            .collect()
    }

    /// Puts them back. Whatever is known about one that was listed again in the meantime is newer and stays.
    pub fn put_back(self, recent: &mut Vec<RecentRepo>, library: &mut Library) {
        for (ix, repo) in self.recent {
            if recent.iter().all(|known| known.path != repo.path) {
                recent.insert(ix.min(recent.len()), repo);
            }
        }
        for (ix, entry) in self.entries {
            if library.find(&entry.path).is_some() {
                continue;
            }
            // Without its group it would be on no list
            if let Some(group) = &entry.group {
                library.add_group(group);
            }
            library.entries.insert(ix.min(library.entries.len()), entry);
        }
    }
}

/// Removes items, with their positions in ascending order.
fn take_where<T>(items: &mut Vec<T>, is_taken: impl Fn(&T) -> bool) -> Vec<(usize, T)> {
    let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(items)
        .into_iter()
        .enumerate()
        .partition(|(_, item)| is_taken(item));
    *items = kept.into_iter().map(|(_, item)| item).collect();
    taken
}

/// Everything the home page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shelf {
    /// Latest first.
    pub recent: Vec<RecentRepo>,
    pub library: Library,
}

/// One change to the home page. The repositories themselves stay as they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "edit")]
pub enum Edit {
    /// Lists repositories: in a group, or else among the recent ones unless they have a place already.
    Add {
        paths: Vec<PathBuf>,
        group: Option<String>,
        favorite: bool,
    },
    /// Takes repositories off the page, with their group, name and note.
    Remove {
        paths: Vec<PathBuf>,
    },
    /// Puts repositories into a group, in front of another one or at its end, or takes them out of their groups.
    Place {
        paths: Vec<PathBuf>,
        group: Option<String>,
        before: Option<PathBuf>,
    },
    Favorite {
        paths: Vec<PathBuf>,
        favorite: bool,
    },
    /// What is `None` stays as it is; an empty text removes it.
    Describe {
        path: PathBuf,
        alias: Option<String>,
        note: Option<String>,
    },
    CreateGroup {
        name: String,
        before: Option<String>,
    },
    RenameGroup {
        from: String,
        to: String,
    },
    /// Without `repositories` they stay, as far as something else keeps them on the page.
    RemoveGroup {
        name: String,
        repositories: bool,
    },
    /// In front of another group, or last.
    MoveGroup {
        name: String,
        before: Option<String>,
    },
    /// All groups without a name.
    CollapseGroup {
        name: Option<String>,
        collapsed: bool,
    },
    ClearRecent,
}

impl Edit {
    /// The repositories it names.
    pub fn paths(&self) -> &[PathBuf] {
        match self {
            Self::Add { paths, .. }
            | Self::Remove { paths }
            | Self::Place { paths, .. }
            | Self::Favorite { paths, .. } => paths,
            Self::Describe { path, .. } => std::slice::from_ref(path),
            _ => &[],
        }
    }
}

fn no_group(name: &str) -> GitError {
    GitError::new(ErrorCode::NotFound, format!("no group {name:?}"))
        .with_hint("Create the group first, or list the groups to see their names.")
}

impl Shelf {
    /// The name of a group as it is stored.
    pub fn group(&self, name: &str) -> Result<String> {
        let name = line(name).unwrap_or_default();
        if self.library.groups.iter().any(|group| group.name == name) {
            Ok(name)
        } else {
            Err(no_group(&name))
        }
    }

    pub fn lists(&self, path: &Path) -> bool {
        self.library.find(path).is_some() || self.recent.iter().any(|recent| recent.path == path)
    }

    fn check_listed(&self, paths: &[PathBuf]) -> Result<()> {
        match paths.iter().find(|path| !self.lists(path)) {
            Some(path) => Err(GitError::new(
                ErrorCode::NotFound,
                format!("{} is not on the home page", path.display()),
            )
            .with_hint("Add it first.")),
            None => Ok(()),
        }
    }

    /// How many repositories would lose a group, a name or the like, which nothing brings back.
    pub fn loses(&self, edit: &Edit) -> usize {
        match edit {
            Edit::Remove { paths } => self.library.count_arranged(paths),
            Edit::RemoveGroup { name, .. } => self.library.of_group(line(name).as_deref()).count(),
            _ => 0,
        }
    }

    /// Applies all changes or none.
    pub fn apply(&mut self, edits: &[Edit]) -> Result<()> {
        let mut changed = self.clone();
        edits.iter().try_for_each(|edit| changed.change(edit))?;
        *self = changed;
        Ok(())
    }

    fn change(&mut self, edit: &Edit) -> Result<()> {
        match edit {
            Edit::Add {
                paths,
                group,
                favorite,
            } => {
                let group = group.as_deref().map(|name| self.group(name)).transpose()?;
                if let Some(group) = &group {
                    // Those that are in it keep their place
                    let is_new = |path: &&PathBuf| {
                        let entry = self.library.find(path);
                        entry.is_none_or(|entry| entry.group.as_ref() != Some(group))
                    };
                    let new: Vec<_> = paths.iter().filter(is_new).cloned().collect();
                    self.library.place(&new, Some(group), None);
                }
                if *favorite {
                    self.library.set_favorites(paths, true);
                }
                let has_place = |path: &&PathBuf| {
                    let entry = self.library.find(path);
                    entry.is_some_and(|entry| entry.favorite || entry.group.is_some())
                };
                let fresh: Vec<_> = paths.iter().filter(|path| !has_place(path)).cloned().collect();
                if !fresh.is_empty() {
                    list_first(&mut self.recent, &fresh);
                }
            }
            Edit::Remove { paths } => {
                self.check_listed(paths)?;
                self.recent.retain(|recent| !paths.contains(&recent.path));
                self.library.forget(paths);
            }
            Edit::Place { paths, group, before } => {
                self.check_listed(paths)?;
                let group = group.as_deref().map(|name| self.group(name)).transpose()?;
                if let Some(before) = before {
                    let there = self.library.find(before);
                    if there.is_none_or(|entry| entry.group != group) {
                        return Err(GitError::new(
                            ErrorCode::NotFound,
                            format!("{} is not in that group", before.display()),
                        ));
                    }
                }
                self.library.place(paths, group.as_deref(), before.as_deref());
                self.keep_listed(paths);
            }
            Edit::Favorite { paths, favorite } => {
                self.check_listed(paths)?;
                self.library.set_favorites(paths, *favorite);
                self.keep_listed(paths);
            }
            Edit::Describe { path, alias, note } => {
                self.check_listed(std::slice::from_ref(path))?;
                let entry = self.library.find(path).cloned().unwrap_or_default();
                let alias = alias.clone().or(entry.alias).unwrap_or_default();
                let note = note.clone().or(entry.note).unwrap_or_default();
                self.library.describe(path, &alias, &note);
                self.keep_listed(std::slice::from_ref(path));
            }
            Edit::CreateGroup { name, before } => {
                let before = before.as_deref().map(|name| self.group(name)).transpose()?;
                if self.group(name).is_ok() {
                    return Err(taken(name));
                }
                let name = self
                    .library
                    .add_group(name)
                    .ok_or_else(|| GitError::invalid("the name of the group is empty"))?;
                if before.is_some() {
                    self.library.move_group(&name, before.as_deref());
                }
            }
            Edit::RenameGroup { from, to } => {
                let from = self.group(from)?;
                if line(to).is_none() {
                    return Err(GitError::invalid("the name of the group is empty"));
                }
                if !self.library.rename_group(&from, to) {
                    return Err(taken(to));
                }
            }
            Edit::RemoveGroup { name, repositories } => {
                let name = self.group(name)?;
                if *repositories {
                    let paths: Vec<_> = self
                        .library
                        .of_group(Some(&name))
                        .map(|entry| entry.path.clone())
                        .collect();
                    self.recent.retain(|recent| !paths.contains(&recent.path));
                    self.library.forget(&paths);
                }
                self.library.remove_group(&name);
            }
            Edit::MoveGroup { name, before } => {
                let name = self.group(name)?;
                let before = before.as_deref().map(|name| self.group(name)).transpose()?;
                self.library.move_group(&name, before.as_deref());
            }
            Edit::CollapseGroup {
                name: None,
                collapsed,
            } => self.library.set_all_collapsed(*collapsed),
            Edit::CollapseGroup {
                name: Some(name),
                collapsed,
            } => {
                let name = self.group(name)?;
                if self.library.is_collapsed(&name) != *collapsed {
                    self.library.toggle_group(&name);
                }
            }
            Edit::ClearRecent => self.recent.clear(),
        }
        Ok(())
    }

    /// Whoever loses the last reason to be arranged goes on as a recent one instead of vanishing. Unlike a click on
    /// the page, nobody may be looking at what happens here.
    fn keep_listed(&mut self, paths: &[PathBuf]) {
        let lost: Vec<_> = paths.iter().filter(|path| !self.lists(path)).cloned().collect();
        if !lost.is_empty() {
            list_first(&mut self.recent, &lost);
        }
    }

    /// Reads it from the settings of the application. Empty when it was never used.
    pub fn read(config: &Path) -> Result<Self> {
        Ok(Self::of(&read_settings(config)?))
    }

    fn of(settings: &Value) -> Self {
        let part = |value: &Value| value.clone();
        Self {
            recent: serde_json::from_value(part(&settings["recent"])).unwrap_or_default(),
            library: serde_json::from_value(part(&settings["desktop"]["library"])).unwrap_or_default(),
        }
    }

    /// Changes the settings in the file. Only for whoever holds the lock on them; see `instance::arrange`.
    pub(crate) fn change_file(config: &Path, edits: &[Edit]) -> Result<Self> {
        let mut settings = read_settings(config)?;
        let mut shelf = Self::of(&settings);
        shelf.apply(edits)?;
        if settings.is_null() {
            settings = serde_json::json!({ UNUSED: true });
        }
        let value = |part| serde_json::to_value(part).map_err(|error| unusable(&error.to_string()));
        settings["recent"] = value(&shelf.recent)?;
        settings["desktop"]["library"] =
            serde_json::to_value(&shelf.library).map_err(|error| unusable(&error.to_string()))?;
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| unusable(&error.to_string()))?;
        write_atomically(config, FILE, &bytes)?;
        Ok(shelf)
    }
}

fn taken(name: &str) -> GitError {
    GitError::new(
        ErrorCode::AlreadyExists,
        format!("there is a group {:?} already", line(name).unwrap_or_default()),
    )
}

fn unusable(reason: &str) -> GitError {
    GitError::new(
        ErrorCode::Io,
        format!("the settings of GitXium cannot be used: {reason}"),
    )
    .with_hint("Nothing was changed. Start GitXium once; it puts a damaged file aside.")
}

pub(crate) fn read_settings(config: &Path) -> Result<Value> {
    let bytes = match std::fs::read(config.join(FILE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
        bytes => bytes?,
    };
    let settings: Value = serde_json::from_slice(&bytes).map_err(|error| unusable(&error.to_string()))?;
    // Anything else could not hold the changes
    let is_usable =
        settings.is_object() && (settings["desktop"].is_null() || settings["desktop"].is_object());
    if is_usable {
        Ok(settings)
    } else {
        Err(unusable("unexpected content"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(path: &str, group: Option<&str>) -> Edit {
        Edit::Add {
            paths: vec![path.into()],
            group: group.map(Into::into),
            favorite: false,
        }
    }

    fn create(name: &str) -> Edit {
        Edit::CreateGroup {
            name: name.into(),
            before: None,
        }
    }

    fn shelf(edits: &[Edit]) -> Shelf {
        let mut shelf = Shelf::default();
        shelf.apply(edits).unwrap();
        shelf
    }

    #[test]
    fn what_was_taken_off_goes_back_to_its_places() {
        let mut shelf = shelf(&[
            create("Work"),
            add("/a", Some("Work")),
            add("/b", Some("Work")),
            add("/c", Some("Work")),
            add("/x", None),
            add("/y", None),
        ]);
        let before = shelf.clone();
        let paths = ["/a", "/c", "/y"].map(PathBuf::from);
        let take = |shelf: &mut Shelf, paths: &[PathBuf]| {
            Removed::take(&mut shelf.recent, &mut shelf.library, paths)
        };
        assert!(take(&mut shelf, &["/unknown".into()]).is_empty());
        let removed = take(&mut shelf, &paths);
        assert_eq!(removed.paths(), paths);
        assert!(paths.iter().all(|path| !shelf.lists(path)));
        removed.clone().put_back(&mut shelf.recent, &mut shelf.library);
        assert_eq!(shelf, before);

        // In the meantime one was arranged anew and the group of the others is gone
        take(&mut shelf, &paths);
        shelf
            .apply(&[
                Edit::RemoveGroup {
                    name: "Work".into(),
                    repositories: true,
                },
                create("New"),
                add("/a", Some("New")),
                add("/y", None),
            ])
            .unwrap();
        removed.put_back(&mut shelf.recent, &mut shelf.library);
        let group = |path: &str| shelf.library.find(Path::new(path)).unwrap().group.clone();
        assert_eq!(group("/a").as_deref(), Some("New"));
        assert_eq!(group("/c").as_deref(), Some("Work"));
        assert!(shelf.group("Work").is_ok());
        assert_eq!(recent(&shelf), ["/y", "/x"]);
    }

    fn recent(shelf: &Shelf) -> Vec<&str> {
        shelf
            .recent
            .iter()
            .filter_map(|repo| repo.path.to_str())
            .collect()
    }

    #[test]
    fn repositories_are_added_where_asked_and_keep_their_place() {
        let mut shelf = shelf(&[create(" Day  job "), add("/a", Some("Day job")), add("/b", None)]);
        assert_eq!(recent(&shelf), ["/b"]);
        shelf
            .apply(&[
                add("/c", Some("Day job")),
                add("/a", Some("Day job")),
                add("/a", None),
            ])
            .unwrap();
        let group: Vec<_> = shelf
            .library
            .of_group(Some("Day job"))
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(group, [PathBuf::from("/a"), PathBuf::from("/c")]);
        assert_eq!(recent(&shelf), ["/b"]);
    }

    #[test]
    fn a_failing_change_takes_the_others_back() {
        let mut shelf = shelf(&[create("Work")]);
        let before = shelf.clone();
        for (edits, code) in [
            (vec![create("Home"), create("Work")], ErrorCode::AlreadyExists),
            (vec![create("Home"), add("/a", Some("Gone"))], ErrorCode::NotFound),
            (vec![create("  ")], ErrorCode::InvalidArgument),
            (
                vec![Edit::Remove {
                    paths: vec!["/a".into()],
                }],
                ErrorCode::NotFound,
            ),
            (
                vec![
                    create("Home"),
                    Edit::RenameGroup {
                        from: "Home".into(),
                        to: "Work".into(),
                    },
                ],
                ErrorCode::AlreadyExists,
            ),
        ] {
            assert_eq!(shelf.apply(&edits).unwrap_err().code, code, "{edits:?}");
            assert_eq!(shelf, before);
        }
    }

    #[test]
    fn repositories_outlive_their_group_unless_they_go_with_it() {
        let mut shelf = shelf(&[create("Work"), add("/a", Some("Work"))]);
        let paths = vec![PathBuf::from("/a")];
        let out = Edit::Place {
            paths,
            group: None,
            before: None,
        };
        let mut other = shelf.clone();
        other.apply(&[out]).unwrap();
        assert_eq!(recent(&other), ["/a"]);
        let remove = |repositories| Edit::RemoveGroup {
            name: "Work".into(),
            repositories,
        };
        assert_eq!(shelf.loses(&remove(false)), 1);
        shelf.apply(&[remove(true)]).unwrap();
        assert_eq!(shelf, Shelf::default());
    }

    #[test]
    fn a_description_changes_only_what_is_given() {
        let mut shelf = shelf(&[add("/a", None)]);
        let describe = |alias: Option<&str>, note: Option<&str>| Edit::Describe {
            path: "/a".into(),
            alias: alias.map(Into::into),
            note: note.map(Into::into),
        };
        shelf
            .apply(&[describe(Some("App"), None), describe(None, Some("mine"))])
            .unwrap();
        let entry = shelf.library.find(Path::new("/a")).unwrap();
        assert_eq!(
            (entry.alias.as_deref(), entry.note.as_deref()),
            (Some("App"), Some("mine"))
        );
        shelf.apply(&[describe(Some(""), Some(""))]).unwrap();
        assert!(shelf.library.entries.is_empty());
        assert_eq!(recent(&shelf), ["/a"]);
    }

    #[test]
    fn the_rest_of_the_settings_is_left_alone() {
        let config = tempfile::tempdir().unwrap();
        let file = config.path().join(FILE);
        std::fs::write(
            &file,
            r#"{"simple": false, "new_field": [1], "desktop": {"motion": "full"}}"#,
        )
        .unwrap();
        Shelf::change_file(config.path(), &[create("Work")]).unwrap();
        let settings: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(settings["simple"], false);
        assert_eq!(settings["new_field"][0], 1);
        assert_eq!(settings["desktop"]["motion"], "full");
        assert!(settings.get(UNUSED).is_none());
        assert_eq!(Shelf::read(config.path()).unwrap().library.groups[0].name, "Work");
        // A damaged file is not replaced
        std::fs::write(&file, "{ nope").unwrap();
        assert!(Shelf::change_file(config.path(), &[create("Home")]).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{ nope");
    }
}
