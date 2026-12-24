//! Patches that carry whole commits, as `git format-patch` writes them: reading what is inside, and making commits
//! from them with `git am`.

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    integrate::OngoingKind,
    repo::Repository,
};

/// One commit in a patch file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PatchMail {
    pub author: String,
    pub email: String,
    pub subject: String,
}

/// Whether the text has messages and authors, and not only changes.
pub fn is_mailbox(patch: &[u8]) -> bool {
    let mut has_author = false;
    for line in patch.split(|byte| *byte == b'\n').take(200) {
        if line.starts_with(b"diff --git ") || line.starts_with(b"--- ") {
            return false;
        }
        has_author |= line.starts_with(b"From: ");
        if has_author && line.starts_with(b"Subject:") {
            return true;
        }
    }
    false
}

/// Files with Windows line endings have them inside the patch, too. They only have to go when the mail itself was
/// converted on its way.
fn keeps_carriage_returns(patch: &[u8]) -> bool {
    let first = patch.split(|byte| *byte == b'\n').next().unwrap_or_default();
    !first.ends_with(b"\r")
}

impl Repository {
    /// Author and subject of every commit in the file, in the order they would be applied.
    pub fn read_mailbox(&self, patch: &[u8]) -> Result<Vec<PatchMail>> {
        if !is_mailbox(patch) {
            return Err(GitError::invalid("the patch has no commits, only changes")
                .with_hint("Choose a file made by git format-patch."));
        }
        let folder = tempfile::Builder::new().prefix("gitxium-mail-").tempdir()?;
        self.git()
            .arg("mailsplit")
            .arg(format!("-o{}", folder.path().display()))
            .args(["-b", "--keep-cr"])
            .stdin(patch)
            .run()?;
        let mut files: Vec<_> = std::fs::read_dir(folder.path())?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .map(|file| file.path())
            .collect();
        files.sort();
        let mut mails = vec![];
        for file in files {
            let output = self
                .git()
                .args(["mailinfo", "-b", "--encoding=UTF-8"])
                .args([folder.path().join("message"), folder.path().join("patch")])
                .stdin(std::fs::read(&file)?)
                .run()?
                .text();
            let field = |name: &str| {
                output
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            };
            mails.push(PatchMail {
                author: field("Author:"),
                email: field("Email:"),
                subject: field("Subject:"),
            });
        }
        Ok(mails)
    }

    /// Makes a commit from each mail, with its author and message. With `three_way`, changes that no longer fit are
    /// merged; conflicts then stop the operation, which can be continued, skipped or aborted like a rebase. In all
    /// other cases either every commit is made or none.
    pub fn apply_mailbox(&self, patch: &[u8], three_way: bool) -> Result<()> {
        let mails = self.read_mailbox(patch)?;
        let target = match mails.as_slice() {
            [] => return Err(GitError::invalid("the patch file is empty")),
            [only] => only.subject.clone(),
            [first, rest @ ..] => format!("{} +{}", first.subject, rest.len()),
        };
        self.mutate("patch.am", &target, |git| {
            self.refuse_ongoing()?;
            self.refuse_uncovered(patch)?;
            let result = git
                .clone()
                .env("GIT_EDITOR", ":")
                .args(["am", "--quiet", "--keep-non-patch"])
                .arg(if three_way { "--3way" } else { "--no-3way" })
                .arg(if keeps_carriage_returns(patch) {
                    "--keep-cr"
                } else {
                    "--no-keep-cr"
                })
                .stdin(patch)
                .run();
            let Err(mut error) = result else {
                return Ok(());
            };
            let has_conflicts = !self.git().args(["ls-files", "-u"]).run()?.stdout.is_empty();
            if has_conflicts {
                error.code = ErrorCode::Conflict;
                error.hint = Some("Resolve the conflicts, then continue or abort.".into());
                return Err(error);
            }
            if self.ongoing_kind() == Some(OngoingKind::Mailbox) {
                // Nothing to resolve: going on would only fail again, or leave the commit out
                git.args(["am", "--abort"]).run()?;
                error.code = ErrorCode::Conflict;
                error.hint = Some(if three_way {
                    "Nothing was changed. This repository lacks the version the patch was made for.".into()
                } else {
                    "Nothing was changed. Try again with a three-way merge.".into()
                });
            }
            Err(error)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conflict::Resolution, patch::PatchSource, testing::TestRepo};

    /// Two commits by someone else on a branch, as one patch file. `main` is where they began.
    fn series() -> (TestRepo, Vec<u8>) {
        let repo = TestRepo::new();
        repo.commit("f", "1\r\n2\r\n3\r\n", "base");
        repo.git(&["switch", "-qc", "topic"]);
        repo.git(&["config", "user.name", "Someone Else"]);
        let one = repo.commit(
            "f",
            "1\r\n2 changed\r\n3\r\n",
            "[ui] 第一个 — with a long subject that has to be folded somewhere\n\nBody\n\nMore",
        );
        repo.write("bin", [0u8, 159, 3]);
        repo.git(&["add", "bin"]);
        repo.git(&["commit", "-qm", "Second"]);
        let two = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["config", "user.name", "测试者"]);
        repo.git(&["switch", "-q", "main"]);
        // The order chosen does not matter
        let source = PatchSource::Commits { ids: vec![two, one] };
        let patch = repo.repo.export_patch(&source).unwrap();
        (repo, patch)
    }

    #[test]
    fn commits_travel_with_author_and_message() {
        let (repo, patch) = series();
        let mails = repo.repo.read_mailbox(&patch).unwrap();
        assert_eq!(mails.len(), 2);
        assert!(mails[0].subject.contains("第一个") && mails[1].subject == "Second");
        assert_eq!(mails[0].author, "Someone Else");
        repo.write("untracked", "mine");
        let head = repo.git(&["rev-parse", "HEAD"]);
        repo.repo.apply_mailbox(&patch, false).unwrap();
        let log = |revision: &str| repo.git(&["log", "--format=%an|%ad|%B", "main~2..", "--", revision]);
        let theirs = repo.git(&["log", "--format=%an|%ad|%B", "topic~2..topic"]);
        assert_eq!(log("."), theirs);
        assert_eq!(
            repo.git(&["rev-parse", "main^{tree}"]),
            repo.git(&["rev-parse", "topic^{tree}"])
        );
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["status", "--porcelain"]), "?? untracked");
        repo.repo.redo().unwrap();
        assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "3");
    }

    #[test]
    fn what_does_not_fit_leaves_nothing_behind() {
        let (repo, patch) = series();
        let head = repo.commit("f", "other\r\n", "diverged");
        repo.write("g", "mine");
        let error = repo.repo.apply_mailbox(&patch, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["status", "--porcelain"]), "?? g");
        assert_eq!(repo.repo.ongoing_kind(), None);
    }

    #[test]
    fn a_three_way_merge_stops_and_can_go_on_or_be_aborted() {
        for finish in [true, false] {
            let (repo, patch) = series();
            let head = repo.commit("f", "1\r\n2 mine\r\n3\r\n", "diverged");
            let error = repo.repo.apply_mailbox(&patch, true).unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert!(repo.repo.conflict("f").is_ok());
            if finish {
                repo.repo.resolve_conflict("f", &Resolution::Theirs).unwrap();
                repo.repo.continue_ongoing().unwrap();
                assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "4");
                assert_eq!(repo.read("f"), "1\r\n2 changed\r\n3\r\n");
                repo.repo.undo().unwrap();
                repo.repo.undo().unwrap();
            }
            repo.repo.abort_ongoing().unwrap();
            assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
            assert_eq!(repo.git(&["status", "--porcelain"]), "");
        }
    }

    #[test]
    fn plain_changes_and_ignored_files_are_refused() {
        let (repo, patch) = series();
        assert!(!is_mailbox(b"diff --git a/f b/f\nFrom: x\nSubject: y\n"));
        assert!(!is_mailbox(b""));
        let error = repo
            .repo
            .apply_mailbox(b"diff --git a/f b/f\n", false)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        repo.commit(".gitignore", "bin\n", "ignore");
        repo.write("bin", "mine");
        assert!(repo.repo.apply_mailbox(&patch, true).is_err());
        assert_eq!(repo.read("bin"), "mine");
        assert_eq!(repo.repo.ongoing_kind(), None);
    }
}
