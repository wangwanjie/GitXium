//! Reports as text to paste somewhere: Markdown, or plain text for a chat or an email.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use super::{Entry, Recap, RepoRecap, Section, Unfinished, release::ReleaseNotes};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Markdown,
    Plain,
}

/// How the commits of a repository are put into groups.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arrange {
    /// Features, fixes and so on, if any subject tells which it is.
    #[default]
    Sections,
    Days,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub format: Format,
    pub arrange: Arrange,
    /// Uncommitted files and commits that were not pushed.
    pub unfinished: bool,
    /// The short ID behind each commit.
    pub ids: bool,
    pub authors: bool,
}

impl Style {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            arrange: Arrange::default(),
            unfinished: true,
            ids: false,
            authors: false,
        }
    }
}

/// The words of a report in the language of its reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labels {
    title: String,
    sections: [String; 7],
    unfinished: String,
    /// With `{count}`.
    uncommitted: String,
    /// With `{count}`.
    unpushed: String,
    nothing: String,
    /// Heads what has no version yet.
    unreleased: String,
    /// With `{name}` and `{items}`.
    item: String,
    separator: String,
}

impl Labels {
    /// Looks each word up under `recap.text.…`.
    pub fn read(translate: impl Fn(&str) -> String) -> Self {
        let word = |name: &str| translate(&format!("recap.text.{name}"));
        Self {
            title: word("title"),
            sections: Section::ALL.map(|section| {
                word(match section {
                    Section::Breaking => "breaking",
                    Section::Features => "features",
                    Section::Fixes => "fixes",
                    Section::Performance => "performance",
                    Section::Refactoring => "refactoring",
                    Section::Documentation => "documentation",
                    Section::Other => "other",
                })
            }),
            unfinished: word("unfinished"),
            uncommitted: word("uncommitted"),
            unpushed: word("unpushed"),
            nothing: word("nothing"),
            unreleased: word("unreleased"),
            item: word("item"),
            separator: word("separator"),
        }
    }

    pub fn section(&self, section: Section) -> &str {
        &self.sections[section as usize]
    }

    /// `3 uncommitted files, 2 commits not pushed`; empty when everything is done.
    pub fn unfinished(&self, state: &Unfinished) -> String {
        let counts = [
            (&self.uncommitted, state.uncommitted + state.conflicts),
            (&self.unpushed, state.unpushed.unwrap_or_default()),
        ];
        let parts: Vec<String> = counts
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(text, count)| text.replace("{count}", &count.to_string()))
            .collect();
        parts.join(&self.separator)
    }
}

/// Commits by section in the order of a report. Without any prefix or symbol there is only one.
pub fn sections<'a>(commits: impl IntoIterator<Item = &'a Entry>) -> Vec<(Section, Vec<&'a Entry>)> {
    let commits: Vec<&Entry> = commits.into_iter().collect();
    let groups = Section::ALL.into_iter().map(|section| {
        let own = commits.iter().filter(|commit| commit.section == section);
        (section, own.copied().collect::<Vec<_>>())
    });
    groups.filter(|(_, commits)| !commits.is_empty()).collect()
}

struct Writer {
    style: Style,
    text: String,
}

impl Writer {
    fn new(style: Style, title: &str) -> Self {
        let mut writer = Self {
            style,
            text: String::new(),
        };
        writer.heading(1, title);
        writer
    }

    fn heading(&mut self, level: usize, title: &str) {
        let markdown = self.style.format == Format::Markdown;
        // Groups of plain text follow the name they belong to without a gap
        let has_gap = self.text.is_empty() || self.text.ends_with("\n\n");
        if !has_gap && (markdown || level < 3) {
            self.text.push('\n');
        }
        if markdown {
            let _ = writeln!(self.text, "{} {}\n", "#".repeat(level), escape(title));
        } else {
            let _ = writeln!(self.text, "{title}");
        }
    }

    fn item(&mut self, text: &str) {
        let text = if self.style.format == Format::Markdown {
            escape(text)
        } else {
            text.to_owned()
        };
        let _ = writeln!(self.text, "- {text}");
    }

    fn commit(&mut self, commit: &Entry, named: bool) {
        // Under the heading of its section the prefix would say the same again
        let mut text = if named { &commit.text } else { &commit.subject }.clone();
        if let Some(scope) = commit.scope.as_ref().filter(|_| named) {
            text = format!("{scope}: {text}");
        }
        let id = commit.id.get(..8).unwrap_or(&commit.id);
        let notes = [
            self.style.authors.then_some(commit.author.as_str()),
            self.style.ids.then_some(id),
        ];
        let notes: Vec<&str> = notes.into_iter().flatten().collect();
        if !notes.is_empty() {
            let _ = write!(text, " ({})", notes.join(", "));
        }
        self.item(&text);
    }

    /// The commits, latest first as they are kept, are written in the order they were made.
    fn commits(&mut self, level: usize, commits: &[&Entry], labels: &Labels) {
        let groups = sections(commits.iter().copied());
        if let [(Section::Other, all)] = groups.as_slice() {
            for commit in all.iter().rev() {
                self.commit(commit, false);
            }
            return;
        }
        for (section, group) in groups {
            self.heading(level, labels.section(section));
            for commit in group.iter().rev() {
                // What has no section of its own keeps its prefix, which tells what it is
                self.commit(commit, section != Section::Other);
            }
        }
    }
}

/// Keeps Markdown from taking parts of a subject for formatting or HTML. Code between backticks is meant.
fn escape(text: &str) -> String {
    let closed = text.matches('`').count() / 2 * 2;
    let mut ticks = 0;
    let mut out = String::with_capacity(text.len());
    let mut before = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let in_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let special = match c {
            '`' => {
                ticks += 1;
                false
            }
            _ if ticks % 2 == 1 && ticks < closed => false,
            '<' | '*' | '\\' => true,
            '_' => !(in_word(before) && in_word(chars.peek().copied())),
            _ => false,
        };
        if special {
            out.push('\\');
        }
        out.push(c);
        before = Some(c);
    }
    out
}

/// What was done, repository by repository, and what is left to do.
pub fn recap(recap: &Recap, labels: &Labels, style: Style) -> String {
    let title = format!("{} {}", labels.title, recap.period.title());
    let mut writer = Writer::new(style, &title);
    let done = recap.repositories.iter().filter(|repo| !repo.days.is_empty());
    let mut empty = true;
    for repo in done {
        empty = false;
        writer.heading(2, &repo.name);
        // One day needs no heading, as the title names it
        if style.arrange == Arrange::Days && !recap.period.is_one_day() {
            for day in repo.days.iter().rev() {
                writer.heading(3, &day.date);
                for commit in day.commits.iter().rev() {
                    writer.commit(commit, false);
                }
            }
        } else if style.arrange == Arrange::Days {
            for commit in repo.commits().rev() {
                writer.commit(commit, false);
            }
        } else {
            writer.commits(3, &repo.commits().collect::<Vec<_>>(), labels);
        }
    }
    let left = |repo: &RepoRecap| {
        let items = labels.unfinished(&repo.unfinished);
        let text = labels.item.replace("{items}", &items);
        (!items.is_empty()).then(|| text.replace("{name}", &repo.name))
    };
    let left: Vec<String> = recap.repositories.iter().filter_map(left).collect();
    if empty {
        let gap = if style.format == Format::Plain { "\n" } else { "" };
        let _ = writeln!(writer.text, "{gap}{}", labels.nothing);
    }
    if style.unfinished && !left.is_empty() {
        writer.heading(2, &labels.unfinished);
        for item in left {
            writer.item(&item);
        }
    }
    writer.text
}

/// What is new in a version.
pub fn release(notes: &ReleaseNotes, labels: &Labels, style: Style) -> String {
    let name = match notes.to.name.as_str() {
        "HEAD" => &labels.unreleased,
        name => name,
    };
    let title = format!("{name} ({})", notes.date);
    let mut writer = Writer::new(style, &title);
    if style.format == Format::Plain {
        writer.text.push('\n');
    }
    if notes.commits.is_empty() {
        let _ = writeln!(writer.text, "{}", labels.nothing);
    } else {
        writer.commits(3, &notes.commits.iter().collect::<Vec<_>>(), labels);
    }
    writer.text
}
