//! What a branch lacks: commits that never came over, and changes that a merge would leave out because they were taken
//! back before.

use std::fmt::Write as _;

use gitxium_core::{
    Repository, Result,
    missing::{MissingCommits, MissingState},
    rewrite::CommitTitle,
    runner::Cancel,
    taken_back::TakenBackSearch,
};
use serde_json::{Value, json};

use crate::{
    commands::{Outcome, reply},
    output,
    page::{self, Key, LIST_LIMIT},
};

fn title(title: &CommitTitle) -> Value {
    json!({ "id": title.id, "subject": title.subject })
}

/// The state as a word, and the commit it is about.
fn state(state: &MissingState) -> (&'static str, Option<&CommitTitle>) {
    match state {
        MissingState::Missing => ("missing", None),
        MissingState::SameChange => ("same_change", None),
        MissingState::TakenBack { by } => ("taken_back", Some(by)),
        MissingState::Reverted { by } => ("reverted", Some(by)),
        MissingState::Reverts { what } => ("reverts", Some(what)),
    }
}

fn describe(found: &MissingCommits) -> Vec<Value> {
    let commits = found.commits.iter();
    commits
        .map(|commit| {
            let (state, other) = state(&commit.state);
            json!({
                "id": commit.title.id,
                "subject": commit.title.subject,
                "author": commit.author,
                "time": commit.time,
                "state": state,
                "is_missing": commit.state.is_missing(),
                "related": other.map(title),
            })
        })
        .collect()
}

fn header(found: &MissingCommits) -> Value {
    json!({
        "source": found.source,
        "target": found.target,
        "missing": found.missing_count(),
        "total": found.total,
        "merges_not_listed": found.merges,
        "copies_not_recognized": found.uncompared,
        "reverts_incomplete": found.incomplete,
    })
}

pub fn view(
    repo: &Repository,
    source: &str,
    target: &str,
    cursor: Option<&str>,
    cancel: &Cancel,
) -> Result<Value> {
    let found = repo.missing_commits(source, target, cancel)?;
    let mut data = header(&found);
    let key = Key::new("missing", repo.root(), (source, target));
    let version = format!("{}..{}", found.target, found.source);
    data["commits"] = json!(page::list(&key, describe(&found), &version, cursor, LIST_LIMIT)?);
    Ok(data)
}

pub fn run(repo: &Repository, source: &str, target: &str) -> Outcome {
    let found = repo.missing_commits(source, target, &Cancel::new())?;
    let mut text = String::new();
    for commit in &found.commits {
        let (word, other) = state(&commit.state);
        let other = other.map_or_else(String::new, |other| format!(" ({})", output::short(&other.id)));
        let _ = writeln!(
            text,
            "{:<11} {} {} {}{other}",
            word.replace('_', " "),
            output::short(&commit.title.id),
            output::date(commit.time),
            commit.title.subject
        );
    }
    let _ = writeln!(
        text,
        "{} commit(s) of {source} are missing in {target}",
        found.missing_count()
    );
    if found.uncompared {
        text.push_str(
            "Too many commits to recognize copies, so some of them may be there under another ID.\n",
        );
    }
    if found.incomplete {
        text.push_str("Only the latest history was searched for reverts.\n");
    }
    let mut data = header(&found);
    data["commits"] = json!(describe(&found));
    reply(&data, text)
}

/// For the preview of a merge or rebase. `None` when nothing is left out, as far as that was looked at.
pub fn taken_back(search: &TakenBackSearch) -> Option<Value> {
    (!search.found.is_empty() || search.incomplete).then(|| {
        let found = search.found.iter().map(|found| {
            json!({
                "revert": title(&found.revert),
                "took_back": title(&found.original),
                "is_merge": found.is_merge,
                "commits": found.commits.iter().map(title).collect::<Vec<_>>(),
                "commit_count": found.count,
            })
        });
        json!({ "reverts": found.collect::<Vec<_>>(), "incomplete": search.incomplete })
    })
}
