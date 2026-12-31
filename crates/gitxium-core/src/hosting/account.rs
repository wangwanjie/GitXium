//! Accounts on hosting platforms. The list is a file without secrets; tokens are in the system keychain, filed by
//! address and login.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{
    address::{Platform, Project, RemoteAddress, check_base, host_of},
    detect::Servers,
    http::Token,
};
use crate::{
    ai::{KeyStore, Keychain},
    config,
    error::{ErrorCode, GitError, Result},
};

/// The tokens of the user, in the system keychain.
pub const KEYS: Keychain = Keychain("com.gitxium.hosting");

const FILE: &str = "accounts.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub platform: Platform,
    /// Address of the service, such as `https://github.com`.
    pub base: String,
    pub login: String,
}

impl Account {
    pub fn host(&self) -> &str {
        self.base.split_once("://").map_or(&self.base, |(_, host)| host)
    }

    /// Logins are the same however they are capitalized.
    pub fn is_same(&self, other: &Self) -> bool {
        self.platform == other.platform
            && self.base == other.base
            && self.login.eq_ignore_ascii_case(&other.login)
    }

    fn key(&self) -> String {
        format!("{}@{}@{}", self.platform.id(), self.base, self.login)
    }

    pub fn token(&self, keys: &dyn KeyStore) -> Result<Token> {
        match keys.get(&self.key())? {
            Some(token) => Token::new(&token),
            None => Err(GitError::new(
                ErrorCode::AuthFailed,
                format!("no access token is stored for {} on {}", self.login, self.host()),
            )
            .with_hint("Sign in to the account again.")),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Accounts {
    pub accounts: Vec<Account>,
    /// What servers without an account were found to run.
    #[serde(skip)]
    pub(super) servers: Servers,
}

impl Accounts {
    /// A missing file means no accounts. A damaged one is reported: writing over it would lose the list.
    pub fn load(dir: &Path) -> Result<Self> {
        let mut all = Self::read(dir)?;
        all.servers = Servers::load(dir);
        Ok(all)
    }

    fn read(dir: &Path) -> Result<Self> {
        let data = match std::fs::read(dir.join(FILE)) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
        };
        serde_json::from_slice(&data).map_err(|_| {
            GitError::new(
                ErrorCode::Io,
                format!("the list of accounts is damaged: {}", dir.join(FILE).display()),
            )
            .with_hint("Move the file away and sign in again.")
        })
    }

    fn save(&self, dir: &Path) -> Result<()> {
        let data = serde_json::to_vec_pretty(self).map_err(|error| GitError::invalid(error.to_string()))?;
        Ok(config::write_atomically(dir, FILE, &data)?)
    }

    /// Stores an account whose token was accepted.
    pub fn add(dir: &Path, keys: &dyn KeyStore, account: Account, token: &Token) -> Result<()> {
        let mut all = Self::load(dir)?;
        keys.set(&account.key(), token.reveal())?;
        all.accounts.retain(|known| known.key() != account.key());
        all.accounts.push(account);
        all.save(dir)
    }

    /// Forgets the token first: a leftover entry in the list does no harm, a leftover token might.
    pub fn remove(dir: &Path, keys: &dyn KeyStore, account: &Account) -> Result<()> {
        keys.delete(&account.key())?;
        let mut all = Self::load(dir)?;
        all.accounts.retain(|known| known.key() != account.key());
        all.save(dir)
    }

    /// The account to use for a project: the latest one for its address.
    pub fn for_project(&self, project: &Project) -> Option<&Account> {
        self.accounts
            .iter()
            .rfind(|account| account.platform == project.platform && account.base == project.base)
    }

    /// Finds out where a remote is hosted. Accounts come first, because they tell what a private server runs.
    pub fn project(&self, url: &str) -> Option<Project> {
        let address = RemoteAddress::parse(url)?;
        let without_port = |host: &str| host.split(':').next().unwrap_or(host).to_owned();
        for account in self.accounts.iter().rev() {
            // A service may live below a folder of its host
            let (host, folder) = account.host().split_once('/').unwrap_or((account.host(), ""));
            let same = host == address.host || without_port(host) == address.host;
            if !same {
                continue;
            }
            let path = if folder.is_empty() {
                address.path.clone()
            } else {
                // Addresses for SSH leave the folder out
                let inside = address
                    .path
                    .strip_prefix(folder)
                    .and_then(|path| path.strip_prefix('/'));
                inside.unwrap_or(&address.path).to_owned()
            };
            return Some(Project {
                platform: account.platform,
                base: account.base.clone(),
                path,
            });
        }
        // Azure DevOps on a private server is recognized by its paths, whatever the server is called
        let platform = if address.path.split('/').any(|part| part == "_git") {
            Platform::AzureDevops
        } else if let Some(platform) = Platform::guess(&address.host) {
            platform
        } else {
            return self.servers.project(address);
        };
        Some(address.on(platform))
    }

    /// The host whose web pages belong to a remote, with its port where that is known. Unlike `project` it does not take
    /// a known platform, only an address that could have pages.
    pub fn web_host(&self, url: &str) -> Option<String> {
        match self.project(url) {
            Some(project) => host_of(&project.base).map(str::to_owned),
            None => Some(RemoteAddress::parse(url)?.host),
        }
    }
}

/// Checks what someone entered to sign in; the public service is meant when the address is empty.
pub fn login_base(platform: Platform, address: &str) -> Result<String> {
    if !platform.has_api() {
        return Err(
            GitError::invalid(format!("{} only opens web pages here", platform.name()))
                .with_hint("No account is needed for that."),
        );
    }
    let address = address.trim();
    match (address.is_empty(), platform.public_host()) {
        (true, Some(host)) => Ok(format!("https://{host}")),
        (true, None) => Err(GitError::invalid("the address of the server is missing")
            .with_hint("Use an address such as https://git.example.com.")),
        _ => check_base(address),
    }
}
