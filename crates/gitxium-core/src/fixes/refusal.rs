//! Files a server named when it refused a push.

use std::{collections::HashMap, sync::OnceLock};

use regex::Regex;

use crate::{
    error::{GitError, Result},
    model::Oid,
    repo::Repository,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    /// Larger than the server allows.
    TooLarge,
    /// The server found a password or key in it.
    Secret,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedFile {
    pub path: String,
    /// As the server put it, such as `120.00 MB`.
    pub size: Option<String>,
    pub kind: RefusalKind,
}

/// How a server names a file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Name {
    Path(String),
    Object(Oid),
}

struct Patterns {
    /// GitHub: `File big.bin is 120.00 MB; this exceeds GitHub's file size limit of 100.00 MB`.
    github: Regex,
    /// GitLab push rules: `File "big.bin" is larger than the allowed size of 50 MiB`.
    gitlab: Regex,
    /// GitLab: `- 5f3c… (123 MiB)` below a line about blobs that exceed the limit.
    listed: Regex,
    /// Gitee: `File: 5f3c… 104.43 MB, exceeds 100.00 MB`.
    gitee: Regex,
    /// Secret scanning of GitHub: `path: config/app.yml:12` below a line about push protection.
    secret: Regex,
}

fn patterns() -> Option<&'static Patterns> {
    static PATTERNS: OnceLock<Option<Patterns>> = OnceLock::new();
    const ID: &str = "([0-9a-f]{64}|[0-9a-f]{40})";
    PATTERNS
        .get_or_init(|| {
            Some(Patterns {
                github: Regex::new(r"\bFile (.+) is ([\d.,]+ ?[KMGT]i?B); this exceeds .*file size limit")
                    .ok()?,
                gitlab: Regex::new(r#"\bFile "(.+)" is larger than the allowed size"#).ok()?,
                listed: Regex::new(&format!(r"^\s*-\s*{ID}\s*\(([\d.,]+ ?[KMGT]?i?B)\)")).ok()?,
                gitee: Regex::new(&format!(
                    r"\bFile:? \[?{ID}\]?,? (?:size )?([\d.,]+ ?[KMGT]i?B),? exceeds"
                ))
                .ok()?,
                secret: Regex::new(r"^\s*path: (.+?):\d+\s*$").ok()?,
            })
        })
        .as_ref()
}

fn parse(message: &str) -> Vec<(Name, Option<String>, RefusalKind)> {
    let Some(patterns) = patterns() else {
        return vec![];
    };
    let lower = message.to_lowercase();
    let lists_blobs = lower.contains("exceed") && lower.contains("limit");
    let lists_secrets = lower.contains("push protection") || lower.contains("contain secrets");
    let mut found: Vec<(Name, Option<String>, RefusalKind)> = vec![];
    for line in message.lines() {
        let line = line.trim_start().strip_prefix("remote:").unwrap_or(line);
        let text =
            |captures: &regex::Captures<'_>, ix: usize| captures.get(ix).map(|part| part.as_str().to_owned());
        let named = if let Some(captures) = patterns.github.captures(line) {
            text(&captures, 1).map(|path| (Name::Path(path), text(&captures, 2), RefusalKind::TooLarge))
        } else if let Some(captures) = patterns.gitlab.captures(line) {
            text(&captures, 1).map(|path| (Name::Path(path), None, RefusalKind::TooLarge))
        } else if let Some(captures) = patterns.gitee.captures(line) {
            text(&captures, 1).map(|id| (Name::Object(id), text(&captures, 2), RefusalKind::TooLarge))
        } else if let Some(captures) = patterns.listed.captures(line).filter(|_| lists_blobs) {
            text(&captures, 1).map(|id| (Name::Object(id), text(&captures, 2), RefusalKind::TooLarge))
        } else if let Some(captures) = patterns.secret.captures(line).filter(|_| lists_secrets) {
            text(&captures, 1).map(|path| (Name::Path(path), None, RefusalKind::Secret))
        } else {
            None
        };
        // The same file is named once for every version or place
        if let Some(named) = named
            && !found.iter().any(|known| known.0 == named.0)
        {
            found.push(named);
        }
    }
    found
}

/// Whether a server refused a push because of certain files. Cheap, for deciding whether to ask `refused_files`.
pub fn names_files(error: &GitError) -> bool {
    !parse(&error.message).is_empty()
}

/// The files as far as the message has their names. Some servers only tell the ID of the content.
pub fn refused_paths(error: &GitError) -> Vec<String> {
    parse(&error.message)
        .into_iter()
        .filter_map(|(name, ..)| match name {
            Name::Path(path) => Some(path),
            Name::Object(_) => None,
        })
        .collect()
}

impl Repository {
    /// The files because of which a server refused a push. Empty for any other error.
    pub fn refused_files(&self, error: &GitError) -> Result<Vec<RefusedFile>> {
        let named = parse(&error.message);
        let mut paths: HashMap<Oid, String> = HashMap::new();
        if named.iter().any(|(name, ..)| matches!(name, Name::Object(_))) {
            // What was refused is on no remote, whichever branch it was
            let output = self
                .git()
                .args(["rev-list", "--objects", "--branches", "--tags", "HEAD"])
                .args(["--not", "--remotes"])
                .run()?
                .text();
            for (id, path) in output.lines().filter_map(|line| line.split_once(' ')) {
                if !path.is_empty() {
                    paths.insert(id.to_owned(), path.to_owned());
                }
            }
        }
        let mut files: Vec<RefusedFile> = vec![];
        for (name, size, kind) in named {
            let path = match name {
                Name::Path(path) => Some(path),
                Name::Object(id) => paths.get(&id).cloned(),
            };
            if let Some(path) = path
                && !files.iter().any(|file| file.path == path)
            {
                files.push(RefusedFile { path, size, kind });
            }
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_name_files_in_their_own_ways() {
        let id = "5f3c1e0a5f3c1e0a5f3c1e0a5f3c1e0a5f3c1e0a";
        let github = "remote: error: Trace: 1\nremote: error: See https://gh.io/lfs for more information.\n\
            remote: error: File assets/big file.bin is 120.00 MB; this exceeds GitHub's file size limit of 100.00 MB\n\
            remote: error: GH001: Large files detected. You may want to try Git Large File Storage.\n\
            ! [remote rejected] main -> main (pre-receive hook declined)";
        assert_eq!(
            parse(github),
            [(
                Name::Path("assets/big file.bin".into()),
                Some("120.00 MB".into()),
                RefusalKind::TooLarge
            )]
        );
        let rule = "remote: GitLab: File \"a/b.zip\" is larger than the allowed size of 50 MiB. Use Git LFS";
        assert_eq!(parse(rule)[0].0, Name::Path("a/b.zip".into()));
        let blobs = format!(
            "remote: GitLab: You are attempting to check in one or more blobs which exceed the 100MiB limit:\n\
             remote: \nremote: - {id} (123 MiB)\nremote: To resolve this error"
        );
        assert_eq!(
            parse(&blobs),
            [(
                Name::Object(id.into()),
                Some("123 MiB".into()),
                RefusalKind::TooLarge
            )]
        );
        let gitee = format!("remote: error: File: {id} 104.43 MB, exceeds 100.00 MB.");
        assert_eq!(parse(&gitee)[0].0, Name::Object(id.into()));
        let secret = "remote: error: GH013: Repository rule violations found for refs/heads/main.\n\
            remote: - GITHUB PUSH PROTECTION\nremote:     - Push cannot contain secrets\n\
            remote:         - commit: 8728dbe67\nremote:           path: config/app.yml:4\n\
            remote:         - commit: 8728dbe68\nremote:           path: config/app.yml:9";
        assert_eq!(
            parse(secret),
            [(Name::Path("config/app.yml".into()), None, RefusalKind::Secret)]
        );
    }

    #[test]
    fn other_refusals_name_nothing() {
        for text in [
            "! [rejected] main -> main (non-fast-forward)",
            "remote: File naming rules: use a short path: like this",
            "remote: path: a.rs:4",
            "remote: - 5f3c1e0a5f3c1e0a5f3c1e0a5f3c1e0a5f3c1e0a (12 MiB)",
        ] {
            assert_eq!(parse(text), [], "{text}");
        }
    }
}
