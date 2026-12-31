//! Solving a conflict only once: Git's `rerere` ("reuse recorded resolution") as a switch of the repository.
//!
//! Git notes a conflict when a merge or rebase stops at it, notes the solution when the operation goes on, and writes
//! that solution into the file when the same conflict comes back. Such a file stays conflicted in the index until
//! somebody accepts it, so nothing is taken over without being seen.
//!
//! What undo does with this: the memory lies in `rr-cache` in the Git directory, which snapshots leave out on purpose.
//! Undoing a merge brings branches, index, files and the list of open conflicts (`MERGE_RR`) back, but keeps what was
//! learned from it, so that merging again does not ask again. A solution is learned only when the operation goes on;
//! taking back a decision before that leaves nothing behind. One that was forgotten does not come back with undo, but
//! the file it had written does, and it is learned again if it is kept that time.

use std::{collections::BTreeSet, fs, path::PathBuf};

use super::{Stage, Stages};
use crate::{
    error::{ErrorCode, GitError, Result},
    index::clean_paths,
    journal::{Raw, copy_index, nul_split},
    repo::Repository,
    runner::Git,
};

/// A folder in which the conflicts are as Git first wrote them, whatever was done to the files since.
struct Desk {
    dir: tempfile::TempDir,
    git_dir: PathBuf,
}

impl Desk {
    fn files(&self) -> PathBuf {
        self.dir.path().join("files")
    }

    fn own_git_dir(&self) -> PathBuf {
        self.dir.path().join("git")
    }

    /// With the list of open conflicts of the repository itself.
    fn git(&self) -> Git {
        Git::at(self.files())
            .writes()
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", self.files())
            .env("GIT_INDEX_FILE", self.dir.path().join("index"))
            .args(["-c", "core.splitIndex=false"])
            // Checking files out would run `post-checkout`, and looking at a conflict must not run anything
            .arg("-c")
            .arg(format!(
                "core.hooksPath={}",
                self.dir.path().join("no-hooks").display()
            ))
    }

    /// With an empty list of its own, but the same memory.
    fn own_git(&self) -> Git {
        self.git().env("GIT_DIR", self.own_git_dir())
    }
}

/// Git remembers how two texts were put together, and nothing else.
fn is_rememberable([_, ours, theirs]: &Stages) -> bool {
    let is_file = |stage: &Option<Stage>| stage.as_ref().is_some_and(|stage| stage.mode.starts_with("100"));
    is_file(ours) && is_file(theirs)
}

impl Repository {
    /// Whether Git remembers how conflicts are resolved in this repository.
    pub fn remembers_conflicts(&self) -> Result<bool> {
        let output = self
            .git()
            .args(["config", "--type=bool", "--get", "rerere.enabled"])
            .output()?;
        Ok(match output.code {
            0 => output.line() == "true",
            // Without a setting, Git goes by whether the folder is there
            _ => self.common_dir().join("rr-cache").is_dir(),
        })
    }

    /// Switches the memory for this repository. Conflicts that are open now are included.
    pub fn remember_conflicts(&self, on: bool) -> Result<()> {
        if self.remembers_conflicts()? == on {
            return Ok(());
        }
        self.mutate(
            if on {
                "conflict.remember"
            } else {
                "conflict.ignore"
            },
            "",
            |git| {
                // Written out when off as well, because the folder with the memory stays and would switch it on again
                let value = if on { "true" } else { "false" };
                git.args(["config", "--local", "rerere.enabled", value]).run()?;
                if on {
                    self.note_conflicts()?;
                }
                Ok(())
            },
        )
    }

    /// Lets Git take note of all conflicts of the operation in progress, resolved or not.
    fn note_conflicts(&self) -> Result<()> {
        let mut found: Vec<(String, Stages)> = self.remembered()?.into_iter().collect();
        let open = self.git().args(["ls-files", "-u", "-z"]).run()?;
        let paths: BTreeSet<String> = nul_split(&open.stdout)
            .filter_map(|record| record.text().split_once('\t').map(|(_, path)| path.to_owned()))
            .collect();
        for path in paths {
            let stages = self.stages(&path)?;
            found.push((path, stages));
        }
        if let Some(desk) = self.desk(&found)? {
            desk.git().arg("rerere").run()?;
        }
        Ok(())
    }

    /// Runs right before an operation goes on, which is when Git learns. Makes sure that it learns what was decided
    /// here, also where the memory was switched on later, or where it offered something else that was not taken.
    ///
    /// Failing to remember is no reason to stop a merge.
    pub(crate) fn learn_resolutions(&self) {
        // The folder is there as soon as Git has noted a conflict. Asked first, because this runs at every commit
        if self.common_dir().join("rr-cache").is_dir()
            && self.ongoing_blocks()
            && matches!(self.remembers_conflicts(), Ok(true))
        {
            let _ = self.learn();
        }
    }

    fn learn(&self) -> Result<()> {
        let resolved: Vec<(String, Stages)> = self.remembered()?.into_iter().collect();
        let Some(desk) = self.desk(&resolved)? else {
            return Ok(());
        };
        desk.git().arg("rerere").run()?;
        let waiting = self.noted_conflicts();
        for (path, stages) in &resolved {
            if !is_rememberable(stages) || waiting.contains(path) {
                continue;
            }
            // Git wrote what it remembers, so it takes this conflict for settled
            let remembered = fs::read(desk.files().join(path)).ok();
            let chosen = fs::read(self.root().join(path)).ok();
            if chosen.is_some() && chosen != remembered {
                self.forget(path)?;
            }
        }
        Ok(())
    }

    /// Conflicts Git waits for a solution of.
    fn noted_conflicts(&self) -> BTreeSet<String> {
        let data = fs::read(self.git_dir().join("MERGE_RR")).unwrap_or_default();
        nul_split(&data)
            .filter_map(|record| record.text().split_once('\t').map(|(_, path)| path.to_owned()))
            .collect()
    }

    /// Whether the text on disk is what Git remembered for this conflict. `text` is known to be without conflicts.
    pub(super) fn is_from_memory(&self, path: &str, stages: &Stages, text: &str) -> Result<bool> {
        if !is_rememberable(stages)
            || !self.common_dir().join("rr-cache").is_dir()
            || self.noted_conflicts().contains(path)
            || !self.remembers_conflicts()?
        {
            return Ok(false);
        }
        let Some(desk) = self.desk(&[(path.to_owned(), stages.clone())])? else {
            return Ok(false);
        };
        let dir = desk.own_git_dir();
        fs::create_dir(&dir)?;
        fs::copy(self.git_dir().join("HEAD"), dir.join("HEAD"))?;
        let mut common = self.common_dir().as_os_str().as_encoded_bytes().to_vec();
        common.push(b'\n');
        fs::write(dir.join("commondir"), common)?;
        desk.own_git().arg("rerere").run()?;
        let written = fs::read(desk.files().join(path))?;
        // Takes back the note of a conflict that turned out to be unknown
        desk.own_git().args(["rerere", "clear"]).run()?;
        Ok(written == text.as_bytes())
    }

    /// Drops the solution Git remembers and makes the file conflicted again, as it was before Git filled it in. What is
    /// decided then is remembered instead. Refused when the file is no longer as `expected`, see `conflict_version`.
    pub fn forget_resolution(&self, path: &str, expected: Option<&str>) -> Result<()> {
        clean_paths(&[path.to_owned()])?;
        self.mutate("conflict.forget", path, |git| {
            let stages = match self.stages(path) {
                Ok(stages) => {
                    if let Some(expected) = expected
                        && self.conflict_version(path)? != expected
                    {
                        return Err(GitError::stale(format!("the conflicted file {path}")));
                    }
                    stages
                }
                Err(error) => self.remembered()?.remove(path).ok_or(error)?,
            };
            self.forget(path)?;
            self.restore_conflict(&git, path, &stages)
        })
    }

    fn forget(&self, path: &str) -> Result<()> {
        self.git()
            .writes()
            .args(["--literal-pathspecs", "rerere", "forget", "--", path])
            .run()?;
        // Git only complains when there was nothing to forget
        if self.noted_conflicts().contains(path) {
            return Ok(());
        }
        Err(GitError::new(
            ErrorCode::NotFound,
            format!("no remembered resolution for {path}"),
        )
        .with_hint("Resolve the file by hand, or take one side as a whole."))
    }

    /// `None` when Git could not remember any of the conflicts anyway.
    fn desk(&self, conflicts: &[(String, Stages)]) -> Result<Option<Desk>> {
        let conflicts: Vec<_> = conflicts
            .iter()
            .filter(|(_, stages)| is_rememberable(stages))
            .collect();
        if conflicts.is_empty() {
            return Ok(None);
        }
        let desk = Desk {
            dir: tempfile::Builder::new().prefix("gitxium-").tempdir()?,
            git_dir: self.git_dir().to_owned(),
        };
        fs::create_dir(desk.files())?;
        // The rest of the index holds the attributes, which decide about line endings
        copy_index(&self.git_dir().join("index"), &desk.dir.path().join("index"))?;
        let mut entries = String::new();
        let mut paths = Vec::new();
        for (path, stages) in conflicts {
            entries.push_str(&unmerged_entries(path, stages));
            paths.push(Raw::from(path.as_str()));
        }
        desk.git()
            .args(["update-index", "-z", "--index-info"])
            .stdin(entries)
            .run()?;
        // Exits with an error for binary files, after it wrote all the others
        desk.git()
            .args(["--literal-pathspecs", "checkout", "--merge"])
            .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
            .stdin(crate::journal::nul_joined(&paths))
            .output()?;
        Ok(Some(desk))
    }
}

/// Input for `update-index` that leaves only the three sides of a file.
pub(super) fn unmerged_entries(path: &str, stages: &Stages) -> String {
    // Mode 0 removes the decision
    let width = stages.iter().flatten().next().map_or(40, |stage| stage.oid.len());
    let mut entries = format!("0 {}\t{path}\0", "0".repeat(width));
    for (ix, stage) in stages.iter().enumerate() {
        if let Some(Stage { mode, oid }) = stage {
            entries.push_str(&format!("{mode} {oid} {}\t{path}\0", ix + 1));
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        conflict::{OnDisk, Resolution},
        integrate::MergeMode,
        testing::TestRepo,
    };

    const PATH: &str = "目录/f [1]";

    /// `main` and `topic` change the same line; `other` is a second file with a conflict.
    fn diverged() -> TestRepo {
        let repo = TestRepo::new();
        let put = |text: &str| {
            for name in [PATH, "other"] {
                repo.write(name, format!("1\n{text} {name}\n3\n"));
            }
            repo.write("bin", format!("\0{text}"));
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-qm", text]);
        };
        put("base");
        repo.git(&["switch", "-qc", "topic"]);
        put("theirs");
        repo.git(&["switch", "-q", "main"]);
        put("ours");
        repo
    }

    fn merge(repo: &TestRepo) {
        let error = repo.repo.merge("topic", MergeMode::Auto).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict, "{error:?}");
    }

    /// Takes back that the merge went on, and then the merge itself.
    fn undo_merge(repo: &TestRepo) {
        repo.repo.undo().unwrap();
        repo.repo.abort_ongoing().unwrap();
    }

    fn resolve(repo: &TestRepo, text: &str) {
        repo.repo
            .resolve_conflict(PATH, &Resolution::Content(text.into()))
            .unwrap();
        for path in ["other", "bin"] {
            if repo.repo.conflict(path).is_ok() {
                repo.repo.resolve_conflict(path, &Resolution::Ours).unwrap();
            }
        }
    }

    fn remembered(repo: &TestRepo) -> bool {
        repo.repo.conflict_details(PATH).unwrap().remembered
    }

    #[test]
    fn nothing_is_remembered_until_somebody_asks_for_it() {
        let repo = diverged();
        assert!(!repo.repo.remembers_conflicts().unwrap());
        merge(&repo);
        resolve(&repo, "mine\n");
        repo.repo.continue_ongoing().unwrap();
        assert!(!repo.path().join(".git/rr-cache").exists());
    }

    #[cfg(unix)]
    #[test]
    fn looking_at_a_remembered_conflict_runs_no_hook() {
        let repo = diverged();
        repo.repo.remember_conflicts(true).unwrap();
        merge(&repo);
        resolve(&repo, "mine\n");
        repo.repo.continue_ongoing().unwrap();
        repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
        merge(&repo);
        let mark = repo.sibling("hook-ran");
        crate::testing::write_script(
            &repo.path().join(".git/hooks/post-checkout"),
            &format!("touch '{}'", mark.display()),
        );
        assert!(remembered(&repo));
        assert!(!mark.exists());
    }

    #[test]
    fn a_solution_comes_back_and_waits_to_be_accepted() {
        let repo = diverged();
        repo.repo.remember_conflicts(true).unwrap();
        merge(&repo);
        assert!(!remembered(&repo));
        resolve(&repo, "1\nmine\n3\n");
        repo.repo.continue_ongoing().unwrap();
        // Undoing the merge step by step keeps what was learned
        repo.repo.undo().unwrap();
        while repo.repo.ongoing_blocks() {
            repo.repo.undo().unwrap();
        }
        // A setting of the user that would accept without a word
        repo.git(&["config", "rerere.autoUpdate", "true"]);
        merge(&repo);
        assert!(remembered(&repo));
        let details = repo.repo.conflict_details(PATH).unwrap();
        assert_eq!(details.on_disk, OnDisk::Changed(Some("1\nmine\n3\n".into())));
        // Edited by hand it is no longer what Git remembered, and looking leaves no traces
        let notes = || repo.git(&["rerere", "status"]);
        let before = notes();
        repo.write(PATH, "1\nedited\n3\n");
        assert!(!remembered(&repo));
        assert_eq!(notes(), before);
        repo.write(PATH, "1\nmine\n3\n");
        assert!(remembered(&repo));
        resolve(&repo, "1\nmine\n3\n");
        repo.repo.continue_ongoing().unwrap();
        assert_eq!(repo.read(PATH), "1\nmine\n3\n");
    }

    #[test]
    fn a_wrong_solution_is_forgotten_and_the_next_one_remembered() {
        let repo = diverged();
        repo.repo.remember_conflicts(true).unwrap();
        merge(&repo);
        resolve(&repo, "1\nwrong\n3\n");
        repo.repo.continue_ongoing().unwrap();
        undo_merge(&repo);
        merge(&repo);
        assert!(repo.repo.forget_resolution(PATH, Some("stale")).is_err());
        assert_eq!(repo.read(PATH), "1\nwrong\n3\n");
        let version = repo.repo.conflict_version(PATH).unwrap();
        repo.repo.forget_resolution(PATH, Some(&version)).unwrap();
        assert!(repo.read(PATH).contains("<<<<<<<"));
        assert!(!remembered(&repo));
        // The file comes back, so nothing that was visible is lost
        repo.repo.undo().unwrap();
        assert_eq!(repo.read(PATH), "1\nwrong\n3\n");
        repo.repo.redo().unwrap();
        resolve(&repo, "1\nright\n3\n");
        repo.repo.continue_ongoing().unwrap();
        undo_merge(&repo);
        merge(&repo);
        assert_eq!(repo.read(PATH), "1\nright\n3\n");
        // Nothing is known about a file that takes a side as a whole
        assert!(repo.repo.forget_resolution("bin", None).is_err());
    }

    #[test]
    fn another_decision_replaces_the_remembered_one() {
        let repo = diverged();
        repo.repo.remember_conflicts(true).unwrap();
        merge(&repo);
        resolve(&repo, "1\nfirst\n3\n");
        repo.repo.continue_ongoing().unwrap();
        undo_merge(&repo);
        merge(&repo);
        // Saved without a word about the offered one, once with a commit of its own
        resolve(&repo, "1\nsecond\n3\n");
        repo.repo.commit("merged", &Default::default()).unwrap();
        undo_merge(&repo);
        merge(&repo);
        assert_eq!(repo.read(PATH), "1\nsecond\n3\n");
    }

    #[test]
    fn switching_it_on_in_the_middle_covers_what_is_decided_already() {
        let repo = diverged();
        merge(&repo);
        repo.repo
            .resolve_conflict(PATH, &Resolution::Content("1\nmine\n3\n".into()))
            .unwrap();
        repo.repo.remember_conflicts(true).unwrap();
        assert_eq!(repo.read(PATH), "1\nmine\n3\n");
        assert!(repo.read("other").contains("<<<<<<<"));
        for path in ["other", "bin"] {
            repo.repo.resolve_conflict(path, &Resolution::Ours).unwrap();
        }
        // Finished in a terminal
        repo.git(&["commit", "-q", "--no-edit"]);
        repo.git(&["reset", "-q", "--hard", "HEAD~"]);
        merge(&repo);
        assert!(remembered(&repo));
        assert!(repo.repo.conflict_details("other").unwrap().remembered);
        assert!(!repo.repo.conflict_details("bin").unwrap().remembered);
        repo.repo.abort_ongoing().unwrap();

        repo.repo.remember_conflicts(false).unwrap();
        merge(&repo);
        assert!(!remembered(&repo) && repo.read(PATH).contains("<<<<<<<"));
        repo.repo.abort_ongoing().unwrap();
        repo.repo.remember_conflicts(true).unwrap();
        merge(&repo);
        assert!(remembered(&repo));
    }

    #[test]
    fn a_rebase_meets_the_same_conflict_only_once() {
        let repo = diverged();
        repo.repo.remember_conflicts(true).unwrap();
        let start = repo.git(&["rev-parse", "HEAD"]);
        assert!(repo.repo.rebase("topic").is_err());
        resolve(&repo, "1\nmine\n3\n");
        repo.repo.continue_ongoing().unwrap();
        repo.repo.undo().unwrap();
        assert!(repo.repo.ongoing_blocks(), "back in the middle of the rebase");
        repo.repo.abort_ongoing().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), start);
        assert!(repo.repo.rebase("topic").is_err());
        assert!(remembered(&repo));
        // Taken back after it was resolved, it is as open as in the beginning
        resolve(&repo, "1\nmine\n3\n");
        repo.repo.forget_resolution(PATH, None).unwrap();
        assert!(repo.repo.conflict(PATH).is_ok() && repo.read(PATH).contains("<<<<<<<"));
        repo.repo.undo().unwrap();
        assert!(repo.repo.conflict(PATH).is_err());
        repo.repo.continue_ongoing().unwrap();
    }
}
