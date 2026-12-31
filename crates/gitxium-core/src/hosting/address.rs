//! Which platform an address belongs to, and the pages it has there.

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result, redact};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    #[serde(rename = "github")]
    GitHub,
    #[serde(rename = "gitlab")]
    GitLab,
    Gitee,
    /// Forgejo speaks the same interface.
    Gitea,
    Bitbucket,
    AzureDevops,
    Gogs,
    #[serde(rename = "gitcode")]
    GitCode,
    Cnb,
    Codeup,
    Coding,
    TencentCode,
    #[serde(rename = "sourcehut")]
    SourceHut,
    Gerrit,
    #[serde(rename = "codecommit")]
    CodeCommit,
}

impl Platform {
    pub const ALL: [Self; 15] = [
        Self::GitHub,
        Self::GitLab,
        Self::Gitee,
        Self::Gitea,
        Self::Bitbucket,
        Self::AzureDevops,
        Self::Gogs,
        Self::GitCode,
        Self::Cnb,
        Self::Codeup,
        Self::Coding,
        Self::TencentCode,
        Self::SourceHut,
        Self::Gerrit,
        Self::CodeCommit,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Gitee => "gitee",
            Self::Gitea => "gitea",
            Self::Bitbucket => "bitbucket",
            Self::AzureDevops => "azure_devops",
            Self::Gogs => "gogs",
            Self::GitCode => "gitcode",
            Self::Cnb => "cnb",
            Self::Codeup => "codeup",
            Self::Coding => "coding",
            Self::TencentCode => "tencent_code",
            Self::SourceHut => "sourcehut",
            Self::Gerrit => "gerrit",
            Self::CodeCommit => "codecommit",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|platform| platform.id() == id)
    }

    /// A proper name, the same in every language.
    pub fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitee => "Gitee",
            Self::Gitea => "Gitea / Forgejo",
            Self::Bitbucket => "Bitbucket",
            Self::AzureDevops => "Azure DevOps",
            Self::Gogs => "Gogs",
            Self::GitCode => "GitCode",
            Self::Cnb => "CNB",
            Self::Codeup => "Codeup",
            Self::Coding => "CODING",
            Self::TencentCode => "Tencent Code",
            Self::SourceHut => "SourceHut",
            Self::Gerrit => "Gerrit",
            Self::CodeCommit => "AWS CodeCommit",
        }
    }

    /// Whether pull requests and issues can be read here. The others only open web pages.
    pub fn has_api(self) -> bool {
        matches!(self, Self::GitHub | Self::GitLab | Self::Gitee | Self::Gitea)
    }

    /// The public service, where there is one that most people mean.
    pub fn public_host(self) -> Option<&'static str> {
        match self {
            Self::GitHub => Some("github.com"),
            Self::GitLab => Some("gitlab.com"),
            Self::Gitee => Some("gitee.com"),
            Self::Gitea => None,
            Self::Bitbucket => Some("bitbucket.org"),
            Self::AzureDevops => Some("dev.azure.com"),
            Self::GitCode => Some("gitcode.com"),
            Self::Cnb => Some("cnb.cool"),
            Self::Codeup => Some("codeup.aliyun.com"),
            Self::TencentCode => Some("git.code.tencent.com"),
            Self::SourceHut => Some("git.sr.ht"),
            // Every team or region has an address of its own
            Self::Coding | Self::CodeCommit => None,
            Self::Gogs | Self::Gerrit => None,
        }
    }

    /// Recognizes public services, and private ones whose name says what they run. For the others see `detect`.
    pub fn guess(host: &str) -> Option<Self> {
        let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
        if host == "dev.azure.com" || host.ends_with(".visualstudio.com") {
            return Some(Self::AzureDevops);
        }
        if host.ends_with(".coding.net") {
            return Some(Self::Coding);
        }
        if host.ends_with(".console.aws.amazon.com") || host.ends_with(".console.amazonaws.cn") {
            return Some(Self::CodeCommit);
        }
        if host.ends_with(".googlesource.com") {
            return Some(Self::Gerrit);
        }
        match host.as_str() {
            "codeberg.org" => return Some(Self::Gitea),
            "jihulab.com" | "salsa.debian.org" | "invent.kde.org" | "framagit.org" | "0xacab.org" => {
                return Some(Self::GitLab);
            }
            _ => {}
        }
        let public = Self::ALL
            .into_iter()
            .find(|platform| platform.public_host() == Some(host.as_str()));
        if public.is_some() {
            return public;
        }
        let labels: Vec<&str> = host.split('.').collect();
        let names = |wanted: &str| {
            labels
                .iter()
                .any(|label| label.split('-').any(|word| word == wanted))
        };
        [
            ("github", Self::GitHub),
            ("gitlab", Self::GitLab),
            ("jihulab", Self::GitLab),
            ("gitee", Self::Gitee),
            ("gitea", Self::Gitea),
            ("forgejo", Self::Gitea),
            ("gogs", Self::Gogs),
            ("gerrit", Self::Gerrit),
            ("bitbucket", Self::Bitbucket),
        ]
        .into_iter()
        .find_map(|(word, platform)| names(word).then_some(platform))
    }

    /// The ref under which the platform publishes the head of a pull request.
    pub fn pull_ref(self, number: u64) -> Option<String> {
        match self {
            Self::GitHub | Self::Gitee | Self::Gitea => Some(format!("refs/pull/{number}/head")),
            Self::GitLab => Some(format!("refs/merge-requests/{number}/head")),
            _ => None,
        }
    }
}

/// Host and path of a remote address, whatever its form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAddress {
    /// With the port for http and https; the port of SSH says nothing about the web pages.
    pub host: String,
    pub path: String,
    pub plain_http: bool,
}

impl RemoteAddress {
    /// `None` for folders on this computer and for forms no hosting platform uses.
    pub fn parse(url: &str) -> Option<Self> {
        let url = url.trim();
        let (host, path, scheme) = match url.split_once("://") {
            Some((scheme, rest)) => {
                let scheme = scheme.to_ascii_lowercase();
                if !matches!(scheme.as_str(), "http" | "https" | "ssh" | "git" | "git+ssh") {
                    return None;
                }
                let (host, path) = rest.split_once('/')?;
                let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
                let web = scheme.starts_with("http");
                let host = if web {
                    host
                } else {
                    host.rsplit_once(':').map_or(host, |(host, _)| host)
                };
                (host.to_owned(), path.to_owned(), scheme)
            }
            None => {
                let (host, path) = url.split_once(':')?;
                // `C:\folder`, `C:/folder` and `./a:b` are folders
                if host.contains(['/', '\\']) || host.len() < 2 || path.contains('\\') {
                    return None;
                }
                let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
                (host.to_owned(), path.to_owned(), "ssh".to_owned())
            }
        };
        let path = path
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let odd = |text: &str| {
            text.is_empty()
                || text.contains(|c: char| {
                    c.is_whitespace() || c.is_control() || matches!(c, '\\' | '"' | '<' | '>')
                })
        };
        if odd(&host) || odd(path) || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return None;
        }
        let host = host.to_ascii_lowercase();
        let (host, path) = web_place(&host, path);
        Some(Self {
            host,
            path,
            plain_http: scheme == "http",
        })
    }
}

impl RemoteAddress {
    /// The address of the web pages, as far as the remote tells.
    pub(super) fn base(&self) -> String {
        let scheme = if self.plain_http { "http" } else { "https" };
        format!("{scheme}://{}", self.host)
    }

    pub(super) fn on(self, platform: Platform) -> Project {
        let base = if platform.public_host() == Some(self.host.as_str()) {
            format!("https://{}", self.host)
        } else {
            self.base()
        };
        Project {
            platform,
            base,
            path: self.path,
        }
    }
}

/// The host of a web page with its port, for names such as "Open on github.com".
pub fn host_of(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    Some(host).filter(|host| !host.is_empty())
}

/// Some services take SSH connections under another name than their web pages.
fn web_place(host: &str, path: &str) -> (String, String) {
    match host {
        "ssh.github.com" => ("github.com".into(), path.into()),
        "altssh.gitlab.com" => ("gitlab.com".into(), path.into()),
        "altssh.bitbucket.org" => ("bitbucket.org".into(), path.into()),
        "ssh.dev.azure.com" | "vs-ssh.visualstudio.com" => {
            let parts: Vec<&str> = path.split('/').collect();
            match parts[..] {
                [_, organization, project, repository] => (
                    "dev.azure.com".into(),
                    format!("{organization}/{project}/_git/{repository}"),
                ),
                _ => ("dev.azure.com".into(), path.into()),
            }
        }
        // The web pages of a team are under its own name
        "e.coding.net" => {
            let parts: Vec<&str> = path.split('/').collect();
            match parts[..] {
                [team, project, repository] => (
                    format!("{team}.coding.net"),
                    format!("p/{project}/d/{repository}"),
                ),
                [team, project] => (format!("{team}.coding.net"), format!("p/{project}/d/{project}")),
                _ => (host.into(), path.into()),
            }
        }
        _ => {
            if let Some(organization) = host.strip_suffix(".codeup.aliyun.com") {
                return ("codeup.aliyun.com".into(), format!("{organization}/{path}"));
            }
            if let Some(place) = code_commit(host, path) {
                return place;
            }
            (host.into(), path.into())
        }
    }
}

/// AWS shows the repositories of a region in its console.
fn code_commit(host: &str, path: &str) -> Option<(String, String)> {
    let rest = host.strip_prefix("git-codecommit.")?;
    let name = path.strip_prefix("v1/repos/")?;
    let host = match rest.strip_suffix(".amazonaws.com.cn") {
        Some(region) => format!("{region}.console.amazonaws.cn"),
        None => format!("{}.console.aws.amazon.com", rest.strip_suffix(".amazonaws.com")?),
    };
    Some((host, format!("codesuite/codecommit/repositories/{name}")))
}

/// Checks where an account lives. A token never travels unencrypted.
pub fn check_base(text: &str) -> Result<String> {
    let text = text.trim();
    let url = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let invalid = |message: &str| {
        GitError::invalid(format!("{message}: {}", redact(&url)))
            .with_hint("Use an address such as https://git.example.com.")
    };
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(invalid("invalid address"));
    };
    let rest = rest.trim_end_matches('/');
    if rest.contains('@') {
        return Err(invalid("the address must not contain a login"));
    }
    if rest.is_empty()
        || rest.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '\\'))
    {
        return Err(invalid("invalid address"));
    }
    let scheme = scheme.to_ascii_lowercase();
    let local = scheme == "http" && crate::ai::is_loopback(&url);
    if scheme != "https" && !local {
        return Err(GitError::invalid(format!("the address must use https: {url}"))
            .with_hint("A token sent over plain http can be read by anyone on the way."));
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    Ok(if path.is_empty() {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}/{path}")
    })
}

/// One repository on a platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Project {
    pub platform: Platform,
    /// Address of the service, such as `https://github.com`.
    pub base: String,
    /// Such as `owner/name`; groups may be nested.
    pub path: String,
}

/// What a page is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page<'a> {
    Home,
    Commit(&'a str),
    Branch(&'a str),
    /// A file at a commit or branch.
    File {
        revision: &'a str,
        path: &'a str,
        line: Option<u32>,
    },
    Pulls,
    Pull(u64),
    Issues,
    Issue(&'a str),
    /// The form for a new pull request from a branch.
    NewPull(&'a str),
}

/// Everything but the characters that mean nothing special in any part of an address.
pub(crate) fn encode(text: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || keep_slash && byte == b'/'
        {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

impl Project {
    pub fn host(&self) -> &str {
        self.base.split_once("://").map_or(&self.base, |(_, host)| host)
    }

    /// The address of a page. `None` when the platform has no such page.
    pub fn page(&self, page: &Page) -> Option<String> {
        let home = format!("{}/{}", self.base, encode(&self.path, true));
        let slashed = |text: &str| encode(text, true);
        let full = |text: &str| encode(text, false);
        let tail = match self.platform {
            Platform::GitHub | Platform::Gitee => match page {
                Page::Home => String::new(),
                Page::Commit(id) => format!("/commit/{}", full(id)),
                Page::Branch(name) => format!("/tree/{}", slashed(name)),
                Page::File { revision, path, line } => format!(
                    "/blob/{}/{}{}",
                    slashed(revision),
                    slashed(path),
                    line.map_or_else(String::new, |line| format!("#L{line}"))
                ),
                Page::Pulls => "/pulls".into(),
                Page::Pull(number) if self.platform == Platform::GitHub => format!("/pull/{number}"),
                Page::Pull(number) => format!("/pulls/{number}"),
                Page::Issues => "/issues".into(),
                Page::Issue(id) => format!("/issues/{}", full(id)),
                Page::NewPull(branch) if self.platform == Platform::GitHub => {
                    format!("/compare/{}?expand=1", slashed(branch))
                }
                Page::NewPull(_) => "/pulls/new".into(),
            },
            Platform::GitLab => match page {
                Page::Home => String::new(),
                Page::Commit(id) => format!("/-/commit/{}", full(id)),
                Page::Branch(name) => format!("/-/tree/{}", slashed(name)),
                Page::File { revision, path, line } => format!(
                    "/-/blob/{}/{}{}",
                    slashed(revision),
                    slashed(path),
                    line.map_or_else(String::new, |line| format!("#L{line}"))
                ),
                Page::Pulls => "/-/merge_requests".into(),
                Page::Pull(number) => format!("/-/merge_requests/{number}"),
                Page::Issues => "/-/issues".into(),
                Page::Issue(id) => format!("/-/issues/{}", full(id)),
                Page::NewPull(branch) => format!(
                    "/-/merge_requests/new?merge_request%5Bsource_branch%5D={}",
                    full(branch)
                ),
            },
            Platform::Gitea => match page {
                Page::Home => String::new(),
                Page::Commit(id) => format!("/commit/{}", full(id)),
                Page::Branch(name) => format!("/src/branch/{}", slashed(name)),
                Page::File { revision, path, line } => {
                    let kind = if is_commit(revision) { "commit" } else { "branch" };
                    format!(
                        "/src/{kind}/{}/{}{}",
                        slashed(revision),
                        slashed(path),
                        line.map_or_else(String::new, |line| format!("#L{line}"))
                    )
                }
                Page::Pulls => "/pulls".into(),
                Page::Pull(number) => format!("/pulls/{number}"),
                Page::Issues => "/issues".into(),
                Page::Issue(id) => format!("/issues/{}", full(id)),
                Page::NewPull(branch) => format!("/compare/{}", slashed(branch)),
            },
            Platform::Bitbucket if self.host() != "bitbucket.org" => return self.bitbucket_server(page),
            Platform::Bitbucket => match page {
                Page::Home => String::new(),
                Page::Commit(id) => format!("/commits/{}", full(id)),
                Page::Branch(name) => format!("/branch/{}", slashed(name)),
                Page::File { revision, path, line } => format!(
                    "/src/{}/{}{}",
                    slashed(revision),
                    slashed(path),
                    line.map_or_else(String::new, |line| format!("#lines-{line}"))
                ),
                Page::Pulls => "/pull-requests/".into(),
                Page::Pull(number) => format!("/pull-requests/{number}"),
                Page::Issues => "/issues".into(),
                Page::Issue(id) => format!("/issues/{}", full(id)),
                Page::NewPull(branch) => format!("/pull-requests/new?source={}", full(branch)),
            },
            Platform::AzureDevops => match page {
                Page::Home => String::new(),
                Page::Commit(id) => format!("/commit/{}", full(id)),
                Page::Branch(name) => format!("?version=GB{}", full(name)),
                Page::File { revision, path, line } => {
                    let kind = if is_commit(revision) { "GC" } else { "GB" };
                    let line = line.map_or_else(String::new, |line| {
                        format!(
                            "&line={line}&lineEnd={}&lineStartColumn=1&lineEndColumn=1",
                            line + 1
                        )
                    });
                    format!(
                        "?path={}&version={kind}{}{line}",
                        full(&format!("/{path}")),
                        full(revision)
                    )
                }
                Page::Pulls => "/pullrequests".into(),
                Page::Pull(number) => format!("/pullrequest/{number}"),
                Page::NewPull(branch) => format!("/pullrequestcreate?sourceRef={}", full(branch)),
                // Work items belong to the project, not to one repository
                Page::Issues | Page::Issue(_) => return None,
            },
            _ => return super::web_only::page(self, page),
        };
        Some(format!("{home}{tail}"))
    }

    /// The version for private servers has other addresses than bitbucket.org.
    fn bitbucket_server(&self, page: &Page) -> Option<String> {
        let path = self.path.strip_prefix("scm/").unwrap_or(&self.path);
        let (owner, name) = path.split_once('/')?;
        let home = match owner.strip_prefix('~') {
            Some(user) => format!(
                "{}/users/{}/repos/{}",
                self.base,
                encode(user, false),
                encode(name, false)
            ),
            None => format!(
                "{}/projects/{}/repos/{}",
                self.base,
                encode(owner, false),
                encode(name, false)
            ),
        };
        let tail = match page {
            Page::Home => "/browse".into(),
            Page::Commit(id) => format!("/commits/{}", encode(id, false)),
            Page::Branch(branch) => format!("/browse?at={}", encode(&format!("refs/heads/{branch}"), false)),
            Page::File { revision, path, line } => format!(
                "/browse/{}?at={}{}",
                encode(path, true),
                encode(revision, false),
                line.map_or_else(String::new, |line| format!("#{line}"))
            ),
            Page::Pulls => "/pull-requests".into(),
            Page::Pull(number) => format!("/pull-requests/{number}"),
            Page::NewPull(branch) => format!("/pull-requests?create&sourceBranch={}", encode(branch, false)),
            Page::Issues | Page::Issue(_) => return None,
        };
        Some(format!("{home}{tail}"))
    }
}

pub(crate) fn is_commit(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The page where a token for the platform is made.
pub fn token_page(platform: Platform, base: &str) -> Option<String> {
    let path = match platform {
        Platform::GitHub => "/settings/tokens",
        Platform::GitLab => "/-/user_settings/personal_access_tokens",
        Platform::Gitee => "/profile/personal_access_tokens",
        Platform::Gitea => "/user/settings/applications",
        _ => return None,
    };
    Some(format!("{base}{path}"))
}

/// Only web addresses may be handed to the browser; platforms report links set by third parties, such as CI services.
pub fn safe_link(url: &str) -> Option<&str> {
    let url = url.trim();
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let web = lower.starts_with("https://") || lower.starts_with("http://");
    (web && !url.contains(|c: char| c.is_control() || c.is_whitespace())).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_addresses_of_every_form() {
        let parse = |url: &str| RemoteAddress::parse(url).map(|address| (address.host, address.path));
        let is = |host: &str, path: &str| Some((host.to_owned(), path.to_owned()));
        for url in [
            "https://github.com/owner/name.git",
            "https://user:pw@GitHub.com/owner/name/",
            "git@github.com:owner/name.git",
            "ssh://git@github.com:22/owner/name",
            "ssh://git@ssh.github.com:443/owner/name.git",
            "github.com:owner/name",
        ] {
            assert_eq!(parse(url), is("github.com", "owner/name"), "{url}");
        }
        assert_eq!(
            parse("https://git.corp:8443/a/b/c.git"),
            is("git.corp:8443", "a/b/c")
        );
        assert_eq!(
            parse(
                "git@ssh.dev.azure.com:v3/org/pro ject/repo"
                    .replace(' ', "")
                    .as_str()
            ),
            is("dev.azure.com", "org/project/_git/repo")
        );
        for url in [
            "/srv/git/a.git",
            "C:\\code\\a",
            "C:/code/a",
            "../a",
            "file:///srv/a",
            "https://github.com",
            "",
            "ext::sh -c x",
            "git@host:../../x",
        ] {
            assert_eq!(parse(url), None, "{url}");
        }
        assert!(RemoteAddress::parse("http://h/a/b").is_some_and(|address| address.plain_http));
    }

    #[test]
    fn platforms_are_recognized_by_name() {
        let cases = [
            ("github.com", Some(Platform::GitHub)),
            ("github.example.com", Some(Platform::GitHub)),
            ("gitlab.example.com:8443", Some(Platform::GitLab)),
            ("my-gitlab.example.com", Some(Platform::GitLab)),
            ("gitee.com", Some(Platform::Gitee)),
            ("codeberg.org", Some(Platform::Gitea)),
            ("forgejo.example.org", Some(Platform::Gitea)),
            ("bitbucket.org", Some(Platform::Bitbucket)),
            ("dev.azure.com", Some(Platform::AzureDevops)),
            ("org.visualstudio.com", Some(Platform::AzureDevops)),
            ("jihulab.com", Some(Platform::GitLab)),
            ("jihulab.example.com", Some(Platform::GitLab)),
            ("gitcode.com", Some(Platform::GitCode)),
            ("cnb.cool", Some(Platform::Cnb)),
            ("codeup.aliyun.com", Some(Platform::Codeup)),
            ("team.coding.net", Some(Platform::Coding)),
            ("git.code.tencent.com", Some(Platform::TencentCode)),
            ("git.sr.ht", Some(Platform::SourceHut)),
            ("gogs.example.com", Some(Platform::Gogs)),
            ("gerrit.example.com", Some(Platform::Gerrit)),
            ("android.googlesource.com", Some(Platform::Gerrit)),
            ("git.example.com", None),
            // Looks similar, but says nothing
            ("notgithub.com", None),
        ];
        for (host, platform) in cases {
            assert_eq!(Platform::guess(host), platform, "{host}");
        }
        for platform in Platform::ALL {
            assert_eq!(Platform::from_id(platform.id()), Some(platform));
            assert_eq!(serde_json::json!(platform), platform.id());
        }
    }

    #[test]
    fn accounts_need_encryption() {
        assert_eq!(check_base("Git.Example.com/").unwrap(), "https://git.example.com");
        assert_eq!(check_base("https://h/Sub/").unwrap(), "https://h/Sub");
        assert_eq!(
            check_base("http://127.0.0.1:3000").unwrap(),
            "http://127.0.0.1:3000"
        );
        for bad in [
            "http://git.example.com",
            "https://u:hunter2@h",
            "ftp://h",
            "https://",
            "https://h?x",
            "https://a b",
        ] {
            let error = check_base(bad).unwrap_err();
            assert!(!error.message.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn pages_of_every_platform() {
        let project = |platform, base: &str, path: &str| Project {
            platform,
            base: base.into(),
            path: path.into(),
        };
        let file = Page::File {
            revision: "feat/a#1",
            path: "src/日 x.rs",
            line: Some(7),
        };
        let page = |project: &Project, page: &Page| project.page(page).unwrap();
        let github = project(Platform::GitHub, "https://github.com", "o/n");
        assert_eq!(
            page(&github, &Page::Commit("abc")),
            "https://github.com/o/n/commit/abc"
        );
        assert_eq!(
            page(&github, &file),
            "https://github.com/o/n/blob/feat/a%231/src/%E6%97%A5%20x.rs#L7"
        );
        let gitlab = project(Platform::GitLab, "https://gitlab.com", "g/s/n");
        assert_eq!(
            page(&gitlab, &Page::Pull(3)),
            "https://gitlab.com/g/s/n/-/merge_requests/3"
        );
        let gitee = project(Platform::Gitee, "https://gitee.com", "o/n");
        assert_eq!(
            page(&gitee, &Page::Issue("I5X")),
            "https://gitee.com/o/n/issues/I5X"
        );
        let gitea = project(Platform::Gitea, "https://codeberg.org", "o/n");
        assert_eq!(
            page(&gitea, &Page::Branch("a/b")),
            "https://codeberg.org/o/n/src/branch/a/b"
        );
        let cloud = project(Platform::Bitbucket, "https://bitbucket.org", "o/n");
        assert_eq!(
            page(&cloud, &Page::Pull(3)),
            "https://bitbucket.org/o/n/pull-requests/3"
        );
        let server = project(Platform::Bitbucket, "https://bitbucket.corp", "scm/key/n");
        assert_eq!(
            page(&server, &Page::Commit("a")),
            "https://bitbucket.corp/projects/key/repos/n/commits/a"
        );
        let azure = project(Platform::AzureDevops, "https://dev.azure.com", "o/p/_git/n");
        assert_eq!(
            page(&azure, &Page::Branch("a/b")),
            "https://dev.azure.com/o/p/_git/n?version=GBa%2Fb"
        );
        assert_eq!(azure.page(&Page::Issues), None);
    }

    #[test]
    fn pages_that_only_open_in_the_browser() {
        let id = "1111111111111111111111111111111111111111";
        let accounts = crate::hosting::Accounts::default();
        // Remote, commit, line 7 of a file on a branch
        let cases = [
            (
                "git@jihulab.com:g/s/n.git",
                "https://jihulab.com/g/s/n/-/commit/ID",
                "https://jihulab.com/g/s/n/-/blob/a/b/x%20y.c#L7",
            ),
            (
                "https://gogs.corp/o/n.git",
                "https://gogs.corp/o/n/commit/ID",
                "https://gogs.corp/o/n/src/a/b/x%20y.c#L7",
            ),
            (
                "https://gitcode.com/o/n.git",
                "https://gitcode.com/o/n/commit/ID",
                "https://gitcode.com/o/n/blob/a/b/x%20y.c#L7",
            ),
            (
                "https://cnb.cool/o/n",
                "https://cnb.cool/o/n/-/commit/ID",
                "https://cnb.cool/o/n/-/blob/a/b/x%20y.c#L7",
            ),
            (
                "git@codeup.aliyun.com:org/g/n.git",
                "https://codeup.aliyun.com/org/g/n/commits/ID",
                "https://codeup.aliyun.com/org/g/n/blob/a/b/x%20y.c#L7",
            ),
            (
                "https://org.codeup.aliyun.com/g/n.git",
                "https://codeup.aliyun.com/org/g/n/commits/ID",
                "https://codeup.aliyun.com/org/g/n/blob/a/b/x%20y.c#L7",
            ),
            (
                "git@e.coding.net:team/p/n.git",
                "https://team.coding.net/p/p/d/n/git/commit/ID",
                "https://team.coding.net/p/p/d/n/git/tree/a/b/x%20y.c",
            ),
            (
                "https://git.code.tencent.com/g/n.git",
                "https://git.code.tencent.com/g/n/commit/ID",
                "https://git.code.tencent.com/g/n/blob/a/b/x%20y.c#L7",
            ),
            (
                "git@git.sr.ht:~u/n",
                "https://git.sr.ht/~u/n/commit/ID",
                "https://git.sr.ht/~u/n/tree/a/b/item/x%20y.c#L7",
            ),
            (
                "ssh://me@gerrit.corp:29418/p/n",
                "https://gerrit.corp/plugins/gitiles/p/n/+/ID",
                "https://gerrit.corp/plugins/gitiles/p/n/+/refs/heads/a/b/x%20y.c#7",
            ),
            (
                "https://android.googlesource.com/a/platform/build",
                "https://android.googlesource.com/platform/build/+/ID",
                "https://android.googlesource.com/platform/build/+/refs/heads/a/b/x%20y.c#7",
            ),
            (
                "https://git-codecommit.us-east-1.amazonaws.com/v1/repos/n",
                "https://us-east-1.console.aws.amazon.com/codesuite/codecommit/repositories/n/commit/ID",
                "https://us-east-1.console.aws.amazon.com/codesuite/codecommit/repositories/n/browse/refs/heads/a/b/--/x%20y.c?lines=7-7",
            ),
            (
                "https://tfs.corp/tfs/Main/p/_git/n",
                "https://tfs.corp/tfs/Main/p/_git/n/commit/ID",
                "https://tfs.corp/tfs/Main/p/_git/n?path=%2Fx%20y.c&version=GBa%2Fb&line=7&lineEnd=8&lineStartColumn=1&lineEndColumn=1",
            ),
        ];
        for (remote, commit, file) in cases {
            let project = accounts.project(remote).expect(remote);
            assert_eq!(
                project.page(&Page::Commit(id)).unwrap(),
                commit.replace("ID", id),
                "{remote}"
            );
            let page = Page::File {
                revision: "a/b",
                path: "x y.c",
                line: Some(7),
            };
            assert_eq!(project.page(&page).unwrap(), file, "{remote}");
        }
    }

    #[test]
    fn only_web_links_reach_the_browser() {
        assert_eq!(safe_link("https://ci/x"), Some("https://ci/x"));
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "vscode://x",
            "https://a\nb",
            "",
        ] {
            assert_eq!(safe_link(bad), None, "{bad}");
        }
    }
}
