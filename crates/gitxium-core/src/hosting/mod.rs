//! Hosting platforms: accounts, pull requests, issues and repositories.
//!
//! Everything blocks and runs in the background. Nothing is sent without being asked for, tokens only go to the address
//! they were entered for, and whatever a platform answers is treated as text from strangers.

pub mod account;
pub mod address;
mod checkout;
mod forge;
mod gitea;
mod gitee;
mod gitlab;
mod http;
pub mod model;
mod shape;
#[cfg(test)]
mod tests;
pub mod write;

use std::path::Path;

pub use self::{
    account::{Account, Accounts},
    address::{Page as WebPage, Platform, Project},
    checkout::{GitLogin, PullCheckout},
    http::Token,
    model::*,
    write::{Caution, LineComment, NewPull, Verdict, Write, WritePreview, Written},
};
use self::{
    address::encode,
    forge::{Call, Forge, forge},
    http::Http,
};
use crate::{
    ai::KeyStore,
    error::{ErrorCode, GitError, Result},
    fingerprint::digest,
    model::Risk,
    proxy::Proxy,
    repo::Repository,
    runner::Cancel,
};

/// A remote of a repository and where it is hosted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Hosted {
    pub remote: String,
    pub project: Project,
}

impl Repository {
    /// The remotes on known platforms, the one the current branch belongs to first, then `origin`.
    pub fn hosted(&self, accounts: &Accounts) -> Result<Vec<Hosted>> {
        let tracked = match self.current_branch()? {
            Some(branch) => self.upstream_of(&branch)?.map(|(remote, _)| remote),
            None => None,
        };
        let mut found: Vec<Hosted> = self
            .remotes()?
            .into_iter()
            .filter_map(|remote| {
                Some(Hosted {
                    project: accounts.project(&remote.fetch_url)?,
                    remote: remote.name,
                })
            })
            .collect();
        found.sort_by_key(|hosted| {
            (
                Some(&hosted.remote) != tracked.as_ref(),
                hosted.remote != "origin",
            )
        });
        Ok(found)
    }

    /// Whether a commit was uploaded to a remote, as far as is known here.
    pub fn is_on_remote(&self, remote: &str, commit: &str) -> Result<bool> {
        let commit = self.resolve(commit)?;
        let output = self
            .git()
            .args(["for-each-ref", "--count=1", "--format=x", "--contains", &commit])
            .arg(format!("refs/remotes/{remote}/"))
            .run()?;
        Ok(!output.stdout.is_empty())
    }
}

/// Access to one platform, and to one project on it where that matters.
#[derive(Debug, Clone)]
pub struct Client {
    platform: Platform,
    http: Http,
    project: Option<Project>,
    login: Option<String>,
}

fn api_base(platform: Platform, base: &str) -> String {
    match platform {
        Platform::GitHub if base == "https://github.com" => "https://api.github.com".into(),
        Platform::GitHub => format!("{base}/api/v3"),
        Platform::GitLab => format!("{base}/api/v4"),
        Platform::Gitee => format!("{base}/api/v5"),
        _ => format!("{base}/api/v1"),
    }
}

fn auth(platform: Platform) -> (&'static str, &'static str) {
    match platform {
        Platform::GitLab => ("private-token", ""),
        Platform::Gitea => ("authorization", "token "),
        _ => ("authorization", "Bearer "),
    }
}

impl Client {
    fn new(platform: Platform, base: &str, token: Option<Token>, proxy: Proxy) -> Self {
        Self {
            platform,
            http: Http::new(api_base(platform, base), auth(platform), token, proxy),
            project: None,
            login: None,
        }
    }

    /// Checks a token and returns the account it belongs to. Stores nothing.
    pub fn sign_in(
        platform: Platform,
        base: &str,
        token: &Token,
        proxy: Proxy,
        cancel: &Cancel,
    ) -> Result<Account> {
        let base = account::login_base(platform, base)?;
        let client = Self::new(platform, &base, Some(token.clone()), proxy);
        let user = client.forge()?.user(&client.call(cancel))?;
        // It becomes a part of the name in the keychain and of the login for Git
        if user.login.is_empty() || user.login.contains(|c: char| c.is_whitespace() || c == ':') {
            return Err(GitError::new(
                ErrorCode::CommandFailed,
                "the platform did not say who the token belongs to",
            )
            .with_hint("Check the address and the kind of platform."));
        }
        Ok(Account {
            platform,
            base,
            login: user.login,
        })
    }

    /// For what belongs to an account rather than to a project.
    pub fn for_account(account: &Account, keys: &dyn KeyStore, proxy: Proxy) -> Result<Self> {
        let mut client = Self::new(account.platform, &account.base, Some(account.token(keys)?), proxy);
        client.login = Some(account.login.clone());
        Ok(client)
    }

    /// Without an account only public projects can be read.
    pub fn for_project(
        project: &Project,
        accounts: &Accounts,
        keys: &dyn KeyStore,
        proxy: Proxy,
    ) -> Result<Self> {
        let mut client = match accounts.for_project(project) {
            Some(account) => Self::for_account(account, keys, proxy)?,
            None => Self::new(project.platform, &project.base, None, proxy),
        };
        client.forge()?;
        client.project = Some(project.clone());
        Ok(client)
    }

    /// Finds the project of a remote, its account and its proxy.
    pub fn for_remote(
        repo: &Repository,
        hosted: &Hosted,
        config: &Path,
        keys: &dyn KeyStore,
    ) -> Result<Self> {
        let accounts = Accounts::load(config)?;
        let base = api_base(hosted.project.platform, &hosted.project.base);
        let proxy = repo.proxy_for(Some(&hosted.remote), &base)?;
        Self::for_project(&hosted.project, &accounts, keys, proxy)
    }

    #[cfg(test)]
    fn with_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.http = self.http.with_timeout(timeout);
        self
    }

    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// `None` while nobody is signed in.
    pub fn login(&self) -> Option<&str> {
        self.login.as_deref()
    }

    pub fn project(&self) -> Option<&Project> {
        self.project.as_ref()
    }

    fn forge(&self) -> Result<&'static dyn Forge> {
        forge(self.platform).ok_or_else(|| {
            GitError::invalid(format!("{} only opens web pages here", self.platform.name()))
                .with_hint("Open the page in the browser instead.")
        })
    }

    fn call<'a>(&'a self, cancel: &'a Cancel) -> Call<'a> {
        let path = self
            .project
            .as_ref()
            .map_or_else(String::new, |project| match self.platform {
                Platform::GitLab => format!("/projects/{}", encode(&project.path, false)),
                _ => format!("/repos/{}", encode(&project.path, true)),
            });
        Call {
            http: &self.http,
            path,
            cancel,
        }
    }

    pub fn repositories(&self, page: u32, cancel: &Cancel) -> Result<Page<RemoteRepo>> {
        self.forge()?.repositories(&self.call(cancel), page)
    }

    pub fn pulls(&self, filter: &Filter, page: u32, cancel: &Cancel) -> Result<Page<Pull>> {
        self.forge()?.pulls(&self.call(cancel), &clean(filter), page)
    }

    pub fn pull(&self, number: u64, cancel: &Cancel) -> Result<PullDetail> {
        self.forge()?.pull(&self.call(cancel), number)
    }

    pub fn commits(&self, number: u64, page: u32, cancel: &Cancel) -> Result<Page<PullCommit>> {
        self.forge()?.commits(&self.call(cancel), number, page)
    }

    pub fn files(&self, number: u64, page: u32, cancel: &Cancel) -> Result<Page<PullFile>> {
        self.forge()?.files(&self.call(cancel), number, page)
    }

    /// The state of the checks for a commit.
    pub fn checks(&self, head: &str, cancel: &Cancel) -> Result<Vec<Check>> {
        if !address::is_commit(head) {
            return Err(GitError::invalid("not a commit"));
        }
        self.forge()?.checks(&self.call(cancel), head)
    }

    /// Comments and reviews, oldest first within a page.
    pub fn remarks(&self, number: u64, page: u32, cancel: &Cancel) -> Result<Page<Remark>> {
        self.forge()?.remarks(&self.call(cancel), number, page)
    }

    pub fn issues(&self, filter: &Filter, page: u32, cancel: &Cancel) -> Result<Page<Issue>> {
        self.forge()?.issues(&self.call(cancel), &clean(filter), page)
    }

    pub fn issue(&self, id: &str, cancel: &Cancel) -> Result<Issue> {
        self.forge()?.issue(&self.call(cancel), id)
    }

    pub fn issue_remarks(&self, id: &str, page: u32, cancel: &Cancel) -> Result<Page<Remark>> {
        self.forge()?.issue_remarks(&self.call(cancel), id, page)
    }

    /// Looks at what a change would affect right now. Only reads.
    pub fn preview(&self, write: &Write, cancel: &Cancel) -> Result<WritePreview> {
        self.forge()?;
        write.check(self.platform)?;
        let project = self
            .project
            .as_ref()
            .ok_or_else(|| GitError::invalid("no project is chosen"))?;
        let Some(login) = &self.login else {
            return Err(GitError::new(
                ErrorCode::AuthFailed,
                format!("nobody is signed in to {}", project.host()),
            )
            .with_hint("Sign in to an account first."));
        };
        let mut cautions = vec![Caution::Published];
        let mut lines = vec![];
        let (target, basis) = match write {
            Write::CreatePull(new) => {
                let from = match &new.source_project {
                    Some(fork) => format!("{fork}:{}", new.source_branch),
                    None => new.source_branch.clone(),
                };
                (format!("{from} → {}", new.target_branch), String::new())
            }
            Write::CommentIssue { id, .. } => {
                let issue = self.issue(id, cancel)?;
                (format!("#{id} {}", issue.title), String::new())
            }
            Write::CommentPull { number, .. } => {
                let pull = self.pull(*number, cancel)?.pull;
                (format!("#{number} {}", pull.title), String::new())
            }
            Write::Review {
                number,
                head,
                lines: sent,
                ..
            } => {
                let pull = self.pull(*number, cancel)?.pull;
                write::check_open(pull.state)?;
                same_head(&pull, head)?;
                lines = sent.clone();
                if self.platform == Platform::Gitee {
                    cautions.push(Caution::Unguarded);
                }
                (format!("#{number} {}", pull.title), pull.head)
            }
            Write::Merge { number, method, head } => {
                let detail = self.pull(*number, cancel)?;
                let pull = detail.pull;
                write::check_open(pull.state)?;
                same_head(&pull, head)?;
                if !detail.methods.contains(method) {
                    return Err(
                        GitError::invalid("the project does not allow this way of merging")
                            .with_hint("Choose another one."),
                    );
                }
                self.look_for_trouble(&pull, detail.mergeable, detail.blocked, &mut cautions, cancel)?;
                (
                    format!(
                        "#{number} {} ({} → {})",
                        pull.title, pull.source_branch, pull.target_branch
                    ),
                    format!("{} {}", pull.head, pull.target_branch),
                )
            }
        };
        let content = write.content(self.platform);
        let (verdict, draft) = match write {
            Write::Review { verdict, .. } => (Some(*verdict), None),
            Write::CreatePull(new) => (None, Some(new.draft)),
            _ => (None, None),
        };
        let state = digest(format!("{:?}\0{login}\0{project:?}\0{target}\0{basis}", write));
        Ok(WritePreview {
            action: write.action(),
            risk: Risk::Danger,
            platform: self.platform,
            host: project.host().to_owned(),
            project: project.path.clone(),
            login: login.clone(),
            target,
            content,
            verdict,
            draft,
            lines,
            cautions,
            state,
        })
    }

    fn look_for_trouble(
        &self,
        pull: &Pull,
        mergeable: Option<bool>,
        blocked: Option<String>,
        cautions: &mut Vec<Caution>,
        cancel: &Cancel,
    ) -> Result<()> {
        if pull.draft {
            cautions.push(Caution::Draft);
        }
        if mergeable == Some(false) || blocked.is_some() {
            cautions.push(Caution::NotMergeable {
                reason: blocked.unwrap_or_default(),
            });
        }
        match self.checks(&pull.head, cancel) {
            Ok(checks) => {
                let count = |state| checks.iter().filter(|check| check.state == state).count();
                let (failed, pending) = (count(CheckState::Failed), count(CheckState::Pending));
                if failed > 0 {
                    cautions.push(Caution::FailedChecks { count: failed });
                }
                if pending > 0 {
                    cautions.push(Caution::PendingChecks { count: pending });
                }
            }
            Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
            Err(_) => cautions.push(Caution::UnknownChecks),
        }
        if self.platform == Platform::Gitee {
            cautions.push(Caution::Unguarded);
        }
        Ok(())
    }

    /// Carries out what a preview showed. Refuses when the preview would look different by now.
    pub fn perform(&self, write: &Write, shown: &str, cancel: &Cancel) -> Result<Written> {
        let current = self.preview(write, cancel)?;
        if current.state != shown {
            return Err(GitError::stale(current.target));
        }
        if cancel.is_cancelled() {
            return Err(GitError::new(ErrorCode::Cancelled, "the request was cancelled"));
        }
        let answer = self.forge()?.write(&self.call(cancel), write)?;
        let number = match write {
            Write::CreatePull(_) => answer["number"].as_u64().or_else(|| answer["iid"].as_u64()),
            _ => None,
        };
        let project = self.project.as_ref();
        let page = project.and_then(|project| match write {
            Write::CreatePull(_) => project.page(&number.map_or(WebPage::Pulls, WebPage::Pull)),
            Write::CommentIssue { id, .. } => project.page(&WebPage::Issue(id)),
            Write::CommentPull { number, .. }
            | Write::Review { number, .. }
            | Write::Merge { number, .. } => project.page(&WebPage::Pull(*number)),
        });
        Ok(Written {
            action: write.action(),
            number,
            page,
        })
    }
}

/// Entries that say nothing are no conditions.
fn clean(filter: &Filter) -> Filter {
    let filled = |text: &Option<String>| {
        text.as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    Filter {
        state: filter.state,
        author: filled(&filter.author),
        text: filled(&filter.text),
    }
}

fn same_head(pull: &Pull, head: &str) -> Result<()> {
    if pull.head == head {
        return Ok(());
    }
    Err(GitError::stale(format!("#{} has new commits", pull.number)))
}
