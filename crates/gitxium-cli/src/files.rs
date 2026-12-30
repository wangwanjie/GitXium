//! Looking at the files of a version without checking it out.

use std::{fmt::Write as _, path::PathBuf};

use clap::Args;
use gitxium_core::{
    GitError, Repository, Result,
    content::{Body, ContentSource, FileContent, MAX_LIMIT, TEXT_LIMIT},
    runner::Cancel,
    tree::TreeFile,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    args::{Cli, Paging},
    commands::{Outcome, Reply, reply},
    ops::check_path,
    output::one_line,
    page::{self, Key, LIST_LIMIT},
    query::PAGE_BYTES,
};

#[derive(Debug, Args)]
pub struct FileArgs {
    pub path: String,
    #[arg(long, default_value = "HEAD")]
    pub revision: String,
    /// The staged version instead of one of a commit.
    #[arg(long, conflicts_with = "revision")]
    pub staged: bool,
    /// Save it here, exactly as it was recorded, instead of printing it. Outside the repository only; a file that
    /// exists is replaced.
    #[arg(short, long, value_name = "FILE", conflicts_with = "staged")]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct FilesArgs {
    #[arg(default_value = "HEAD")]
    pub revision: String,
    /// Limit to this file or folder.
    #[arg(long)]
    pub path: Option<String>,
    #[command(flatten)]
    pub paging: Paging,
}

fn source(revision: &str, staged: bool) -> Result<ContentSource> {
    if staged {
        return Ok(ContentSource::Index);
    }
    gitxium_core::repo::check_revision(revision)?;
    Ok(ContentSource::Commit {
        id: revision.to_owned(),
    })
}

pub fn file(cli: &Cli, repo: &Repository, args: &FileArgs) -> Outcome {
    check_path(&args.path)?;
    if let Some(output) = &args.output {
        let target = std::path::absolute(output).map_err(GitError::from)?;
        gitxium_core::repo::check_revision(&args.revision)?;
        let commit = repo.resolve(&args.revision)?;
        if !cli.dry_run {
            repo.export_file(&commit, &args.path, &target, &Cancel::new())?;
        }
        let word = if cli.dry_run { "Would save" } else { "Saved" };
        return reply(
            &json!({
                "dry_run": cli.dry_run,
                "commit": commit,
                "path": args.path,
                "file": target,
                "replaces": cli.dry_run && target.exists(),
            }),
            format!("{word} {} as {}\n", args.path, target.display()),
        );
    }
    let content = repo.read_content(
        &source(&args.revision, args.staged)?,
        &args.path,
        MAX_LIMIT,
        &Cancel::new(),
    )?;
    let text = match &content.body {
        Body::Text { text, .. } => text.clone(),
        Body::Symlink { target } => format!("link to {}\n", one_line(target)),
        Body::Submodule { commit } => format!("submodule at {}\n", commit.as_deref().unwrap_or("nothing")),
        Body::Lfs { size, .. } => format!("Git LFS file of {size} bytes\n"),
        Body::Image { .. } | Body::Binary { .. } => "Binary file; save it with --output\n".into(),
        Body::Missing => "Left out of this partial clone\n".into(),
    };
    reply(&content, text)
}

/// Files below `path`, or all of them.
fn below(files: Vec<TreeFile>, path: Option<&str>) -> Result<Vec<TreeFile>> {
    let Some(path) = path.map(|path| path.trim_end_matches('/')) else {
        return Ok(files);
    };
    check_path(path)?;
    let inside = |file: &TreeFile| {
        path == "."
            || file.path == path
            || file
                .path
                .strip_prefix(path)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    Ok(files.into_iter().filter(inside).collect())
}

/// One page of the files of a version. The commit it names now is the version of the cursor.
pub fn page(
    repo: &Repository,
    revision: &str,
    path: Option<&str>,
    cursor: Option<&str>,
    limit: usize,
    cancel: &Cancel,
) -> Result<Value> {
    gitxium_core::repo::check_revision(revision)?;
    let tree = repo.list_tree(revision, cancel)?;
    let key = Key::new("files", repo.root(), (revision, path));
    let files = page::values(&below(tree.files, path)?)?;
    let files = page::list(&key, files, &tree.commit, cursor, limit.clamp(1, LIST_LIMIT))?;
    Ok(json!({ "commit": tree.commit, "files": files }))
}

pub fn files(repo: &Repository, args: &FilesArgs) -> Outcome {
    let path = args.path.as_deref();
    if args.paging.wanted() {
        let limit = args.paging.limit.unwrap_or(LIST_LIMIT);
        let data = page(
            repo,
            &args.revision,
            path,
            args.paging.cursor.as_deref(),
            limit,
            &Cancel::new(),
        )?;
        let text = format!("{data:#}\n");
        return Ok(Reply { data, text });
    }
    gitxium_core::repo::check_revision(&args.revision)?;
    let tree = repo.list_tree(&args.revision, &Cancel::new())?;
    let files = below(tree.files, path)?;
    let mut text = String::new();
    for file in &files {
        let _ = writeln!(text, "{}", one_line(&file.path));
    }
    reply(&json!({ "commit": tree.commit, "files": files }), text)
}

/// Longer lines are cut; they are rarely written by people.
const LINE: usize = 2_000;

/// Lines of a text that fit in one reply.
#[derive(Debug, Serialize)]
pub struct Lines {
    /// One-based number of the first line.
    pub first_line: usize,
    pub total_lines: usize,
    pub text: String,
    /// Lines that were shortened.
    pub cut_lines: usize,
    pub next_cursor: Option<String>,
}

/// One page of lines, limited by their number and by bytes. Always makes progress.
pub fn lines<'a>(
    key: &Key,
    all: impl Iterator<Item = &'a str>,
    cursor: Option<&str>,
    max_lines: usize,
) -> Result<Lines> {
    let all: Vec<&str> = all.collect();
    let version = page::hash(&all);
    let [start] = key.resume(cursor, version)?;
    let start = start.min(all.len());
    let (mut text, mut cut_lines, mut end) = (String::new(), 0, start);
    while end < all.len() && end - start < max_lines.max(1) {
        let line = all[end];
        let cut = line.char_indices().nth(LINE).map(|(at, _)| at);
        let shown = &line[..cut.unwrap_or(line.len())];
        if !text.is_empty() && text.len() + shown.len() > PAGE_BYTES {
            break;
        }
        text.push_str(shown);
        if cut.is_some() {
            text.push_str("… [cut]");
            cut_lines += 1;
        }
        text.push('\n');
        end += 1;
    }
    Ok(Lines {
        first_line: start + 1,
        total_lines: all.len(),
        text,
        cut_lines,
        next_cursor: (end < all.len()).then(|| key.cursor(version, &[end])),
    })
}

/// A file as of a version, its text page by page.
pub fn version_page(
    repo: &Repository,
    revision: Option<&str>,
    path: &str,
    cursor: Option<&str>,
    max_lines: usize,
    cancel: &Cancel,
) -> Result<Value> {
    check_path(path)?;
    // `None` is what is staged
    let source = source(revision.unwrap_or_default(), revision.is_none())?;
    let content: FileContent = repo.read_content(&source, path, TEXT_LIMIT, cancel)?;
    let mut data = serde_json::to_value(&content).map_err(|error| GitError::invalid(error.to_string()))?;
    if let Body::Text { text, .. } = &content.body {
        let key = Key::new("file", repo.root(), (revision, path));
        let page = lines(&key, text.lines(), cursor, max_lines)?;
        data["body"]["text"] = json!(page.text);
        data["first_line"] = json!(page.first_line);
        data["total_lines"] = json!(page.total_lines);
        data["cut_lines"] = json!(page.cut_lines);
        data["next_cursor"] = json!(page.next_cursor);
    } else if cursor.is_some() {
        return Err(page::stale());
    }
    Ok(data)
}
