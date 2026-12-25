//! GitXium as the program that `git mergetool` and `git difftool` start.

use std::path::{Path, PathBuf};

use crate::{
    error::{GitError, Result},
    runner::Git,
};

/// The name GitXium has in the settings of Git.
pub const NAME: &str = "gitxium";

/// One setting of the user's Git configuration.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Setting {
    pub key: &'static str,
    pub value: String,
    /// What is set now, if anything.
    pub before: Option<String>,
}

impl Setting {
    pub fn is_set(&self) -> bool {
        self.before.as_ref() == Some(&self.value)
    }

    /// The command that writes it, for showing.
    pub fn command(&self) -> String {
        format!("git config --global {} {}", self.key, quoted(&self.value))
    }
}

/// One word for the shell that Git runs these commands with.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn values(program: &str) -> [(&'static str, String); 5] {
    let program = quoted(program);
    [
        ("merge.tool", NAME.to_owned()),
        (
            "mergetool.gitxium.cmd",
            format!(r#"{program} mergetool "$BASE" "$LOCAL" "$REMOTE" "$MERGED""#),
        ),
        // The status tells whether everything was decided, so Git need not ask
        ("mergetool.gitxium.trustExitCode", "true".to_owned()),
        ("diff.tool", NAME.to_owned()),
        (
            "difftool.gitxium.cmd",
            format!(r#"{program} difftool "$LOCAL" "$REMOTE""#),
        ),
    ]
}

/// The command line program that was installed together with the application. `None` when there is none, or when its
/// place changes with every start, as within an AppImage.
pub fn program_beside(app: &Path) -> Option<PathBuf> {
    if std::env::var_os("APPIMAGE").is_some() {
        return None;
    }
    let folder = dunce::canonicalize(app).ok()?.parent()?.to_owned();
    let places: &[&str] = if cfg!(windows) {
        &["cli/gitxium.exe", "gitxium.exe"]
    } else if cfg!(target_os = "macos") {
        &["../Helpers/gitxium", "gitxium"]
    } else {
        &["gitxium"]
    };
    let found = places
        .iter()
        .map(|place| folder.join(place))
        .find(|path| path.is_file())?;
    dunce::canonicalize(found).ok()
}

/// What would be written so that Git starts the given command line program of GitXium. Changes nothing.
pub fn settings(program: &Path) -> Result<Vec<Setting>> {
    let program = program
        .to_str()
        .filter(|_| program.is_absolute())
        .ok_or_else(|| GitError::invalid(format!("not an absolute path: {}", program.display())))?;
    values(program)
        .into_iter()
        .map(|(key, value)| {
            let output = Git::bare().args(["config", "--global", "--get", key]).output()?;
            // Exits with 1 when there is no such setting, which includes having no file at all
            let before = (output.code == 0).then(|| output.text().trim_end_matches(['\n', '\r']).to_owned());
            Ok(Setting { key, value, before })
        })
        .collect()
}

/// Writes settings that were shown before. Refuses when somebody changed one of them since.
pub fn write(program: &Path, shown: &[Setting]) -> Result<()> {
    if settings(program)? != shown {
        return Err(GitError::stale("the Git configuration"));
    }
    for setting in shown.iter().filter(|setting| !setting.is_set()) {
        Git::bare()
            .writes()
            .args(["config", "--global", setting.key, &setting.value])
            .run()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_is_found_next_to_the_application() {
        let folder = tempfile::tempdir().unwrap();
        let app = folder.path().join("gitxium-app");
        std::fs::write(&app, "").unwrap();
        assert_eq!(program_beside(&app), None);
        let name = if cfg!(windows) { "gitxium.exe" } else { "gitxium" };
        std::fs::write(folder.path().join(name), "").unwrap();
        assert!(program_beside(&app).unwrap().ends_with(name));
    }

    #[test]
    fn the_program_stays_one_word_for_the_shell() {
        let settings = values("/Applications/It's here/gitxium");
        assert_eq!(
            settings[1].1,
            r#"'/Applications/It'\''s here/gitxium' mergetool "$BASE" "$LOCAL" "$REMOTE" "$MERGED""#
        );
        assert!(super::settings(Path::new("gitxium")).is_err());
    }
}
