//! Unified errors: a stable code for agents, and a `hint` telling users what to do next.

use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, GitError>;

/// Codes are part of the public CLI and MCP interface: add only, never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    GitNotFound,
    NotARepository,
    InvalidArgument,
    NotFound,
    AlreadyExists,
    DirtyWorktree,
    Conflict,
    NothingToCommit,
    IdentityMissing,
    AuthFailed,
    Network,
    NonFastForward,
    NoUpstream,
    HookFailed,
    Locked,
    Cancelled,
    ConfirmationRequired,
    SecretDetected,
    Io,
    CommandFailed,
    /// Something a preview was based on changed before it was carried out.
    StalePlan,
    /// The connection broke while sending; the remote may or may not have it.
    OutcomeUnknown,
    /// The policy of this session forbids it, or the person who has to approve it did not.
    NotPermitted,
    GitTooOld,
    /// A bare repository has no files, so nothing can be checked out in it.
    NoWorktree,
    /// Changes that are kept on this computer only are in the way of a new version of the same file.
    LocalFilesInTheWay,
    /// Git's settings do not allow this kind of address here, such as a local folder as a submodule.
    TransportBlocked,
}

const NO_WORKTREE_HINT: &str = "Clone this repository into another folder and work there.";

#[derive(Debug, Clone, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct GitError {
    pub code: ErrorCode,
    pub message: String,
    /// Actionable advice in English; the UI shows localized text based on `code`.
    pub hint: Option<String>,
    /// The git arguments that failed, with credentials redacted.
    pub command: Option<String>,
}

impl GitError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            command: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// The repository moved on since the preview, so what was agreed to is not what would happen.
    pub fn stale(what: impl std::fmt::Display) -> Self {
        Self::new(
            ErrorCode::StalePlan,
            format!("changed since it was previewed: {what}"),
        )
        .with_hint("Nothing was changed. Preview it again, then confirm.")
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub(crate) fn no_worktree() -> Self {
        Self::new(
            ErrorCode::NoWorktree,
            "this is a bare repository, which has no working files",
        )
        .with_hint(NO_WORKTREE_HINT)
    }

    /// Classifies git stderr. Git runs with `LC_ALL=C`, so its wording is stable.
    pub fn from_output(args: &str, output: &str) -> Self {
        let text = output.to_ascii_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
        let (code, hint) = if has(&["not a git repository"]) {
            (
                ErrorCode::NotARepository,
                "Open a folder that contains a Git repository, or create one.",
            )
        } else if has(&[
            "must be run in a work tree",
            "is not allowed in a bare repository",
        ]) {
            (ErrorCode::NoWorktree, NO_WORKTREE_HINT)
        } else if text.contains("transport '") && text.contains("' not allowed") {
            (
                ErrorCode::TransportBlocked,
                "Git does not use local folders as submodules, because such an address in a foreign repository could be an attack. Use an address on a server, or allow them yourself in the setting protocol.file.allow.",
            )
        } else if has(&["index.lock", "cannot lock ref", ".lock': file exists"]) {
            (
                ErrorCode::Locked,
                "Another Git process is running. Wait for it to finish and retry.",
            )
        } else if has(&[
            "please tell me who you are",
            "empty ident name",
            "unable to auto-detect email",
            "auto-detection is disabled",
        ]) {
            (ErrorCode::IdentityMissing, "Set user.name and user.email first.")
        } else if has(&[
            "authentication failed",
            "permission denied (publickey",
            "could not read username",
            "terminal prompts disabled",
        ]) {
            (
                ErrorCode::AuthFailed,
                "Check your credentials or SSH key for this remote.",
            )
        } else if has(&[
            "could not resolve host",
            "connection refused",
            "connection timed out",
            "unable to access",
            "failed to connect",
        ]) {
            (
                ErrorCode::Network,
                "Check your network or proxy settings and retry.",
            )
        } else if has(&[
            "non-fast-forward",
            "fetch first",
            "stale info",
            "not possible to fast-forward",
        ]) {
            (
                ErrorCode::NonFastForward,
                "The remote has new commits. Pull first, then push again.",
            )
        } else if has(&["has no upstream branch", "no tracking information"]) {
            (ErrorCode::NoUpstream, "Choose a remote branch to track.")
        } else if has(&[
            "would be overwritten",
            "you have unstaged changes",
            "contains uncommitted changes",
            "contains modified or untracked",
        ]) {
            (ErrorCode::DirtyWorktree, "Commit or stash your changes first.")
        } else if has(&["conflict (", "fix conflicts", "unmerged files", "could not apply"]) {
            (
                ErrorCode::Conflict,
                "Resolve the conflicts, then continue or abort.",
            )
        } else if has(&["nothing to commit", "no changes added to commit"]) {
            (ErrorCode::NothingToCommit, "Stage at least one change first.")
        } else if has(&["already exists"]) {
            (ErrorCode::AlreadyExists, "Choose another name.")
        } else if has(&[
            "unknown revision",
            "bad revision",
            "not a valid object name",
            "pathspec",
            "invalid reference",
            "needed a single revision",
        ]) {
            (ErrorCode::NotFound, "Check that the name or path exists.")
        } else if has(&["hook"]) {
            (
                ErrorCode::HookFailed,
                "A repository hook rejected the operation. Read its output for details.",
            )
        } else {
            (ErrorCode::CommandFailed, "Read the Git output for details.")
        };
        let message = redact(output.trim());
        Self {
            code,
            message: if message.is_empty() {
                "git command failed".into()
            } else {
                message
            },
            hint: Some(hint.into()),
            command: Some(redact(args)),
        }
    }
}

/// Whether git failed because an object it was about to read had just been moved to another pack, as happens when it
/// repacks in the background. Asking again finds the new place. An object that is really lost reads the same, and
/// fails again.
pub(crate) fn was_repacked(output: &str) -> bool {
    let text = output.to_ascii_lowercase();
    // A partial clone lacks objects on purpose
    if text.contains("promisor") {
        return false;
    }
    // The same words also begin messages about passwords and connections
    let names_object = |start: &str| {
        text.match_indices(start).any(|(at, _)| {
            let id = text[at + start.len()..].bytes().take_while(u8::is_ascii_hexdigit);
            id.count() >= 40
        })
    };
    text.contains("failed to traverse parents of commit")
        || [
            "could not read ",
            "unable to read ",
            "unable to read tree ",
            "failed to read object ",
            "bad object ",
            "missing object ",
        ]
        .into_iter()
        .any(names_object)
}

impl From<std::io::Error> for GitError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorCode::Io, error.to_string())
    }
}

/// Stands for a name and password in an address.
pub(crate) const HIDDEN_LOGIN: &str = "***";

/// Removes user names and passwords from URLs so logs and the UI never leak credentials.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find("://") {
        let (head, tail) = rest.split_at(position + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str(HIDDEN_LOGIN);
                out.push_str(&tail[at..end]);
            }
            None => out.push_str(&tail[..end]),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_a_repack() {
        let id = "1234567890123456789012345678901234567890";
        for text in [
            format!("error: Could not read {id}"),
            format!("fatal: Failed to traverse parents of commit {id}"),
            format!("fatal: unable to read tree {id}"),
        ] {
            assert!(was_repacked(&text), "{text}");
        }
        for text in [
            "fatal: could not read Username for 'https://example.com': terminal prompts disabled",
            "fatal: Could not read from remote repository.",
            "fatal: ambiguous argument 'x': unknown revision",
            &format!("error: Could not read {id}\nfatal: could not fetch {id} from promisor remote"),
        ] {
            assert!(!was_repacked(text), "{text}");
        }
    }

    #[test]
    fn redacts_credentials_everywhere() {
        assert_eq!(
            redact("a https://u:p@h.com/x b https://h.com/y@z"),
            "a https://***@h.com/x b https://h.com/y@z"
        );
        assert_eq!(redact("https://tok@h"), "https://***@h");
        assert_eq!(redact("无链接"), "无链接");
    }

    #[test]
    fn classifies_common_failures() {
        let cases = [
            (
                "fatal: not a git repository (or any parent)",
                ErrorCode::NotARepository,
            ),
            (
                "fatal: Unable to create '/x/.git/index.lock': File exists.",
                ErrorCode::Locked,
            ),
            (
                "! [rejected] main -> main (non-fast-forward)",
                ErrorCode::NonFastForward,
            ),
            (
                "fatal: Authentication failed for 'https://x'",
                ErrorCode::AuthFailed,
            ),
            ("CONFLICT (content): Merge conflict in a", ErrorCode::Conflict),
            (
                "fatal: this operation must be run in a work tree",
                ErrorCode::NoWorktree,
            ),
            (
                "fatal: mixed reset is not allowed in a bare repository",
                ErrorCode::NoWorktree,
            ),
            ("fatal: transport 'file' not allowed", ErrorCode::TransportBlocked),
            ("weird", ErrorCode::CommandFailed),
        ];
        for (text, code) in cases {
            assert_eq!(GitError::from_output("x", text).code, code, "{text}");
        }
    }
}
