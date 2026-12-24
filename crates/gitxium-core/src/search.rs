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
    /// Words that all occur in the name or the email of the author, in any case.
    pub author: String,
    /// Author time in seconds, both ends included.
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// File or folder, also one that no longer exists.
    pub path: String,
    /// Commits reachable from this branch, tag or commit; empty means all branches and tags.
    pub branch: String,
    /// Only merges, or no merges.
    pub merges: Option<bool>,
    pub first_parent: bool,
    /// Text whose number of occurrences the commit changed, in exactly this case.
    pub content: String,
}

impl HistoryFilter {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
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
        if [&filter.author, &filter.path, &filter.branch, &filter.content]
            .iter()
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
            // Attached to the option, so text starting with `-` stays text
            git = git.arg(format!("-S{}", filter.content));
            if filter.merges == Some(true) {
                // Without it, Git never looks into merges and would find nothing
                git = git.args(["-m", "-s"]);
            }
        }
        git = if filter.branch.is_empty() {
            git.args(ALL_REFS)
        } else {
            git.arg(self.resolve(&filter.branch)?)
        };
        git = git.arg("--");
        let path = filter.path.trim_end_matches('/');
        if !path.is_empty() {
            check_path(path)?;
            git = git.arg(path);
        }
        let words: Vec<String> = filter.author.split_whitespace().map(str::to_lowercase).collect();
        let mut last = String::new();
        git.cancel(cancel).stream(0, |record| {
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
            let author = fields.next().unwrap_or_default().to_lowercase();
            if !words.iter().all(|word| author.contains(word.as_str())) || last == id {
                return true;
            }
            id.clone_into(&mut last);
            on_hit(last.clone())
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
            with(|filter| filter.author = "LOVELACE ada@".into()),
            ["Third", "First"]
        );
        assert_eq!(with(|filter| filter.author = "李雷".into()), ["Fourth", "Second"]);
        assert_eq!(with(|filter| filter.path = "src/".into()), ["Third", "First"]);
        assert_eq!(
            with(|filter| filter.content = "Needle".into()),
            ["Fourth", "Second"]
        );
        assert!(with(|filter| filter.content = "needle".into()).is_empty());
        assert_eq!(with(|filter| filter.merges = Some(true)), ["Join"]);
        assert_eq!(with(|filter| filter.merges = Some(false)).len(), 4);
        assert_eq!(
            with(|filter| filter.branch = "topic".into()),
            ["Third", "Second", "First"]
        );
        assert_eq!(
            with(|filter| {
                filter.first_parent = true;
                filter.branch = "main".into();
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
                filter.author = "ada".into();
                filter.path = "src/a".into();
                filter.content = "two".into();
            }),
            ["Third"]
        );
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
            branch: branch.into(),
            path: path.into(),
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
