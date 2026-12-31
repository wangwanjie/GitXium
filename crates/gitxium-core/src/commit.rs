//! Committing and rewriting.

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
    runner::Git,
    signing::Sign,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetMode {
    /// Only move the branch; keep the index and worktree.
    Soft,
    /// Move the branch and reset the index.
    Mixed,
    /// Reset everything.
    Hard,
}

#[derive(Debug, Clone, Default)]
pub struct CommitOptions {
    pub amend: bool,
    pub allow_empty: bool,
    pub sign_off: bool,
    pub skip_hooks: bool,
    /// Someone else wrote it; whoever commits stays the committer.
    pub author: Option<Author>,
    pub sign: Sign,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub name: String,
    pub email: String,
}

impl Author {
    /// Reads `Name <email>`.
    pub fn parse(text: &str) -> Result<Self> {
        let invalid = || {
            GitError::invalid(format!("not an author: {text:?}"))
                .with_hint("Write it as: Name <name@example.com>")
        };
        let (name, rest) = text.trim().split_once('<').ok_or_else(invalid)?;
        let author = Self {
            name: name.trim().to_owned(),
            email: rest.strip_suffix('>').ok_or_else(invalid)?.trim().to_owned(),
        };
        author.check().map_err(|_| invalid())?;
        Ok(author)
    }

    fn check(&self) -> Result<()> {
        for value in [&self.name, &self.email] {
            if value.trim().is_empty() || value.contains(['\n', '\0', '<', '>']) {
                return Err(GitError::invalid(format!("invalid name or email: {value:?}")));
            }
        }
        Ok(())
    }
}

impl CommitOptions {
    /// How the journal names the commit. Only an amended commit can keep its message.
    pub(crate) fn journal_entry<'a>(&self, message: &'a str) -> Result<(&'static str, &'a str)> {
        let message = message.trim();
        if message.is_empty() && !self.amend {
            return Err(GitError::invalid("the commit message is empty")
                .with_hint("Describe what changed, then commit again."));
        }
        let action = if self.amend { "commit.amend" } else { "commit" };
        Ok((action, message.lines().next().unwrap_or_default()))
    }
}

impl Repository {
    /// Commits the index and returns the new commit ID. With `amend` and an empty message, keeps the old message.
    pub fn commit(&self, message: &str, options: &CommitOptions) -> Result<Oid> {
        let (action, subject) = options.journal_entry(message)?;
        self.mutate(action, subject, |git| self.run_commit(git, message, options))
    }

    /// `git` decides which index is committed.
    pub(crate) fn run_commit(&self, git: Git, message: &str, options: &CommitOptions) -> Result<Oid> {
        self.learn_resolutions();
        // `:` is git's own no-op editor and works on every platform
        let (git, signing) = options.sign.apply(git.env("GIT_EDITOR", ":"));
        let mut git = git.arg("commit").args(signing);
        if let Some(author) = &options.author {
            author.check()?;
            git = git.arg(format!("--author={} <{}>", author.name, author.email));
        }
        for (enabled, option) in [
            (options.amend, "--amend"),
            (options.allow_empty, "--allow-empty"),
            (options.sign_off, "--signoff"),
            (options.skip_hooks, "--no-verify"),
        ] {
            if enabled {
                git = git.arg(option);
            }
        }
        let result = if message.trim().is_empty() {
            git.arg("--no-edit").run()
        } else {
            // Lines starting with `#` are content here, since no editor adds comments
            git.args(["--cleanup=whitespace", "-F", "-"]).stdin(message).run()
        };
        result.map_err(|error| self.explain_commit(error, options))?;
        Ok(self.git().args(["rev-parse", "HEAD"]).run()?.line())
    }

    /// A rejecting hook leaves no trace in git's own output, so its presence is the only clue.
    fn explain_commit(&self, mut error: GitError, options: &CommitOptions) -> GitError {
        if error.message.contains("nothing added to commit") {
            error.code = ErrorCode::NothingToCommit;
            error.hint = Some("Stage at least one change first.".into());
            return error;
        }
        if error.code != ErrorCode::CommandFailed || options.skip_hooks {
            return error;
        }
        let hooks = ["pre-commit", "commit-msg", "prepare-commit-msg"]
            .iter()
            .any(|name| {
                self.git()
                    .args([
                        "rev-parse",
                        "--path-format=absolute",
                        "--git-path",
                        &format!("hooks/{name}"),
                    ])
                    .run()
                    .is_ok_and(|output| std::path::Path::new(&output.line()).is_file())
            });
        if hooks {
            error.code = ErrorCode::HookFailed;
            error.hint = Some("A repository hook rejected the commit. Read its output for details.".into());
        }
        error
    }

    /// Moves the current branch to the given commit.
    pub fn reset(&self, revision: &str, mode: ResetMode) -> Result<()> {
        let target = self.resolve(revision)?;
        if mode == ResetMode::Hard {
            self.guard_ignored(&target)?;
        }
        self.mutate("reset", revision, |git| {
            let option = match mode {
                ResetMode::Soft => "--soft",
                ResetMode::Mixed => "--mixed",
                ResetMode::Hard => {
                    self.refuse_unsaveable_changes()?;
                    "--hard"
                }
            };
            git.args(["reset", "-q", option, &target, "--"]).run()?;
            Ok(())
        })
    }

    /// "Back to this version": makes the worktree and index match that version without changing history; the user then commits.
    /// Untracked files stay unless the version contains the same path.
    pub fn restore_version(&self, revision: &str) -> Result<()> {
        let target = self.resolve(revision)?;
        self.guard_ignored(&target)?;
        self.mutate("restore_version", revision, |git| {
            if self.ongoing_kind().is_some() {
                // The next commit would otherwise become a merge with unrelated content
                return Err(GitError::new(
                    ErrorCode::Conflict,
                    "a merge, rebase or similar operation is still in progress",
                )
                .with_hint("Continue or abort it first."));
            }
            self.refuse_unsaveable_changes()?;
            git.args(["read-tree", "--reset", "-u", &target]).run()?;
            Ok(())
        })
    }

    /// Reads `(user.name, user.email)`.
    pub fn identity(&self) -> Result<(Option<String>, Option<String>)> {
        let read = |key: &str| -> Result<Option<String>> {
            let output = self.git().args(["config", "--get", key]).output()?;
            Ok((output.code == 0)
                .then(|| output.line())
                .filter(|value| !value.is_empty()))
        };
        Ok((read("user.name")?, read("user.email")?))
    }

    /// Sets the commit identity. The global setting lies outside the repository, so undo does not cover it.
    pub fn set_identity(&self, name: &str, email: &str, global: bool) -> Result<()> {
        let (name, email) = check_person(name, email)?;
        let write = |scope: &str| -> Result<()> {
            for (key, value) in [("user.name", name), ("user.email", email)] {
                self.git()
                    .writes()
                    .args(["config", scope, "--replace-all", key, value])
                    .run()?;
            }
            Ok(())
        };
        if global {
            write("--global")
        } else {
            self.mutate("identity.set", &format!("{name} <{email}>"), |_| write("--local"))
        }
    }
}

/// Name and email without blanks around them, if Git can store them in a commit.
pub(crate) fn check_person<'a>(name: &'a str, email: &'a str) -> Result<(&'a str, &'a str)> {
    let (name, email) = (name.trim(), email.trim());
    for value in [name, email] {
        if value.is_empty() || value.contains(['\n', '\0', '<', '>']) {
            return Err(GitError::invalid(format!("invalid name or email: {value:?}")));
        }
    }
    Ok((name, email))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn plain() -> CommitOptions {
        CommitOptions::default()
    }

    #[test]
    fn refuses_to_guess_an_identity() {
        let repo = TestRepo::new();
        repo.write("a.txt", "one\n");
        repo.git(&["add", "a.txt"]);
        // Empty values shadow whatever the machine has configured globally
        repo.git(&["config", "user.name", ""]);
        repo.git(&["config", "user.email", ""]);
        let error = repo.repo.commit("first", &CommitOptions::default()).unwrap_err();
        assert_eq!(error.code, ErrorCode::IdentityMissing, "{error}");
        assert!(
            repo.repo
                .git()
                .args(["rev-parse", "--verify", "-q", "HEAD"])
                .run()
                .is_err()
        );
        // Snapshots do not depend on the user's identity
        repo.repo.checkpoint("without identity").unwrap();
    }

    #[test]
    fn keeps_the_message_verbatim() {
        let repo = TestRepo::new();
        repo.write("a", "a");
        repo.repo.stage(&[]).unwrap();
        let id = repo
            .repo
            .commit("标题\n\n# not a comment\n正文", &plain())
            .unwrap();
        assert_eq!(id, repo.git(&["rev-parse", "HEAD"]));
        assert_eq!(
            repo.git(&["log", "-1", "--format=%B"]).trim(),
            "标题\n\n# not a comment\n正文"
        );
        let options = CommitOptions {
            amend: true,
            sign_off: true,
            ..plain()
        };
        repo.repo.commit("", &options).unwrap();
        let message = repo.git(&["log", "-1", "--format=%B"]);
        assert!(
            message.starts_with("标题") && message.contains("Signed-off-by: 测试者"),
            "{message}"
        );
        assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "1");
    }

    #[test]
    fn someone_else_can_be_the_author() {
        let repo = TestRepo::new();
        repo.write("a", "a");
        repo.git(&["add", "a"]);
        let mut options = CommitOptions {
            author: Some(Author::parse(" 名 字  <a@b.c> ").unwrap()),
            ..plain()
        };
        repo.repo.commit("one", &options).unwrap();
        assert_eq!(
            repo.git(&["log", "-1", "--format=%an|%ae|%cn"]),
            "名 字|a@b.c|测试者"
        );
        for text in ["", "name", "<a@b>", "name <>", "a <b> <c>", "a\nb <c@d>"] {
            assert!(Author::parse(text).is_err(), "{text:?}");
        }
        options.author = Some(Author {
            name: "a\nb".into(),
            email: "x".into(),
        });
        options.allow_empty = true;
        assert!(repo.repo.commit("two", &options).is_err());
        assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "1");
    }

    #[test]
    fn explains_why_nothing_was_committed() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let code = |message: &str| repo.repo.commit(message, &plain()).unwrap_err().code;
        assert_eq!(code("x"), ErrorCode::NothingToCommit);
        repo.write("a", "b");
        assert_eq!(code("x"), ErrorCode::NothingToCommit);
        repo.git(&["restore", "a"]);
        repo.write("new", "b");
        assert_eq!(code("x"), ErrorCode::NothingToCommit);
        assert_eq!(code("  \n"), ErrorCode::InvalidArgument);
        let options = CommitOptions {
            allow_empty: true,
            ..plain()
        };
        repo.repo.commit("empty", &options).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn reports_and_skips_hooks() {
        use std::os::unix::fs::PermissionsExt;
        let repo = TestRepo::new();
        repo.write(
            ".git/hooks/pre-commit",
            "#!/bin/sh\necho 'lint failed' >&2\nexit 1\n",
        );
        let hook = repo.path().join(".git/hooks/pre-commit");
        std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        repo.write("a", "a");
        repo.repo.stage(&[]).unwrap();
        let error = repo.repo.commit("x", &plain()).unwrap_err();
        assert_eq!(error.code, ErrorCode::HookFailed);
        assert!(error.message.contains("lint failed"));
        let options = CommitOptions {
            skip_hooks: true,
            ..plain()
        };
        repo.repo.commit("x", &options).unwrap();
    }

    #[test]
    fn restores_an_old_version_without_rewriting_history() {
        let repo = TestRepo::new();
        repo.commit("a", "old", "one");
        repo.commit("b", "b", "two");
        repo.write("a", "edited");
        repo.write("untracked", "stays");
        repo.repo.restore_version("HEAD~1").unwrap();
        assert_eq!(repo.read("a"), "old");
        assert!(!repo.path().join("b").exists());
        assert_eq!(repo.read("untracked"), "stays");
        assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "2");
        assert_eq!(repo.git(&["diff", "--cached", "--name-status"]), "D\tb");
        for revision in ["--hard", "", "missing"] {
            assert!(repo.repo.restore_version(revision).is_err());
        }
    }

    #[test]
    fn reads_and_writes_the_identity() {
        let repo = TestRepo::new();
        repo.repo.set_identity(" 名字 ", "a@example.com", false).unwrap();
        let expected = (Some("名字".to_owned()), Some("a@example.com".to_owned()));
        assert_eq!(repo.repo.identity().unwrap(), expected);
        assert!(repo.repo.set_identity("", "a@example.com", false).is_err());
        assert!(repo.repo.set_identity("a\nb", "a@example.com", false).is_err());
    }
}
