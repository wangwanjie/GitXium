//! Which shell runs, and what it finds in its environment.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// The user's shell with its arguments, or the one chosen instead.
pub(crate) fn command(chosen: Option<String>) -> (String, Vec<String>) {
    let program = chosen.unwrap_or_else(usual);
    let arguments = arguments(&program);
    // The library does not quote the program itself on Windows
    let program = if cfg!(windows) && program.contains(' ') {
        format!("\"{program}\"")
    } else {
        program
    };
    (program, arguments)
}

fn usual() -> String {
    if cfg!(windows) {
        // The current PowerShell where it is installed, else the one that comes with the system
        return in_path("pwsh.exe")
            .map_or_else(|| "powershell.exe".to_owned(), |path| path.display().to_string());
    }
    let known = std::env::var("SHELL").ok().filter(|shell| !shell.is_empty());
    known.unwrap_or_else(|| {
        let fallback = if cfg!(target_os = "macos") {
            "/bin/zsh"
        } else {
            "/bin/sh"
        };
        fallback.into()
    })
}

fn arguments(program: &str) -> Vec<String> {
    if cfg!(target_os = "macos") {
        // Only login shells read the profile that sets the PATH there
        return vec!["-l".into()];
    }
    if cfg!(windows) {
        let name = Path::new(program).file_stem().unwrap_or_default();
        return match name.to_string_lossy().to_lowercase().as_str() {
            "pwsh" | "powershell" => vec!["-NoLogo".into()],
            "bash" => vec!["--login".into(), "-i".into()],
            _ => Vec::new(),
        };
    }
    Vec::new()
}

fn in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|path| path.is_file())
}

/// Shells that are installed, for choosing one. Reads the disk.
pub fn shells() -> Vec<String> {
    let mut found: Vec<PathBuf> = if cfg!(windows) {
        let bash = std::env::var_os("ProgramFiles")
            .map(|folder| Path::new(&folder).join(r"Git\bin\bash.exe"))
            .filter(|path| path.is_file());
        ["pwsh.exe", "powershell.exe", "cmd.exe", "wsl.exe"]
            .into_iter()
            .filter_map(in_path)
            .chain(bash)
            .collect()
    } else {
        listed(&std::fs::read_to_string("/etc/shells").unwrap_or_default())
            .into_iter()
            .filter(|path| path.is_file())
            .collect()
    };
    let mut seen = std::collections::HashSet::new();
    // `/bin/sh` and `/usr/bin/sh` are often the same
    found.retain(|path| {
        let name = path.file_name().map(ToOwned::to_owned);
        seen.insert((name, path.canonicalize().ok()))
    });
    found.iter().map(|path| path.display().to_string()).collect()
}

/// The entries of `/etc/shells` that people talk to.
fn listed(text: &str) -> Vec<PathBuf> {
    let silent = ["nologin", "false", "git-shell", "rbash", "tmux", "screen"];
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with('/'))
        .map(PathBuf::from)
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            !silent.contains(&&*name)
        })
        .collect()
}

/// Added to what this program has itself.
pub(crate) fn environment(folder: &Path) -> HashMap<String, String> {
    let mut variables = HashMap::from(
        [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "GitXium"),
            ("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION")),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    if cfg!(unix) {
        if let Some(folder) = folder.to_str() {
            // Keeps the path the user knows where it leads through a link
            variables.insert("PWD".into(), folder.to_owned());
        }
        let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        if !["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(is_set) {
            // Applications started from the Dock have none, and then anything but ASCII is shown as question marks
            let locale = if cfg!(target_os = "macos") {
                "en_US.UTF-8"
            } else {
                "C.UTF-8"
            };
            variables.insert("LANG".into(), locale.into());
        }
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shells_to_talk_to_are_listed() {
        let text = "# comment\n/bin/zsh\n  /bin/bash  \n/usr/sbin/nologin\nrelative\n/usr/bin/tmux\n";
        assert_eq!(listed(text), ["/bin/zsh", "/bin/bash"].map(PathBuf::from));
        assert!(listed("").is_empty());
    }

    #[test]
    fn a_chosen_shell_takes_the_place_of_the_usual_one() {
        assert_eq!(command(Some("/opt/fish".into())).0, "/opt/fish");
        assert!(!command(None).0.is_empty());
        if cfg!(unix) {
            assert!(shells().iter().any(|shell| shell.ends_with("/sh")));
        }
    }
}
