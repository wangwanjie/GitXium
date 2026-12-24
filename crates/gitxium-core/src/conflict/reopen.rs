//! Taking a decision about a conflicted file back while the operation is still going on.

use std::{collections::BTreeMap, fs};

use super::Stage;
use crate::{
    error::{ErrorCode, GitError, Result},
    index::clean_paths,
    journal::Raw,
    repo::Repository,
};

impl Repository {
    /// The sides Git remembers of conflicts that were resolved since the operation stopped, by path.
    fn remembered(&self) -> Result<BTreeMap<String, [Option<Stage>; 3]>> {
        let mut found: BTreeMap<String, [Option<Stage>; 3]> = BTreeMap::new();
        // Outside an operation these are left over from an earlier one
        if !self.ongoing_blocks() {
            return Ok(found);
        }
        let output = self
            .git()
            .args(["ls-files", "--resolve-undo", "--full-name", "-z"])
            .run()?
            .text();
        for record in output.split('\0') {
            let Some((head, path)) = record.split_once('\t') else {
                continue;
            };
            let fields: Vec<&str> = head.split(' ').collect();
            let [mode, oid, stage] = fields[..] else {
                continue;
            };
            let slot = stage.parse::<usize>().ok().and_then(|stage| stage.checked_sub(1));
            if let Some(slot) = slot.filter(|slot| *slot < 3) {
                found.entry(path.to_owned()).or_default()[slot] = Some(Stage {
                    mode: mode.to_owned(),
                    oid: oid.to_owned(),
                });
            }
        }
        // Git keeps the note for a file that is open again
        let open = self.git().args(["ls-files", "-u", "-z"]).run()?.text();
        for record in open.split('\0') {
            if let Some((_, path)) = record.split_once('\t') {
                found.remove(path);
            }
        }
        Ok(found)
    }

    /// Files whose conflicts were resolved and can be opened again.
    pub fn resolved_conflicts(&self) -> Result<Vec<String>> {
        Ok(self.remembered()?.into_keys().collect())
    }

    /// Makes a resolved file conflicted again, as Git first left it. The decision that is taken back stays in the
    /// journal and can be restored with undo.
    pub fn reopen_conflict(&self, path: &str) -> Result<()> {
        clean_paths(&[path.to_owned()])?;
        self.mutate("conflict.reopen", path, |git| {
            let stages = self.remembered()?.remove(path).ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("{path} has no resolved conflict"))
                    .with_hint("Conflicts can be reopened until the merge or rebase goes on.")
            })?;
            let is_file = |stage: &Option<Stage>| stage.as_ref().is_some_and(|stage| stage.mode != "160000");
            if stages.iter().any(is_file) {
                self.refuse_folder(&Raw::from(path))?;
            }
            // Mode 0 removes the decision, so that only the three sides are left
            let width = stages.iter().flatten().next().map_or(40, |stage| stage.oid.len());
            let mut entries = format!("0 {}\t{path}\0", "0".repeat(width));
            for (ix, stage) in stages.iter().enumerate() {
                if let Some(Stage { mode, oid }) = stage {
                    entries.push_str(&format!("{mode} {oid} {}\t{path}\0", ix + 1));
                }
            }
            git.clone()
                .args(["update-index", "-z", "--index-info"])
                .stdin(entries)
                .run()?;
            let [_, ours, theirs] = &stages;
            let checkout = |options: &[&str]| -> Result<()> {
                git.clone()
                    .args(["--literal-pathspecs", "checkout"])
                    .args(options)
                    .args(["--", path])
                    .run()?;
                Ok(())
            };
            match (is_file(ours), is_file(theirs)) {
                // Binary files and links cannot be merged; Git then leaves our version in place
                (true, true) => checkout(&["--merge"]).or_else(|_| checkout(&["--ours"])),
                (true, false) => checkout(&["--ours"]),
                (false, true) => checkout(&["--theirs"]),
                (false, false) => {
                    let full = self.root().join(path);
                    if fs::symlink_metadata(&full).is_ok_and(|file| !file.is_dir()) {
                        fs::remove_file(full)?;
                    }
                    Ok(())
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{conflict::Resolution, error::ErrorCode, integrate::MergeMode, testing::TestRepo};

    /// Two files both sides changed, one only our side kept, one only theirs kept, and a binary one.
    fn stopped() -> TestRepo {
        let repo = TestRepo::new();
        let put = |text: &str| {
            for name in ["目录/a", "b"] {
                repo.write(name, format!("1\n{text}\n3\n"));
            }
            repo.write("bin", format!("\0{text}"));
        };
        let commit = |message: &str| {
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-qm", message]);
        };
        put("base");
        repo.write("ours-kept", "1\n");
        repo.write("theirs-kept", "1\n");
        commit("base");
        repo.git(&["switch", "-qc", "topic"]);
        put("theirs");
        std::fs::remove_file(repo.path().join("ours-kept")).unwrap();
        repo.write("theirs-kept", "2\n");
        commit("theirs");
        repo.git(&["switch", "-q", "main"]);
        put("ours");
        repo.write("ours-kept", "2\n");
        std::fs::remove_file(repo.path().join("theirs-kept")).unwrap();
        commit("ours");
        repo.repo.merge("topic", MergeMode::Auto).unwrap_err();
        repo
    }

    #[test]
    fn every_kind_of_resolved_file_is_as_before_again() {
        let repo = stopped();
        let stages = repo.git(&["ls-files", "-u"]);
        let left = repo.read("目录/a");
        assert!(repo.repo.resolved_conflicts().unwrap().is_empty());
        let all = ["目录/a", "b", "bin", "ours-kept", "theirs-kept"];
        for (ix, path) in all.iter().enumerate() {
            let choice = [Resolution::Ours, Resolution::Theirs][ix % 2].clone();
            repo.repo.resolve_conflict(path, &choice).unwrap();
        }
        assert_eq!(repo.git(&["ls-files", "-u"]), "");
        assert_eq!(repo.repo.resolved_conflicts().unwrap().len(), all.len());
        for path in all {
            repo.repo.reopen_conflict(path).unwrap();
        }
        assert_eq!(repo.git(&["ls-files", "-u"]), stages);
        let again = repo.read("目录/a");
        assert_eq!(again.lines().count(), left.lines().count());
        assert!(again.contains("<<<<<<<") && again.contains("theirs"));
        assert_eq!(repo.read("ours-kept"), "2\n");
        assert_eq!(repo.read("theirs-kept"), "2\n");
        assert!(repo.repo.resolved_conflicts().unwrap().is_empty());
    }

    #[test]
    fn undo_brings_the_decision_back() {
        let repo = stopped();
        let mine = Resolution::Content("1\nmine\n3\n".into());
        repo.repo.resolve_conflict("b", &mine).unwrap();
        repo.write("untracked", "stays");
        repo.repo.reopen_conflict("b").unwrap();
        assert!(repo.repo.conflict("b").is_ok());
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("b"), "1\nmine\n3\n");
        assert_eq!(repo.git(&["show", ":b"]), "1\nmine\n3");
        repo.repo.redo().unwrap();
        assert!(repo.repo.conflict("b").is_ok());
        assert_eq!(repo.read("untracked"), "stays");
    }

    #[test]
    fn nothing_can_be_reopened_without_an_operation() {
        let repo = stopped();
        assert_eq!(
            repo.repo.reopen_conflict("b").unwrap_err().code,
            ErrorCode::NotFound
        );
        for path in ["目录/a", "b", "bin", "ours-kept", "theirs-kept"] {
            repo.repo.resolve_conflict(path, &Resolution::Ours).unwrap();
        }
        repo.repo.continue_ongoing().unwrap();
        assert!(repo.repo.resolved_conflicts().unwrap().is_empty());
        assert!(repo.repo.reopen_conflict("b").is_err());
    }
}
