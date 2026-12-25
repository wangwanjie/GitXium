//! `gitxium://` links. They come from web pages and messages, so they can only name a place to look at: a folder and
//! a commit. Nothing in them is ever carried out or passed on to a command.

use std::path::{Component, Path, PathBuf};

use crate::error::{GitError, Result};

pub const SCHEME: &str = "gitxium";
const MAX_LENGTH: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Absolute, and without steps upwards that would hide where it leads.
    pub path: PathBuf,
    /// Hexadecimal, possibly shortened.
    pub commit: Option<String>,
}

impl Link {
    /// Reads `gitxium://open?path=<folder>&commit=<id>`.
    pub fn parse(text: &str) -> Result<Self> {
        let invalid = |reason: &str| {
            GitError::invalid(format!("invalid link: {reason}"))
                .with_hint("Links look like gitxium://open?path=/folder&commit=0123abcd.")
        };
        if text.len() > MAX_LENGTH {
            return Err(invalid("too long"));
        }
        let (scheme, rest) = text.split_once("://").ok_or_else(|| invalid("no scheme"))?;
        if !scheme.eq_ignore_ascii_case(SCHEME) {
            return Err(invalid("unknown scheme"));
        }
        let rest = rest.split('#').next().unwrap_or_default();
        let (action, query) = rest.split_once('?').unwrap_or((rest, ""));
        if action.trim_end_matches('/') != "open" {
            return Err(invalid("unknown action"));
        }
        let (mut path, mut commit) = (None, None);
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let slot = match name {
                "path" => &mut path,
                "commit" => &mut commit,
                // Later versions may add more, which must not keep this one from opening the folder
                _ => continue,
            };
            let value = decode(value).ok_or_else(|| invalid("broken encoding"))?;
            // With two of them, whoever checked the link may have looked at the other one
            if slot.replace(value).is_some() {
                return Err(invalid("named twice"));
            }
        }
        let path = PathBuf::from(path.ok_or_else(|| invalid("no path"))?);
        check_path(&path).map_err(invalid)?;
        if let Some(commit) = &commit
            && !((4..=64).contains(&commit.len()) && commit.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(invalid("not a commit ID"));
        }
        Ok(Self { path, commit })
    }

    pub fn to_url(&self) -> String {
        let mut url = format!("{SCHEME}://open?path={}", encode(&self.path.to_string_lossy()));
        if let Some(commit) = &self.commit {
            url.push_str("&commit=");
            url.push_str(commit);
        }
        url
    }
}

/// Whether text on the command line is meant as a link.
pub fn is_link(text: &str) -> bool {
    text.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(SCHEME))
}

fn check_path(path: &Path) -> std::result::Result<(), &'static str> {
    if !path.is_absolute() {
        return Err("the path is not absolute");
    }
    if path.to_string_lossy().chars().any(char::is_control) {
        return Err("the path has control characters");
    }
    // Opening a network path on Windows sends the user's credentials to whoever is named there. Both kinds of slash
    // count, also mixed
    if path.to_string_lossy().replace('\\', "/").starts_with("//") {
        return Err("network paths are not opened");
    }
    if path.components().any(|part| part == Component::ParentDir) {
        return Err("the path leads upwards");
    }
    Ok(())
}

/// Resolves `%20` and the like. `None` when that is broken or not text.
pub fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let digits = [rest.next()?, rest.next()?];
            if !digits.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let digits = std::str::from_utf8(&digits).ok()?;
            bytes.push(u8::from_str_radix(digits, 16).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> &'static str {
        if cfg!(windows) { "C:/" } else { "/" }
    }

    #[test]
    fn links_survive_being_written_and_read() {
        for commit in [None, Some("0123abcdef".to_owned())] {
            let link = Link {
                path: PathBuf::from(format!("{}a b/中文&x=1#%", root())),
                commit,
            };
            assert_eq!(Link::parse(&link.to_url()).unwrap(), link, "{}", link.to_url());
        }
        let loose = format!("GitXium://open/?later=1&path={}repo", root());
        assert_eq!(Link::parse(&loose).unwrap().commit, None);
        assert!(is_link(&loose) && !is_link("/a/b") && !is_link("https://x"));
    }

    #[test]
    fn anything_but_a_place_to_look_at_is_refused() {
        let root = root();
        for text in [
            "gitxium://open".to_owned(),
            "gitxium:open?path=/a".into(),
            "https://open?path=/a".into(),
            format!("gitxium://run?path={root}a"),
            "gitxium://open?path=relative".into(),
            "gitxium://open?path=--upload-pack".into(),
            format!("gitxium://open?path={root}a/../../etc"),
            format!("gitxium://open?path={root}a%0Ab"),
            format!("gitxium://open?path={root}a%zz"),
            format!("gitxium://open?path={root}a%+1"),
            format!("gitxium://open?path={root}a%f"),
            format!("gitxium://open?path={root}a%ff"),
            format!("gitxium://open?path={root}a&path={root}b"),
            "gitxium://open?path=//server/share".into(),
            r"gitxium://open?path=\\server\share".into(),
            "gitxium://open?path=/%5Cserver/share".into(),
            "gitxium://open?path=%5C/server/share".into(),
            format!("gitxium://open?path={root}a&commit=HEAD"),
            format!("gitxium://open?path={root}a&commit=--all"),
            format!("gitxium://open?path={root}a&commit=abc"),
            format!("gitxium://open?path={root}{}", "a".repeat(5000)),
        ] {
            assert!(Link::parse(&text).is_err(), "{text}");
        }
    }
}
