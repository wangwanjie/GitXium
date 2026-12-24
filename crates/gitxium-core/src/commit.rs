//! Committing and rewriting.

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

impl Repository {
    /// Commits the index and returns the new commit ID. With `amend` and an empty message, keeps the old message.
    pub fn commit(&self, message: &str, options: &CommitOptions) -> Result<Oid> {
        let keep_message = message.trim().is_empty();
        if keep_message && !options.amend {
            return Err(GitError::invalid("the commit message is empty")
                .with_hint("Describe what changed, then commit again."));
        }
        let action = if options.amend { "commit.amend" } else { "commit" };
        let subject = message.trim().lines().next().unwrap_or_default();
        self.mutate(action, subject, |git| {
            // `:` is git's own no-op editor and works on every platform
            let mut git = git.env("GIT_EDITOR", ":").arg("commit");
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
            let result = if keep_message {
                git.arg("--no-edit").run()
            } else {
                // Lines starting with `#` are content here, since no editor adds comments
                git.args(["--cleanup=whitespace", "-F", "-"]).stdin(message).run()
            };
            result.map_err(|error| self.explain_commit(error, options))?;
            Ok(self.git().args(["rev-parse", "HEAD"]).run()?.line())
        })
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
        let (name, email) = (name.trim(), email.trim());
        for value in [name, email] {
            if value.is_empty() || value.contains(['\n', '\0', '<', '>']) {
                return Err(GitError::invalid(format!("invalid name or email: {value:?}")));
            }
        }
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
