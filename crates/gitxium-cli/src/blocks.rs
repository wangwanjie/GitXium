//! Blocks and lines of one file: listing them with numbers, and choosing some without ever hitting others.
//!
//! Numbers alone would mean something else as soon as the file changes. So every listing has a version, a choice has
//! to name it, and core compares the blocks once more before it writes.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    fingerprint::digest,
    handover::{Piece, TaskSource},
    index::check_editable,
    model::{DiffOptions, DiffSource, FileDiff, Hunk, LineKind, LineSelection},
};
use serde_json::{Value, json};

use crate::{
    ops::{Operation, Preview, check_path},
    page::{self, Key},
};

/// Longer lines are cut; a line is chosen by its number, so nothing is lost.
const LINE_CHARS: usize = 500;

/// Some blocks, or some lines, of a listing.
#[derive(Debug, Clone, Default)]
pub struct Choice {
    pub version: Option<String>,
    pub blocks: Vec<usize>,
    /// Block and line, both from zero.
    pub lines: Vec<(usize, usize)>,
}

impl Choice {
    pub fn is_empty(&self) -> bool {
        self.version.is_none() && self.blocks.is_empty() && self.lines.is_empty()
    }

    /// The selection, and the blocks as they were listed.
    pub fn of(&self, diff: &FileDiff) -> Result<(LineSelection, Vec<Hunk>)> {
        let hint = "List the blocks of the file first; the reply has their numbers and the version.";
        let Some(expected) = &self.version else {
            return Err(
                GitError::invalid("a choice of blocks or lines needs their `version`").with_hint(hint),
            );
        };
        if *expected != version(diff) {
            return Err(GitError::stale("the blocks of this file"));
        }
        let selection = match (self.blocks.is_empty(), self.lines.is_empty()) {
            (false, true) => LineSelection::Hunks(self.blocks.clone()),
            (true, false) => LineSelection::Lines(self.lines.clone()),
            _ => {
                return Err(GitError::invalid("choose either `blocks` or `lines`").with_hint(hint));
            }
        };
        let changes = |hunk: usize, line: usize| {
            let line = diff.hunks.get(hunk).and_then(|hunk| hunk.lines.get(line));
            line.is_some_and(|line| line.kind != LineKind::Context)
        };
        // An unchanged line among them would silently mean nothing
        let known = match &selection {
            LineSelection::Hunks(blocks) => blocks.iter().all(|block| *block < diff.hunks.len()),
            LineSelection::Lines(lines) => lines.iter().all(|(hunk, line)| changes(*hunk, *line)),
        };
        if !known {
            return Err(GitError::invalid("there is no such block or changed line").with_hint(hint));
        }
        Ok((selection, diff.hunks.clone()))
    }
}

fn version(diff: &FileDiff) -> String {
    digest(format!("{} {:?}", diff.change.path, diff.hunks))[..16].to_owned()
}

pub fn load(repo: &Repository, source: &DiffSource, path: &str) -> Result<FileDiff> {
    check_path(path)?;
    let diff = repo.file_diff(source, path, DiffOptions::default())?;
    if diff.hunks.is_empty() {
        return Err(GitError::new(
            ErrorCode::NotFound,
            format!("{path} has no blocks to choose from"),
        )
        .with_hint("It is unchanged there, binary, or only its name or mode changed. Use the whole file."));
    }
    Ok(diff)
}

/// Lists the blocks with the numbers a choice needs, one page at a time.
pub fn view(
    repo: &Repository,
    source: &DiffSource,
    path: &str,
    cursor: Option<&str>,
    (max_lines, max_bytes): (usize, usize),
) -> Result<Value> {
    let diff = load(repo, source, path)?;
    let version = version(&diff);
    let key = Key::new("blocks", repo.root(), (format!("{source:?}"), path));
    let seen = page::hash(&version);
    let [mut block, mut line] = key.resume(cursor, seen)?;
    let (mut lines_left, mut bytes_left) = (max_lines.max(1), max_bytes);
    let mut blocks = vec![];
    while block < diff.hunks.len() && lines_left > 0 && bytes_left > 0 {
        let hunk = &diff.hunks[block];
        let mut lines = vec![];
        while line < hunk.lines.len() && lines_left > 0 && bytes_left > 0 {
            let shown = &hunk.lines[line];
            let sign = match shown.kind {
                LineKind::Context => " ",
                LineKind::Added => "+",
                LineKind::Removed => "-",
            };
            let text = shown.text.trim_end_matches('\r');
            let cut = text.char_indices().nth(LINE_CHARS).map(|(end, _)| &text[..end]);
            let mut item = json!({ "line": line, "sign": sign, "text": cut.unwrap_or(text) });
            if cut.is_some() {
                item["cut"] = json!(true);
            }
            if shown.no_newline {
                item["no_newline"] = json!(true);
            }
            bytes_left = bytes_left.saturating_sub(item.to_string().len());
            lines_left -= 1;
            lines.push(item);
            line += 1;
        }
        blocks.push(json!({
            "block": block,
            "old_start": hunk.old_start,
            "new_start": hunk.new_start,
            "section": hunk.section,
            "lines": lines,
        }));
        if line == hunk.lines.len() {
            block += 1;
            line = 0;
        }
    }
    let more = block < diff.hunks.len();
    Ok(json!({
        "path": diff.change.path,
        "version": version,
        "total_blocks": diff.hunks.len(),
        "blocks": blocks,
        "lossy": diff.lossy,
        "next_cursor": more.then(|| key.cursor(seen, &[block, line])),
    }))
}

pub fn text(view: &Value) -> String {
    let mut text = String::new();
    for block in view["blocks"].as_array().into_iter().flatten() {
        text.push_str(&format!(
            "block {}  @@ -{} +{} @@ {}\n",
            block["block"],
            block["old_start"],
            block["new_start"],
            block["section"].as_str().unwrap_or_default()
        ));
        for line in block["lines"].as_array().into_iter().flatten() {
            let part = |name: &str| line[name].as_str().unwrap_or_default().to_owned();
            text.push_str(&format!(
                "{:>4}:{:<4} {}{}\n",
                block["block"].as_u64().unwrap_or_default(),
                line["line"].as_u64().unwrap_or_default(),
                part("sign"),
                part("text")
            ));
        }
    }
    text.push_str(&format!(
        "version: {}\n",
        view["version"].as_str().unwrap_or_default()
    ));
    if let Some(cursor) = view["next_cursor"].as_str() {
        text.push_str(&format!("more: --cursor {cursor}\n"));
    }
    text
}

fn count(selection: &LineSelection) -> String {
    match selection {
        LineSelection::Hunks(blocks) => format!("{} block(s)", blocks.len()),
        LineSelection::Lines(lines) => format!("{} line(s)", lines.len()),
    }
}

/// Taking files or parts of them over from a task.
pub fn take(source: TaskSource, pieces: Vec<Piece>, from: String) -> Operation {
    Operation::TakeParts { source, pieces, from }
}

pub fn preview_taking(
    repo: &Repository,
    source: &TaskSource,
    pieces: &[Piece],
    from: &str,
    preview: &mut Preview,
) -> Result<()> {
    let plan = repo.inspect_acceptance(source, pieces)?;
    if !plan.check.fits() {
        let failing = plan.check.files.iter().filter_map(|file| file.problem.clone());
        let reasons: Vec<String> = failing.chain(plan.check.problems.iter().cloned()).collect();
        return Err(GitError::new(
            ErrorCode::Conflict,
            format!("the selected parts do not fit here: {}", reasons.join("; ")),
        )
        .with_hint("Nothing was changed. Take the commits instead; conflicts can then be resolved."));
    }
    let what: Vec<String> = pieces
        .iter()
        .map(|piece| match &piece.part {
            Some(part) => format!("{} of {}", count(part), piece.path),
            None => piece.path.clone(),
        })
        .collect();
    preview.summary = format!("take {} from {from}", what.join(", "));
    preview.taken = plan.check.files;
    preview.notes.push(
        "They arrive as uncommitted changes. The task, its branch and its folder stay as they are.".into(),
    );
    Ok(())
}
pub fn preview_lines(path: &str, unstage: bool, selection: &LineSelection, preview: &mut Preview) {
    let verb = if unstage { "unstage" } else { "stage" };
    preview.summary = format!("{verb} {} of {path}", count(selection));
    preview
        .notes
        .push("Only the index changes; the file on disk stays as it is.".into());
}

/// Staging or unstaging a choice of blocks or lines.
pub fn stage(repo: &Repository, path: &str, unstage: bool, choice: &Choice) -> Result<Operation> {
    let diff = load(repo, &index_source(unstage), path)?;
    check_editable(&diff)?;
    let (selection, seen) = choice.of(&diff)?;
    Ok(Operation::EditLines {
        path: path.to_owned(),
        unstage,
        selection,
        seen,
    })
}

/// What can be staged, or with `staged` what can be unstaged.
pub fn index_source(staged: bool) -> DiffSource {
    if staged {
        DiffSource::Staged
    } else {
        DiffSource::Unstaged
    }
}

/// What the commits of a local branch changed since it left the current one, pinned to commit IDs.
pub fn of_branch(repo: &Repository, branch: &str) -> Result<TaskSource> {
    repo.check_ref_name("refs/heads/", branch)?;
    let to = repo.resolve(&format!("refs/heads/{branch}"))?;
    let bases = repo.merge_bases("HEAD", &to)?;
    match bases.as_slice() {
        [base] => Ok(TaskSource::Committed {
            from: base.clone(),
            to,
        }),
        _ => Err(GitError::invalid(format!(
            "{branch} and the current branch have {} common ancestors, so it is not clear what it changed",
            bases.len()
        ))
        .with_hint("Merge the branch, or copy single commits.")),
    }
}

/// The two sides of `of_branch` for reading.
pub fn range(source: &TaskSource) -> Result<DiffSource> {
    match source {
        TaskSource::Committed { from, to } => Ok(DiffSource::Range {
            from: from.clone(),
            to: to.clone(),
            three_dot: false,
        }),
        TaskSource::Uncommitted { .. } => Err(GitError::invalid("only commits can be read here")),
    }
}

/// Files another branch changed, or a part of one of them, for the worktree an agent has to itself.
pub fn take_from_branch(
    repo: &Repository,
    branch: &str,
    paths: &[String],
    choice: &Choice,
) -> Result<Operation> {
    if repo.git_dir() == repo.common_dir() {
        // Here it would look as if the person had taken the work over
        return Err(GitError::new(
            ErrorCode::NotPermitted,
            "this is the main folder of the project, where only the user takes over work",
        )
        .with_hint("Create a worktree of your own with manage_worktrees and work there."));
    }
    if paths.is_empty() {
        return Err(GitError::invalid("name the files to take in `paths`"));
    }
    if !choice.is_empty() && paths.len() > 1 {
        return Err(GitError::invalid(
            "blocks and lines belong to one file; pass one path",
        ));
    }
    let source = of_branch(repo, branch)?;
    let shown = range(&source)?;
    let changed = repo.changed_files(&shown)?;
    let pieces = paths
        .iter()
        .map(|path| {
            check_path(path)?;
            let file = changed.iter().find(|file| file.path == *path).ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("{branch} did not change {path}"))
                    .with_hint("compare_versions with since_split=true lists the files.")
            })?;
            let (part, seen) = if choice.is_empty() {
                (None, vec![])
            } else {
                let (selection, seen) = choice.of(&load(repo, &shown, path)?)?;
                (Some(selection), seen)
            };
            Ok(Piece {
                path: file.path.clone(),
                old_path: file.old_path.clone(),
                part,
                seen,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(take(source, pieces, branch.to_owned()))
}
