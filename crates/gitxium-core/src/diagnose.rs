//! Tells apart why a connection failed, and which setting helps. Works on the words of Git, SSH and curl, which are
//! always English here, and on those of `hosting`.

use serde::Serialize;

use crate::error::{ErrorCode, GitError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The proxy wants a login.
    ProxyAuth,
    /// Nothing answers at the address of the proxy.
    ProxyUnreachable,
    /// The server is there, but does not take connections on this port.
    PortRefused,
    /// The name of the server is unknown.
    HostUnresolved,
    TimedOut,
    Certificate,
    /// The access token or password is wrong, expired or revoked.
    TokenRejected,
    /// Git has no login for this address and may not ask for one here.
    LoginMissing,
    /// The server knows none of the SSH keys that were offered.
    KeyRejected,
    /// This computer has never seen the server's SSH key.
    HostKeyUnknown,
    /// The server's SSH key is another one than before.
    HostKeyChanged,
    /// The repository does not exist, or the account may not see it.
    NoSuchRepository,
    RateLimited,
}

/// Where the problem can be fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Remedy {
    Proxy,
    Accounts,
    SshKeys,
    /// The address of the remote.
    Remote,
    /// Only waiting or another network helps.
    Wait,
}

impl Cause {
    pub fn remedy(self) -> Remedy {
        match self {
            Self::ProxyAuth
            | Self::ProxyUnreachable
            | Self::PortRefused
            | Self::TimedOut
            | Self::Certificate => Remedy::Proxy,
            Self::HostUnresolved | Self::NoSuchRepository => Remedy::Remote,
            Self::TokenRejected | Self::LoginMissing => Remedy::Accounts,
            Self::KeyRejected | Self::HostKeyUnknown | Self::HostKeyChanged => Remedy::SshKeys,
            Self::RateLimited => Remedy::Wait,
        }
    }

    /// The serialized name, which the texts are keyed by.
    pub fn id(self) -> &'static str {
        match self {
            Self::ProxyAuth => "proxy_auth",
            Self::ProxyUnreachable => "proxy_unreachable",
            Self::PortRefused => "port_refused",
            Self::HostUnresolved => "host_unresolved",
            Self::TimedOut => "timed_out",
            Self::Certificate => "certificate",
            Self::TokenRejected => "token_rejected",
            Self::LoginMissing => "login_missing",
            Self::KeyRejected => "key_rejected",
            Self::HostKeyUnknown => "host_key_unknown",
            Self::HostKeyChanged => "host_key_changed",
            Self::NoSuchRepository => "no_such_repository",
            Self::RateLimited => "rate_limited",
        }
    }
}

/// `None` when the failure has nothing to do with a connection, or nobody can tell.
pub fn diagnose(error: &GitError) -> Option<Cause> {
    let connection = matches!(
        error.code,
        ErrorCode::Network
            | ErrorCode::AuthFailed
            | ErrorCode::CommandFailed
            | ErrorCode::NotFound
            | ErrorCode::OutcomeUnknown
    );
    if !connection {
        return None;
    }
    from_text(&error.message)
}

pub(crate) fn from_text(text: &str) -> Option<Cause> {
    let text = text.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    // The first match counts: the more specific reasons come before those they also look like
    let cause = if has(&["remote host identification has changed"]) {
        Cause::HostKeyChanged
    } else if has(&["host key verification failed", "no matching host key fingerprint"]) {
        Cause::HostKeyUnknown
    } else if has(&[
        "permission denied (publickey",
        "no supported authentication methods",
    ]) {
        Cause::KeyRejected
    } else if has(&["(407)", "code 407", "error: 407", "proxy authentication required"]) {
        Cause::ProxyAuth
    } else if has(&["rate limit", "error: 429"]) {
        Cause::RateLimited
    } else if has(&["could not resolve proxy", "by the proxy ", "connect to the proxy ", "host: the proxy "])
        // Git only says where it tried to connect to; over a proxy the address of the server follows elsewhere
        || has(&["proxy connect aborted", "from proxy after connect"])
    {
        Cause::ProxyUnreachable
    } else if has(&[
        "could not resolve host",
        "name or service not known",
        "nodename nor servname",
    ]) {
        Cause::HostUnresolved
    } else if has(&["connection refused", "couldn't connect to server"]) {
        Cause::PortRefused
    } else if has(&["timed out", "timeout"]) {
        Cause::TimedOut
    } else if has(&[
        "ssl certificate problem",
        "certificate verif",
        "server certificate",
    ]) {
        Cause::Certificate
    } else if has(&[
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
    ]) {
        Cause::LoginMissing
    } else if has(&[
        "rejected the access token",
        "authentication failed",
        "invalid username or",
        "error: 401",
        "no access token is stored",
    ]) {
        Cause::TokenRejected
    } else if has(&[
        "repository not found",
        "project you were looking for could not be found",
        "does not appear to be a git repository",
        "error: 404",
    ]) || text.contains("repository '") && text.contains("' not found")
    {
        Cause::NoSuchRepository
    } else {
        return None;
    };
    Some(cause)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_reasons_apart() {
        let cases = [
            (
                "fatal: unable to access 'https://h/a/': Received HTTP code 407 from proxy after CONNECT",
                Cause::ProxyAuth,
            ),
            (
                "fatal: unable to access 'https://h/': Could not resolve proxy: nope",
                Cause::ProxyUnreachable,
            ),
            (
                "connection refused by the proxy http://127.0.0.1:1",
                Cause::ProxyUnreachable,
            ),
            (
                "fatal: unable to access 'https://h/': Failed to connect to h port 443 after 3 ms: Connection refused",
                Cause::PortRefused,
            ),
            (
                "fatal: unable to access 'https://h/': Failed to connect to h port 443 after 3 ms: Couldn't connect to server",
                Cause::PortRefused,
            ),
            (
                "ssh: connect to host h port 22: Connection refused\nfatal: Could not read from remote repository.",
                Cause::PortRefused,
            ),
            (
                "fatal: unable to access 'https://nope/': Could not resolve host: nope",
                Cause::HostUnresolved,
            ),
            (
                "ssh: Could not resolve hostname nope: nodename nor servname provided, or not known",
                Cause::HostUnresolved,
            ),
            (
                "ssh: connect to host h port 22: Operation timed out",
                Cause::TimedOut,
            ),
            (
                "fatal: unable to access 'https://h/': SSL certificate problem: self-signed certificate",
                Cause::Certificate,
            ),
            (
                "remote: Invalid username or token.\nfatal: Authentication failed for 'https://h/'",
                Cause::TokenRejected,
            ),
            (
                "the platform rejected the access token (401): Bad credentials",
                Cause::TokenRejected,
            ),
            (
                "fatal: could not read Username for 'https://h': terminal prompts disabled",
                Cause::LoginMissing,
            ),
            (
                "git@h: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                Cause::KeyRejected,
            ),
            (
                "No ED25519 host key is known for h and you have requested strict checking.\nHost key verification failed.",
                Cause::HostKeyUnknown,
            ),
            (
                "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.",
                Cause::HostKeyChanged,
            ),
            (
                "ERROR: Repository not found.\nfatal: Could not read from remote repository.",
                Cause::NoSuchRepository,
            ),
            (
                "fatal: repository 'https://h/a.git/' not found",
                Cause::NoSuchRepository,
            ),
            (
                "rate limit reached: the platform accepts no more requests for 9 seconds",
                Cause::RateLimited,
            ),
        ];
        for (text, cause) in cases {
            assert_eq!(from_text(text), Some(cause), "{text}");
            assert_eq!(serde_json::json!(cause), cause.id());
        }
        assert_eq!(
            diagnose(&GitError::new(ErrorCode::CommandFailed, "fatal: bad object")),
            None
        );
        // A conflict in a file about timeouts is no timeout
        assert_eq!(
            diagnose(&GitError::new(ErrorCode::Conflict, "CONFLICT in timeout.rs")),
            None
        );
    }
}
