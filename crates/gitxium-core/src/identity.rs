//! Who commits are made as, and where Git takes that from.

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    repo::Repository,
};

/// Which settings a value comes from; the later ones win.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingScope {
    /// The whole computer.
    System,
    /// All repositories of this user.
    Global,
    /// This repository.
    Local,
    /// This worktree only.
    Worktree,
    /// Environment variables of this process, which beat every setting.
    Environment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Sourced {
    pub value: String,
    pub scope: SettingScope,
}

/// The kind of cryptographic signature on commits; a `Signed-off-by` line is something else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Signing {
    /// `openpgp`, `ssh` or `x509`.
    pub format: String,
    /// A key is chosen. Without one, Git picks a key by the email address.
    pub has_key: bool,
}

/// Everything about the author that is safe to show. Contains no key and no password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IdentityInfo {
    pub name: Option<Sourced>,
    pub email: Option<Sourced>,
    /// `None` when commits are not signed.
    pub signing: Option<Signing>,
    /// Programs that remember passwords, by name only.
    pub credential_helpers: Vec<String>,
}

impl IdentityInfo {
    pub fn is_complete(&self) -> bool {
        self.name.is_some() && self.email.is_some()
    }

    /// The repository has an author of its own instead of the one for all repositories.
    pub fn is_own(&self) -> bool {
        [&self.name, &self.email]
            .into_iter()
            .flatten()
            .any(|value| matches!(value.scope, SettingScope::Local | SettingScope::Worktree))
    }
}

const KEYS: &str = r"^(user\.(name|email|signingkey)|author\.(name|email)|commit\.gpgsign|gpg\.format|credential\.(.*\.)?helper)$";

impl Repository {
    /// Reads the author, where it is set, and how commits are signed.
    pub fn identity_info(&self) -> Result<IdentityInfo> {
        let output = self
            .git()
            .args(["config", "--null", "--show-scope", "--get-regexp", KEYS])
            .output()?;
        // 1 means that nothing matched
        if !matches!(output.code, 0 | 1) {
            return Err(GitError::from_output(
                "git config --get-regexp",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        let mut info = read(&output.text());
        for (variable, value) in [
            ("GIT_AUTHOR_NAME", &mut info.name),
            ("GIT_AUTHOR_EMAIL", &mut info.email),
        ] {
            if let Some(text) = std::env::var(variable).ok().filter(|text| !text.is_empty()) {
                *value = Some(Sourced {
                    value: text,
                    scope: SettingScope::Environment,
                });
            }
        }
        Ok(info)
    }

    /// Drops the repository's own author, so that the one for all repositories applies again.
    pub fn clear_identity(&self) -> Result<()> {
        if !self.identity_info()?.is_own() {
            return Err(GitError::new(
                ErrorCode::NotFound,
                "this repository has no author of its own",
            ));
        }
        // Checked before anything goes: half of one author and half of the other would be the worst result
        let count = |options: &[&str], own: fn(&str) -> bool| -> Result<usize> {
            let output = self
                .git()
                .args(["config", "--null", "--show-scope"])
                .args(options)
                .args(["--get-regexp", r"^(user|author)\.(name|email)$"])
                .output()?;
            let text = output.text();
            Ok(text.split('\0').step_by(2).filter(|scope| own(scope)).count())
        };
        let own = |scope: &str| matches!(scope, "local" | "worktree");
        if count(&[], own)? > count(&["--local", "--no-includes"], own)? {
            return Err(GitError::new(
                ErrorCode::InvalidArgument,
                "the author is set for this worktree only, or in a file the configuration includes",
            )
            .with_hint("Nothing was changed. Remove it there; `git config --show-origin --get-regexp user` tells where it is."));
        }
        self.mutate("identity.clear", "", |git| {
            for key in ["user.name", "user.email", "author.name", "author.email"] {
                let output = git
                    .clone()
                    .args(["config", "--local", "--unset-all", key])
                    .output()?;
                // 5 means that the key was not set
                if !matches!(output.code, 0 | 5) {
                    return Err(GitError::from_output(
                        "git config --unset-all",
                        &String::from_utf8_lossy(&output.stderr),
                    ));
                }
            }
            Ok(())
        })
    }
}

/// Reads records of `scope NUL key LF value NUL`.
fn read(text: &str) -> IdentityInfo {
    let mut info = IdentityInfo::default();
    let (mut author_name, mut author_email) = (None, None);
    let (mut signs, mut format, mut has_key) = (false, "openpgp".to_owned(), false);
    let mut fields = text.split('\0');
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        // Git leaves out the line break for a key without a value, which means "true"
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        let scope = match scope {
            "system" => SettingScope::System,
            "global" => SettingScope::Global,
            "worktree" => SettingScope::Worktree,
            "command" => SettingScope::Environment,
            _ => SettingScope::Local,
        };
        // An empty value hides the one before
        let sourced = Some(value.trim())
            .filter(|value| !value.is_empty())
            .map(|value| Sourced {
                value: value.to_owned(),
                scope,
            });
        match key {
            "user.name" => info.name = sourced,
            "user.email" => info.email = sourced,
            "author.name" => author_name = sourced,
            "author.email" => author_email = sourced,
            "user.signingkey" => has_key = sourced.is_some(),
            "commit.gpgsign" => {
                signs = matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1");
            }
            "gpg.format" => format = value.to_owned(),
            _ if value.is_empty() => info.credential_helpers.clear(),
            _ => {
                let name = helper_name(value);
                if !info.credential_helpers.contains(&name) {
                    info.credential_helpers.push(name);
                }
            }
        }
    }
    info.name = author_name.or(info.name);
    info.email = author_email.or(info.email);
    info.signing = signs.then_some(Signing { format, has_key });
    info
}

/// The name of a helper without its arguments, which may contain secrets.
fn helper_name(value: &str) -> String {
    if value.starts_with('!') {
        return "custom".into();
    }
    // Paths may contain escaped blanks; the last part up to its first argument is enough to recognize the program
    let program = value.replace("\\ ", "\u{a0}");
    let program = program.split(' ').next().unwrap_or_default();
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    name.strip_prefix("git-credential-").unwrap_or(name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn record(scope: &str, key: &str, value: &str) -> String {
        format!("{scope}\0{key}\n{value}\0")
    }

    #[test]
    fn the_last_setting_wins_and_keeps_its_source() {
        let text = [
            record("system", "credential.helper", "osxkeychain"),
            record("global", "user.name", "Private"),
            record("global", "user.email", "me@home"),
            record("global", "user.signingkey", "SECRET"),
            record("global", "gpg.format", "ssh"),
            "global\0commit.gpgsign\0".to_owned(),
            record("local", "user.email", "me@work"),
        ]
        .concat();
        let info = read(&text);
        let (name, email) = (info.name.clone().unwrap(), info.email.clone().unwrap());
        assert_eq!(
            (name.value.as_str(), name.scope),
            ("Private", SettingScope::Global)
        );
        assert_eq!(
            (email.value.as_str(), email.scope),
            ("me@work", SettingScope::Local)
        );
        let signing = info.signing.clone().unwrap();
        assert!(signing.format == "ssh" && signing.has_key);
        assert!(info.is_own() && info.is_complete());
        assert!(!format!("{info:?}").contains("SECRET"));
    }

    #[test]
    fn helpers_are_named_without_their_arguments() {
        let text = [
            record("system", "credential.helper", "osxkeychain"),
            record("global", "credential.helper", ""),
            record("global", "credential.helper", "store --file=/private/place"),
            record(
                "global",
                "credential.helper",
                "!f() { echo password=hunter2; }; f",
            ),
            record(
                "global",
                "credential.https://example.com.helper",
                "C:/Program\\ Files/Git/git-credential-manager.exe --token=x",
            ),
        ]
        .concat();
        assert_eq!(read(&text).credential_helpers, ["store", "custom", "manager"]);
    }

    #[test]
    fn a_repository_can_have_its_own_author_and_give_it_up() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.repo.set_identity("Work", "me@work.example", false).unwrap();
        let info = repo.repo.identity_info().unwrap();
        assert_eq!(info.email.unwrap().scope, SettingScope::Local);
        repo.repo.clear_identity().unwrap();
        assert!(!repo.repo.identity_info().unwrap().is_own());
        assert!(repo.repo.clear_identity().is_err());
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["config", "--local", "user.email"]), "me@work.example");
    }

    #[test]
    fn every_kind_of_own_author_is_given_up_or_named() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.git(&["config", "author.name", "Work"]);
        assert!(repo.repo.identity_info().unwrap().is_own());
        repo.repo.clear_identity().unwrap();
        assert!(!repo.repo.identity_info().unwrap().is_own());

        repo.git(&["config", "extensions.worktreeConfig", "true"]);
        repo.git(&["config", "--worktree", "user.name", "Only here"]);
        repo.git(&["config", "user.email", "me@work.example"]);
        assert!(repo.repo.clear_identity().is_err());
        // Nothing is half gone
        assert_eq!(repo.git(&["config", "--local", "user.email"]), "me@work.example");
        assert!(repo.repo.identity_info().unwrap().is_own());
    }
}
