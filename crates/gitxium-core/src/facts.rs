//! What a repository is like, for someone who looks into a problem: its format and the settings that change how Git
//! behaves. Nothing here tells what the repository is about, whose it is or where it is.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::{
    error::{GitError, Result},
    repo::Repository,
};

/// Settings worth knowing. Names with a part of the user's own, such as `remote.<name>.url`, do not belong here.
const SETTINGS: [&str; 36] = [
    "commit.gpgsign",
    "core.autocrlf",
    "core.bare",
    "core.commitgraph",
    "core.compression",
    "core.eol",
    "core.filemode",
    "core.fsmonitor",
    "core.hookspath",
    "core.ignorecase",
    "core.longpaths",
    "core.precomposeunicode",
    "core.quotepath",
    "core.safecrlf",
    "core.sparsecheckout",
    "core.splitindex",
    "core.sshcommand",
    "core.symlinks",
    "core.untrackedcache",
    "credential.helper",
    "extensions.objectformat",
    "extensions.partialclone",
    "extensions.refstorage",
    "extensions.worktreeconfig",
    "feature.manyfiles",
    "fetch.prune",
    "gpg.format",
    "http.proxy",
    "http.sslbackend",
    "index.version",
    "merge.conflictstyle",
    "protocol.version",
    "pull.ff",
    "pull.rebase",
    "push.default",
    "rerere.enabled",
];

/// Values with a meaning to Git. Anything else may be a path, a command or a name.
const VALUES: [&str; 33] = [
    "always",
    "auto",
    "crlf",
    "current",
    "diff3",
    "false",
    "files",
    "if-asked",
    "input",
    "interactive",
    "lf",
    "matching",
    "merge",
    "merges",
    "native",
    "no",
    "nothing",
    "off",
    "on",
    "only",
    "openpgp",
    "openssl",
    "reftable",
    "schannel",
    "sha1",
    "sha256",
    "simple",
    "ssh",
    "true",
    "upstream",
    "warn",
    "x509",
    "zdiff3",
];

/// Stands for a value that is not told.
const SET: &str = "(set)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Facts {
    pub bare: bool,
    /// One of several worktrees, and not the first.
    pub linked_worktree: bool,
    pub shallow: bool,
    /// Git treats letters beyond ASCII and spaces in special ways in many places.
    pub path_has_spaces: bool,
    pub path_beyond_ascii: bool,
    pub path_length: usize,
    /// By name. Of several values the last one counts, as for Git.
    pub settings: BTreeMap<String, String>,
}

impl Repository {
    pub fn facts(&self) -> Result<Facts> {
        let path = self.root().to_string_lossy();
        Ok(Facts {
            bare: self.is_bare(),
            linked_worktree: self.git_dir() != self.common_dir(),
            shallow: self.is_shallow()?,
            path_has_spaces: path.contains(' '),
            path_beyond_ascii: !path.is_ascii(),
            path_length: path.chars().count(),
            settings: self.telling_settings()?,
        })
    }

    fn telling_settings(&self) -> Result<BTreeMap<String, String>> {
        let names: Vec<String> = SETTINGS.iter().map(|name| name.replace('.', r"\.")).collect();
        let pattern = format!("^({})$", names.join("|"));
        let output = self
            .git()
            .args(["config", "--null", "--get-regexp", &pattern])
            .output()?;
        // 1 means that there are none
        if !matches!(output.code, 0 | 1) {
            return Err(GitError::from_output(
                "git config",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        Ok(parse(&String::from_utf8_lossy(&output.stdout)))
    }
}

/// Reads `key\nvalue\0`.
fn parse(text: &str) -> BTreeMap<String, String> {
    text.split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            // A key without a value means true
            let (name, value) = entry.split_once('\n').unwrap_or((entry, "true"));
            let value = value.to_ascii_lowercase();
            let is_number = value.len() <= 4 && value.bytes().all(|byte| byte.is_ascii_digit());
            let is_known = VALUES.contains(&value.as_str()) || is_number;
            (name.to_owned(), if is_known { value } else { SET.to_owned() })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn settings_are_told_without_what_is_personal_in_them() {
        let test = TestRepo::new();
        for (name, value) in [
            ("core.autocrlf", "Input"),
            ("core.hooksPath", "/Users/someone/hooks"),
            ("http.proxy", "http://me:secret@proxy.example.com"),
            ("pull.rebase", "true"),
            ("remote.private-name.url", "https://example.com/private"),
            ("index.version", "4"),
        ] {
            test.git(&["config", name, value]);
        }
        let facts = Repository::open(test.path()).unwrap().facts().unwrap();
        let value = |name: &str| facts.settings.get(name).map(String::as_str);
        assert_eq!(value("core.autocrlf"), Some("input"));
        assert_eq!(value("core.hookspath"), Some(SET));
        assert_eq!(value("http.proxy"), Some(SET));
        assert_eq!(value("pull.rebase"), Some("true"));
        assert_eq!(value("index.version"), Some("4"));
        assert!(!facts.bare && !facts.shallow && !facts.linked_worktree);
        let text = serde_json::to_string(&facts).unwrap();
        for secret in ["someone", "secret", "example", "private"] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[test]
    fn a_setting_without_a_value_is_on_and_the_last_one_counts() {
        let found = parse("core.bare\0pull.ff\nonly\0pull.ff\nfalse\0index.version\n123456\0");
        assert_eq!(found["core.bare"], "true");
        assert_eq!(found["pull.ff"], "false");
        assert_eq!(found["index.version"], SET);
    }
}
