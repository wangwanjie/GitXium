//! Changes as patch files: writing them, checking whether one fits, and applying it as a whole or not at all.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    diff::lossy,
    error::{ErrorCode, GitError, Result},
    index::{LITERAL, clean_paths},
    journal::{Blockers, Raw},
    repo::Repository,
    runner::Git,
};

const NOT_COVERED: &str = "ignored, or part of another repository, so undo does not cover it";

/// What goes into a patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchSource {
    /// What is staged; no paths means all of it.
    Staged { paths: Vec<String> },
    /// Changes in the worktree that are not staged. New files have to be staged first.
    Unstaged { paths: Vec<String> },
    /// One commit with its message and author, for `git am`.
    Commit { id: String },
    /// Several commits in one file, oldest first whatever their order here.
    Commits { ids: Vec<String> },
}

/// How a patch is applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApplyOptions {
    /// Changes the index as well.
    pub staged: bool,
    /// Takes back what the patch did.
    pub reverse: bool,
    /// Merges what does not fit, which may leave conflicts. Changes the index as well.
    pub three_way: bool,
}

/// One file of a patch, with the reason why it does not fit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PatchFile {
    pub path: String,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    /// Git's own words; `None` when the part for this file fits.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PatchCheck {
    pub files: Vec<PatchFile>,
    /// Problems that belong to no single file.
    pub problems: Vec<String>,
}

impl PatchCheck {
    pub fn fits(&self) -> bool {
        self.problems.is_empty() && self.files.iter().all(|file| file.problem.is_none())
    }
}

impl Repository {
    /// Writes changes as a patch that also covers binary files.
    pub fn export_patch(&self, source: &PatchSource) -> Result<Vec<u8>> {
        let options = FORMAT;
        let git = match source {
            PatchSource::Staged { paths } | PatchSource::Unstaged { paths } => {
                clean_paths(paths)?;
                let mut git = self.git().args([LITERAL, "diff"]).args(options);
                if matches!(source, PatchSource::Staged { .. }) {
                    git = git.arg("--cached");
                }
                git.arg("--").args(paths)
            }
            PatchSource::Commit { id } => {
                let id = self.resolve(id)?;
                self.git()
                    .args(["format-patch", "--stdout", "-1"])
                    .args(options)
                    .args([&id, "--"])
            }
            PatchSource::Commits { ids } => {
                let mut patch = vec![];
                for id in self.oldest_first(ids)? {
                    patch.extend(self.export_patch(&PatchSource::Commit { id })?);
                }
                return Ok(patch);
            }
        };
        let patch = git.run()?.stdout;
        if patch.is_empty() {
            return Err(
                GitError::new(ErrorCode::NothingToCommit, "there is nothing to export")
                    .with_hint("New files must be staged before they can be part of a patch."),
            );
        }
        Ok(patch)
    }

    /// The commits in the order they can be applied. Merges cannot be written as a patch.
    fn oldest_first(&self, commits: &[String]) -> Result<Vec<String>> {
        let mut wanted = HashSet::new();
        for commit in commits {
            let id = self.resolve(commit)?;
            if self.parents(&id)?.len() > 1 {
                return Err(GitError::invalid(format!("{} is a merge commit", &id[..10]))
                    .with_hint("Leave merge commits out; the commits they bring in can be exported."));
            }
            wanted.insert(id);
        }
        if wanted.is_empty() {
            return Err(GitError::invalid("no commits are selected"));
        }
        let mut order = vec![];
        self.git()
            .args(["rev-list", "--topo-order"])
            .args(&wanted)
            .stream(b'\n', |line| {
                let id = String::from_utf8_lossy(line).into_owned();
                if wanted.contains(&id) {
                    order.push(id);
                }
                // The rest of a long history does not matter
                order.len() < wanted.len()
            })?;
        order.reverse();
        Ok(order)
    }

    /// Writes each commit to a file of its own, numbered in the order they apply. Existing files are never replaced.
    pub fn save_patch_series(&self, commits: &[String], folder: &Path) -> Result<Vec<PathBuf>> {
        self.export_folder(&folder.join("0001.patch"))?;
        let draft = tempfile::Builder::new().prefix("gitxium-patches-").tempdir()?;
        for (ix, id) in self.oldest_first(commits)?.iter().enumerate() {
            self.git()
                .args(["format-patch", "-1", "-o"])
                .arg(draft.path())
                .arg(format!("--start-number={}", ix + 1))
                .args(FORMAT)
                .args([id, "--"])
                .run()?;
        }
        let mut names: Vec<_> = std::fs::read_dir(draft.path())?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .map(|file| file.file_name())
            .collect();
        names.sort();
        if let Some(name) = names.iter().find(|name| folder.join(name).exists()) {
            return Err(GitError::new(
                ErrorCode::AlreadyExists,
                format!("{} already exists", folder.join(name).display()),
            )
            .with_hint("Choose an empty folder."));
        }
        let mut written = vec![];
        for name in names {
            let target = folder.join(&name);
            // Renaming does not work between drives
            std::fs::copy(draft.path().join(&name), &target)?;
            written.push(target);
        }
        Ok(written)
    }

    /// Writes a patch to a file outside the repository, where nothing of the user's work can be in the way.
    pub fn save_patch(&self, source: &PatchSource, target: &Path) -> Result<()> {
        self.export_folder(target)?;
        std::fs::write(target, self.export_patch(source)?)?;
        Ok(())
    }

    /// Tells for every file whether its part fits. Changes nothing.
    pub fn check_patch(&self, patch: &[u8], staged: bool) -> Result<PatchCheck> {
        self.check_patch_with(
            patch,
            ApplyOptions {
                staged,
                ..ApplyOptions::default()
            },
        )
    }

    pub fn check_patch_with(&self, patch: &[u8], options: ApplyOptions) -> Result<PatchCheck> {
        let output = apply(self.git(), options)
            .args(["--numstat", "-z"])
            .stdin(patch)
            .output()?;
        if output.code != 0 {
            return Err(GitError::new(
                ErrorCode::InvalidArgument,
                format!("not a usable patch: {}", lossy(&output.stderr).trim()),
            )
            .with_hint("Choose a file made by git diff or git format-patch."));
        }
        let (mut files, sources) = parse_numstat(&lossy(&output.stdout));
        let output = apply(self.git(), options).arg("--check").stdin(patch).output()?;
        let mut problems = vec![];
        if output.code != 0 {
            let text = lossy(&output.stderr);
            for line in text.lines().filter_map(|line| line.strip_prefix("error: ")) {
                match files.iter_mut().find(|file| is_about(line, &file.path)) {
                    // The first message has the line number
                    Some(file) => {
                        file.problem.get_or_insert_with(|| line.to_owned());
                    }
                    None => problems.push(line.to_owned()),
                }
            }
            if problems.is_empty() && files.iter().all(|file| file.problem.is_none()) {
                problems.push(text.trim().to_owned());
            }
        }
        // Snapshots have no ignored files, so undo could not bring back what the patch changes there
        let names = files.iter().map(|file| &file.path).chain(&sources);
        let uncovered = self.outside_snapshots(names.map(String::as_str).collect())?;
        for file in &mut files {
            if uncovered.contains(&file.path) {
                file.problem
                    .get_or_insert_with(|| format!("{}: {NOT_COVERED}", file.path));
            }
        }
        problems.extend(
            sources
                .into_iter()
                .filter(|path| uncovered.contains(path))
                .map(|path| format!("{path}: {NOT_COVERED}")),
        );
        Ok(PatchCheck { files, problems })
    }

    /// Which of these paths are ignored or belong to another repository inside this one.
    fn outside_snapshots(&self, mut paths: Vec<&str>) -> Result<HashSet<String>> {
        // One name behind a link would make Git refuse to judge any of them. A patch never writes there
        let mut blockers = Blockers::new(self.root());
        paths.retain(|path| blockers.of(&Raw::from(*path)).is_none());
        // By Git's own rules, which also know whether the disk tells `.env` from `.ENV`. Tracked files are not ignored
        let output = self
            .git()
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(paths.iter().map(|path| format!("{path}\0")).collect::<String>())
            .output()?;
        let mut found: HashSet<String> = lossy(&output.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect();
        for path in paths {
            let mut folder = Path::new(path).parent();
            while let Some(inside) = folder.filter(|folder| !folder.as_os_str().is_empty()) {
                if self.root().join(inside).join(".git").symlink_metadata().is_ok() {
                    found.insert(path.to_owned());
                }
                folder = inside.parent();
            }
        }
        Ok(found)
    }

    /// Applies a patch to the worktree, or to the worktree and the index. Nothing changes unless all of it fits.
    pub fn apply_patch(&self, patch: &[u8], staged: bool) -> Result<()> {
        self.apply_patch_with(
            patch,
            ApplyOptions {
                staged,
                ..ApplyOptions::default()
            },
        )
    }

    /// Like `apply_patch`. Only a three-way merge may change files although not everything fits: it then fails with
    /// `Conflict` and leaves the conflicts to be resolved.
    pub fn apply_patch_with(&self, patch: &[u8], options: ApplyOptions) -> Result<()> {
        let action = if options.reverse {
            "patch.reverse"
        } else {
            "patch.apply"
        };
        self.mutate(action, "", |git| {
            let check = self.check_patch_with(patch, options)?;
            if !check.fits() {
                let failing = check.files.iter().filter_map(|file| file.problem.as_deref());
                let reasons: Vec<&str> = failing.chain(check.problems.iter().map(String::as_str)).collect();
                return Err(GitError::new(
                    ErrorCode::Conflict,
                    format!("the patch does not fit: {}", reasons.join("; ")),
                )
                .with_hint(
                    "Nothing was changed. Go to the version the patch was made for, or adjust the patch.",
                ));
            }
            let result = apply(git, options).stdin(patch).run();
            if let Err(mut error) = result {
                if !self.git().args(["ls-files", "-u"]).run()?.stdout.is_empty() {
                    error.code = ErrorCode::Conflict;
                    error.hint = Some("Resolve the conflicts, or undo to go back.".into());
                }
                return Err(error);
            }
            Ok(())
        })
    }

    /// Refuses a patch that changes files undo could not bring back.
    pub(crate) fn refuse_uncovered(&self, patch: &[u8]) -> Result<()> {
        let output = self
            .git()
            .args(["apply", "--numstat", "-z"])
            .stdin(patch)
            .output()?;
        let (files, sources) = parse_numstat(&lossy(&output.stdout));
        let names = files.iter().map(|file| &file.path).chain(&sources);
        let mut uncovered: Vec<String> = self
            .outside_snapshots(names.map(String::as_str).collect())?
            .into_iter()
            // A file that does not exist yet has nothing to lose
            .filter(|path| self.root().join(path).symlink_metadata().is_ok())
            .collect();
        uncovered.sort();
        match uncovered.first() {
            Some(path) => Err(
                GitError::new(ErrorCode::DirtyWorktree, format!("{path}: {NOT_COVERED}"))
                    .with_hint("Move this file away first."),
            ),
            None => Ok(()),
        }
    }
}

const FORMAT: [&str; 7] = [
    "--binary",
    "--full-index",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    // Settings may leave the prefixes out, and Git then takes away a folder when applying the patch
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

fn apply(git: Git, options: ApplyOptions) -> Git {
    // Settings must not reject or rewrite what the patch says
    let git = git.args(["apply", "--whitespace=nowarn"]);
    let flags = [
        (options.staged && !options.three_way, "--index"),
        (options.reverse, "--reverse"),
        (options.three_way, "--3way"),
    ];
    git.args(flags.iter().filter(|(on, _)| *on).map(|(_, flag)| flag))
}

/// `patch failed: <path>:<line>`, `<path>: <reason>`
fn is_about(line: &str, path: &str) -> bool {
    let line = line.strip_prefix("patch failed: ").unwrap_or(line);
    line.strip_prefix(path).is_some_and(|rest| rest.starts_with(':'))
}

/// `added TAB deleted TAB path NUL`; for renames the path is empty and both names follow, each ended by NUL.
/// The second list has the old names of renamed files.
fn parse_numstat(text: &str) -> (Vec<PatchFile>, Vec<String>) {
    let mut files = vec![];
    let mut sources = vec![];
    let mut records = text.split('\0');
    while let Some(record) = records.next() {
        let mut fields = record.splitn(3, '\t');
        let (Some(additions), Some(deletions), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            sources.extend(records.next().map(str::to_owned));
            records.next().unwrap_or_default()
        } else {
            path
        };
        files.push(PatchFile {
            path: path.to_owned(),
            additions: additions.parse().ok(),
            deletions: deletions.parse().ok(),
            problem: None,
        });
    }
    (files, sources)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn all(staged: bool) -> PatchSource {
        let paths = vec![];
        if staged {
            PatchSource::Staged { paths }
        } else {
            PatchSource::Unstaged { paths }
        }
    }

    #[test]
    fn a_patch_travels_with_binary_files_and_is_undone() {
        let repo = TestRepo::new();
        repo.commit("text", "1\n2\n", "one");
        repo.write("text", "1\n2 changed\n");
        repo.write("图 [1].bin", [0u8, 1, 2, 255]);
        repo.git(&["add", "-A"]);
        // A user's settings must not change the format
        repo.git(&["config", "diff.noprefix", "true"]);
        let patch = repo.repo.export_patch(&all(true)).unwrap();
        repo.git(&["reset", "-q", "--hard"]);
        let check = repo.repo.check_patch(&patch, false).unwrap();
        assert!(check.fits() && check.files.len() == 2, "{check:?}");
        repo.repo.apply_patch(&patch, false).unwrap();
        assert_eq!(repo.read("text"), "1\n2 changed\n");
        assert_eq!(
            std::fs::read(repo.path().join("图 [1].bin")).unwrap(),
            [0, 1, 2, 255]
        );
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn a_patch_that_fits_in_part_names_the_file_and_changes_nothing() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.commit("b", "1\n", "two");
        repo.write("a", "2\n");
        repo.write("b", "2\n");
        let patch = repo.repo.export_patch(&all(false)).unwrap();
        repo.git(&["checkout", "-q", "--", "a"]);
        repo.write("b", "something else\n");
        let check = repo.repo.check_patch(&patch, false).unwrap();
        assert!(check.files[0].problem.is_none());
        assert!(
            check.files[1].problem.as_ref().unwrap().contains("b:1"),
            "{check:?}"
        );
        let error = repo.repo.apply_patch(&patch, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(
            (repo.read("a").as_str(), repo.read("b").as_str()),
            ("1\n", "something else\n")
        );
    }

    #[test]
    fn existing_files_and_unusable_input_are_refused() {
        let repo = TestRepo::new();
        repo.commit(".gitignore", "secret\n", "one");
        repo.write("secret", "patch\n");
        repo.git(&["add", "-f", "secret"]);
        let patch = repo.repo.export_patch(&all(true)).unwrap();
        repo.git(&["rm", "-q", "--cached", "secret"]);
        repo.write("secret", "mine\n");
        assert!(repo.repo.apply_patch(&patch, false).is_err());
        assert_eq!(repo.read("secret"), "mine\n");
        let error = repo.repo.check_patch(b"not a patch", false).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert_eq!(
            repo.repo.export_patch(&all(true)).unwrap_err().code,
            ErrorCode::NothingToCommit
        );
    }

    #[test]
    fn a_commit_keeps_its_message() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        let id = repo.commit("a", "2\n", "Explain the change");
        let patch = repo.repo.export_patch(&PatchSource::Commit { id }).unwrap();
        assert!(String::from_utf8_lossy(&patch).contains("Subject: [PATCH] Explain the change"));
        repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
        repo.repo.apply_patch(&patch, true).unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "M  a");
    }

    #[test]
    fn ignored_files_and_the_repository_itself_are_out_of_reach() {
        let repo = TestRepo::new();
        repo.commit(".env", "old\n", "one");
        repo.write(".env", "new\n");
        let patch = repo.repo.export_patch(&all(false)).unwrap();
        let inside = repo.path().join(".env");
        assert!(repo.repo.save_patch(&all(false), &inside).is_err());
        repo.git(&["rm", "-q", "--cached", ".env"]);
        repo.write(".env", "old\n");
        repo.commit(".gitignore", ".env\n", "two");
        let check = repo.repo.check_patch(&patch, false).unwrap();
        assert!(
            check.files[0].problem.as_ref().unwrap().contains("ignored"),
            "{check:?}"
        );
        assert!(repo.repo.apply_patch(&patch, false).is_err());
        assert_eq!(repo.read(".env"), "old\n");
    }

    #[test]
    fn repositories_inside_and_new_ignored_files_are_out_of_reach() {
        let repo = TestRepo::new();
        repo.commit("n/f", "1\n", "one");
        repo.commit("new.log", "1\n", "two");
        repo.write("n/f", "2\n");
        let nested = repo.repo.export_patch(&all(false)).unwrap();
        let created = repo
            .repo
            .export_patch(&PatchSource::Commit { id: "HEAD".into() })
            .unwrap();
        repo.git(&["rm", "-q", "-r", "-f", "n", "new.log"]);
        repo.commit(".gitignore", "*.log\n", "three");
        Repository::init(repo.path().join("n")).unwrap();
        repo.write("n/f", "1\n");
        for patch in [&nested, &created] {
            assert!(!repo.repo.check_patch(patch, false).unwrap().fits());
            assert!(repo.repo.apply_patch(patch, false).is_err());
        }
        assert_eq!(repo.read("n/f"), "1\n");
        assert!(!repo.path().join("new.log").exists());
    }

    #[test]
    fn several_commits_are_exported_oldest_first() {
        let repo = TestRepo::new();
        let ids: Vec<String> = ["one", "two", "three"]
            .iter()
            .map(|name| repo.commit(name, name, name))
            .collect();
        let chosen = vec![ids[2].clone(), ids[0].clone()];
        let folder = repo.sibling("patches");
        std::fs::create_dir(&folder).unwrap();
        let files = repo.repo.save_patch_series(&chosen, &folder).unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|file| file.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["0001-one.patch", "0002-three.patch"]);
        std::fs::write(&files[1], "mine").unwrap();
        std::fs::remove_file(&files[0]).unwrap();
        let error = repo.repo.save_patch_series(&chosen, &folder).unwrap_err();
        assert_eq!(error.code, ErrorCode::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&files[1]).unwrap(), "mine");
        assert!(!files[0].exists());
        assert!(repo.repo.save_patch_series(&chosen, repo.path()).is_err());

        let one = repo
            .repo
            .export_patch(&PatchSource::Commits { ids: chosen })
            .unwrap();
        let text = String::from_utf8(one).unwrap();
        assert!(text.find("Subject: [PATCH] one").unwrap() < text.find("Subject: [PATCH] three").unwrap());
        repo.git(&["switch", "-qc", "side", "HEAD~1"]);
        repo.commit("s", "s", "s");
        repo.git(&["merge", "-q", "--no-edit", "main"]);
        let merge = PatchSource::Commits {
            ids: vec!["HEAD".into()],
        };
        let error = repo.repo.export_patch(&merge).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn a_patch_is_taken_back_and_merged() {
        let repo = TestRepo::new();
        let text = |first: &str, last: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n{last}\n");
        repo.commit("f", &text("1", "8"), "one");
        let id = repo.commit("f", &text("1 changed", "8"), "two");
        let patch = repo.repo.export_patch(&PatchSource::Commit { id }).unwrap();
        let reverse = ApplyOptions {
            reverse: true,
            ..ApplyOptions::default()
        };
        assert!(!repo.repo.check_patch(&patch, false).unwrap().fits());
        assert!(repo.repo.check_patch_with(&patch, reverse).unwrap().fits());
        repo.repo.apply_patch_with(&patch, reverse).unwrap();
        assert_eq!(repo.read("f"), text("1", "8"));
        assert_eq!(repo.repo.journal(1).unwrap()[0].action, "patch.reverse");
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("f"), text("1 changed", "8"));

        // Both changed the same line, so only a merge can combine them
        repo.commit("f", &text("1 mine", "8 mine"), "three");
        repo.write("untracked", "mine");
        let merge = ApplyOptions {
            three_way: true,
            ..ApplyOptions::default()
        };
        assert!(repo.repo.check_patch_with(&patch, merge).unwrap().fits());
        let error = repo.repo.apply_patch_with(&patch, merge).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(repo.repo.conflict("f").is_ok());
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "?? untracked");
        assert_eq!(repo.read("f"), text("1 mine", "8 mine"));
    }
}
