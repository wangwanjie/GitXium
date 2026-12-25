//! Newer versions of GitXium itself: finding them, fetching the package that fits this installation, and putting it in
//! place (`install`).
//!
//! A release carries `update.json`, which lists its packages with their checksums and says what is new, and a signature
//! of that file made on a maintainer's machine. Nothing is trusted because of where it came from: neither the host nor whoever may upload to
//! the release can make GitXium install something without that key.

pub mod install;

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::{
    error::{ErrorCode, GitError, Result},
    net::block_on,
    runner::Cancel,
};

const RELEASES: &str = "https://github.com/wangwanjie/GitXium/releases";
const KEY: &str = include_str!("../../../../packaging/update-key.pub");
const MANIFEST: &str = "update.json";
/// The packages take a few hundred bytes, the notes of all versions some kilobytes.
const MAX_MANIFEST: u64 = 1 << 20;
/// Many times the size of a package; only keeps a mistake in the list from filling the disk.
const MAX_PACKAGE: u64 = 1 << 30;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Without a single byte for this long the connection counts as lost.
const SILENCE: Duration = Duration::from_secs(60);
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// Slow connections may take long, as long as something arrives.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);

/// Where releases are published and which key signs them.
#[derive(Debug, Clone)]
pub struct Source {
    base: String,
    key: String,
}

impl Source {
    /// The project's own releases. Both values can only be replaced while compiling, for trying out updates; the
    /// packaging scripts refuse to build a package that way.
    pub fn official() -> Self {
        Self::new(
            option_env!("GITXIUM_UPDATE_BASE").unwrap_or(RELEASES),
            option_env!("GITXIUM_UPDATE_KEY").unwrap_or(KEY),
        )
    }

    /// `key` is the text of a minisign key file, or the key alone.
    pub fn new(base: &str, key: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            key: key.trim().to_owned(),
        }
    }

    fn verify(&self, data: &[u8], signature: &[u8]) -> Result<()> {
        let key = PublicKey::decode(&self.key).or_else(|_| PublicKey::from_base64(&self.key));
        let signature = std::str::from_utf8(signature)
            .ok()
            .and_then(|text| Signature::decode(text).ok());
        match (key, signature) {
            (Ok(key), Some(signature)) if key.verify(data, &signature, false).is_ok() => Ok(()),
            _ => Err(untrusted("the list of packages is not signed by GitXium")),
        }
    }
}

/// A version that is newer than this one.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: Version,
    /// The package for this installation, if the release has one.
    pub package: Option<Package>,
    /// Where people read about it and download it by hand.
    pub page: String,
    /// What changed since the version in use, newest first. Releases up to 0.2.1 came without.
    pub notes: Vec<Note>,
}

/// What is new in one version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Note {
    pub version: Version,
    /// `2026-12-25`
    #[serde(default)]
    pub date: Option<String>,
    /// Markdown.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Package {
    target: String,
    name: String,
    pub size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: Version,
    packages: Vec<Package>,
    #[serde(default)]
    notes: Vec<Note>,
}

fn untrusted(message: impl Into<String>) -> GitError {
    GitError::invalid(message)
        .with_hint("Nothing was installed. Try again later, or download GitXium from its release page.")
}

fn cancelled() -> GitError {
    GitError::new(ErrorCode::Cancelled, "the update was cancelled")
}

fn timed_out() -> GitError {
    GitError::new(ErrorCode::Network, "the connection timed out")
        .with_hint("Check your network or proxy settings and retry.")
}

fn unreachable(error: reqwest::Error) -> GitError {
    let mut text = String::from("cannot reach the release server");
    let error = error.without_url();
    let mut cause: Option<&dyn std::error::Error> = Some(&error);
    while let Some(error) = cause {
        text.push_str(&format!(": {error}"));
        cause = error.source();
    }
    GitError::new(ErrorCode::Network, text).with_hint("Check your network or proxy settings and retry.")
}

impl Package {
    /// The name becomes part of an address and of a path.
    fn is_plausible(&self) -> bool {
        let name = &self.name;
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-+".contains(&byte);
        !name.is_empty()
            && !name.starts_with('.')
            && name.bytes().all(plain)
            && (1..=MAX_PACKAGE).contains(&self.size)
            && self.sha256.len() == 64
    }

    /// Whether the file is exactly what was signed for.
    fn matches(&self, file: &Path) -> bool {
        let Ok(mut opened) = std::fs::File::open(file) else {
            return false;
        };
        let mut hasher = Sha256::new();
        let size = std::io::copy(&mut opened, &mut Hashing(&mut hasher));
        size.is_ok_and(|size| size == self.size) && self.sha256.eq_ignore_ascii_case(&hex(hasher))
    }

    /// Fails unless the file is still exactly what was signed for.
    pub fn check(&self, file: &Path) -> Result<()> {
        if self.matches(file) {
            return Ok(());
        }
        Err(untrusted("the downloaded package is damaged"))
    }
}

struct Hashing<'a>(&'a mut Sha256);

impl std::io::Write for Hashing<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.update(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hex(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn client(base: &str) -> Result<reqwest::Client> {
    let local = crate::ai::is_loopback(base);
    if !local && !base.starts_with("https://") {
        return Err(GitError::invalid("updates are only fetched over https"));
    }
    let mut builder = reqwest::Client::builder()
        .user_agent(concat!("GitXium/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(SILENCE)
        .https_only(!local)
        // Downloads move to another host, which is fine because the content is checked
        .redirect(reqwest::redirect::Policy::limited(5));
    if local {
        builder = builder.no_proxy();
    }
    builder.build().map_err(unreachable)
}

/// Hands what the address answers to `take`, at most `limit` bytes.
async fn fetch(
    client: &reqwest::Client,
    url: &str,
    limit: u64,
    mut take: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut response = client.get(url).send().await.map_err(unreachable)?;
    let status = response.status();
    if status.as_u16() == 404 {
        return Err(GitError::new(
            ErrorCode::NotFound,
            "the latest release has no information for updates",
        )
        .with_hint("Look at the release page instead."));
    }
    if !status.is_success() {
        return Err(GitError::new(
            ErrorCode::Network,
            format!("the release server answered {status}"),
        )
        .with_hint("Try again later."));
    }
    let mut received = 0;
    while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
        received += chunk.len() as u64;
        if received > limit {
            return Err(untrusted("the release server sent more than it should"));
        }
        take(&chunk)?;
    }
    Ok(())
}

/// Looks for a version newer than `current`. `target` names the package for this installation; see
/// `Installation`. Blocks; run in the background.
pub fn check(
    source: &Source,
    current: &Version,
    target: Option<&str>,
    cancel: &Cancel,
) -> Result<Option<Release>> {
    let client = client(&source.base)?;
    let address = format!("{}/latest/download/{MANIFEST}", source.base);
    let (list, signature) = block_on(CHECK_TIMEOUT, cancel, timed_out, cancelled, async {
        let (mut list, mut signature) = (Vec::new(), Vec::new());
        fetch(&client, &address, MAX_MANIFEST, |chunk| {
            list.extend_from_slice(chunk);
            Ok(())
        })
        .await?;
        fetch(&client, &format!("{address}.minisig"), MAX_MANIFEST, |chunk| {
            signature.extend_from_slice(chunk);
            Ok(())
        })
        .await?;
        Ok((list, signature))
    })?;
    source.verify(&list, &signature)?;
    read(&list, &source.base, current, target)
}

/// What a list that has been verified offers to `current`.
fn read(list: &[u8], base: &str, current: &Version, target: Option<&str>) -> Result<Option<Release>> {
    let manifest: Manifest = serde_json::from_slice(list)
        .map_err(|error| untrusted(format!("the list of packages cannot be read: {error}")))?;
    // An older list with a valid signature must not lead back to a version with known problems
    if manifest.version <= *current {
        return Ok(None);
    }
    let mut packages = manifest.packages.into_iter();
    let package = packages.find(|package| Some(package.target.as_str()) == target);
    if package.as_ref().is_some_and(|package| !package.is_plausible()) {
        return Err(untrusted("the list of packages contains an impossible entry"));
    }
    // Whoever skipped some versions wants to know about all of them
    let mut notes = manifest.notes;
    notes.retain(|note| note.version > *current && note.version <= manifest.version);
    notes.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(Some(Release {
        page: format!("{base}/tag/v{}", manifest.version),
        notes,
        version: manifest.version,
        package,
    }))
}

/// The section about one version in a changelog like that of GitXium: `## [0.2.1] - 2026-12-25` and what follows.
pub fn note_in(changelog: &str, version: &Version) -> Option<Note> {
    let heading = format!("## [{version}]");
    let mut lines = changelog.lines();
    let rest = lines.find_map(|line| line.strip_prefix(&heading))?;
    let date = rest.trim_start_matches([' ', '-']).trim();
    let text: Vec<&str> = lines.take_while(|line| !line.starts_with("## ")).collect();
    Some(Note {
        version: version.clone(),
        date: (!date.is_empty()).then(|| date.to_owned()),
        text: text.join("\n").trim().to_owned(),
    })
}

/// Where the package of a release is kept once it has arrived completely.
pub fn downloaded(release: &Release, folder: &Path) -> Option<PathBuf> {
    let package = release.package.as_ref()?;
    let file = folder.join(&package.name);
    package.matches(&file).then_some(file)
}

/// Fetches the package of a release into `folder` and checks it. A package that is already there is not fetched again.
/// `progress` gets the number of bytes so far. Blocks; run in the background.
pub fn download(
    source: &Source,
    release: &Release,
    folder: &Path,
    progress: &(dyn Fn(u64) + Sync),
    cancel: &Cancel,
) -> Result<PathBuf> {
    let Some(package) = &release.package else {
        return Err(GitError::new(
            ErrorCode::NotFound,
            "the release has no package for this installation",
        ));
    };
    if let Some(file) = downloaded(release, folder) {
        return Ok(file);
    }
    std::fs::create_dir_all(folder)?;
    let client = client(&source.base)?;
    let address = format!("{}/download/v{}/{}", source.base, release.version, package.name);
    // Removed by itself unless everything goes well
    let mut partial = tempfile::NamedTempFile::with_prefix_in("partial-", folder)?;
    let mut hasher = Sha256::new();
    let mut received = 0;
    block_on(DOWNLOAD_TIMEOUT, cancel, timed_out, cancelled, async {
        fetch(&client, &address, package.size, |chunk| {
            partial.write_all(chunk)?;
            hasher.update(chunk);
            received += chunk.len() as u64;
            progress(received);
            Ok(())
        })
        .await
    })?;
    if received != package.size || !package.sha256.eq_ignore_ascii_case(&hex(hasher)) {
        return Err(untrusted("the downloaded package is damaged"));
    }
    partial.as_file().sync_all()?;
    let file = folder.join(&package.name);
    partial.persist(&file).map_err(|error| error.error)?;
    Ok(file)
}

/// Removes packages and leftovers other than `keep`. Failing to is harmless.
pub fn prune(folder: &Path, keep: Option<&Path>) {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    for path in entries.map(|entry| entry.path()) {
        if Some(path.as_path()) == keep {
            continue;
        }
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests;
