//! What somebody did in a period, and what is new in a version. Only reads.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
};

use clap::{Args, ValueEnum};
use gitxium_core::{
    GitError, Repository, Result, config,
    library::{Shelf, shelf::folder_name},
    recap::{
        Entry, Period, Place, Preferences, Recap, Request, Span, gather,
        release::ReleaseNotes,
        text::{self, Arrange, Format, Labels, Style},
    },
    runner::Cancel,
};
use gitxium_i18n::translate;
use serde_json::{Value, json};

use crate::{
    args::Cli,
    commands::{Outcome, directory, reply},
    projects::{listed, load, root_of},
};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PeriodName {
    Today,
    Yesterday,
    /// Since Monday.
    Week,
    /// From Monday to Sunday.
    LastWeek,
}

impl From<PeriodName> for Span {
    fn from(name: PeriodName) -> Self {
        match name {
            PeriodName::Today => Self::Today,
            PeriodName::Yesterday => Self::Yesterday,
            PeriodName::Week => Self::ThisWeek,
            PeriodName::LastWeek => Self::LastWeek,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum GroupBy {
    /// Features, fixes and so on, after the prefixes of the subjects.
    Kind,
    Day,
}

#[derive(Debug, Args)]
pub struct RecapArgs {
    #[arg(value_enum, default_value = "today", conflicts_with_all = ["since", "until"])]
    period: PeriodName,
    /// The first day instead: 2026-12-24, yesterday, or 7d, 2w, 3m, 1y ago.
    #[arg(long, value_name = "DAY")]
    since: Option<String>,
    /// The last day; today otherwise.
    #[arg(long, value_name = "DAY", requires = "since")]
    until: Option<String>,
    /// Only this repository; repeatable. All on the home page of the desktop app otherwise.
    #[arg(long = "folder", value_name = "FOLDER")]
    folders: Vec<PathBuf>,
    /// Only this group of the home page.
    #[arg(long, value_name = "GROUP", conflicts_with = "folders")]
    group: Option<String>,
    /// One more address of yours; repeatable. Those configured in the repositories and in the app always count.
    #[arg(long = "email", value_name = "EMAIL")]
    emails: Vec<String>,
    /// Merge commits as well.
    #[arg(long)]
    merges: bool,
    #[arg(long, value_enum, default_value = "kind")]
    by: GroupBy,
    /// Leave out uncommitted files and commits that were not pushed.
    #[arg(long)]
    no_unfinished: bool,
    /// Plain text instead of Markdown.
    #[arg(long)]
    plain: bool,
}

#[derive(Debug, Args)]
pub struct NotesArgs {
    /// The version: a tag, branch or commit.
    #[arg(default_value = "HEAD")]
    to: String,
    /// The version before it; found among the tags otherwise.
    #[arg(long, value_name = "VERSION")]
    from: Option<String>,
    /// Everything up to the version, as for a first release.
    #[arg(long, conflicts_with = "from")]
    all: bool,
    /// Merge commits as well.
    #[arg(long)]
    merges: bool,
    /// The short ID behind each commit.
    #[arg(long)]
    ids: bool,
    /// The author behind each commit.
    #[arg(long)]
    authors: bool,
    /// Plain text instead of Markdown.
    #[arg(long)]
    plain: bool,
}

/// The period by name, or by its first and last day.
pub fn period(name: Option<Span>, since: Option<&str>, until: Option<&str>) -> Result<Period> {
    match (name, since, until) {
        (Some(name), None, None) => Period::current(name),
        (None, None, None) => Period::current(Span::Today),
        (None, Some(since), until) => Period::typed(since, until.unwrap_or("today")),
        (Some(_), ..) => Err(GitError::invalid("name a period or its first day, not both")),
        (None, None, Some(_)) => Err(GitError::invalid("the first day is missing")),
    }
}

/// The repositories of the home page with the names they have there, or those of one group.
pub fn places(shelf: &Shelf, group: Option<&str>) -> Result<Vec<Place>> {
    let group = group.map(|group| shelf.group(group)).transpose()?;
    let paths = listed(shelf).into_iter().filter(|path| {
        let entry = shelf.library.find(path);
        group
            .as_ref()
            .is_none_or(|group| entry.is_some_and(|entry| entry.group.as_ref() == Some(group)))
    });
    Ok(paths.map(|path| named(shelf, path)).collect())
}

pub fn named(shelf: &Shelf, path: &Path) -> Place {
    let alias = shelf.library.alias(path).map(str::to_owned);
    Place {
        path: path.to_owned(),
        name: alias.unwrap_or_else(|| folder_name(path)),
    }
}

/// The addresses the user added in the app, and more of them.
pub fn emails(more: &[String]) -> Vec<String> {
    let mut emails = Preferences::read(&config::dir()).emails;
    emails.extend(more.iter().cloned());
    emails
}

pub fn labels() -> Labels {
    Labels::read(|key| translate(key, &[]))
}

pub fn style(plain: bool) -> Style {
    Style::new(if plain { Format::Plain } else { Format::Markdown })
}

/// A recap as data. `skip` and `limit` count commits; repositories stay, so that nothing seems to be missing.
pub fn recap_data(mut recap: Recap, skip: usize, limit: usize) -> Result<Value> {
    let total = recap.commits().count();
    let shown: std::collections::HashSet<_> = recap
        .commits()
        .enumerate()
        .filter(|(ix, _)| (skip..skip.saturating_add(limit)).contains(ix))
        .map(|(_, commit)| commit.id.clone())
        .collect();
    let left_out: std::collections::HashSet<_> = recap
        .commits()
        .filter(|commit| !shown.contains(&commit.id))
        .map(|commit| commit.id.clone())
        .collect();
    let lacks_identity = recap.lacks_identity();
    recap = recap.without(&left_out);
    let mut data = value(&recap)?;
    data["total"] = json!(total);
    data["no_identity"] = json!(lacks_identity);
    continue_at(&mut data, skip + shown.len(), total);
    Ok(data)
}

pub fn notes_data(mut notes: ReleaseNotes, skip: usize, limit: usize) -> Result<Value> {
    let total = notes.commits.len();
    let shown: Vec<Entry> = notes.commits.drain(..).skip(skip).take(limit).collect();
    let end = skip.min(total) + shown.len();
    notes.commits = shown;
    let mut data = value(&notes)?;
    data["total"] = json!(total);
    continue_at(&mut data, end, total);
    Ok(data)
}

fn continue_at(data: &mut Value, end: usize, total: usize) {
    if end < total {
        data["next_skip"] = json!(end);
    }
}

fn value(data: &impl serde::Serialize) -> Result<Value> {
    serde_json::to_value(data).map_err(|error| GitError::invalid(error.to_string()))
}

pub fn run(cli: &Cli, args: &RecapArgs) -> Outcome {
    let shelf = load()?;
    let here = directory(cli);
    let mut places = if args.folders.is_empty() {
        places(&shelf, args.group.as_deref())?
    } else {
        let folders = args.folders.iter().map(|folder| {
            let folder = std::path::absolute(here.join(folder)).unwrap_or_else(|_| here.join(folder));
            // A folder within a repository stands for all of it; one that cannot be read is reported later
            named(&shelf, &root_of(&folder).unwrap_or(folder))
        });
        folders.collect()
    };
    if places.is_empty() && args.group.is_none() {
        // The app was never used, so the repository around is what can be meant
        let root = root_of(&here).map_err(|error| {
            error.with_hint("The home page lists no repositories. Name some with --folder, or add them with `gitxium project add`.")
        })?;
        places.push(named(&shelf, &root));
    }
    let name = args.since.is_none().then(|| args.period.into());
    let request = Request {
        places,
        period: period(name, args.since.as_deref(), args.until.as_deref())?,
        emails: emails(&args.emails),
        merges: args.merges,
    };
    let recap = gather(&request, &Cancel::new(), &mut |_, _| {})?;
    let style = Style {
        arrange: match args.by {
            GroupBy::Kind => Arrange::Sections,
            GroupBy::Day => Arrange::Days,
        },
        unfinished: !args.no_unfinished,
        ..style(args.plain)
    };
    let text = text::recap(&recap, &labels(), style);
    if !cli.json {
        // Not part of what is pasted somewhere
        let mut notes = std::io::stderr().lock();
        for skipped in &recap.skipped {
            let _ = writeln!(notes, "skipped {}: {}", skipped.path.display(), skipped.message);
        }
        if recap.lacks_identity() {
            let _ = writeln!(notes, "no email address is configured; name yours with --email");
        }
    }
    let mut data = recap_data(recap, 0, usize::MAX)?;
    data["text"] = json!(text);
    reply(&data, text)
}

/// The notes with the earlier version that was asked for, or the one that comes before.
pub fn notes(
    repo: &Repository,
    from: Option<&str>,
    to: &str,
    all: bool,
    merges: bool,
    cancel: &Cancel,
) -> Result<ReleaseNotes> {
    let previous = match from {
        Some(from) => Some(from.to_owned()),
        None if all => None,
        // With its full name, as a branch may be called the same
        None => repo.previous_tag(to)?.map(|tag| format!("refs/tags/{tag}")),
    };
    repo.release_notes(previous.as_deref(), to, merges, cancel)
}

pub fn release_notes(repo: &Repository, args: &NotesArgs) -> Outcome {
    let notes = notes(
        repo,
        args.from.as_deref(),
        &args.to,
        args.all,
        args.merges,
        &Cancel::new(),
    )?;
    let style = Style {
        ids: args.ids,
        authors: args.authors,
        ..style(args.plain)
    };
    let text = text::release(&notes, &labels(), style);
    let mut data = notes_data(notes, 0, usize::MAX)?;
    data["text"] = json!(text);
    reply(&data, text)
}
