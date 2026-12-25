//! What SourceTree knows about the user's repositories and accounts, for taking it over.
//!
//! Only its lists are read. Tokens and passwords are out of bounds: fields that may hold one are skipped while the file
//! is parsed, the files with credentials are never opened, and errors do not quote what was read.
//!
//! The files are treated as untrusted. Their size, depth and number of entries are limited, and references may form
//! cycles.

mod archive;
mod windows;

use std::{
    collections::HashSet,
    io::Read as _,
    path::{Path, PathBuf},
};

use crate::{
    config,
    error::{ErrorCode, GitError, Result, redact},
    hosting::{Platform, address::check_base},
    projects::is_repository,
    runner::Cancel,
};

/// Pictures of the accounts are in the same file, so it is larger than its text.
const MAX_BYTES: u64 = 16 << 20;
/// Folders within folders.
const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 10_000;
/// Longer than any path or name that works anywhere.
const MAX_TEXT: usize = 4096;
/// Between the names of nested folders, since groups are flat.
const NESTED: &str = " / ";

/// What was found, in the order SourceTree shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Each folder once.
    pub bookmarks: Vec<Bookmark>,
    /// Bookmarks left out because their folder was listed before.
    pub repeated: usize,
    pub accounts: Vec<FoundAccount>,
    /// Names of files that are damaged or not in the expected form.
    pub unreadable: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    /// The real path when the folder exists, which is how open repositories are known.
    pub path: PathBuf,
    /// Only when it differs from the name of the folder.
    pub alias: Option<String>,
    /// Names of the folders it is in, joined.
    pub group: Option<String>,
    pub state: BookmarkState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookmarkState {
    Ready,
    /// The folder is gone, or its disk is not connected.
    Missing,
    /// A Mercurial repository, or no repository any more.
    NotGit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundAccount {
    pub login: String,
    /// For showing it, without logins.
    pub address: String,
    pub support: Support,
}

/// Whether an account can be signed in to here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    /// With a token at this address.
    Ready {
        platform: Platform,
        base: String,
    },
    /// No account is needed, as only its web pages are opened.
    WebOnly(Platform),
    UnknownPlatform,
    /// Not usable for signing in, such as one without encryption.
    BadAddress(Platform),
}

/// Where SourceTree keeps its lists. `None` where it does not exist.
pub fn folder() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(config::home_dir()?.join("Library/Application Support/SourceTree"))
    } else if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").filter(|folder| !folder.is_empty())?;
        Some(PathBuf::from(local).join("Atlassian").join("SourceTree"))
    } else {
        None
    }
}

/// Reads the lists in a folder of SourceTree and looks at the bookmarked folders. Changes nothing. Blocks; run in the
/// background.
pub fn read(folder: &Path, cancel: &Cancel) -> Result<Found> {
    let mut found = Found::default();
    let bookmarks = read_first(
        folder,
        &[
            ("browser.plist", archive::bookmarks as Parse<Vec<Node>>),
            ("bookmarks.xml", windows::bookmarks),
        ],
        &mut found.unreadable,
    )?;
    let accounts = read_first(
        folder,
        &[
            (
                "hostingservices_new.plist",
                archive::accounts as Parse<Vec<RawAccount>>,
            ),
            ("accounts.json", windows::accounts),
        ],
        &mut found.unreadable,
    )?;
    if bookmarks.is_none() && accounts.is_none() && found.unreadable.is_empty() {
        return Err(GitError::new(
            ErrorCode::NotFound,
            "SourceTree has not stored anything for this user",
        ));
    }
    let mut seen = HashSet::new();
    for listed in flatten(bookmarks.unwrap_or_default()) {
        if cancel.is_cancelled() {
            return Err(GitError::new(ErrorCode::Cancelled, "operation cancelled"));
        }
        let bookmark = listed.look();
        if seen.insert(bookmark.path.clone()) {
            found.bookmarks.push(bookmark);
        } else {
            found.repeated += 1;
        }
    }
    for account in accounts.unwrap_or_default() {
        let account = account.judge();
        if !found.accounts.contains(&account) {
            found.accounts.push(account);
        }
    }
    Ok(found)
}

/// `None` for content that is not what SourceTree writes. Nothing of it is told, as it may be a secret.
type Parse<T> = fn(&[u8]) -> Option<T>;

/// Parses the first of the files that exists.
fn read_first<T>(
    folder: &Path,
    files: &[(&str, Parse<T>)],
    unreadable: &mut Vec<String>,
) -> Result<Option<T>> {
    for (name, parse) in files {
        let path = folder.join(name);
        match std::fs::metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(data) if !data.is_file() => continue,
            Ok(_) => {}
        }
        let mut bytes = Vec::new();
        // The file may grow after its size was asked for
        std::fs::File::open(&path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        let small = bytes.len() as u64 <= MAX_BYTES;
        let parsed = small.then(|| parse(&bytes)).flatten();
        if parsed.is_none() {
            unreadable.push((*name).to_owned());
        }
        return Ok(parsed);
    }
    Ok(None)
}

/// A folder or a repository in the list of bookmarks.
#[derive(Debug, Default, PartialEq)]
struct Node {
    name: String,
    /// Only repositories have one.
    path: Option<String>,
    children: Vec<Self>,
}

#[derive(Debug, PartialEq)]
struct Listed {
    name: String,
    path: PathBuf,
    group: Option<String>,
}

/// The repositories from top to bottom. The parsers limit the depth.
fn flatten(nodes: Vec<Node>) -> Vec<Listed> {
    fn collect(nodes: Vec<Node>, folders: &mut Vec<String>, all: &mut Vec<Listed>) {
        for node in nodes {
            let name = clean(&node.name);
            match node.path {
                Some(path) => {
                    let path = path.trim();
                    if !path.is_empty() && !path.contains(char::is_control) {
                        all.push(Listed {
                            name,
                            path: path.into(),
                            group: (!folders.is_empty()).then(|| folders.join(NESTED)),
                        });
                    }
                }
                None => {
                    let named = !name.is_empty();
                    if named {
                        folders.push(name);
                    }
                    collect(node.children, folders, all);
                    if named {
                        folders.pop();
                    }
                }
            }
        }
    }
    let mut all = Vec::new();
    collect(nodes, &mut Vec::new(), &mut all);
    all
}

/// One line without control characters.
fn clean(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Listed {
    fn look(self) -> Bookmark {
        let real = dunce::canonicalize(&self.path).ok();
        let state = match &real {
            // A relative path would mean whatever folder GitXium was started in
            Some(real) if self.path.is_absolute() && is_repository(real) => BookmarkState::Ready,
            Some(_) => BookmarkState::NotGit,
            None => BookmarkState::Missing,
        };
        let folder = self.path.file_name().map(|name| name.to_string_lossy());
        let alias = (!self.name.is_empty() && folder.as_deref() != Some(&self.name)).then_some(self.name);
        Bookmark {
            path: real.unwrap_or(self.path),
            alias,
            group: self.group,
            state,
        }
    }
}

struct RawAccount {
    /// Names that tell which platform it is: classes and IDs.
    kind: String,
    address: Option<String>,
    login: String,
}

impl RawAccount {
    fn judge(self) -> FoundAccount {
        let kind = self.kind.to_ascii_lowercase();
        let platform = [
            ("github", Platform::GitHub),
            ("gitlab", Platform::GitLab),
            ("bitbucket", Platform::Bitbucket),
            ("vsts", Platform::AzureDevops),
            ("visualstudio", Platform::AzureDevops),
            ("azure", Platform::AzureDevops),
        ]
        .into_iter()
        .find_map(|(word, platform)| kind.contains(word).then_some(platform));
        let address = clean(self.address.as_deref().unwrap_or_default());
        let public = platform.and_then(Platform::public_host);
        let host = address
            .split_once("://")
            .map_or(address.as_str(), |(_, host)| host);
        let own_server = ["enterprise", "gitlabce", "gitlabee", "server"]
            .iter()
            .any(|word| kind.contains(word));
        let is_public = host.is_empty() && !own_server
            || public.is_some_and(|public| {
                let host = host.trim_end_matches('/');
                // Some versions store the address of the interface instead of that of the web pages
                host.eq_ignore_ascii_case(public) || host.eq_ignore_ascii_case(&format!("api.{public}"))
            });
        let address = match public {
            Some(public) if is_public => format!("https://{public}"),
            _ => address,
        };
        let support = match platform {
            None => Support::UnknownPlatform,
            Some(platform) if !platform.has_api() => Support::WebOnly(platform),
            Some(platform) => match check_base(&address) {
                Ok(base) => Support::Ready { platform, base },
                Err(_) => Support::BadAddress(platform),
            },
        };
        FoundAccount {
            login: clean(&self.login),
            address: redact(&address),
            support,
        }
    }
}

#[cfg(test)]
mod tests;
