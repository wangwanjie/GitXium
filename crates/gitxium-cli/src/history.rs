//! Commands that look into the past: searching, the history of lines, reflogs, and saving a version as an archive.

use std::{fmt::Write as _, path::Path};

use gitxium_core::{
    GitError, Repository, Result,
    archive::ArchiveFormat,
    history::Commit,
    line_history::{LineHistoryQuery, LineRange},
    model::RefKind,
    query::SearchQuery,
    runner::Cancel,
};
use serde_json::json;

use crate::{
    commands::{Outcome, line_range, reply},
    output, query,
};

fn commit_text(text: &mut String, commit: &Commit) {
    let _ = writeln!(
        text,
        "{} {} UTC {}  {}",
        output::short(&commit.id),
        output::date(commit.time),
        commit.author,
        commit.subject
    );
}

pub fn search(repo: &Repository, text: &str, limit: usize, print_command: bool, cancel: &Cancel) -> Outcome {
    let query = SearchQuery::parse(text).map_err(|error| error.describe())?;
    if print_command {
        let command = repo.search_command(&query, &[])?;
        let data = json!({
            "command": command.text,
            "dates_differ": command.dates_differ,
            "words_differ": command.words_differ,
        });
        return reply(&data, format!("{}\n", command.text));
    }
    let mut commits = vec![];
    let mut has_more = false;
    repo.search(&query, cancel, &mut |commit| {
        has_more = commits.len() == limit;
        if !has_more {
            commits.push(commit);
        }
        !has_more
    })?;
    let mut text = String::new();
    commits.iter().for_each(|commit| commit_text(&mut text, commit));
    if has_more {
        text.push_str("more: raise --limit\n");
    }
    reply(&json!({ "commits": commits, "has_more": has_more }), text)
}

pub fn lines(
    repo: &Repository,
    path: &str,
    lines: Option<&str>,
    function: Option<&str>,
    revision: Option<&str>,
    limit: usize,
) -> Outcome {
    let range = match (lines, function) {
        (Some(lines), _) => {
            let (start, end) = line_range(lines)?;
            LineRange::Lines { start, end }
        }
        (None, Some(name)) => LineRange::Function {
            name: name.to_owned(),
        },
        (None, None) => return Err(GitError::invalid("pass --lines or --function").into()),
    };
    let request = LineHistoryQuery {
        path: path.to_owned(),
        range,
        revision: revision.map(str::to_owned),
        limit: Some(limit),
    };
    let mut changes = vec![];
    repo.line_history(&request, &Cancel::new(), &mut |change| {
        changes.push(change);
        true
    })?;
    let mut text = String::new();
    for change in &changes {
        commit_text(&mut text, &change.commit);
        for line in query::patch_lines(&change.file) {
            let _ = writeln!(text, "    {line}");
        }
    }
    reply(&json!({ "path": path, "changes": changes }), text)
}

pub fn contains(repo: &Repository, revision: &str, cancel: &Cancel) -> Outcome {
    let commit = repo.resolve(revision)?;
    let refs = repo.refs_containing(&commit, cancel)?;
    let mut text = String::new();
    for found in &refs {
        let kind = match found.kind {
            RefKind::LocalBranch => "branch",
            RefKind::RemoteBranch => "remote",
            RefKind::Tag => "tag",
        };
        let _ = writeln!(text, "{kind:<7} {}", found.name);
    }
    if refs.is_empty() {
        text.push_str("No branch or tag contains it\n");
    }
    reply(&json!({ "commit": commit, "refs": refs }), text)
}

pub fn reflog(repo: &Repository, name: &str, limit: usize) -> Outcome {
    let mut log = repo.reflog(name)?;
    log.truncated |= log.entries.len() > limit;
    log.entries.truncate(limit);
    let mut text = String::new();
    for entry in &log.entries {
        let gone = if entry.exists { "" } else { " (gone)" };
        let _ = writeln!(
            text,
            "{}@{{{}}} {} {} UTC {}{gone}",
            log.name,
            entry.index,
            output::short(&entry.id),
            output::date(entry.time),
            entry.message
        );
    }
    reply(&log, text)
}

pub fn archive(
    repo: &Repository,
    revision: &str,
    output: &Path,
    folder: Option<&str>,
    dry_run: bool,
) -> Outcome {
    let target = absolute(output)?;
    let commit = repo.resolve(revision)?;
    let format = if dry_run {
        ArchiveFormat::of(&target)
    } else {
        Some(repo.export_archive(&commit, folder, &target, &Cancel::new())?)
    };
    let data = json!({
        "commit": commit,
        "file": target,
        "format": format,
        "dry_run": dry_run,
        "replaces": dry_run && target.exists(),
    });
    let done = if dry_run { "Would save" } else { "Saved" };
    reply(
        &data,
        format!("{done} {} as {}\n", output::short(&commit), target.display()),
    )
}

fn absolute(path: &Path) -> Result<std::path::PathBuf> {
    Ok(std::path::absolute(path)?)
}
