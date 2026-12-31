//! Changes without a change: files Git lists as modified although a person sees no difference, because only the line
//! endings or the executable bit differ.

use std::{
    collections::{HashMap, HashSet},
    fs,
};

use serde::Serialize;

use crate::{
    error::Result,
    index::{FROM_STDIN, LITERAL, clean_paths, summary},
    journal::{Raw, nul_joined, nul_split},
    model::{ChangeKind, FileChange},
    repo::Repository,
};

/// Bounds of one look, which happens after every change in the folder.
const MOST_FILES: usize = 5_000;
const LARGEST: u64 = 8 << 20;
const MOST_BYTES: u64 = 64 << 20;
/// Windows allows 32 K characters for a whole command.
const COMMAND_LENGTH: usize = 16_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhantomKind {
    /// Some program saved the file with other line endings.
    LineEndings,
    /// The rules in `.gitattributes` ask for other line endings than those recorded. No fix on disk lasts; the
    /// conversion has to be committed once.
    Conversion,
    /// Only the permission to run the file as a program differs.
    Mode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Phantom {
    pub path: String,
    pub kind: PhantomKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Phantoms {
    pub files: Vec<Phantom>,
    /// Some files were not looked at, because there are too many or they are too large.
    pub limited: bool,
}

impl Phantoms {
    pub fn of(&self, kind: PhantomKind) -> Vec<String> {
        self.files
            .iter()
            .filter(|file| file.kind == kind)
            .map(|file| file.path.clone())
            .collect()
    }
}

impl Repository {
    /// Finds phantoms among the unstaged changes of `status`. Files whose counted lines rule it out cost nothing, so
    /// usually no process is started.
    pub fn phantom_changes(&self, unstaged: &[FileChange]) -> Result<Phantoms> {
        let mut found = Phantoms::default();
        let mut suspects: Vec<&str> = vec![];
        let (mut bytes, mut length) = (0, 0);
        for change in unstaged {
            // Both turn as many lines into others as they take away
            let even = change.additions.is_some() && change.additions == change.deletions;
            if change.kind != ChangeKind::Modified || change.is_submodule || !even {
                continue;
            }
            if change.additions == Some(0) {
                found.files.push(Phantom {
                    path: change.path.clone(),
                    kind: PhantomKind::Mode,
                });
                continue;
            }
            let size = fs::symlink_metadata(self.root().join(&change.path)).map_or(0, |file| file.len());
            if size > LARGEST || bytes + size > MOST_BYTES || suspects.len() == MOST_FILES {
                found.limited = true;
                continue;
            }
            bytes += size;
            length += change.path.len() + 1;
            suspects.push(&change.path);
        }
        if suspects.is_empty() {
            return Ok(found);
        }
        // Naming none looks at all changed files, which is only fine when these are most of them
        let all = length > COMMAND_LENGTH;
        if all && found.limited {
            let mut length = 0;
            suspects.retain(|path| {
                length += path.len() + 1;
                length <= COMMAND_LENGTH
            });
        }
        let named: &[&str] = if all && !found.limited { &[] } else { &suspects };
        let same = self.same_but_for_line_ends(named, &suspects)?;
        if !same.is_empty() {
            let converted = self.converted(&same)?;
            found.files.extend(same.into_iter().map(|path| Phantom {
                kind: if converted.contains(&path) {
                    PhantomKind::Conversion
                } else {
                    PhantomKind::LineEndings
                },
                path,
            }));
        }
        found.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(found)
    }

    fn same_but_for_line_ends(&self, named: &[&str], suspects: &[&str]) -> Result<Vec<String>> {
        let output = crate::diff::diff_base(self.git())
            .args([
                "diff",
                "--numstat",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
            ])
            .args(["--ignore-cr-at-eol", "--"])
            .args(named)
            .run()?;
        // `added<TAB>deleted<TAB>path`; a file without any other difference is missing or has zeros
        let mut differs = HashMap::new();
        for record in output.text().split('\0') {
            let mut fields = record.splitn(3, '\t');
            if let (Some(added), Some(deleted), Some(path)) = (fields.next(), fields.next(), fields.next()) {
                differs.insert(path.to_owned(), (added, deleted) != ("0", "0"));
            }
        }
        Ok(suspects
            .iter()
            .filter(|path| !differs.get(**path).copied().unwrap_or(false))
            .map(|path| (*path).to_owned())
            .collect())
    }

    /// Those that Git converts on the way in although the recorded version has the other line endings.
    fn converted(&self, paths: &[String]) -> Result<HashSet<String>> {
        let chosen: HashSet<&String> = paths.iter().collect();
        let length: usize = paths.iter().map(|path| path.len() + 1).sum();
        let named = if length > COMMAND_LENGTH { &[] } else { paths };
        let output = self
            .git()
            .args([LITERAL, "ls-files", "--eol", "-z", "--"])
            .args(named)
            .run()?;
        Ok(nul_split(&output.stdout)
            .filter_map(|record| {
                // `i/crlf  w/crlf  attr/text eol=lf <TAB>path`
                let text = record.text();
                let (facts, path) = text.split_once('\t')?;
                let recorded = facts.split_whitespace().next()?;
                let rules: Vec<&str> = facts.split_once("attr/")?.1.split_whitespace().collect();
                let asks = rules.contains(&"text") || rules.iter().any(|rule| rule.starts_with("eol="));
                let converts =
                    matches!(recorded, "i/crlf" | "i/mixed") && asks && !rules.contains(&"text=auto");
                (converts && chosen.contains(&path.to_owned())).then(|| path.to_owned())
            })
            .collect())
    }

    /// Gives files the line endings back that Git expects. Those with other changes by now are left alone; returns how
    /// many were changed.
    pub fn restore_line_endings(&self, paths: &[String]) -> Result<usize> {
        self.require_worktree()?;
        let wanted: HashSet<String> = clean_paths(paths)?.iter().map(Raw::text).collect();
        self.mutate("phantom.line_endings", &summary(&clean_paths(paths)?), |git| {
            // Looked at again under the lock, because restoring would take any other change along
            let status = self.status()?;
            let chosen: Vec<FileChange> = status
                .unstaged
                .into_iter()
                .filter(|change| wanted.contains(&change.path))
                .collect();
            let files: Vec<Raw> = self
                .phantom_changes(&chosen)?
                .of(PhantomKind::LineEndings)
                .iter()
                .map(|path| Raw::from(path.as_str()))
                .collect();
            if files.is_empty() {
                return Ok(0);
            }
            git.args([LITERAL, "restore", "--worktree"])
                .args(FROM_STDIN)
                .stdin(nul_joined(&files))
                .run()?;
            Ok(files.len())
        })
    }

    /// Tells Git to pay no attention to the executable bit in this repository, on this computer.
    pub fn ignore_file_mode(&self) -> Result<()> {
        self.mutate("phantom.file_mode", "core.fileMode", |git| {
            git.args(["config", "--local", "core.fileMode", "false"]).run()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runner::trace, testing::TestRepo};

    fn found(repo: &TestRepo) -> Vec<(String, PhantomKind)> {
        let status = repo.repo.status().unwrap();
        let phantoms = repo.repo.phantom_changes(&status.unstaged).unwrap();
        assert!(!phantoms.limited);
        let files = phantoms.files.into_iter();
        files.map(|file| (file.path, file.kind)).collect()
    }

    #[test]
    fn line_endings_are_told_from_real_changes_and_brought_back() {
        let repo = TestRepo::new();
        for name in ["a [1].txt", "b", "real", "both"] {
            repo.commit(name, "one\ntwo\n", name);
        }
        repo.write("a [1].txt", "one\r\ntwo\r\n");
        repo.write("b", "one\r\ntwo\n");
        repo.write("real", "one\r\n2\r\n");
        repo.write("new", "x\r\n");
        assert_eq!(
            found(&repo),
            [
                ("a [1].txt".to_owned(), PhantomKind::LineEndings),
                ("b".to_owned(), PhantomKind::LineEndings)
            ]
        );
        let all = ["a [1].txt", "b", "real"].map(str::to_owned);
        assert_eq!(repo.repo.restore_line_endings(&all).unwrap(), 2);
        assert_eq!(repo.read("a [1].txt"), "one\ntwo\n");
        assert_eq!(repo.read("real"), "one\r\n2\r\n");
        let left = repo.repo.status().unwrap().unstaged;
        assert_eq!(left.len(), 2);
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("b"), "one\r\ntwo\n");
    }

    #[test]
    fn rules_that_ask_for_a_conversion_are_told_apart() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "one\r\ntwo\r\n", "one");
        repo.commit(".gitattributes", "*.txt text\n", "two");
        // Git only looks at files whose time has changed
        repo.write("a.txt", "one\r\ntwo\r\n");
        let file = fs::File::options()
            .write(true)
            .open(repo.path().join("a.txt"))
            .unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(found(&repo), [("a.txt".to_owned(), PhantomKind::Conversion)]);
        assert_eq!(repo.repo.restore_line_endings(&["a.txt".into()]).unwrap(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_changed_mode_is_found_without_a_process_and_can_be_ignored() {
        use std::os::unix::fs::PermissionsExt as _;
        let repo = TestRepo::new();
        repo.commit("run", "one\n", "one");
        repo.commit("other", "one\n", "two");
        let mode = |name: &str| {
            fs::set_permissions(repo.path().join(name), fs::Permissions::from_mode(0o755)).unwrap();
        };
        mode("run");
        mode("other");
        repo.write("other", "one\nmore\n");
        let status = repo.repo.status().unwrap();
        let (phantoms, commands) = trace::during(repo.path(), || {
            repo.repo.phantom_changes(&status.unstaged).unwrap()
        });
        assert!(commands.is_empty(), "{commands:?}");
        assert_eq!(phantoms.of(PhantomKind::Mode), ["run"]);
        repo.repo.ignore_file_mode().unwrap();
        let left = repo.repo.status().unwrap().unstaged;
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].path, "other");
        repo.repo.undo().unwrap();
        assert_eq!(repo.repo.status().unwrap().unstaged.len(), 2);
    }

    #[test]
    fn the_cost_is_bounded() {
        let repo = TestRepo::new();
        let line = "x".repeat(99);
        let text = |end: &str| format!("{line}{end}").repeat((LARGEST / 100) as usize + 10);
        repo.commit("large", &text("\n"), "one");
        repo.write("large", text("\r\n"));
        for ix in 0..400 {
            repo.write(&format!("{}/{ix}", "folder".repeat(9)), "one\n");
        }
        repo.git(&["add", "-A", "--", ":!large"]);
        repo.git(&["commit", "-qm", "two"]);
        for ix in 0..400 {
            repo.write(&format!("{}/{ix}", "folder".repeat(9)), "one\r\n");
        }
        let status = repo.repo.status().unwrap();
        let (phantoms, commands) = trace::during(repo.path(), || {
            repo.repo.phantom_changes(&status.unstaged).unwrap()
        });
        assert!(phantoms.limited);
        assert!(
            (200..400).contains(&phantoms.files.len()),
            "{}",
            phantoms.files.len()
        );
        assert!(commands.len() <= 2, "{commands:?}");
        let small: Vec<_> = status
            .unstaged
            .into_iter()
            .filter(|file| file.path != "large")
            .collect();
        assert_eq!(repo.repo.phantom_changes(&small).unwrap().files.len(), 400);
    }
}
