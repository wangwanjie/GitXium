//! Finding commits by several conditions at once.

use crate::{
    diff::check_path,
    error::{GitError, Result},
    history::ALL_REFS,
    repo::Repository,
    runner::Cancel,
};

/// All conditions have to hold; empty ones are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryFilter {
    /// Any of these authors, each given as words that all occur in the name or the email, in any case.
    /// `me` stands for the user; see [`Repository::with_identity`].
    pub authors: Vec<String>,
    /// Author time in seconds, both ends included.
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// Any of these files or folders, also ones that no longer exist.
    pub paths: Vec<String>,
    /// Commits reachable from any of these branches, tags or commits; empty means all branches and tags.
    pub branches: Vec<String>,
    /// Only merges, or no merges.
    pub merges: Option<bool>,
    pub first_parent: bool,
    /// Text whose number of occurrences the commit changed, in exactly this case.
    pub content: String,
    /// `content` is an extended regular expression that an added or removed line matches.
    pub regex: bool,
}

/// Whether an author stands for the user.
pub fn is_me(author: &str) -> bool {
    matches!(author.trim().to_ascii_lowercase().as_str(), "me" | "@me")
}

/// Authors prepared for comparing them with many commits.
#[derive(Debug, Clone, Default)]
pub struct AuthorMatcher(Vec<Vec<String>>);

impl AuthorMatcher {
    pub fn new(authors: &[String]) -> Self {
        let words = |author: &String| author.split_whitespace().map(str::to_lowercase).collect();
        Self(
            authors
                .iter()
                .map(words)
                .filter(|words: &Vec<_>| !words.is_empty())
                .collect(),
        )
    }

    /// `person` is the name and the email with a tab between them. Without any author, everybody matches. A word in
    /// angle brackets is the whole address, as in `<ada@example.com>`.
    pub fn matches(&self, person: &str) -> bool {
        if self.0.is_empty() {
            return true;
        }
        let person = person.to_lowercase();
        let email = person.rsplit_once('\t').map_or("", |(_, email)| email);
        let has = |word: &String| match word.strip_prefix('<').and_then(|word| word.strip_suffix('>')) {
            Some(address) => address == email,
            None => person.contains(word.as_str()),
        };
        self.0.iter().any(|words| words.iter().all(has))
    }
}

impl HistoryFilter {
    pub fn is_empty(&self) -> bool {
        // Without content it does not matter how content would be compared
        let regex = self.regex && self.content.is_empty();
        *self
            == Self {
                regex,
                ..Self::default()
            }
    }

    /// Attached to the option, so text starting with `-` stays text.
    pub(crate) fn content_argument(&self) -> String {
        format!("-{}{}", if self.regex { 'G' } else { 'S' }, self.content)
    }
}

impl Repository {
    /// Reports the IDs of matching commits, newest first. Stops early when the callback returns `false`.
    pub fn search_history(
        &self,
        filter: &HistoryFilter,
        cancel: &Cancel,
        on_hit: &mut dyn FnMut(String) -> bool,
    ) -> Result<()> {
        let filter = &self.with_identity(filter)?;
        let lists = [&filter.authors, &filter.paths, &filter.branches];
        if lists
            .into_iter()
            .flatten()
            .chain([&filter.content])
            .any(|text| text.contains('\0'))
        {
            return Err(GitError::invalid("search text must not contain NUL"));
        }
        let mut git = self
            .git()
            .args(["--literal-pathspecs", "-c", "log.showSignature=false"])
            .args(["-c", "log.follow=false", "-c", "log.mailmap=false"])
            .args(["log", "-z", "--encoding=UTF-8", "--format=%H %at %an%x09%ae"])
            .args(["--no-ext-diff", "--no-textconv", "--find-renames"]);
        match filter.merges {
            Some(true) => git = git.arg("--merges"),
            Some(false) => git = git.arg("--no-merges"),
            None => {}
        }
        if filter.first_parent {
            git = git.arg("--first-parent");
        }
        if !filter.content.is_empty() {
            git = git.arg(filter.content_argument());
            if filter.merges == Some(true) {
                // Without it, Git never looks into merges and would find nothing
                git = git.args(["-m", "-s"]);
            }
        }
        if filter.branches.is_empty() {
            git = git.args(ALL_REFS);
        }
        for branch in &filter.branches {
            git = git.arg(self.resolve(branch)?);
        }
        git = git.arg("--");
        for path in &filter.paths {
            let path = path.trim_end_matches('/');
            check_path(path)?;
            git = git.arg(path);
        }
        let authors = AuthorMatcher::new(&filter.authors);
        let mut last = String::new();
        let result = git.cancel(cancel).stream(0, |record| {
            let record = String::from_utf8_lossy(record);
            // With `-m`, a merge is printed once for every parent, preceded by line breaks
            let mut fields = record.trim_start().splitn(3, ' ');
            let (Some(id), Some(time)) = (fields.next(), fields.next()) else {
                return true;
            };
            let time: i64 = time.parse().unwrap_or(0);
            // Git's own date options go by the committer and stop at the first older commit
            if filter.since.is_some_and(|since| time < since)
                || filter.until.is_some_and(|until| time > until)
            {
                return true;
            }
            if last == id || !authors.matches(fields.next().unwrap_or_default()) {
                return true;
            }
            id.clone_into(&mut last);
            on_hit(last.clone())
        });
        result.map_err(|error| {
            if filter.regex && error.message.contains("invalid regex") {
                return GitError::invalid(error.message)
                    .with_hint("Check brackets and backslashes, or search for the text as it is.");
            }
            error
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::ErrorCode, testing::TestRepo};

    fn search(repo: &TestRepo, filter: HistoryFilter) -> Vec<String> {
        let mut hits = vec![];
        repo.repo
            .search_history(&filter, &Cancel::new(), &mut |id| {
                hits.push(repo.git(&["log", "-1", "--format=%s", &id]));
                true
            })
            .unwrap();
        hits
    }

    fn sample() -> TestRepo {
        let repo = TestRepo::new();
        let commit = |path: &str, text: &str, message: &str, author: &str, date: i64| {
            repo.write(path, text);
            repo.git(&["add", "--", path]);
            repo.git(&[
                "commit",
                "-q",
                "-m",
                message,
                &format!("--author={author}"),
                &format!("--date=@{date} +0000"),
            ]);
        };
        commit(
            "src/a",
            "one\n",
            "First",
            "Ada Lovelace <ada@example.com>",
            1_000_000,
        );
        commit("b", "Needle\n", "Second", "李雷 <lilei@example.com>", 2_000_000);
        repo.git(&["checkout", "-q", "-b", "topic"]);
        commit(
            "src/a",
            "one\ntwo\n",
            "Third",
            "Ada Lovelace <ada@example.com>",
            3_000_000,
        );
        repo.git(&["checkout", "-q", "main"]);
        // Written long ago and committed now
        commit("b", "none\n", "Fourth", "李雷 <lilei@example.com>", 500_000);
        repo.git(&["merge", "-q", "-m", "Join", "topic"]);
        repo
    }

    #[test]
    fn every_condition_narrows_the_result() {
        let repo = sample();
        let with = |edit: fn(&mut HistoryFilter)| {
            let mut filter = HistoryFilter::default();
            edit(&mut filter);
            assert!(!filter.is_empty());
            search(&repo, filter)
        };
        assert_eq!(
            with(|filter| filter.authors = vec!["LOVELACE ada@".into()]),
            ["Third", "First"]
        );
        assert_eq!(
            with(|filter| filter.authors = vec!["李雷".into()]),
            ["Fourth", "Second"]
        );
        assert_eq!(
            with(|filter| filter.paths = vec!["src/".into()]),
            ["Third", "First"]
        );
        assert_eq!(
            with(|filter| filter.content = "Needle".into()),
            ["Fourth", "Second"]
        );
        assert!(with(|filter| filter.content = "needle".into()).is_empty());
        assert_eq!(with(|filter| filter.merges = Some(true)), ["Join"]);
        assert_eq!(with(|filter| filter.merges = Some(false)).len(), 4);
        assert_eq!(
            with(|filter| filter.branches = vec!["topic".into()]),
            ["Third", "Second", "First"]
        );
        assert_eq!(
            with(|filter| {
                filter.first_parent = true;
                filter.branches = vec!["main".into()];
            }),
            ["Join", "Fourth", "Second", "First"]
        );
        // The old date of a recent commit neither hides it nor ends the search
        assert_eq!(
            with(|filter| {
                filter.since = Some(400_000);
                filter.until = Some(2_000_000);
            }),
            ["Fourth", "Second", "First"]
        );
        assert_eq!(
            with(|filter| {
                filter.authors = vec!["ada".into()];
                filter.paths = vec!["src/a".into()];
                filter.content = "two".into();
            }),
            ["Third"]
        );
    }

    #[test]
    fn several_values_of_one_condition_are_alternatives() {
        let repo = sample();
        let strings = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>();
        let authors = |authors: &[&str]| {
            search(
                &repo,
                HistoryFilter {
                    authors: strings(authors),
                    ..HistoryFilter::default()
                },
            )
        };
        // The user of the test repository only made the merge
        assert_eq!(authors(&["me"]), ["Join"]);
        assert_eq!(authors(&["@Me", "ada"]), ["Join", "Third", "First"]);
        assert_eq!(authors(&["nobody", "李雷"]), ["Fourth", "Second"]);
        assert_eq!(authors(&["  "]).len(), 5);
        let mut filter = HistoryFilter {
            paths: strings(&["b", "src"]),
            ..HistoryFilter::default()
        };
        assert_eq!(search(&repo, filter.clone()).len(), 5);
        filter.branches = strings(&["topic", "main~"]);
        assert_eq!(search(&repo, filter).len(), 4);
        // Without anyone to be, "me" is an error rather than everybody
        repo.git(&["config", "user.name", ""]);
        repo.git(&["config", "user.email", ""]);
        let me = HistoryFilter {
            authors: strings(&["me"]),
            ..HistoryFilter::default()
        };
        let error = repo
            .repo
            .search_history(&me, &Cancel::new(), &mut |_| true)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::IdentityMissing);
    }

    #[test]
    fn changed_lines_are_found_by_expression() {
        let repo = TestRepo::new();
        repo.commit("a", "let x1 = 1;\n", "add");
        repo.commit("a", "let x1 = 2;\n", "edit");
        repo.commit("a", "let x1 = 2;\nother\n", "unrelated");
        let filter = |content: &str| HistoryFilter {
            content: content.into(),
            regex: true,
            ..HistoryFilter::default()
        };
        // The number of occurrences stays the same, which only an expression notices
        assert_eq!(search(&repo, filter(r"x[0-9] = ")), ["edit", "add"]);
        assert_eq!(search(&repo, filter(r"^other$")), ["unrelated"]);
        let run = |content: &str| {
            let result = repo
                .repo
                .search_history(&filter(content), &Cancel::new(), &mut |_| true);
            result.map_err(|error| error.code)
        };
        assert_eq!(run("(open"), Err(ErrorCode::InvalidArgument));
        assert_eq!(run("--x"), Ok(()));
        assert!(filter("").is_empty());
    }

    #[test]
    fn content_is_never_taken_for_an_option() {
        let repo = TestRepo::new();
        repo.commit("a", "x\n--needle 针\n", "add");
        repo.commit("a", "x\n--needle 针\ny\n", "unrelated");
        repo.commit("a", "x\n", "remove");
        let filter = HistoryFilter {
            content: "--needle 针".into(),
            ..HistoryFilter::default()
        };
        assert_eq!(search(&repo, filter), ["remove", "add"]);
    }

    #[test]
    fn merges_are_searched_for_content_too() {
        let repo = sample();
        let filter = HistoryFilter {
            merges: Some(true),
            content: "two".into(),
            ..HistoryFilter::default()
        };
        assert_eq!(search(&repo, filter), ["Join"]);
    }

    #[test]
    fn failures_and_cancellation_are_reported() {
        let repo = sample();
        let run = |filter: HistoryFilter, cancel: &Cancel| {
            repo.repo
                .search_history(&filter, cancel, &mut |_| true)
                .map_err(|error| error.code)
        };
        let filter = |branch: &str, path: &str| HistoryFilter {
            branches: Some(branch.to_owned())
                .filter(|name| !name.is_empty())
                .into_iter()
                .collect(),
            paths: Some(path.to_owned())
                .filter(|path| !path.is_empty())
                .into_iter()
                .collect(),
            ..HistoryFilter::default()
        };
        assert_eq!(run(filter("gone", ""), &Cancel::new()), Err(ErrorCode::NotFound));
        assert_eq!(
            run(filter("--all", ""), &Cancel::new()),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            run(filter("", "../x"), &Cancel::new()),
            Err(ErrorCode::InvalidArgument)
        );
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(run(filter("", "b"), &cancel), Err(ErrorCode::Cancelled));
        // No matching commit is not an error, and neither is a repository without commits
        assert_eq!(run(filter("", "nothing here"), &Cancel::new()), Ok(()));
        let empty = TestRepo::new();
        let filter = HistoryFilter {
            merges: Some(true),
            ..HistoryFilter::default()
        };
        empty
            .repo
            .search_history(&filter, &Cancel::new(), &mut |_| true)
            .unwrap();
    }
}
