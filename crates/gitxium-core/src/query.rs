//! The search language of the history: words, phrases and conditions such as `author:ada after:2026-01-01`.
//!
//! Anything that is not a known condition is a word, so `fix: crash` finds what it says.

use jiff::{Span, ZonedDateTime, civil::Date, tz::TimeZone};

use crate::{
    error::{GitError, Result},
    history::{ALL_REFS, Commit, CommitRow, HistoryQuery},
    repo::Repository,
    runner::Cancel,
    search::{AuthorMatcher, HistoryFilter, is_me},
};

/// What was typed, taken apart. All conditions have to hold; several of one kind are alternatives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// Words and phrases, all of which have to occur in the subject, the author or as the start of the ID.
    pub words: Vec<String>,
    /// Everything else. Its `authors`, dates and `merges` can be checked without Git; see [`SearchQuery::split`].
    pub filter: HistoryFilter,
}

/// Why a query cannot be carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    /// The text is no date.
    Date(String),
    /// The first day is after the last one.
    Range,
    /// Both only merges and no merges.
    Merges,
    /// More than one text or expression to look for in the changes.
    Content,
}

impl QueryError {
    /// The same for programs, in English.
    pub fn describe(&self) -> GitError {
        let (message, hint) = match self {
            Self::Date(text) => (
                format!("not a date: {text:?}"),
                "Write 2026-12-24, today, yesterday, or how long ago: 7d, 2w, 3m, 1y.",
            ),
            Self::Range => (
                "the first day is after the last one".into(),
                "Swap after: and before:.",
            ),
            Self::Merges => ("both is:merge and no:merge".into(), "Use one of the two."),
            Self::Content => (
                "more than one text to look for in the changes".into(),
                "Use content: or regex: only once.",
            ),
        };
        GitError::invalid(message).with_hint(hint)
    }
}

/// One part of the input, still with its condition.
struct Token {
    key: Option<String>,
    value: String,
}

/// Splits at spaces outside quotes. A quote opens a phrase only at the start of a word or of a value.
fn tokens(text: &str) -> Vec<Token> {
    let mut tokens = vec![];
    let mut chars = text.chars().peekable();
    while let Some(first) = chars.peek().copied() {
        if first.is_whitespace() {
            chars.next();
            continue;
        }
        let mut token = Token {
            key: None,
            value: String::new(),
        };
        let mut quoted = false;
        while let Some(c) = chars.peek().copied() {
            if c.is_whitespace() {
                break;
            }
            chars.next();
            if c == '"' && token.value.is_empty() && !quoted {
                quoted = true;
                // An open quote reaches to the end: the user is still typing
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('"')) => token.value.extend(chars.next()),
                        c => token.value.push(c),
                    }
                }
            } else if c == ':' && token.key.is_none() && !quoted && is_key(&token.value) {
                token.key = Some(std::mem::take(&mut token.value).to_ascii_lowercase());
            } else {
                token.value.push(c);
            }
        }
        tokens.push(token);
    }
    tokens
}

fn is_key(text: &str) -> bool {
    const KEYS: &[&str] = &[
        "author", "after", "since", "before", "until", "path", "file", "branch", "tag", "ref", "content",
        "regex", "is", "no",
    ];
    KEYS.iter().any(|key| key.eq_ignore_ascii_case(text))
}

impl SearchQuery {
    /// Reads what was typed. Conditions without a value are ignored, because the user is about to type it.
    pub fn parse(text: &str) -> std::result::Result<Self, QueryError> {
        Self::parse_at(text, &ZonedDateTime::now())
    }

    fn parse_at(text: &str, now: &ZonedDateTime) -> std::result::Result<Self, QueryError> {
        let mut query = Self::default();
        let filter = &mut query.filter;
        for Token { key, value } in tokens(text) {
            if value.trim().is_empty() {
                continue;
            }
            let Some(key) = key else {
                query.words.push(value);
                continue;
            };
            match key.as_str() {
                "author" => filter.authors.push(value),
                "after" | "since" => filter.since = Some(day(&value, now)?.0),
                "before" | "until" => filter.until = Some(day(&value, now)?.1 - 1),
                "path" | "file" => filter.paths.push(value),
                "branch" | "tag" | "ref" => filter.branches.push(value),
                "content" | "regex" => {
                    if !filter.content.is_empty() {
                        return Err(QueryError::Content);
                    }
                    filter.content = value;
                    filter.regex = key == "regex";
                }
                _ => {
                    let only = key == "is";
                    if !matches!(value.to_ascii_lowercase().as_str(), "merge" | "merges") {
                        query.words.push(format!("{key}:{value}"));
                    } else if filter.merges.is_some_and(|merges| merges != only) {
                        return Err(QueryError::Merges);
                    } else {
                        filter.merges = Some(only);
                    }
                }
            }
        }
        if let (Some(since), Some(until)) = (filter.since, filter.until)
            && since > until
        {
            return Err(QueryError::Range);
        }
        Ok(query)
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.filter.is_empty()
    }

    /// The part a list of commits can answer by itself, and the part that needs Git.
    pub fn split(self) -> (Self, HistoryFilter) {
        let mut rest = self.filter;
        let known = HistoryFilter {
            authors: std::mem::take(&mut rest.authors),
            since: rest.since.take(),
            until: rest.until.take(),
            merges: rest.merges.take(),
            ..HistoryFilter::default()
        };
        let own = Self {
            words: self.words,
            filter: known,
        };
        (own, rest)
    }
}

/// The text of a search without its conditions of some kinds, such as `author`, as they are now set elsewhere.
pub fn without_conditions(text: &str, kinds: &[&str]) -> String {
    let kept = tokens(text).into_iter().filter(|token| {
        let key = token.key.as_deref().unwrap_or_default();
        !kinds.contains(&key)
    });
    let words = kept.map(|Token { key, value }| {
        let is_plain = !value.is_empty() && !value.contains(char::is_whitespace) && !value.starts_with('"');
        // What looks like a condition but is none has to stay in its quotes
        let is_word = key.is_none() && value.split_once(':').is_some_and(|(start, _)| is_key(start));
        let value = if is_plain && !is_word {
            value
        } else {
            format!("\"{}\"", value.replace('"', "\\\""))
        };
        match key {
            Some(key) => format!("{key}:{value}"),
            None => value,
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

/// The part of a query that a commit answers by itself, prepared for comparing many of them.
#[derive(Debug, Clone, Default)]
pub struct QueryMatcher {
    words: Vec<String>,
    authors: AuthorMatcher,
    since: Option<i64>,
    until: Option<i64>,
    merges: Option<bool>,
}

/// What a query says about one person. People repeat for thousands of commits, so callers keep it.
#[derive(Debug, Clone)]
pub struct PersonMatch {
    wanted: bool,
    /// Which words are in the name or the email.
    words: Vec<bool>,
}

/// What a query compares of a commit, whether it stands alone or in a `HistoryStore`.
pub trait Searched {
    fn time(&self) -> i64;
    fn is_merge(&self) -> bool;
    fn id_starts_with(&self, digits: &str) -> bool;
    fn subject(&self) -> &str;
}

impl Searched for Commit {
    fn time(&self) -> i64 {
        self.time
    }

    fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }

    fn id_starts_with(&self, digits: &str) -> bool {
        self.id.starts_with(digits)
    }

    fn subject(&self) -> &str {
        &self.subject
    }
}

impl Searched for CommitRow<'_> {
    fn time(&self) -> i64 {
        CommitRow::time(self)
    }

    fn is_merge(&self) -> bool {
        CommitRow::is_merge(self)
    }

    fn id_starts_with(&self, digits: &str) -> bool {
        CommitRow::id_starts_with(self, digits)
    }

    fn subject(&self) -> &str {
        CommitRow::subject(self)
    }
}

impl QueryMatcher {
    /// "me" must have been replaced by [`Repository::with_identity`].
    pub fn new(query: &SearchQuery) -> Self {
        Self {
            words: query.words.iter().map(|word| word.to_lowercase()).collect(),
            authors: AuthorMatcher::new(&query.filter.authors),
            since: query.filter.since,
            until: query.filter.until,
            merges: query.filter.merges,
        }
    }

    pub fn person(&self, name: &str, email: &str) -> PersonMatch {
        let text = format!("{name}\t{email}").to_lowercase();
        PersonMatch {
            wanted: self.authors.matches(&text),
            words: self
                .words
                .iter()
                .map(|word| text.contains(word.as_str()))
                .collect(),
        }
    }

    pub fn matches(&self, person: &PersonMatch, commit: &impl Searched) -> bool {
        person.wanted
            && self.since.is_none_or(|since| commit.time() >= since)
            && self.until.is_none_or(|until| commit.time() <= until)
            && self.merges.is_none_or(|merges| merges == commit.is_merge())
            && self.words.iter().zip(&person.words).all(|(word, by_person)| {
                *by_person || commit.id_starts_with(word) || contains_folded(commit.subject(), word)
            })
    }
}

/// Case-insensitive search; `needle` is already lowercase. ASCII text avoids allocating per commit.
fn contains_folded(text: &str, needle: &str) -> bool {
    if !text.is_ascii() {
        return text.to_lowercase().contains(needle);
    }
    let needle = needle.as_bytes();
    text.as_bytes()
        .windows(needle.len().max(1))
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// A day as it is typed: `2026-12-24`, `today`, `yesterday` and how long ago it was, such as `7d`, `2w`, `3m` or `1y`.
pub fn date(text: &str, today: Date) -> std::result::Result<Date, QueryError> {
    let ago = |span: Span| today.checked_sub(span).ok();
    match text.to_ascii_lowercase().as_str() {
        "today" => Some(today),
        "yesterday" => today.yesterday().ok(),
        // The parser alone would also accept `20261224` and a time after the date
        exact if exact.len() == 10 => exact.parse::<Date>().ok(),
        short => short.char_indices().next_back().and_then(|(end, unit)| {
            // Limited, because spans panic beyond what a calendar holds
            let count = short[..end]
                .parse::<u16>()
                .ok()
                .filter(|count| *count < 10_000 && !short.starts_with('+'))?;
            let span = Span::new();
            match unit {
                'd' => ago(span.days(count)),
                'w' => ago(span.weeks(count)),
                'm' => ago(span.months(count)),
                'y' => ago(span.try_years(count).ok()?),
                _ => None,
            }
        }),
    }
    .ok_or_else(|| QueryError::Date(text.to_owned()))
}

/// First second of a day in local time, and the first one after it. For the forms of a day, see [`date`].
pub fn day(text: &str, now: &ZonedDateTime) -> std::result::Result<(i64, i64), QueryError> {
    let wrong = || QueryError::Date(text.to_owned());
    let date = date(text, now.date())?;
    let zone = now.time_zone().clone();
    let start = |date: Date| Some(date.to_zoned_datetime(zone.clone()).ok()?.timestamp().as_second());
    let next = date.tomorrow().ok().ok_or_else(wrong)?;
    Ok((start(date).ok_or_else(wrong)?, start(next).ok_or_else(wrong)?))
}

/// A search as a command for a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCommand {
    pub text: String,
    /// Git compares dates with the time of the commit, while a search here goes by the author's time.
    pub dates_differ: bool,
    /// Git looks for words in the whole message, but not in names or IDs.
    pub words_differ: bool,
}

/// Quotes one argument for a POSIX shell, which includes the one that comes with Git for Windows.
pub fn shell_quote(text: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_./=:@%+,".contains(&byte);
    if !text.is_empty() && text.bytes().all(plain) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Makes text match itself in an extended regular expression.
fn literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if r"\.^$|?*+()[]{}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// An expression for all words in any order. Beyond three words only the given order is tried.
fn all_words(text: &str) -> String {
    let words: Vec<String> = text.split_whitespace().map(literal).collect();
    let orders: Vec<Vec<usize>> = match words.len() {
        2 => vec![vec![0, 1], vec![1, 0]],
        3 => vec![
            vec![0, 1, 2],
            vec![0, 2, 1],
            vec![1, 0, 2],
            vec![1, 2, 0],
            vec![2, 0, 1],
            vec![2, 1, 0],
        ],
        count => vec![(0..count).collect()],
    };
    let expressions: Vec<String> = orders
        .into_iter()
        .map(|order| {
            let words: Vec<&str> = order.into_iter().map(|ix| words[ix].as_str()).collect();
            words.join(".*")
        })
        .collect();
    expressions.join("|")
}

impl Repository {
    /// Reports the commits that meet a query, newest first, until the callback returns `false`.
    pub fn search(
        &self,
        query: &SearchQuery,
        cancel: &Cancel,
        on_hit: &mut dyn FnMut(Commit) -> bool,
    ) -> Result<()> {
        let (own, rest) = query.clone().split();
        let own = SearchQuery {
            filter: self.with_identity(&own.filter)?,
            words: own.words,
        };
        // Whatever Git has to look up comes first; the list then says what the commits are
        let found = if rest.is_empty() {
            None
        } else {
            let mut found = std::collections::HashSet::new();
            self.search_history(&rest, cancel, &mut |id| {
                found.insert(id);
                true
            })?;
            Some(found)
        };
        let mut history = HistoryQuery {
            order: crate::history::HistoryOrder::Date,
            ..HistoryQuery::default()
        };
        for branch in &rest.branches {
            history.revisions.push(self.resolve(branch)?);
        }
        let matcher = QueryMatcher::new(&own);
        self.history(&history, cancel, &mut |batch| {
            batch
                .into_iter()
                .filter(|commit| found.as_ref().is_none_or(|found| found.contains(&commit.id)))
                .filter(|commit| matcher.matches(&matcher.person(&commit.author, &commit.email), commit))
                .all(&mut *on_hit)
        })
    }

    /// The `git log` that finds the same commits, ready to be pasted. `scope` are the refs searched when the filter
    /// names none; all branches and tags when it is empty as well.
    pub fn search_command(&self, query: &SearchQuery, scope: &[String]) -> Result<SearchCommand> {
        let filter = self.with_identity(&query.filter)?;
        let mut args: Vec<String> = vec!["git".into()];
        if !filter.paths.is_empty() {
            args.push("--literal-pathspecs".into());
        }
        args.push("log".into());
        if !filter.authors.is_empty() || !query.words.is_empty() {
            args.extend(["--regexp-ignore-case".into(), "--extended-regexp".into()]);
        }
        for author in &filter.authors {
            args.push(format!("--author={}", all_words(author)));
        }
        for word in &query.words {
            args.push(format!("--grep={}", literal(word)));
        }
        if query.words.len() > 1 {
            args.push("--all-match".into());
        }
        let time = |seconds: i64| {
            jiff::Timestamp::from_second(seconds)
                .map(|time| {
                    time.to_zoned_datetime(TimeZone::system())
                        .strftime("%Y-%m-%dT%H:%M:%S%:z")
                        .to_string()
                })
                .map_err(|error| GitError::invalid(error.to_string()))
        };
        if let Some(since) = filter.since {
            args.push(format!("--since-as-filter={}", time(since)?));
        }
        if let Some(until) = filter.until {
            args.push(format!("--until={}", time(until)?));
        }
        match filter.merges {
            Some(true) => args.push("--merges".into()),
            Some(false) => args.push("--no-merges".into()),
            None => {}
        }
        if filter.first_parent {
            args.push("--first-parent".into());
        }
        if !filter.content.is_empty() {
            args.push(filter.content_argument());
            if filter.merges == Some(true) {
                args.push("-m".into());
            }
        }
        let revisions = if filter.branches.is_empty() {
            scope
        } else {
            &filter.branches
        };
        if revisions.is_empty() {
            args.extend(ALL_REFS.iter().map(|arg| (*arg).to_owned()));
        } else {
            for revision in revisions {
                crate::repo::check_revision(revision)?;
                args.push(revision.clone());
            }
        }
        // Keeps a branch from being taken for a file of the same name
        args.push("--".into());
        args.extend(
            filter
                .paths
                .iter()
                .map(|path| path.trim_end_matches('/').to_owned()),
        );
        let words: Vec<String> = args.iter().map(|arg| shell_quote(arg)).collect();
        Ok(SearchCommand {
            text: words.join(" "),
            dates_differ: filter.since.is_some() || filter.until.is_some(),
            words_differ: !query.words.is_empty(),
        })
    }

    /// Replaces "me" by the user's own address, or by the name when there is no address.
    pub fn with_identity(&self, filter: &HistoryFilter) -> Result<HistoryFilter> {
        let mut filter = filter.clone();
        if !filter.authors.iter().any(|author| is_me(author)) {
            return Ok(filter);
        }
        let known = self.identity_info()?;
        // In brackets it is the whole address, not a part of a longer one
        let email = known.email.map(|email| format!("<{}>", email.value));
        let own = email.or(known.name.map(|name| name.value)).ok_or_else(|| {
            GitError::new(
                crate::ErrorCode::IdentityMissing,
                "neither user.email nor user.name is set",
            )
        })?;
        for author in filter.authors.iter_mut().filter(|author| is_me(author)) {
            author.clone_from(&own);
        }
        Ok(filter)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::process::Command;

    use super::*;
    use crate::testing::TestRepo;

    fn now() -> ZonedDateTime {
        "2026-12-24T15:00:00+00:00[UTC]".parse().unwrap()
    }

    fn parse(text: &str) -> SearchQuery {
        SearchQuery::parse_at(text, &now()).unwrap()
    }

    fn seconds(date: &str) -> i64 {
        date.parse::<Date>()
            .unwrap()
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second()
    }

    #[test]
    fn conditions_are_taken_out_and_the_rest_means_the_same() {
        let text = r#"crash "exact  phrase" author:"Ada L" "path:not one" say:"hi" AUTHOR:me path:"with space" after:7d"#;
        let rest = without_conditions(text, &["author"]);
        let mut wanted = parse(text);
        wanted.filter.authors.clear();
        assert_eq!(parse(&rest), wanted, "{rest}");
        let rest = without_conditions(&rest, &["path", "file"]);
        wanted.filter.paths.clear();
        assert_eq!(parse(&rest), wanted, "{rest}");
        assert_eq!(without_conditions("author:ada", &["author"]), "");
        let quotes = parse(r#""a \"b\" c""#);
        assert_eq!(parse(&without_conditions(r#""a \"b\" c""#, &["author"])), quotes);
    }

    #[test]
    fn words_phrases_and_conditions_are_told_apart() {
        let query = parse(
            r#"crash "exact  phrase" author:"Ada Lovelace" author:me path:src/a.rs FILE:"with space" branch:main tag:v1 is:merge"#,
        );
        assert_eq!(query.words, ["crash", "exact  phrase"]);
        assert_eq!(query.filter.authors, ["Ada Lovelace", "me"]);
        assert_eq!(query.filter.paths, ["src/a.rs", "with space"]);
        assert_eq!(query.filter.branches, ["main", "v1"]);
        assert_eq!(query.filter.merges, Some(true));
        // Ordinary messages contain colons and quotes too
        let query = parse(r#"fix: "author:x" https://a.b say"hi" is:open no:merges a\b"#);
        assert_eq!(
            query.words,
            ["fix:", "author:x", "https://a.b", r#"say"hi""#, "is:open", r"a\b"]
        );
        assert_eq!(query.filter.merges, Some(false));
        assert!(query.filter.authors.is_empty());
    }

    #[test]
    fn half_typed_queries_are_harmless() {
        assert!(parse("").is_empty() && parse("  ").is_empty());
        assert!(parse(r#"author: after: path:"" ""#).is_empty());
        assert_eq!(parse(r#"path:"half open"#).filter.paths, ["half open"]);
        assert_eq!(
            parse(r#"content:"say \"hi\" \d""#).filter.content,
            r#"say "hi" \d"#
        );
        let regex = parse(r"regex:foo\(\d+\)").filter;
        assert_eq!((regex.content.as_str(), regex.regex), (r"foo\(\d+\)", true));
    }

    #[test]
    fn dates_include_both_days_and_may_be_relative() {
        let filter = parse("after:2026-12-01 before:2026-12-24").filter;
        assert_eq!(filter.since, Some(seconds("2026-12-01")));
        assert_eq!(filter.until, Some(seconds("2026-12-25") - 1));
        for (text, date) in [
            ("today", "2026-12-24"),
            ("Yesterday", "2026-12-23"),
            ("7d", "2026-12-17"),
            ("2w", "2026-12-10"),
            ("1m", "2026-11-24"),
            ("1y", "2025-12-24"),
        ] {
            assert_eq!(
                parse(&format!("since:{text}")).filter.since,
                Some(seconds(date)),
                "{text}"
            );
        }
    }

    #[test]
    fn contradictions_are_named() {
        let error = |text: &str| SearchQuery::parse_at(text, &now()).unwrap_err();
        for text in ["2026-13-01", "20261224", "soon", "9999999d", "+7d", "d", "十天"] {
            assert_eq!(error(&format!("after:{text}")), QueryError::Date(text.into()));
        }
        assert_eq!(error("after:2026-12-24 before:2026-12-23"), QueryError::Range);
        assert_eq!(error("is:merge no:merge"), QueryError::Merges);
        assert_eq!(error("content:a regex:b"), QueryError::Content);
    }

    #[test]
    fn only_what_needs_git_goes_to_git() {
        let (own, git) = parse("word author:ada after:1d no:merge path:a branch:b content:c").split();
        assert_eq!((own.words.len(), own.filter.authors.len()), (1, 1));
        assert!(own.filter.since.is_some() && own.filter.merges == Some(false));
        assert!(own.filter.paths.is_empty() && own.filter.content.is_empty());
        assert_eq!(
            (git.paths.len(), git.branches.len(), git.content.as_str()),
            (1, 1, "c")
        );
        assert!(git.authors.is_empty() && git.since.is_none() && git.merges.is_none());
    }

    #[test]
    fn words_and_conditions_are_searched_together() {
        let repo = TestRepo::new();
        let one = repo.commit("a", "1\n", "Fix the Parser");
        repo.write("b", "2\n");
        repo.git(&["add", "-A"]);
        repo.git(&[
            "commit",
            "-qm",
            "Parser: Umlaut ÄÖ",
            "--author=Ada <ada@example.com>",
        ]);
        repo.commit("a", "3\n", "Unrelated");
        let search = |text: &str| -> Vec<String> {
            let mut found = vec![];
            repo.repo
                .search(
                    &SearchQuery::parse(text).unwrap(),
                    &Cancel::new(),
                    &mut |commit| {
                        found.push(commit.subject);
                        true
                    },
                )
                .unwrap();
            found
        };
        assert_eq!(search("parser"), ["Parser: Umlaut ÄÖ", "Fix the Parser"]);
        assert_eq!(search("parser author:me"), ["Fix the Parser"]);
        assert_eq!(search("ada äö"), ["Parser: Umlaut ÄÖ"]);
        assert_eq!(search("\"the parser\""), ["Fix the Parser"]);
        assert!(search("\"parser the\"").is_empty());
        assert_eq!(search(&one[..7]), ["Fix the Parser"]);
        assert_eq!(search("path:a content:3"), ["Unrelated"]);
        assert_eq!(search("branch:main~ path:a"), ["Fix the Parser"]);
        assert!(search("is:merge").is_empty());
        assert_eq!(search("").len(), 3);
        let mut seen = 0;
        repo.repo
            .search(&SearchQuery::default(), &Cancel::new(), &mut |_| {
                seen += 1;
                false
            })
            .unwrap();
        assert_eq!(seen, 1);
    }

    // Windows has no `sh` outside of Git Bash
    #[cfg(unix)]
    #[test]
    fn arguments_survive_the_shell() {
        for text in [
            "",
            "plain-1.0",
            "two words",
            "it's",
            "$HOME `x` \\ \"q\"",
            "a\nb",
            "*?[",
            "~",
            "针",
            "#x",
            "!!",
        ] {
            let output = Command::new("sh")
                .args(["-c", &format!("printf %s {}", shell_quote(text))])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(output.stdout).unwrap(), text);
        }
    }

    /// The copied command, run by a real shell, finds exactly what the search finds.
    #[cfg(unix)]
    #[test]
    fn the_command_finds_the_same_commits() {
        let repo = TestRepo::new();
        let commit = |path: &str, text: &str, message: &str, author: &str| {
            repo.write(path, text);
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-qm", message, &format!("--author={author}")]);
        };
        commit("a", "call(1)\n", "One (first)", "Ada Lovelace <ada@example.com>");
        commit("it's here/$b", "x\n", "Two", "Bob.C <bob@example.com>");
        repo.git(&["checkout", "-qb", "topic"]);
        commit("a", "call(22)\n", "Three", "BobxC <other@example.com>");
        repo.git(&["checkout", "-q", "main"]);
        commit("a", "none\n", "Four", "测试者 <test@example.com>");
        repo.git(&["merge", "-qm", "Join", "-Xours", "topic"]);
        for text in [
            "",
            "author:lovelace",
            r#"author:"lovelace ada@""#,
            "author:bob.c",
            "author:ada author:me",
            "no:merge",
            "is:merge",
            r#"path:"it's here/$b""#,
            "path:a branch:topic",
            "branch:main branch:topic",
            "content:call(1)",
            r"regex:call\([0-9]{2}\)",
            "after:2020-01-01 before:today",
        ] {
            let query = SearchQuery::parse(text).unwrap();
            let mut found = vec![];
            repo.repo
                .search_history(&query.filter, &Cancel::new(), &mut |id| {
                    found.push(id);
                    true
                })
                .unwrap();
            let command = repo.repo.search_command(&query, &[]).unwrap();
            assert_eq!(command.dates_differ, text.starts_with("after"));
            // The user pastes it into a terminal, where nothing else is set
            let script = command.text.replacen(" log ", " log --format=%H ", 1);
            let output = Command::new("sh")
                .args(["-c", &script])
                .current_dir(repo.path())
                .output()
                .unwrap();
            assert!(output.status.success(), "{script}: {output:?}");
            let mut shown: Vec<String> = String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
            shown.sort();
            found.sort();
            assert_eq!(shown, found, "{text}: {script}");
        }
        let words = parse(r#""(first)" one"#);
        let command = repo.repo.search_command(&words, &["main".into()]).unwrap();
        assert!(
            command.words_differ && command.text.ends_with(" main --"),
            "{}",
            command.text
        );
        let script = command.text.replacen(" log ", " log --format=%s ", 1);
        let output = Command::new("sh")
            .args(["-c", &script])
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "One (first)\n");
        let wrong = repo
            .repo
            .search_command(&words, &["--output=x".into()])
            .unwrap_err();
        assert_eq!(wrong.code, crate::ErrorCode::InvalidArgument);
    }
}
