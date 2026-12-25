//! Which proxy the connection to a remote uses. The choice is kept in Git's own configuration, so the terminal and
//! other clients behave the same.

use serde::Serialize;

use crate::{
    error::{GitError, HIDDEN_LOGIN, Result, redact},
    repo::Repository,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "url")]
pub enum Proxy {
    /// Whatever applies to everything else: Git's `http.proxy`, or the settings of the system.
    #[default]
    Inherit,
    /// Connects directly, even when there is a proxy for everything else.
    Direct,
    Custom(String),
}

impl Proxy {
    /// Accepts `host:port` as well, the way curl does.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let invalid = |message: String| {
            GitError::invalid(message)
                .with_hint("Use an address such as http://127.0.0.1:7890 or socks5h://127.0.0.1:1080.")
        };
        let (scheme, rest) = text.split_once("://").unwrap_or(("http", text));
        if !["http", "https", "socks4", "socks4a", "socks5", "socks5h"].contains(&scheme) {
            return Err(invalid(format!("{scheme:?} is not a kind of proxy")));
        }
        let rest = rest.trim_end_matches('/');
        let (login, host) = rest.rsplit_once('@').unwrap_or(("", rest));
        if login.contains(':') {
            return Err(
                GitError::invalid("a proxy address must not contain a password").with_hint(
                    "Leave the password out: this address is stored as plain text. Git asks its credential helper for it.",
                ),
            );
        }
        let port = host
            .rsplit_once(':')
            .map(|(name, port)| (name, port.parse::<u16>()));
        let valid = match port {
            Some((name, Ok(port))) => !name.is_empty() && port > 0,
            Some((_, Err(_))) => false,
            None => !host.is_empty(),
        };
        if !valid
            || text.starts_with('-')
            || rest.contains(|c: char| c.is_whitespace() || c.is_control() || c == '/')
        {
            return Err(invalid(format!("invalid proxy address: {:?}", redact(text))));
        }
        Ok(Self::Custom(format!("{scheme}://{rest}")))
    }

    fn from_config(value: Option<String>) -> Self {
        match value {
            None => Self::Inherit,
            Some(url) if url.is_empty() => Self::Direct,
            Some(url) => Self::Custom(url),
        }
    }

    /// The address with a login made unreadable, for display.
    pub fn address(&self) -> Option<String> {
        let bare = self.without_login()?;
        if !self.has_login() {
            return Some(bare);
        }
        let (scheme, host) = bare.split_once("://").unwrap_or(("http", &bare));
        Some(format!("{scheme}://{HIDDEN_LOGIN}@{host}"))
    }

    /// The address without a login, for editing.
    pub fn without_login(&self) -> Option<String> {
        let Self::Custom(url) = self else {
            return None;
        };
        // Whatever else set it may have left out the kind of proxy, and a password may contain any character
        let (scheme, rest) = match url.split_once("://") {
            Some((scheme, rest)) if !scheme.contains(['@', ':']) => (format!("{scheme}://"), rest),
            _ => (String::new(), url.as_str()),
        };
        let host = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
        Some(format!("{scheme}{host}"))
    }

    pub fn has_login(&self) -> bool {
        matches!(self, Self::Custom(url) if url.contains('@'))
    }
}

impl Repository {
    fn config_value(&self, args: &[&str]) -> Result<Option<String>> {
        let output = self.git().arg("config").args(args).output()?;
        Ok((output.code == 0).then(|| output.line()))
    }

    /// The proxy set for one remote. SSH addresses do not use it.
    pub fn remote_proxy(&self, remote: &str) -> Result<Proxy> {
        self.check_remote(remote)?;
        let key = format!("remote.{remote}.proxy");
        Ok(Proxy::from_config(self.config_value(&["--get", &key])?))
    }

    pub fn set_remote_proxy(&self, remote: &str, proxy: &Proxy) -> Result<()> {
        self.check_remote(remote)?;
        let key = format!("remote.{remote}.proxy");
        let value = match proxy {
            Proxy::Inherit => None,
            Proxy::Direct => Some(String::new()),
            Proxy::Custom(url) => match Proxy::parse(url)? {
                Proxy::Custom(url) => Some(url),
                _ => None,
            },
        };
        self.mutate("remote.set_proxy", remote, |git| {
            match value {
                Some(value) => {
                    git.args(["config", "--local", "--replace-all", &key, &value])
                        .run()?;
                }
                // Removing what is not there is fine
                None if self.config_value(&["--local", "--get-all", &key])?.is_some() => {
                    git.args(["config", "--local", "--unset-all", &key]).run()?;
                }
                None => {}
            }
            Ok(())
        })
    }

    /// The proxy Git would use for an address: that of the remote, or the one configured for the address.
    pub fn proxy_for(&self, remote: Option<&str>, url: &str) -> Result<Proxy> {
        if let Some(remote) = remote {
            let own = self.remote_proxy(remote)?;
            if own != Proxy::Inherit {
                return Ok(own);
            }
        }
        Ok(Proxy::from_config(self.config_value(&[
            "--get-urlmatch",
            "http.proxy",
            url,
        ])?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::ErrorCode, testing::TestRepo};

    #[test]
    fn addresses_are_checked_and_passwords_refused() {
        let custom = |url: &str| Proxy::Custom(url.into());
        assert_eq!(
            Proxy::parse(" 127.0.0.1:7890 ").unwrap(),
            custom("http://127.0.0.1:7890")
        );
        assert_eq!(
            Proxy::parse("socks5h://me@host:1/").unwrap(),
            custom("socks5h://me@host:1")
        );
        for bad in [
            "",
            "ftp://h:1",
            "http://h:x",
            "http://:80",
            "http://a b:1",
            "http://h:1/path",
            "--global",
        ] {
            assert_eq!(
                Proxy::parse(bad).unwrap_err().code,
                ErrorCode::InvalidArgument,
                "{bad}"
            );
        }
        let error = Proxy::parse("http://me:hunter2@host:1").unwrap_err();
        assert!(!format!("{error:?}").contains("hunter2"));
    }

    #[test]
    fn logins_are_neither_shown_nor_offered_for_editing() {
        for (url, bare, shown) in [
            ("http://h:1", "http://h:1", "http://h:1"),
            ("http://me:pw@h:1", "http://h:1", "http://***@h:1"),
            ("http://me:p/w@h:1", "http://h:1", "http://***@h:1"),
            ("me:p://w@h:1", "h:1", "http://***@h:1"),
            ("socks5h://me@h:1", "socks5h://h:1", "socks5h://***@h:1"),
        ] {
            let proxy = Proxy::Custom(url.into());
            assert_eq!(proxy.without_login().as_deref(), Some(bare), "{url}");
            assert_eq!(proxy.address().as_deref(), Some(shown), "{url}");
            assert_eq!(proxy.has_login(), url.contains('@'));
        }
        assert_eq!(Proxy::Direct.without_login(), None);
    }

    #[test]
    fn a_remote_overrides_the_general_proxy_and_undo_takes_it_back() {
        let t = TestRepo::new();
        t.commit("a", "1\n", "First");
        t.git(&["remote", "add", "origin", "https://example.com/a/b.git"]);
        t.git(&["remote", "add", "other", "https://example.com/c/d.git"]);
        t.git(&["config", "http.proxy", "http://general:1"]);
        let url = "https://example.com";
        let general = Proxy::Custom("http://general:1".into());
        assert_eq!(t.repo.proxy_for(Some("origin"), url).unwrap(), general);

        let own = Proxy::parse("socks5://127.0.0.1:1080").unwrap();
        t.repo.set_remote_proxy("origin", &own).unwrap();
        assert_eq!(t.repo.proxy_for(Some("origin"), url).unwrap(), own);
        assert_eq!(t.repo.proxy_for(Some("other"), url).unwrap(), general);
        t.repo.set_remote_proxy("origin", &Proxy::Direct).unwrap();
        assert_eq!(t.repo.proxy_for(Some("origin"), url).unwrap(), Proxy::Direct);
        t.repo.set_remote_proxy("origin", &Proxy::Inherit).unwrap();
        t.repo.set_remote_proxy("origin", &Proxy::Inherit).unwrap();
        assert_eq!(t.repo.remote_proxy("origin").unwrap(), Proxy::Inherit);
        assert_eq!(t.repo.remote_proxy("nope").unwrap_err().code, ErrorCode::NotFound);
    }
}
