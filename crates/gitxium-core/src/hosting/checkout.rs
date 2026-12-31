//! Getting a pull request into the repository.

use base64::{Engine as _, prelude::BASE64_STANDARD};

use super::{Account, Platform, Token};
use crate::{
    error::{ErrorCode, GitError, Result},
    remote::{OnProgress, run_network},
    repo::Repository,
    runner::{Cancel, Git},
};

/// Lets one git command sign in to one address with the token of an account.
///
/// It travels in the environment: arguments show up in process lists and error messages, and a file could stay behind.
/// Git before 2.31 ignores it and asks its credential helper as always.
#[derive(Debug, Clone)]
pub struct GitLogin {
    base: String,
    user: String,
    token: Token,
}

impl GitLogin {
    pub fn new(account: &Account, token: Token) -> Self {
        let user = match account.platform {
            Platform::GitHub => "x-access-token".to_owned(),
            Platform::GitLab => "oauth2".to_owned(),
            _ => account.login.clone(),
        };
        Self {
            base: account.base.clone(),
            user,
            token,
        }
    }

    pub(crate) fn apply(&self, git: Git) -> Git {
        let known = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|count| count.parse::<usize>().ok())
            .unwrap_or(0);
        let login = BASE64_STANDARD.encode(format!("{}:{}", self.user, self.token.reveal()));
        let mut settings = vec![
            (
                format!("http.{}/.extraHeader", self.base),
                format!("Authorization: Basic {login}"),
            ),
            // The header must not follow to another address
            (format!("http.{}/.followRedirects", self.base), "false".to_owned()),
        ];
        if crate::ai::is_loopback(&self.base) {
            // A server on this computer may use plain HTTP, and a proxy would read the token along the way
            settings.push((format!("http.{}/.proxy", self.base), String::new()));
        }
        let mut git = git.env("GIT_CONFIG_COUNT", (known + settings.len()).to_string());
        for (index, (key, value)) in settings.into_iter().enumerate() {
            git = git
                .env(format!("GIT_CONFIG_KEY_{}", known + index), key)
                .env(format!("GIT_CONFIG_VALUE_{}", known + index), value);
        }
        git
    }
}

/// Which pull request to get, as it was shown.
#[derive(Debug, Clone)]
pub struct PullCheckout {
    pub remote: String,
    pub platform: Platform,
    pub number: u64,
    /// The commit that was looked at.
    pub head: String,
    /// The branch on the remote when it is in the same project; the local branch then follows it.
    pub source_branch: Option<String>,
    /// Name of the local branch.
    pub branch: String,
}

impl Repository {
    /// Downloads a pull request and switches to a local branch with it. A branch that is already there only moves
    /// forward, never away from commits of its own.
    pub fn check_out_pull(
        &self,
        pull: &PullCheckout,
        login: Option<&GitLogin>,
        cancel: &Cancel,
        on_progress: OnProgress<'_>,
    ) -> Result<()> {
        self.check_remote(&pull.remote)?;
        self.check_ref_name("refs/heads/", &pull.branch)?;
        if !super::address::is_commit(&pull.head) {
            return Err(GitError::invalid("the commit of the pull request is not known"));
        }
        let wanted = match &pull.source_branch {
            Some(branch) => {
                self.check_ref_name("refs/heads/", branch)?;
                format!("refs/heads/{branch}")
            }
            None => pull.platform.pull_ref(pull.number).ok_or_else(|| {
                GitError::invalid(format!(
                    "{} does not publish pull requests as refs",
                    pull.platform.name()
                ))
                .with_hint("Open the page and fetch the branch from the other repository.")
            })?,
        };
        let target = format!("#{} {}", pull.number, pull.branch);
        self.mutate("pull.checkout", &target, |git| {
            let fetch = git
                .clone()
                .args(["fetch", "--progress", "--no-tags", "--", &pull.remote, &wanted]);
            let fetch = match login {
                Some(login) => login.apply(fetch),
                None => fetch,
            };
            run_network(fetch, cancel, on_progress)?;
            if self.resolve("FETCH_HEAD")? != pull.head {
                return Err(GitError::new(
                    ErrorCode::StalePlan,
                    format!("#{} has other commits than those shown", pull.number),
                )
                .with_hint("Load the pull request again, then check it out."));
            }
            let overwrite = self.guard_ignored(&pull.head)?;
            let local = format!("refs/heads/{}", pull.branch);
            let exists = self
                .git()
                .args(["show-ref", "--verify", "--quiet", &local])
                .output()?
                .code
                == 0;
            if exists {
                let ancestor = self
                    .git()
                    .args(["merge-base", "--is-ancestor", &local, &pull.head])
                    .output()?;
                if ancestor.code != 0 {
                    return Err(GitError::new(
                        ErrorCode::AlreadyExists,
                        format!(
                            "the branch {} has commits the pull request does not have",
                            pull.branch
                        ),
                    )
                    .with_hint("Choose another name for the local branch."));
                }
                // The branch may have an older version of an ignored file that is the same in the pull request
                let older = self.guard_ignored(&local)?;
                git.clone()
                    .args(["switch", "-q", older, "--no-guess", &pull.branch])
                    .run()?;
                git.args(["merge", "-q", "--ff-only", overwrite, &pull.head])
                    .run()?;
                return Ok(());
            }
            // Not every remote is set up to keep track of its branches
            let tracked = pull
                .source_branch
                .as_ref()
                .map(|branch| format!("refs/remotes/{}/{branch}", pull.remote));
            let start = match tracked {
                Some(tracked) if self.resolve(&tracked).is_ok_and(|id| id == pull.head) => {
                    ["--track".to_owned(), tracked]
                }
                _ => ["--no-track".to_owned(), pull.head.clone()],
            };
            git.args(["switch", "-q", overwrite])
                .arg(&start[0])
                .args(["-c", &pull.branch, &start[1]])
                .run()?;
            Ok(())
        })
    }
}
