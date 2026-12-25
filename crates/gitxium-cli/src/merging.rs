//! GitXium as the tool of `git mergetool` and `git difftool`: opens a window, waits for it and passes its status on.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command as Process, ExitCode, Stdio},
};

use gitxium_core::{
    ErrorCode, GitError, Result,
    merge::{files::is_nothing, tool},
};
use serde_json::json;

use crate::{
    args::{Cli, Command},
    commands::{self, Outcome, directory, reply},
};

/// `None` for all other commands.
pub fn run(cli: &Cli) -> Option<Result<ExitCode>> {
    let base = directory(cli);
    let full = |path: &Path| {
        // A name for nothing, not one of a file in this folder
        if is_nothing(path) {
            return Ok(path.into());
        }
        std::path::absolute(base.join(path)).map(OsString::from)
    };
    let arguments = match &cli.command {
        Command::Mergetool {
            base,
            local,
            remote,
            merged,
        } => [base, local, remote, merged]
            .into_iter()
            .map(|path| full(path))
            .collect::<std::io::Result<Vec<_>>>()
            .map(|paths| ("--merge", paths)),
        Command::Difftool { local, remote } => {
            // `git difftool --dir-diff` hands over folders
            let kind = if base.join(local).is_dir() {
                "--compare"
            } else {
                "--merge-two"
            };
            let paths = [local, remote].into_iter().map(|path| full(path));
            paths
                .collect::<std::io::Result<Vec<_>>>()
                .map(|paths| (kind, paths))
        }
        _ => return None,
    };
    Some(
        arguments
            .map_err(GitError::from)
            .and_then(|(kind, paths)| wait(kind, paths)),
    )
}

fn wait(kind: &str, paths: Vec<OsString>) -> Result<ExitCode> {
    let missing = || {
        GitError::new(ErrorCode::NotFound, "the GitXium desktop app was not found")
            .with_hint("Install GitXium, or set GITXIUM_APP to the path of the app binary.")
    };
    let status = Process::new(program().ok_or_else(missing)?)
        .arg(kind)
        .args(paths)
        .stdin(Stdio::null())
        .status()
        .map_err(|_| missing())?;
    // Ended by a signal is not finished either
    let code = status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1);
    Ok(ExitCode::from(code))
}

/// The program itself: only that one tells how it ended.
fn program() -> Option<OsString> {
    let (program, _) = commands::app_command(vec![]);
    if program != "open" {
        return Some(program);
    }
    let folders = [
        Some(PathBuf::from("/Applications")),
        gitxium_core::config::home_dir().map(|home| home.join("Applications")),
    ];
    let programs = folders
        .into_iter()
        .flatten()
        .map(|folder| folder.join("GitXium.app/Contents/MacOS/GitXium"));
    programs.into_iter().find(|path| path.is_file()).map(Into::into)
}

/// Shows what makes Git use this program, and writes it when that was asked for.
pub fn set_up(cli: &Cli) -> Outcome {
    let program = std::env::current_exe()
        .and_then(dunce::canonicalize)
        .map_err(GitError::from)?;
    let settings = tool::settings(&program)?;
    let missing: Vec<_> = settings.iter().filter(|setting| !setting.is_set()).collect();
    let write = cli.yes && !cli.dry_run && !missing.is_empty();
    let mut text = String::new();
    for setting in &missing {
        text.push_str(&setting.command());
        text.push('\n');
        if let Some(before) = &setting.before {
            text.push_str(&format!("  # now: {before}\n"));
        }
    }
    if missing.is_empty() {
        text.push_str("Git already uses GitXium.\n");
    } else if write {
        tool::write(&program, &settings)?;
        text.push_str("Written.\n");
    } else {
        text.push_str("Nothing was written. Add --yes to run these commands.\n");
    }
    reply(&json!({ "settings": settings, "written": write }), text)
}
