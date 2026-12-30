//! Finds out what a server runs whose name does not tell: from what was found before, from the traces the platform left
//! in the repository, and at last by asking the server.

use std::{collections::BTreeMap, path::Path};

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Hosted,
    account::Accounts,
    address::{Platform, Project, RemoteAddress},
    auth,
    http::{Http, Reply},
};
use crate::{
    config,
    error::{ErrorCode, GitError, Result},
    model::Remote,
    proxy::Proxy,
    repo::Repository,
    runner::Cancel,
};

const FILE: &str = "servers.json";
/// Commits that are searched for traces. Merges are frequent where the platform makes them.
const SEARCHED: &str = "--max-count=5000";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Server {
    platform: Platform,
    /// Address of its web pages, which remotes for SSH do not contain.
    base: String,
}

/// What servers answered when they were asked, by host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Servers(BTreeMap<String, Server>);

impl Servers {
    /// Only saves asking again, so a damaged file counts as an empty one.
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    fn remember(dir: &Path, host: &str, server: Server) -> Result<()> {
        let mut all = Self::load(dir);
        all.0.insert(host.to_owned(), server);
        let data = serde_json::to_vec_pretty(&all).map_err(|error| GitError::invalid(error.to_string()))?;
        Ok(config::write_atomically(dir, FILE, &data)?)
    }

    pub fn project(&self, address: RemoteAddress) -> Option<Project> {
        let server = self.0.get(&address.host)?;
        Some(Project {
            platform: server.platform,
            base: server.base.clone(),
            path: address.path,
        })
    }
}

impl Repository {
    /// The remotes on known platforms, the one the current branch belongs to first, then `origin`. Asks no server.
    pub fn hosted(&self, accounts: &Accounts) -> Result<Vec<Hosted>> {
        let mut found = vec![];
        for remote in self.remotes_by_use()? {
            if let Some(project) = self.known_project(&remote, accounts)? {
                found.push(Hosted {
                    remote: remote.name,
                    project,
                });
            }
        }
        Ok(found)
    }

    /// Like `hosted`, for one remote or all of them. When the first one is on an unknown server, that is asked what it
    /// runs: anonymously, and only once if it tells.
    pub fn find_hosted(&self, dir: &Path, remote: Option<&str>, cancel: &Cancel) -> Result<Vec<Hosted>> {
        let accounts = Accounts::load(dir)?;
        let mut found: Vec<Hosted> = vec![];
        for candidate in self.remotes_by_use()? {
            if remote.is_some_and(|remote| candidate.name != remote) {
                continue;
            }
            let mut project = self.known_project(&candidate, &accounts)?;
            if project.is_none() && found.is_empty() {
                project = self.ask_server(&candidate, dir, cancel)?;
            }
            if let Some(project) = project {
                found.push(Hosted {
                    remote: candidate.name,
                    project,
                });
            }
        }
        Ok(found)
    }

    fn remotes_by_use(&self) -> Result<Vec<Remote>> {
        let tracked = match self.current_branch()? {
            Some(branch) => self.upstream_of(&branch)?.map(|(remote, _)| remote),
            None => None,
        };
        let mut remotes = self.remotes()?;
        remotes.sort_by_key(|remote| (Some(&remote.name) != tracked.as_ref(), remote.name != "origin"));
        Ok(remotes)
    }

    fn known_project(&self, remote: &Remote, accounts: &Accounts) -> Result<Option<Project>> {
        if let Some(project) = accounts.project(&remote.fetch_url) {
            return Ok(Some(project));
        }
        let Some(address) = RemoteAddress::parse(&remote.fetch_url) else {
            return Ok(None);
        };
        let gitlab = self.was_merged_by_gitlab(&remote.name, &address.path)?;
        Ok(gitlab.then(|| address.on(Platform::GitLab)))
    }

    /// GitLab ends its merge commits with a line that names the project. The name has to match: history that was moved
    /// here from another place says nothing about this server.
    fn was_merged_by_gitlab(&self, remote: &str, path: &str) -> Result<bool> {
        let output = self
            .git()
            .args(["log", SEARCHED, "--format=%b", "--branches"])
            .arg(format!("--remotes={remote}"))
            .run()?;
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(text.lines().any(|line| {
            line.trim()
                .strip_prefix("See merge request ")
                .and_then(|rest| rest.split_once('!'))
                .is_some_and(|(project, number)| {
                    project.eq_ignore_ascii_case(path)
                        && !number.is_empty()
                        && number.bytes().all(|byte| byte.is_ascii_digit())
                })
        }))
    }

    fn ask_server(&self, remote: &Remote, dir: &Path, cancel: &Cancel) -> Result<Option<Project>> {
        let Some(address) = RemoteAddress::parse(&remote.fetch_url) else {
            return Ok(None);
        };
        let web = remote.fetch_url.trim().to_ascii_lowercase().starts_with("http");
        let mut bases = vec![address.base()];
        if !web {
            // Nothing in an address for SSH tells whether the pages are encrypted
            bases.push(format!("http://{}", address.host));
        }
        for base in bases {
            let proxy = self.proxy_for(Some(&remote.name), &base)?;
            match ask(&base, proxy, cancel) {
                Ok(Some(platform)) => {
                    let server = Server {
                        platform,
                        base: base.clone(),
                    };
                    // Not being able to remember only means asking again
                    let _ = Servers::remember(dir, &address.host, server);
                    return Ok(Some(Project {
                        platform,
                        base,
                        path: address.path,
                    }));
                }
                // It is there, but does not tell
                Ok(None) => break,
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(_) => {}
            }
        }
        // Weaker signs, which is why the server was asked first. They are not remembered
        let platform = if web && address.path.starts_with("scm/") {
            Some(Platform::Bitbucket)
        } else if self.has_gitlab_pipeline()? {
            Some(Platform::GitLab)
        } else {
            None
        };
        Ok(platform.map(|platform| address.on(platform)))
    }

    fn has_gitlab_pipeline(&self) -> Result<bool> {
        if self.resolve("HEAD").is_err() {
            return Ok(false);
        }
        let output = self
            .git()
            .args([
                "ls-tree",
                "--name-only",
                "--full-tree",
                "HEAD",
                "--",
                ".gitlab-ci.yml",
            ])
            .run()?;
        Ok(!output.stdout.is_empty())
    }
}

/// Asks a server what it runs, without any login. Fails when it cannot be reached.
fn ask(base: &str, proxy: Proxy, cancel: &Cancel) -> Result<Option<Platform>> {
    let http = Http::new(base.to_owned(), auth(Platform::GitLab), None, proxy);
    for path in [
        "/api/v4/version",
        "/api/v1/version",
        "/rest/api/1.0/application-properties",
        "/config/server/version",
        "/",
    ] {
        if let Some(platform) = judge(path, &http.look(path, cancel)?) {
            return Ok(Some(platform));
        }
    }
    Ok(None)
}

fn judge(path: &str, reply: &Reply) -> Option<Platform> {
    by_headers(&reply.headers).or_else(|| {
        if path == "/" {
            return by_page(&String::from_utf8_lossy(&reply.body));
        }
        // Gerrit puts this in front, so that the answer cannot run as a script
        if path == "/config/server/version" {
            return reply.body.starts_with(b")]}'").then_some(Platform::Gerrit);
        }
        let value: Value = serde_json::from_slice(&reply.body).ok()?;
        let message = value["message"].as_str().unwrap_or_default();
        let version = value["version"].is_string();
        match path {
            "/api/v4/version" => (message == "401 Unauthorized" || version && value["revision"].is_string())
                .then_some(Platform::GitLab),
            "/api/v1/version" => {
                (version || message.starts_with("Only signed in user")).then_some(Platform::Gitea)
            }
            _ => (value["displayName"] == "Bitbucket").then_some(Platform::Bitbucket),
        }
    })
}

fn by_headers(headers: &HeaderMap) -> Option<Platform> {
    let named = |start: &str| headers.keys().any(|name| name.as_str().starts_with(start));
    let cookie = |start: &str| {
        headers
            .get_all("set-cookie")
            .iter()
            .any(|value| value.as_bytes().starts_with(start.as_bytes()))
    };
    if named("x-gitlab-") || cookie("_gitlab_session") {
        Some(Platform::GitLab)
    } else if named("x-github-") {
        Some(Platform::GitHub)
    } else if cookie("i_like_gitea") {
        Some(Platform::Gitea)
    } else if cookie("i_like_gogs") {
        Some(Platform::Gogs)
    } else {
        None
    }
}

/// The name a page gives its site for previews. Text elsewhere on the page may be about anything.
fn by_page(page: &str) -> Option<Platform> {
    page.split('<')
        .filter(|tag| tag.starts_with("meta ") && tag.contains("og:site_name"))
        .find_map(|tag| {
            [
                ("GitLab\"", Platform::GitLab),
                ("\"Gitee", Platform::Gitee),
                ("\"Gitea", Platform::Gitea),
                ("\"Forgejo", Platform::Gitea),
                ("\"Gogs", Platform::Gogs),
            ]
            .into_iter()
            .find_map(|(name, platform)| tag.contains(name).then_some(platform))
        })
}
