//! Files that should never have been part of a version, such as `node_modules`, `.env` or build output: they leave the
//! next version and stay on this computer.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    index::{LITERAL, clean_paths, covers, summary},
    journal::{Raw, index_entries, nul_joined, nul_split},
    repo::Repository,
    safety,
};

/// Paths listed by name; the rest is counted.
const LISTED: usize = 200;

/// Why a tracked file is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UntrackReason {
    /// Settings with passwords, such as `.env`. Earlier versions keep them, so the passwords have to be changed.
    Secret,
    /// Downloaded or built, or left by the system, going by the name.
    Generated,
    /// A rule ignores it, which has no effect as long as it is tracked.
    Ignored,
}

/// Tracked files that belong together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UntrackGroup {
    /// A file, or a folder with a slash at the end.
    pub path: String,
    pub reason: UntrackReason,
    pub files: usize,
    /// The rule that would keep it from coming back; `None` when there already is one.
    pub rule: Option<String>,
}

/// What stopping to track would do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UntrackPreview {
    /// The first of them.
    pub files: Vec<String>,
    pub count: usize,
    /// Those no rule covers afterwards. They would be offered as new files right away.
    pub uncovered: usize,
    /// Rules that would cover them.
    pub rules: Vec<String>,
    /// Some look like they hold passwords, which stay readable in earlier versions.
    pub secrets: bool,
}

/// The rule for a path that has just been chosen.
fn rule_for(path: &str, generated: bool) -> String {
    let folder = path.ends_with('/');
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path);
    // These are unwanted wherever they turn up
    if generated && folder && name != "target" {
        return format!("{name}/");
    }
    if generated && matches!(name, ".DS_Store" | "Thumbs.db" | "desktop.ini") {
        return name.to_owned();
    }
    let kind = crate::ignore::IgnoreKind::File;
    let rule = crate::ignore::ignore_rule(path.trim_end_matches('/'), kind).unwrap_or_default();
    if folder { format!("{rule}/") } else { rule }
}

impl Repository {
    /// Tracked files that a rule ignores or that rarely belong in a repository, folder by folder. Reads only.
    pub fn untrack_suggestions(&self) -> Result<Vec<UntrackGroup>> {
        if self.is_bare() {
            return Ok(vec![]);
        }
        let output = self
            .git()
            .args(["ls-files", "-z", "--cached", "--ignored", "--exclude-standard"])
            .run()?;
        let ignored: HashSet<Raw> = nul_split(&output.stdout).collect();
        let tracked: Vec<Raw> = index_entries(self)?
            .into_iter()
            .filter(|entry| entry.stage == 0 && entry.mode != "160000")
            .map(|entry| entry.path)
            .collect();
        let mut groups: BTreeMap<String, (UntrackReason, usize, bool)> = BTreeMap::new();
        let mut rest: Vec<&Raw> = vec![];
        for path in &tracked {
            let text = path.text();
            let is_ignored = ignored.contains(path);
            match safety::unwanted(&text) {
                Some((rule, place)) => {
                    let reason = if matches!(rule, "env_file" | "key_file") {
                        UntrackReason::Secret
                    } else {
                        UntrackReason::Generated
                    };
                    let group = groups.entry(place).or_insert((reason, 0, true));
                    group.1 += 1;
                    group.2 &= is_ignored;
                }
                None if is_ignored => rest.push(path),
                None => {}
            }
        }
        for (place, count) in whole_folders(&rest, &tracked) {
            groups
                .entry(place)
                .or_insert((UntrackReason::Ignored, count, true));
        }
        let mut groups: Vec<UntrackGroup> = groups
            .into_iter()
            .map(|(path, (reason, files, covered))| UntrackGroup {
                rule: (!covered).then(|| rule_for(&path, reason == UntrackReason::Generated)),
                path,
                reason,
                files,
            })
            .collect();
        groups.sort_by(|a, b| a.reason.cmp(&b.reason).then_with(|| a.path.cmp(&b.path)));
        Ok(groups)
    }

    /// Works out what stopping to track these files and folders would do. Reads only.
    pub fn preview_untrack(&self, paths: &[String]) -> Result<UntrackPreview> {
        let files = self.files_to_untrack(&clean_paths(paths)?)?;
        let covered: HashSet<Raw> = {
            let output = self
                .git()
                .args(["check-ignore", "--no-index", "-z", "--stdin"])
                .stdin(nul_joined(&files))
                .output()?;
            nul_split(&output.stdout).collect()
        };
        let open: Vec<&Raw> = files.iter().filter(|file| !covered.contains(file)).collect();
        let mut rules = vec![];
        for path in paths {
            let raw = Raw::from(path.as_str());
            if !open.iter().any(|file| covers(std::slice::from_ref(&raw), file)) {
                continue;
            }
            let folder = !files.contains(&raw);
            let place = format!("{}{}", path.trim_end_matches('/'), if folder { "/" } else { "" });
            let known = safety::unwanted(&if folder {
                format!("{place}x")
            } else {
                place.clone()
            });
            let generated =
                known.is_some_and(|(rule, at)| at == place && !matches!(rule, "env_file" | "key_file"));
            let rule = rule_for(&place, generated);
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
        Ok(UntrackPreview {
            count: files.len(),
            uncovered: open.len(),
            rules,
            secrets: files.iter().any(|file| {
                safety::unwanted(&file.text())
                    .is_some_and(|(rule, _)| matches!(rule, "env_file" | "key_file"))
            }),
            files: files.iter().take(LISTED).map(Raw::text).collect(),
        })
    }

    fn files_to_untrack(&self, paths: &[Raw]) -> Result<Vec<Raw>> {
        if paths.is_empty() {
            return Err(GitError::invalid("name at least one file or folder"));
        }
        let mut files = vec![];
        let mut met = vec![false; paths.len()];
        for entry in index_entries(self)? {
            let mut hit = false;
            for (path, met) in paths.iter().zip(&mut met) {
                if covers(std::slice::from_ref(path), &entry.path) {
                    (hit, *met) = (true, true);
                }
            }
            if !hit {
                continue;
            }
            let name = entry.path.text();
            if entry.stage != 0 {
                return Err(
                    GitError::new(ErrorCode::Conflict, format!("{name} has conflicts"))
                        .with_hint("Resolve the conflicts first."),
                );
            }
            if entry.mode == "160000" {
                return Err(GitError::invalid(format!("{name} is a submodule")));
            }
            files.push(entry.path);
        }
        if let Some(at) = met.iter().position(|met| !met) {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("{} is not tracked", paths[at].text()),
            ));
        }
        Ok(files)
    }

    /// Takes files and folders out of the next version and adds `rules` to `.gitignore`. The files stay on this
    /// computer. Whoever pulls that version loses their copy, because for Git the files were deleted.
    pub fn stop_tracking(&self, paths: &[String], rules: &[String]) -> Result<usize> {
        self.require_worktree()?;
        let paths = clean_paths(paths)?;
        for rule in rules {
            crate::ignore::check_rule(rule)?;
        }
        self.mutate("untrack", &summary(&paths), |git| {
            let files = self.files_to_untrack(&paths)?;
            if !rules.is_empty() {
                let file = ".gitignore";
                let clean = self
                    .git()
                    .args([LITERAL, "status", "--porcelain", "-z", "--", file])
                    .run()?
                    .stdout
                    .is_empty();
                let is_new = fs::symlink_metadata(self.root().join(file)).is_err();
                let before = fs::read(self.root().join(file)).unwrap_or_default();
                for rule in rules {
                    self.write_ignore_rule(rule)?;
                }
                let changed = fs::read(self.root().join(file)).unwrap_or_default() != before;
                // Together with the files, but not with other changes the user has made to the rules
                if changed && (clean || is_new) && !files.contains(&Raw::from(file)) {
                    git.clone().args([LITERAL, "add", "--force", "--", file]).run()?;
                }
            }
            git.args(["update-index", "--force-remove", "-z", "--stdin"])
                .stdin(nul_joined(&files))
                .run()?;
            Ok(files.len())
        })
    }
}

/// Puts files into the topmost folders that hold nothing else that is tracked.
fn whole_folders(chosen: &[&Raw], tracked: &[Raw]) -> Vec<(String, usize)> {
    fn folders(path: &Raw) -> impl Iterator<Item = &[u8]> {
        memchr::memchr_iter(b'/', &path.0).map(|end| &path.0[..=end])
    }
    let mut counts: HashMap<&[u8], usize> = HashMap::new();
    for path in chosen {
        for folder in folders(path) {
            *counts.entry(folder).or_default() += 1;
        }
    }
    let mut totals: HashMap<&[u8], usize> = HashMap::new();
    for path in tracked {
        for folder in folders(path) {
            // Folders without any of them are of no interest
            if counts.contains_key(folder) {
                *totals.entry(folder).or_default() += 1;
            }
        }
    }
    let mut places: BTreeMap<String, usize> = BTreeMap::new();
    for path in chosen {
        let whole = folders(path).find(|folder| counts.get(folder) == totals.get(folder));
        let place = whole.map_or_else(
            || path.text(),
            |folder| String::from_utf8_lossy(folder).into_owned(),
        );
        *places.entry(place).or_default() += 1;
    }
    places.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn names(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    fn messy() -> TestRepo {
        let repo = TestRepo::new();
        // The rules of whoever runs the tests must not count
        repo.git(&["config", "core.excludesFile", ""]);
        for path in [
            "web/node_modules/a/index.js",
            "web/node_modules/b/index.js",
            "web/app.js",
            ".env",
            ".env.example",
            "dist/one.js",
            "dist/two/three.js",
            "logs/kept.txt",
            "logs/a.log",
        ] {
            repo.write(path, path);
        }
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "everything"]);
        repo.commit(".gitignore", "/dist/\n*.log\n", "rules");
        repo
    }

    #[test]
    fn suggests_what_is_ignored_or_rarely_wanted() {
        let repo = messy();
        let groups = repo.repo.untrack_suggestions().unwrap();
        let brief: Vec<_> = groups
            .iter()
            .map(|group| {
                (
                    group.path.as_str(),
                    group.reason,
                    group.files,
                    group.rule.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            brief,
            [
                (".env", UntrackReason::Secret, 1, Some("/.env")),
                (
                    "web/node_modules/",
                    UntrackReason::Generated,
                    2,
                    Some("node_modules/")
                ),
                ("dist/", UntrackReason::Ignored, 2, None),
                ("logs/a.log", UntrackReason::Ignored, 1, None),
            ]
        );
        assert!(TestRepo::new().repo.untrack_suggestions().unwrap().is_empty());
    }

    #[test]
    fn files_stay_on_disk_and_out_of_the_next_version() {
        let repo = messy();
        let paths = names(&["web/node_modules", ".env"]);
        let preview = repo.repo.preview_untrack(&paths).unwrap();
        assert_eq!((preview.count, preview.uncovered, preview.secrets), (3, 3, true));
        assert_eq!(preview.rules, ["node_modules/", "/.env"]);
        assert_eq!(repo.repo.stop_tracking(&paths, &preview.rules).unwrap(), 3);
        assert_eq!(repo.read(".env"), ".env");
        assert_eq!(
            repo.read("web/node_modules/a/index.js"),
            "web/node_modules/a/index.js"
        );
        let status = repo.repo.status().unwrap();
        // Three files and the rules, all ready to be committed
        assert_eq!((status.staged.len(), status.unstaged.len()), (4, 0));
        assert_eq!(repo.read(".gitignore"), "/dist/\n*.log\nnode_modules/\n/.env\n");

        repo.repo.undo().unwrap();
        assert!(repo.repo.status().unwrap().is_clean());
        assert_eq!(repo.read(".env"), ".env");
        assert_eq!(repo.read(".gitignore"), "/dist/\n*.log\n");
    }

    #[test]
    fn other_changes_to_the_rules_are_not_staged() {
        let repo = messy();
        repo.write(".gitignore", "/dist/\n*.log\nmine\n");
        repo.repo
            .stop_tracking(&names(&["dist"]), &names(&["/more/"]))
            .unwrap();
        let status = repo.repo.status().unwrap();
        assert_eq!((status.staged.len(), status.unstaged.len()), (2, 1));
        assert_eq!(repo.read(".gitignore"), "/dist/\n*.log\nmine\n/more/\n");
    }

    #[test]
    fn edited_files_and_the_first_rule_work_too() {
        let repo = TestRepo::new();
        repo.commit(".env", "A=1\n", "one");
        repo.write(".env", "A=2\n");
        let preview = repo.repo.preview_untrack(&names(&[".env"])).unwrap();
        repo.repo
            .stop_tracking(&names(&[".env"]), &preview.rules)
            .unwrap();
        assert_eq!(repo.read(".env"), "A=2\n");
        assert_eq!(repo.read(".gitignore"), "/.env\n");
        assert_eq!(repo.repo.status().unwrap().staged.len(), 2);
        repo.repo.undo().unwrap();
        assert_eq!(repo.read(".env"), "A=2\n");
        assert!(!repo.path().join(".gitignore").exists());
        assert_eq!(repo.repo.status().unwrap().unstaged.len(), 1);
    }

    #[test]
    fn unknown_paths_and_bad_rules_change_nothing() {
        let repo = messy();
        let code = |paths: &[&str], rules: &[&str]| {
            let error = repo.repo.stop_tracking(&names(paths), &names(rules));
            error.unwrap_err().code
        };
        assert_eq!(code(&["dist", "none"], &[]), ErrorCode::NotFound);
        assert_eq!(code(&[], &[]), ErrorCode::InvalidArgument);
        assert_eq!(code(&["../x"], &[]), ErrorCode::InvalidArgument);
        assert_eq!(code(&["dist"], &["a\nb"]), ErrorCode::InvalidArgument);
        assert!(repo.repo.status().unwrap().is_clean());
    }
}
