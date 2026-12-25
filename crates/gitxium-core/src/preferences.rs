//! The user's own Git settings, which hold for all repositories and for `git` on the command line as well. They lie
//! outside of any repository, so neither snapshots nor undo cover them.

use std::path::PathBuf;

use crate::{
    commit::check_person,
    error::{GitError, Result},
    refs::check_branch,
    runner::{Git, Output},
};

const KEYS: &str = r"^(user\.(name|email)|init\.defaultbranch|commit\.gpgsign)$";

/// What is set for the user. Values that only the whole computer or one repository has are not in here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preferences {
    pub name: Option<String>,
    pub email: Option<String>,
    /// Name of the first branch of new repositories.
    pub default_branch: Option<String>,
    pub sign_commits: bool,
}

/// The file with the user's Git settings.
#[derive(Debug, Clone, Default)]
pub struct GlobalConfig {
    /// `None` leaves it to Git where that file is.
    file: Option<PathBuf>,
}

impl GlobalConfig {
    pub fn of_user() -> Self {
        Self::default()
    }

    /// Another file instead, so that tests never touch the settings of whoever runs them.
    pub fn at(file: impl Into<PathBuf>) -> Self {
        Self {
            file: Some(file.into()),
        }
    }

    fn git(&self) -> Git {
        let git = Git::bare().arg("config");
        match &self.file {
            Some(file) => git.arg("--file").arg(file),
            None => git.arg("--global"),
        }
    }

    pub fn read(&self) -> Result<Preferences> {
        let output = self
            .git()
            .args(["--includes", "--null", "--get-regexp", KEYS])
            .output()?;
        // 1 means that nothing matched, or that there is no such file yet
        expect(&output, &[0, 1])?;
        Ok(parse(&output.text()))
    }

    pub fn set_person(&self, name: &str, email: &str) -> Result<()> {
        // Both are checked before either is written
        let (name, email) = check_person(name, email)?;
        self.write("user.name", name)?;
        self.write("user.email", email)
    }

    /// `None` goes back to Git's own choice.
    pub fn set_default_branch(&self, name: Option<&str>) -> Result<()> {
        match name {
            Some(name) => {
                check_branch(name)?;
                self.write("init.defaultBranch", name)
            }
            None => {
                let git = self.git().writes();
                let output = git.args(["--unset-all", "init.defaultBranch"]).output()?;
                // 5 means that it was not set
                expect(&output, &[0, 5])
            }
        }
    }

    pub fn set_sign_commits(&self, sign: bool) -> Result<()> {
        self.write("commit.gpgSign", if sign { "true" } else { "false" })
    }

    fn write(&self, key: &str, value: &str) -> Result<()> {
        let git = self.git().writes();
        git.args(["--replace-all", key, value]).run().map(drop)
    }
}

fn expect(output: &Output, codes: &[i32]) -> Result<()> {
    if codes.contains(&output.code) {
        return Ok(());
    }
    Err(GitError::from_output(
        "git config",
        &String::from_utf8_lossy(&output.stderr),
    ))
}

/// Reads `key\nvalue\0`. The last of several values wins, as for Git.
fn parse(text: &str) -> Preferences {
    let mut found = Preferences::default();
    for entry in text.split('\0').filter(|entry| !entry.is_empty()) {
        // A key without a value means true
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        let text = Some(value.to_owned()).filter(|value| !value.is_empty());
        match key {
            "user.name" => found.name = text,
            "user.email" => found.email = text,
            "init.defaultbranch" => found.default_branch = text,
            "commit.gpgsign" => {
                let value = value.to_ascii_lowercase();
                found.sign_commits = matches!(value.as_str(), "true" | "yes" | "on" | "1");
            }
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("my config");
        let config = GlobalConfig::at(&file);
        assert_eq!(config.read().unwrap(), Preferences::default());
        // Nothing to take back is no failure
        std::fs::write(&file, "").unwrap();
        config.set_default_branch(None).unwrap();

        config.set_person(" 名 字 ", "a@b.c").unwrap();
        config.set_default_branch(Some("主干/main")).unwrap();
        config.set_sign_commits(true).unwrap();
        let expected = Preferences {
            name: Some("名 字".into()),
            email: Some("a@b.c".into()),
            default_branch: Some("主干/main".into()),
            sign_commits: true,
        };
        assert_eq!(config.read().unwrap(), expected);

        config.set_default_branch(None).unwrap();
        config.set_sign_commits(false).unwrap();
        let now = config.read().unwrap();
        assert!(now.default_branch.is_none() && !now.sign_commits);
    }

    #[test]
    fn other_settings_and_included_files_are_respected() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config");
        std::fs::write(dir.path().join("work"), "[user]\n\temail = work@b.c\n").unwrap();
        std::fs::write(
            &file,
            "[alias]\n\tst = status\n[commit]\n\tgpgSign\n[include]\n\tpath = work\n",
        )
        .unwrap();
        let config = GlobalConfig::at(&file);
        let found = config.read().unwrap();
        assert!(found.sign_commits, "a key without a value means true");
        assert_eq!(found.email.as_deref(), Some("work@b.c"));
        config.set_sign_commits(false).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("st = status"));
    }

    #[test]
    fn bad_values_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = GlobalConfig::at(dir.path().join("config"));
        for (name, email) in [("", "a@b.c"), ("A", ""), ("A\nB", "a@b.c"), ("A", "<a@b.c>")] {
            assert!(config.set_person(name, email).is_err(), "{name:?} {email:?}");
        }
        for name in ["", "-d", "a b", "a..b", "HEAD"] {
            assert!(config.set_default_branch(Some(name)).is_err(), "{name:?}");
        }
        assert_eq!(config.read().unwrap(), Preferences::default());
        std::fs::write(dir.path().join("config"), "[broken").unwrap();
        assert!(config.read().is_err());
    }
}
