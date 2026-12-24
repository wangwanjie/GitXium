//! Resolving a file with the merge program set up in Git.
//!
//! Such a program may stay open for hours. It therefore works on a copy in a temporary folder, with a copy of the index:
//! the repository stays free for everything else, and the result goes the same checked and undoable way as any other.

use std::fs;

use super::Resolution;
use crate::{
    error::{ErrorCode, GitError, Result},
    journal::copy_index,
    repo::Repository,
    runner::{Cancel, Git},
};

impl Repository {
    /// The name of the merge program from the settings; one with a window comes first.
    pub fn merge_tool(&self) -> Result<Option<String>> {
        for key in ["merge.guitool", "merge.tool"] {
            let output = self.git().args(["config", "--get", key]).output()?;
            let name = output.line();
            if output.code == 0 && !name.is_empty() {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    /// Opens the file in the merge program, waits until it is closed, and saves the result if the program reported
    /// success and the file still is as `expected`; see `conflict_version`.
    pub fn resolve_with_tool(&self, path: &str, expected: &str, cancel: &Cancel) -> Result<()> {
        let tool = self.merge_tool()?.ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, "no merge program is set up")
                .with_hint("Set one with: git config --global merge.tool <name>")
        })?;
        if self.conflict(path)?.binary {
            return Err(GitError::invalid(format!("{path} is not a text file"))
                .with_hint("Choose one of the two sides instead."));
        }
        let folder = tempfile::Builder::new().prefix("gitxium-merge-").tempdir()?;
        let files = folder.path().join("files");
        let index = folder.path().join("index");
        let copy = files.join(path);
        fs::create_dir_all(copy.parent().unwrap_or(&files))?;
        match fs::copy(self.root().join(path), &copy) {
            Ok(_) => {}
            // Deleted on disk, although both sides are still known
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::write(&copy, "")?,
            Err(error) => return Err(error.into()),
        }
        copy_index(&self.git_dir().join("index"), &index)?;
        let before = fs::read(&copy)?;
        let output = Git::at(&files)
            .writes()
            .cancel(cancel)
            .env("GIT_DIR", self.git_dir())
            .env("GIT_WORK_TREE", &files)
            .env("GIT_INDEX_FILE", &index)
            .args(["-c", "core.splitIndex=false"])
            .args(["-c", "mergetool.writeToTemp=true"])
            .args(["--literal-pathspecs", "mergetool", "--no-prompt"])
            .arg(format!("--tool={tool}"))
            .args(["--", path])
            .output()?;
        if output.code != 0 {
            let text = [output.stdout, output.stderr].concat();
            return Err(GitError::new(
                ErrorCode::CommandFailed,
                format!("{tool}: {}", String::from_utf8_lossy(&text).trim()),
            )
            .with_hint("The merge program did not report a finished merge. Nothing was changed."));
        }
        let after = fs::read(&copy)?;
        if after == before {
            return Err(
                GitError::new(ErrorCode::NothingToCommit, format!("{path} was not changed"))
                    .with_hint("Save the result in the merge program before closing it."),
            );
        }
        let text = String::from_utf8(after)
            .map_err(|_| GitError::invalid(format!("the result of {path} is not UTF-8 text")))?;
        self.resolve_conflict_if(path, &Resolution::Content(text), Some(expected))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{integrate::MergeMode, testing::TestRepo};

    fn stopped(command: &str) -> TestRepo {
        let repo = TestRepo::new();
        repo.git(&["config", "merge.tool", "fake"]);
        repo.git(&["config", "merge.guitool", ""]);
        repo.git(&["config", "mergetool.fake.cmd", command]);
        repo.git(&["config", "mergetool.fake.trustExitCode", "true"]);
        repo.commit("目录/f [1]", "base\n", "base");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("目录/f [1]", "theirs\n", "theirs");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("目录/f [1]", "ours\n", "ours");
        repo.repo.merge("topic", MergeMode::Auto).unwrap_err();
        repo
    }

    const PATH: &str = "目录/f [1]";

    fn run(repo: &TestRepo) -> Result<()> {
        let version = repo.repo.conflict_version(PATH).unwrap();
        repo.repo.resolve_with_tool(PATH, &version, &Cancel::new())
    }

    #[test]
    fn the_result_of_the_program_is_saved_and_can_be_undone() {
        let repo = stopped("cat \"$LOCAL\" \"$BASE\" \"$REMOTE\" > \"$MERGED\"");
        assert_eq!(repo.repo.merge_tool().unwrap().as_deref(), Some("fake"));
        let left = repo.read(PATH);
        run(&repo).unwrap();
        assert_eq!(repo.read(PATH), "ours\nbase\ntheirs\n");
        assert_eq!(repo.git(&["ls-files", "-u"]), "");
        // Neither backups nor other leftovers
        assert_eq!(repo.git(&["status", "--porcelain", "-uall"]).lines().count(), 1);
        repo.repo.undo().unwrap();
        assert_eq!(repo.read(PATH), left);
        assert_ne!(repo.git(&["ls-files", "-u"]), "");
    }

    #[test]
    fn a_program_that_gives_up_or_changes_nothing_leaves_the_conflict() {
        for command in ["echo broken > \"$MERGED\"; false", "true"] {
            let repo = stopped(command);
            let left = repo.read(PATH);
            assert!(run(&repo).is_err());
            assert_eq!(repo.read(PATH), left);
            assert_ne!(repo.git(&["ls-files", "-u"]), "");
            assert!(
                repo.repo
                    .journal(5)
                    .unwrap()
                    .iter()
                    .all(|entry| entry.action == "merge")
            );
        }
        let repo = stopped("true");
        repo.git(&["config", "merge.tool", ""]);
        assert_eq!(run(&repo).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn a_file_changed_meanwhile_is_not_overwritten() {
        let repo = stopped("echo merged > \"$MERGED\"");
        let version = repo.repo.conflict_version(PATH).unwrap();
        repo.write(PATH, "edited elsewhere\n");
        let error = repo
            .repo
            .resolve_with_tool(PATH, &version, &Cancel::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        assert_eq!(repo.read(PATH), "edited elsewhere\n");
    }
}
