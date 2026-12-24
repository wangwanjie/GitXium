//! Read-only queries shared by the command line and the MCP server.

use std::{
    collections::BTreeMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Read,
    time::UNIX_EPOCH,
};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    history::{Commit, HistoryQuery},
    model::{ChangeKind, DiffOptions, DiffSource, FileChange, FileDiff, LineKind},
    runner::Cancel,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::page::{self, Key, LIST_LIMIT, Page};

/// Longer lines are cut, so one minified file cannot flood an agent's context.
const MAX_LINE_CHARS: usize = 500;
const LINE_CUT: &str = "… [line cut]";
/// History reads this many commits in one order; asking for fewer could order pages differently.
const STABLE_HISTORY: usize = 201;
/// Larger worktree files are fingerprinted by size and time instead of content.
const HASH_LIMIT: u64 = 8 * 1024 * 1024;
/// The size of a diff page, so that one reply cannot flood an agent's context.
pub const PAGE_LINES: usize = 400;
pub const PAGE_LINES_MAX: usize = 1500;
pub const PAGE_BYTES: usize = 40_000;

#[derive(Debug, Default)]
pub struct LogRequest {
    pub revisions: Vec<String>,
    pub path: Option<String>,
    /// All branches and tags instead of HEAD.
    pub all: bool,
    pub first_parent: bool,
    pub skip: usize,
    pub limit: usize,
    /// `next_cursor` of the previous page; replaces `skip`.
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LogPage {
    pub commits: Vec<Commit>,
    pub has_more: bool,
    /// Commits the query matches; unknown when only one path is followed through renames.
    pub total: Option<usize>,
    pub next_cursor: Option<String>,
    pub omitted_reason: Option<&'static str>,
}

pub fn log(repo: &Repository, request: &LogRequest, cancel: &Cancel) -> Result<LogPage> {
    let mut revisions = request.revisions.clone();
    for revision in &revisions {
        gitxium_core::repo::check_revision(revision)?;
    }
    if let Some(path) = &request.path {
        crate::ops::check_path(path)?;
    }
    if request.cursor.is_some() && request.skip > 0 {
        return Err(GitError::invalid("pass either `cursor` or `skip`"));
    }
    if revisions.is_empty() && !request.all {
        match repo.resolve("HEAD") {
            Ok(_) => revisions.push("HEAD".to_owned()),
            // A repository without commits has no HEAD yet, which is not an error
            Err(error) if error.code == ErrorCode::NotFound && request.cursor.is_none() => {
                return Ok(LogPage {
                    commits: Vec::new(),
                    has_more: false,
                    total: Some(0),
                    next_cursor: None,
                    omitted_reason: None,
                });
            }
            Err(error) => return Err(error),
        }
    }
    let key = Key::new(
        "history",
        repo.root(),
        (
            &request.revisions,
            &request.path,
            request.all,
            request.first_parent,
        ),
    );
    // Reading commit ids instead of names keeps the page at the version the cursor records
    let tips = tips(repo, &revisions)?;
    let version = page::hash(&tips);
    let [position] = key.resume(request.cursor.as_deref(), version)?;
    let skip = if request.cursor.is_some() {
        position
    } else {
        request.skip
    };
    let revisions = if revisions.is_empty() { revisions } else { tips };
    let wanted = skip.saturating_add(request.limit).saturating_add(1);
    let query = HistoryQuery {
        revisions: revisions.clone(),
        path: request.path.clone(),
        first_parent: request.first_parent,
        limit: Some(wanted.max(STABLE_HISTORY)),
        ..HistoryQuery::default()
    };
    let mut commits = Vec::new();
    repo.history(&query, cancel, &mut |batch| {
        commits.extend(batch);
        commits.len() < wanted
    })?;
    // With `all` git reads the refs itself, so look again that they did not move meanwhile
    if revisions.is_empty() && page::hash(tips_of_all(repo)?) != version {
        return Err(page::stale());
    }
    let has_more = commits.len() >= wanted && request.limit > 0;
    let commits: Vec<Commit> = commits.into_iter().skip(skip).take(request.limit).collect();
    let end = skip + commits.len();
    let total = if !has_more {
        (!commits.is_empty() || skip == 0).then_some(end)
    } else if request.path.is_some() {
        None
    } else {
        Some(count(repo, &revisions, request.first_parent)?)
    };
    Ok(LogPage {
        commits,
        has_more,
        total,
        next_cursor: has_more.then(|| key.cursor(version, &[end])),
        omitted_reason: has_more.then_some("page_limit"),
    })
}

/// The commits the revisions name now; every ref when there are none.
fn tips(repo: &Repository, revisions: &[String]) -> Result<Vec<String>> {
    if revisions.is_empty() {
        return tips_of_all(repo);
    }
    // `check_revision` has refused anything starting with `-`
    let output = repo.git().arg("rev-parse").args(revisions).arg("--").run()?;
    Ok(output
        .text()
        .lines()
        .filter(|line| *line != "--")
        .map(str::to_owned)
        .collect())
}

fn tips_of_all(repo: &Repository) -> Result<Vec<String>> {
    let refs = repo
        .git()
        .args(["for-each-ref", "--format=%(objectname) %(refname)"])
        .args(["refs/heads", "refs/tags", "refs/remotes"])
        .run()?
        .text();
    let head = repo
        .git()
        .args(["rev-parse", "-q", "--verify", "HEAD"])
        .output()?
        .line();
    Ok(refs.lines().map(str::to_owned).chain([head]).collect())
}

fn count(repo: &Repository, revisions: &[String], first_parent: bool) -> Result<usize> {
    let mut git = repo.git().args(["rev-list", "--count"]);
    if first_parent {
        git = git.arg("--first-parent");
    }
    git = if revisions.is_empty() {
        git.args(["--ignore-missing", "--branches", "--tags", "--remotes", "HEAD"])
    } else {
        git.args(revisions)
    };
    let text = git.arg("--").run()?.line();
    text.parse()
        .map_err(|_| GitError::new(ErrorCode::CommandFailed, "git did not count the commits"))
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
                text.push_str(LINE_CUT);
            }
            lines.push(text);
        }
    }
    lines
}

/// Why a file has a patch or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    Text,
    Binary,
    /// Nothing to show line by line: an empty file, a pure rename or a change of mode.
    Empty,
    /// The content could not be read, so nothing is known about it.
    Unreadable,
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
    pub state: FileState,
    /// `permission_denied` or `read_failed` when the state is `unreadable`.
    pub unreadable_reason: Option<&'static str>,
    /// Lines of this patch that were shortened.
    pub cut_lines: usize,
    /// The content is not valid UTF-8 and is shown with replacement characters.
    pub lossy: bool,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DiffPage {
    pub total_files: usize,
    pub files: Vec<PagedFile>,
    /// Pass back to read the next page; absent on the last one.
    pub next_cursor: Option<String>,
    /// Files that are not complete yet, counting one that continues.
    pub omitted: usize,
    /// The budget that ended this page: `line_budget`, `byte_budget` or `file_limit`.
    pub omitted_reason: Option<&'static str>,
}

/// Names commits by id, so that later pages cannot follow a branch that moved.
fn pin(repo: &Repository, source: &DiffSource) -> Result<DiffSource> {
    Ok(match source {
        DiffSource::Commit { id } => DiffSource::Commit {
            id: repo.resolve(id)?,
        },
        DiffSource::Range { from, to, three_dot } => DiffSource::Range {
            from: repo.resolve(from)?,
            to: repo.resolve(to)?,
            three_dot: *three_dot,
        },
        other => other.clone(),
    })
}

/// The changed files and a number that differs whenever their diff does.
fn snapshot(repo: &Repository, source: &DiffSource, paths: &[String]) -> Result<(Vec<FileChange>, u64)> {
    let changes = changed(repo, source, paths)?;
    let mut hasher = DefaultHasher::new();
    // Ids never change their content, so they stand for the whole diff
    if let DiffSource::Commit { .. } | DiffSource::Range { .. } = source {
        format!("{source:?}").hash(&mut hasher);
        return Ok((changes, hasher.finish()));
    }
    for change in &changes {
        (&change.path, &change.old_path, change.kind).hash(&mut hasher);
    }
    let staged = matches!(
        source,
        DiffSource::Staged | DiffSource::Local { staged: true, .. }
    );
    // The object ids and modes git holds for both sides
    // Without the setting `git diff` may rewrite the index, which a read must not do
    let mut git = repo.git().args(["-c", "diff.autoRefreshIndex=false"]);
    git = git.args([
        "diff",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--no-ext-diff",
        "-z",
    ]);
    if let DiffSource::Local { commit, .. } = source {
        // Both the commit and the direction decide what the diff says
        format!("{source:?}").hash(&mut hasher);
        if staged {
            git = git.arg("--cached");
        }
        git = git.args(commit);
    } else if staged {
        git = git.arg("--cached");
    } else if *source == DiffSource::Worktree
        && let Ok(head) = repo.resolve("HEAD")
    {
        git = git.arg(head);
    }
    let raw = git.arg("--").run()?.text();
    let unmerged = repo.git().args(["ls-files", "-u", "-z", "--"]).run()?.text();
    let mut ids: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut fields = raw.split('\0');
    while let (Some(info), Some(path)) = (fields.next(), fields.next()) {
        ids.entry(path).or_default().push(info);
    }
    for record in unmerged.split('\0') {
        if let Some((info, path)) = record.split_once('\t') {
            ids.entry(path).or_default().push(info);
        }
    }
    for change in &changes {
        for path in std::iter::once(&change.path).chain(&change.old_path) {
            ids.get(path.as_str()).hash(&mut hasher);
        }
        // git does not record what is in the worktree, so read it
        if !staged {
            if change.is_submodule && change.kind != ChangeKind::Untracked {
                format!(
                    "{:?}",
                    repo.file_diff(source, &change.path, DiffOptions::default())?
                        .hunks
                )
                .hash(&mut hasher);
            } else {
                hash_file(repo, &change.path, &mut hasher);
            }
        }
    }
    Ok((changes, hasher.finish()))
}

fn hash_file(repo: &Repository, path: &str, hasher: &mut DefaultHasher) {
    let full = repo.root().join(path);
    let mut read = || -> std::io::Result<()> {
        let meta = full.symlink_metadata()?;
        meta.permissions().readonly().hash(hasher);
        #[cfg(unix)]
        std::os::unix::fs::PermissionsExt::mode(&meta.permissions()).hash(hasher);
        if meta.is_symlink() {
            fs::read_link(&full)?.hash(hasher);
        } else if meta.len() > HASH_LIMIT {
            meta.len().hash(hasher);
            meta.modified()?.duration_since(UNIX_EPOCH).ok().hash(hasher);
        } else if meta.is_file() {
            let mut file = fs::File::open(&full)?;
            let mut buffer = [0u8; 16 * 1024];
            loop {
                let size = file.read(&mut buffer)?;
                if size == 0 {
                    break;
                }
                hasher.write(&buffer[..size]);
            }
            meta.len().hash(hasher);
        }
        Ok(())
    };
    // A file that is gone or closed off is a state too
    if let Err(error) = read() {
        error.kind().hash(hasher);
    }
}

/// Core reports an untracked file it cannot open as one without content, so look for the reason here.
fn unreadable(repo: &Repository, diff: &FileDiff) -> Option<&'static str> {
    if diff.change.kind != ChangeKind::Untracked || diff.change.is_submodule {
        return None;
    }
    let full = repo.root().join(&diff.change.path);
    let opened = full.symlink_metadata().and_then(|meta| {
        if meta.is_symlink() {
            fs::read_link(&full).map(drop)
        } else {
            fs::File::open(&full).map(drop)
        }
    });
    opened.err().map(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            "permission_denied"
        } else {
            "read_failed"
        }
    })
}

/// One page of a diff, bounded by a line, a byte and a file budget. The cursor records the file and line.
pub fn diff_page(
    repo: &Repository,
    source: &DiffSource,
    paths: &[String],
    options: DiffOptions,
    cursor: Option<&str>,
    max_lines: usize,
    max_bytes: usize,
) -> Result<DiffPage> {
    let key = Key::new(
        "diff",
        repo.root(),
        (
            format!("{source:?}"),
            paths,
            options.context,
            options.ignore_whitespace,
        ),
    );
    let pinned = pin(repo, source)?;
    let (changes, version) = snapshot(repo, &pinned, paths)?;
    let [mut index, mut offset] = key.resume(cursor, version)?;
    let mut files: Vec<PagedFile> = Vec::new();
    let (mut lines_left, mut bytes_left) = (max_lines.max(1), max_bytes.max(1));
    let mut reason = "line_budget";
    while index < changes.len() {
        let change = &changes[index];
        // The names count too, or thousands of binary files would fit in one page
        let header = 160 + change.path.len() + change.old_path.as_ref().map_or(0, String::len);
        if !files.is_empty() && (files.len() >= LIST_LIMIT || header > bytes_left || lines_left == 0) {
            reason = if files.len() >= LIST_LIMIT {
                "file_limit"
            } else if lines_left == 0 {
                "line_budget"
            } else {
                "byte_budget"
            };
            break;
        }
        bytes_left = bytes_left.saturating_sub(header);
        let diff = repo.file_diff(&pinned, &change.path, options)?;
        let all = patch_lines(&diff);
        let mut patch = String::new();
        let mut cut_lines = 0;
        let mut end = offset.min(all.len());
        while end < all.len() && lines_left > 0 {
            let size = all[end].len() + 1;
            // A page always makes progress, even when a single line exceeds the budget
            if size > bytes_left && !(patch.is_empty() && files.is_empty()) {
                reason = "byte_budget";
                bytes_left = 0;
                break;
            }
            cut_lines += usize::from(all[end].ends_with(LINE_CUT));
            patch.push_str(&all[end]);
            patch.push('\n');
            bytes_left = bytes_left.saturating_sub(size);
            lines_left -= 1;
            end += 1;
        }
        let partial = end < all.len();
        if !(partial && patch.is_empty()) {
            let unreadable_reason = unreadable(repo, &diff);
            let state = if unreadable_reason.is_some() {
                FileState::Unreadable
            } else if diff.binary {
                FileState::Binary
            } else if all.is_empty() {
                FileState::Empty
            } else {
                FileState::Text
            };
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
                state,
                unreadable_reason,
                cut_lines,
                lossy: diff.lossy,
                old_mode: diff.old_mode,
                new_mode: diff.new_mode,
            });
        }
        if partial {
            if lines_left == 0 {
                reason = "line_budget";
            }
            offset = end;
            break;
        }
        index += 1;
        offset = 0;
    }
    // The files were read after the version was taken
    let moving = !matches!(pinned, DiffSource::Commit { .. } | DiffSource::Range { .. });
    if cursor.is_some() && moving && snapshot(repo, &pinned, paths)?.1 != version {
        return Err(page::stale());
    }
    let more = index < changes.len();
    Ok(DiffPage {
        total_files: changes.len(),
        files,
        next_cursor: more.then(|| key.cursor(version, &[index, offset])),
        omitted: changes.len() - index,
        omitted_reason: more.then_some(reason),
    })
}

/// The changed files without their patches, with sums over all of them.
pub fn stat_page(
    repo: &Repository,
    source: &DiffSource,
    paths: &[String],
    cursor: Option<&str>,
    limit: usize,
) -> Result<Value> {
    let key = Key::new("stat", repo.root(), (format!("{source:?}"), paths));
    let pinned = pin(repo, source)?;
    let files = changed(repo, &pinned, paths)?;
    let sum = |count: fn(&FileChange) -> Option<u32>| -> u64 {
        files.iter().filter_map(count).map(u64::from).sum()
    };
    let totals = json!({
        "additions": sum(|file| file.additions),
        "deletions": sum(|file| file.deletions),
        // Binary files, submodules and files too large or unreadable to count
        "uncounted": files.iter().filter(|file| file.additions.is_none()).count(),
    });
    let seed = match &pinned {
        DiffSource::Commit { .. } | DiffSource::Range { .. } => format!("{pinned:?}"),
        _ => String::new(),
    };
    let limit = limit.clamp(1, LIST_LIMIT);
    let files = page::list(&key, page::values(&files)?, &seed, cursor, limit)?;
    Ok(json!({ "files": serde_json::to_value(files).map_err(io)?, "totals": totals }))
}

fn io(error: serde_json::Error) -> GitError {
    GitError::new(ErrorCode::Io, error.to_string())
}

pub fn status_page(repo: &Repository, cursor: Option<&str>, limit: usize) -> Result<Value> {
    let status = repo.status()?;
    let groups = vec![
        ("staged", page::values(&status.staged)?),
        ("unstaged", page::values(&status.unstaged)?),
        ("conflicts", page::values(&status.conflicts)?),
    ];
    let mut reply = Map::new();
    for (name, value) in [
        ("root", json!(repo.root())),
        ("branch", json!(status.branch)),
        ("head", json!(status.head)),
        ("upstream", json!(status.upstream)),
        ("ahead", json!(status.ahead)),
        ("behind", json!(status.behind)),
        ("ongoing", json!(status.ongoing)),
        // Sent without learning whether it arrived; shared with the desktop app
        ("pending_pushes", json!(repo.pending_pushes())),
    ] {
        reply.insert(name.to_owned(), value);
    }
    reply.extend(page::lists("status", repo.root(), groups, cursor, limit)?);
    Ok(Value::Object(reply))
}

pub fn refs_page(repo: &Repository, cursor: Option<&str>, limit: usize) -> Result<Value> {
    let groups = vec![
        ("refs", page::values(&repo.refs()?)?),
        ("remotes", page::values(&repo.remotes()?)?),
        ("stashes", page::values(&repo.stashes()?)?),
        ("worktrees", page::values(&repo.worktrees()?)?),
    ];
    Ok(Value::Object(page::lists(
        "refs",
        repo.root(),
        groups,
        cursor,
        limit,
    )?))
}

/// The files of one commit; `revision` is part of the query, the commit it names now is the version.
pub fn commit_files(
    repo: &Repository,
    revision: &str,
    id: &str,
    files: &[FileChange],
    cursor: Option<&str>,
    limit: usize,
) -> Result<Page> {
    let key = Key::new("commit", repo.root(), revision);
    page::list(&key, page::values(files)?, id, cursor, limit.clamp(1, LIST_LIMIT))
}

/// Notes one reply holds; older ones are rarely of interest and can be long.
const NOTES: usize = 10;

/// The latest notes about the work in this folder.
pub fn task_notes(repo: &Repository) -> Result<Value> {
    let mut own = repo.own_notes()?;
    let total = own.notes.len();
    own.notes.drain(..total.saturating_sub(NOTES));
    Ok(json!({
        "branch": own.branch,
        "total": total,
        "omitted": total - own.notes.len(),
        "notes": page::values(&own.notes)?,
        "changed_since_statement": own.changed_since,
    }))
}

pub fn journal_page(repo: &Repository, cursor: Option<&str>, limit: usize) -> Result<Value> {
    let entries = page::values(&repo.journal(usize::MAX)?)?;
    let key = Key::new("journal", repo.root(), ());
    let page = page::list(&key, entries, "", cursor, limit)?;
    Ok(json!({
        "entries": page.items,
        "total": page.total,
        "next_cursor": page.next_cursor,
        "omitted": page.omitted,
        "omitted_reason": page.omitted_reason,
    }))
}
