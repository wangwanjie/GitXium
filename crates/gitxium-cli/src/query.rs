//! Read-only queries shared by the command line and the MCP server.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    history::{Commit, HistoryQuery},
    model::{DiffOptions, DiffSource, FileChange, FileDiff, LineKind},
    runner::Cancel,
};
use serde::Serialize;

/// Longer lines are cut, so one minified file cannot flood an agent's context.
const MAX_LINE_CHARS: usize = 500;

#[derive(Debug, Default)]
pub struct LogRequest {
    pub revisions: Vec<String>,
    pub path: Option<String>,
    /// All branches and tags instead of HEAD.
    pub all: bool,
    pub first_parent: bool,
    pub skip: usize,
    pub limit: usize,
}

#[derive(Debug, Serialize)]
pub struct LogPage {
    pub commits: Vec<Commit>,
    pub has_more: bool,
}

pub fn log(repo: &Repository, request: &LogRequest, cancel: &Cancel) -> Result<LogPage> {
    let mut revisions = request.revisions.clone();
    for revision in &revisions {
        gitxium_core::repo::check_revision(revision)?;
    }
    if let Some(path) = &request.path {
        crate::ops::check_path(path)?;
    }
    if revisions.is_empty() && !request.all {
        match repo.resolve("HEAD") {
            Ok(_) => revisions.push("HEAD".to_owned()),
            // A repository without commits has no HEAD yet, which is not an error
            Err(error) if error.code == ErrorCode::NotFound => {
                return Ok(LogPage {
                    commits: Vec::new(),
                    has_more: false,
                });
            }
            Err(error) => return Err(error),
        }
    }
    let wanted = request.skip.saturating_add(request.limit).saturating_add(1);
    let query = HistoryQuery {
        revisions,
        path: request.path.clone(),
        first_parent: request.first_parent,
        limit: Some(wanted),
        ..HistoryQuery::default()
    };
    let mut commits = Vec::new();
    repo.history(&query, cancel, &mut |batch| {
        commits.extend(batch);
        commits.len() < wanted
    })?;
    let has_more = commits.len() >= wanted && request.limit > 0;
    let commits = commits
        .into_iter()
        .skip(request.skip)
        .take(request.limit)
        .collect();
    Ok(LogPage { commits, has_more })
}

/// Chooses the diff sides from the options both entry points accept.
pub fn diff_source(
    staged: bool,
    worktree: bool,
    commit: Option<String>,
    range: Option<String>,
) -> Result<DiffSource> {
    let chosen = usize::from(staged)
        + usize::from(worktree)
        + usize::from(commit.is_some())
        + usize::from(range.is_some());
    if chosen > 1 {
        return Err(GitError::invalid(
            "choose only one of staged, worktree, commit and range",
        ));
    }
    if let Some(id) = commit {
        gitxium_core::repo::check_revision(&id)?;
        return Ok(DiffSource::Commit { id });
    }
    if let Some(range) = range {
        let (from, to, three_dot) = match range.split_once("...") {
            Some((from, to)) => (from, to, true),
            None => match range.split_once("..") {
                Some((from, to)) => (from, to, false),
                None => return Err(GitError::invalid("a range looks like A..B or A...B")),
            },
        };
        gitxium_core::repo::check_revision(from)?;
        gitxium_core::repo::check_revision(to)?;
        return Ok(DiffSource::Range {
            from: from.to_owned(),
            to: to.to_owned(),
            three_dot,
        });
    }
    Ok(if staged {
        DiffSource::Staged
    } else if worktree {
        DiffSource::Worktree
    } else {
        DiffSource::Unstaged
    })
}

/// Changed files, narrowed to the given paths or directories.
pub fn changed(repo: &Repository, source: &DiffSource, paths: &[String]) -> Result<Vec<FileChange>> {
    for path in paths {
        crate::ops::check_path(path)?;
    }
    let mut files = repo.changed_files(source)?;
    if !paths.is_empty() {
        files.retain(|change| {
            paths.iter().any(|path| {
                let path = path.trim_end_matches('/');
                path == "."
                    || change.path == path
                    || change
                        .path
                        .strip_prefix(path)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        });
    }
    Ok(files)
}

pub fn diffs(
    repo: &Repository,
    source: &DiffSource,
    paths: &[String],
    options: DiffOptions,
) -> Result<Vec<FileDiff>> {
    changed(repo, source, paths)?
        .iter()
        .map(|change| repo.file_diff(source, &change.path, options))
        .collect()
}

/// A unified-diff rendering of the hunks, one string per line.
pub fn patch_lines(diff: &FileDiff) -> Vec<String> {
    let mut lines = Vec::new();
    for hunk in &diff.hunks {
        let header = format!(
            "@@ -{},{} +{},{} @@ {}",
            hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count, hunk.section
        );
        lines.push(header.trim_end().to_owned());
        for line in &hunk.lines {
            let marker = match line.kind {
                LineKind::Context => ' ',
                LineKind::Added => '+',
                LineKind::Removed => '-',
            };
            let mut text = format!("{marker}{}", line.text.trim_end_matches('\r'));
            if let Some((end, _)) = text.char_indices().nth(MAX_LINE_CHARS) {
                text.truncate(end);
                text.push_str("… [line cut]");
            }
            lines.push(text);
        }
    }
    lines
}

#[derive(Debug, Serialize)]
pub struct PagedFile {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: gitxium_core::model::ChangeKind,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub binary: bool,
    /// The patch starts here rather than at the beginning of the file's diff.
    pub from_line: usize,
    /// More of this file follows on the next page.
    pub partial: bool,
    pub patch: String,
}

#[derive(Debug, Serialize)]
pub struct DiffPage {
    pub total_files: usize,
    pub files: Vec<PagedFile>,
    /// Pass back to read the next page; absent on the last one.
    pub next_cursor: Option<String>,
}

/// One page of a diff, bounded by a line and a byte budget. The cursor is `file:line`.
pub fn diff_page(
    repo: &Repository,
    source: &DiffSource,
    paths: &[String],
    options: DiffOptions,
    cursor: Option<&str>,
    max_lines: usize,
    max_bytes: usize,
) -> Result<DiffPage> {
    let (mut index, mut offset) = match cursor {
        None => (0, 0),
        Some(cursor) => cursor
            .split_once(':')
            .and_then(|(file, line)| Some((file.parse::<usize>().ok()?, line.parse::<usize>().ok()?)))
            .ok_or_else(|| GitError::invalid("unknown cursor; use next_cursor from the previous page"))?,
    };
    let changes = changed(repo, source, paths)?;
    let mut files = Vec::new();
    let (mut lines_left, mut bytes_left) = (max_lines.max(1), max_bytes.max(1));
    while index < changes.len() && lines_left > 0 && bytes_left > 0 {
        let change = &changes[index];
        let diff = repo.file_diff(source, &change.path, options)?;
        let all = patch_lines(&diff);
        let mut patch = String::new();
        let mut end = offset.min(all.len());
        while end < all.len() && lines_left > 0 {
            let size = all[end].len() + 1;
            // A page always makes progress, even when a single line exceeds the budget
            if size > bytes_left && !(patch.is_empty() && files.is_empty()) {
                bytes_left = 0;
                break;
            }
            patch.push_str(&all[end]);
            patch.push('\n');
            bytes_left = bytes_left.saturating_sub(size);
            lines_left -= 1;
            end += 1;
        }
        let partial = end < all.len();
        if !(partial && patch.is_empty()) {
            files.push(PagedFile {
                path: change.path.clone(),
                old_path: change.old_path.clone(),
                kind: change.kind,
                additions: change.additions,
                deletions: change.deletions,
                binary: diff.binary,
                from_line: offset,
                partial,
                patch,
            });
        }
        if partial {
            offset = end;
            break;
        }
        index += 1;
        offset = 0;
    }
    Ok(DiffPage {
        total_files: changes.len(),
        files,
        next_cursor: (index < changes.len()).then(|| format!("{index}:{offset}")),
    })
}
