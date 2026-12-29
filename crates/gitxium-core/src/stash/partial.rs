//! Stashing some hunks or lines of a file.

use super::*;
use crate::{
    model::{Hunk, LineSelection},
    runner::Git,
};

impl Repository {
    /// Stashes the chosen part of the unstaged changes of one file and takes it out of the file. Positions refer to
    /// `file_diff(Unstaged, path)`; `seen` are the hunks that were on screen, and nothing happens when they changed.
    pub fn stash_lines(
        &self,
        path: &str,
        selection: &LineSelection,
        seen: &[Hunk],
        message: Option<&str>,
    ) -> Result<()> {
        clean_paths(&[path.to_owned()])?;
        let message = message.map(str::trim).filter(|message| !message.is_empty());
        self.mutate("stash.lines", message.unwrap_or(path), |_| {
            let Some(head) = self.head_commit()? else {
                return Err(
                    GitError::new(ErrorCode::NotFound, "there is no commit to stash against")
                        .with_hint("Make the first commit, then stash."),
                );
            };
            let part = self.unstaged_part(path, selection, seen)?;
            let raw = Raw::from(path);
            self.refuse_unsaveable([&raw])?;
            // Before anything is stored, since the part could not be taken out of the file afterwards
            self.refuse_blocked(path)?;
            let committed = self.entry_in(&head, path)?;
            let staged = self.staged_id(path)?;
            // What is staged for the file stays where it is, so it must not end up in the stash as well
            let content = match (&committed, &staged) {
                (Some(committed), Some(staged)) if committed.oid != *staged => {
                    let wanted = self.write_blob(&part.content)?;
                    self.merge_blobs(&committed.oid, staged, &wanted)?
                        .ok_or_else(|| {
                            GitError::new(
                                ErrorCode::Conflict,
                                format!("{path} also has staged changes in the same place"),
                            )
                            .with_hint("Nothing was changed. Unstage the file or stash all of it.")
                        })?
                }
                (None, Some(_)) => {
                    return Err(
                        GitError::new(ErrorCode::Conflict, format!("{path} has just been added"))
                            .with_hint("Unstage the file first, or stash all of it."),
                    );
                }
                _ => self.write_blob(&part.content)?,
            };
            let mode = committed.map_or_else(|| part.mode.clone(), |entry| entry.mode);

            let dir = tempfile::tempdir()?;
            let scratch = || -> Git {
                self.git()
                    .writes()
                    .env("GIT_INDEX_FILE", dir.path().join("index"))
            };
            scratch().args(["read-tree", &head]).run()?;
            if part.removes_file {
                scratch()
                    .args(["update-index", "--force-remove", "--", path])
                    .run()?;
            } else {
                scratch()
                    .args(["update-index", "--add", "-z", "--index-info"])
                    .stdin(format!("{mode} {content} 0\t{path}\0"))
                    .run()?;
            }
            let tree = scratch().arg("write-tree").run()?.line();
            let branch = self.current_branch()?.unwrap_or_else(|| "(no branch)".into());
            let title = match message {
                Some(message) => format!("On {branch}: {message}"),
                None => format!("On {branch}: {path}"),
            };
            let unchanged = format!("{head}^{{tree}}");
            let index = self.stash_commit(&unchanged, &[&head], &format!("index on {branch}"))?;
            let stash = self.stash_commit(&tree, &[&head, &index], &title)?;
            self.git()
                .writes()
                .args(["stash", "store", "-q", "-m", &title, &stash])
                .run()?;
            self.drop_part(path, &part)
        })
    }

    fn staged_id(&self, path: &str) -> Result<Option<Oid>> {
        let output = self
            .git()
            .args([LITERAL, "ls-files", "-s", "-z", "--", path])
            .run()?
            .text();
        Ok(output.split([' ', '\t']).nth(1).map(str::to_owned))
    }

    fn write_blob(&self, content: &[u8]) -> Result<Oid> {
        Ok(self
            .git()
            .writes()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(content)
            .run()?
            .line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::DiffOptions, testing::TestRepo};

    fn lines(first: &str, last: &str) -> String {
        format!("{first}\n{}{last}\n", "same\n".repeat(20))
    }

    fn hunks(repo: &TestRepo, path: &str) -> Vec<Hunk> {
        repo.repo
            .file_diff(&DiffSource::Unstaged, path, DiffOptions::default())
            .unwrap()
            .hunks
    }

    #[test]
    fn stashes_one_hunk_and_brings_it_back() {
        let repo = TestRepo::new();
        repo.commit("文件", &lines("a", "z"), "one");
        repo.write("文件", lines("A", "Z"));
        let seen = hunks(&repo, "文件");
        let first = LineSelection::Hunks(vec![0]);
        repo.repo
            .stash_lines("文件", &first, &seen, Some("第一处"))
            .unwrap();
        assert_eq!(repo.read("文件"), lines("a", "Z"));
        let stash = repo.repo.stashes().unwrap().remove(0);
        assert_eq!(stash.message, "On main: 第一处");
        assert_eq!(repo.git(&["show", "stash@{0}:文件"]) + "\n", lines("A", "z"));
        repo.git(&["commit", "-q", "-am", "the rest"]);
        repo.repo.stash_apply(0, true).unwrap();
        assert_eq!(repo.read("文件"), lines("A", "Z"));

        // Undo brings back the state before, and what is outdated changes nothing
        assert_eq!(
            repo.repo
                .stash_lines("文件", &first, &seen, None)
                .unwrap_err()
                .code,
            ErrorCode::StalePlan
        );
        repo.repo
            .stash_lines("文件", &first, &hunks(&repo, "文件"), None)
            .unwrap();
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("文件"), lines("A", "Z"));
        assert!(repo.repo.stashes().unwrap().is_empty());
    }

    #[test]
    fn leaves_staged_changes_alone() {
        let repo = TestRepo::new();
        repo.commit("f", &lines("a", "z"), "one");
        repo.write("f", lines("staged", "z"));
        repo.git(&["add", "f"]);
        repo.write("f", lines("staged", "Z"));
        let all = LineSelection::Hunks(vec![0]);
        repo.repo
            .stash_lines("f", &all, &hunks(&repo, "f"), None)
            .unwrap();
        assert_eq!(repo.git(&["show", "stash@{0}:f"]) + "\n", lines("a", "Z"));
        assert_eq!(repo.git(&["show", ":f"]) + "\n", lines("staged", "z"));
        assert_eq!(repo.read("f"), lines("staged", "z"));

        repo.write("f", lines("staged again", "z"));
        let error = repo
            .repo
            .stash_lines("f", &all, &hunks(&repo, "f"), None)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(repo.read("f"), lines("staged again", "z"));
    }

    #[test]
    fn handles_new_and_deleted_files() {
        let repo = TestRepo::new();
        repo.commit("old", "1\n2\n", "one");
        repo.write("new", "x\ny\n");
        let one = LineSelection::Lines(vec![(0, 0)]);
        repo.repo
            .stash_lines("new", &one, &hunks(&repo, "new"), None)
            .unwrap();
        assert_eq!(repo.read("new"), "y\n");
        assert_eq!(repo.git(&["show", "stash@{0}:new"]), "x");
        std::fs::remove_file(repo.path().join("old")).unwrap();
        let all = LineSelection::Hunks(vec![0]);
        repo.repo
            .stash_lines("old", &all, &hunks(&repo, "old"), None)
            .unwrap();
        assert_eq!(repo.read("old"), "1\n2\n");
        assert_eq!(repo.git(&["ls-tree", "--name-only", "stash@{0}"]), "");
        assert!(repo.repo.stash_lines("../x", &all, &[], None).is_err());
    }
}
