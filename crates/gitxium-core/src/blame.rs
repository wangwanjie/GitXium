//! Line-by-line blame.

use std::collections::HashMap;

use crate::{
    diff::{check_path, lossy},
    error::{ErrorCode, Result},
    model::BlameLine,
    repo::Repository,
    runner::Cancel,
};

#[derive(Default)]
struct Origin {
    author: String,
    time: i64,
    summary: String,
    previous: Option<(String, String)>,
}

impl Repository {
    /// When `revision` is empty, includes uncommitted worktree lines; their commit ID is all zeros.
    pub fn blame(&self, path: &str, revision: Option<&str>) -> Result<Vec<BlameLine>> {
        self.blame_until(path, revision, &Cancel::new())
    }

    /// The same for somebody who may lose interest: a long history takes seconds.
    pub fn blame_until(&self, path: &str, revision: Option<&str>, cancel: &Cancel) -> Result<Vec<BlameLine>> {
        check_path(path)?;
        let mut git = self
            .git()
            .args(["blame", "--porcelain", "--no-textconv", "--encoding=UTF-8"])
            .cancel(cancel);
        if let Some(revision) = revision.filter(|revision| !revision.is_empty()) {
            git = git.arg(self.resolve(revision)?);
        }
        let output = git.arg("--").arg(path).run().map_err(|mut error| {
            if error.message.contains("no such path") || error.message.contains("no such ref") {
                error.code = ErrorCode::NotFound;
            }
            error
        })?;
        Ok(parse_blame(&output.stdout))
    }
}

fn parse_blame(data: &[u8]) -> Vec<BlameLine> {
    let mut lines = vec![];
    // Commit details are only printed the first time a commit appears
    let mut origins: HashMap<String, Origin> = HashMap::new();
    let mut commit = String::new();
    let (mut number, mut original) = (0, 0);
    let mut expect_header = true;
    for record in data
        .strip_suffix(b"\n")
        .unwrap_or(data)
        .split(|byte| *byte == b'\n')
    {
        if let Some(text) = record.strip_prefix(b"\t") {
            let origin = origins.entry(commit.clone()).or_default();
            lines.push(BlameLine {
                line: number,
                commit: commit.clone(),
                author: origin.author.clone(),
                time: origin.time,
                summary: origin.summary.clone(),
                text: lossy(text),
                previous: origin.previous.clone(),
                original_line: original,
            });
            expect_header = true;
            continue;
        }
        let record = String::from_utf8_lossy(record);
        if expect_header {
            // <commit> <original line> <final line> [<lines in group>]
            let mut parts = record.split(' ');
            commit = parts.next().unwrap_or_default().to_owned();
            let mut line = || parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
            (original, number) = (line(), line());
            expect_header = false;
            continue;
        }
        let Some((key, value)) = record.split_once(' ') else {
            continue;
        };
        let origin = origins.entry(commit.clone()).or_default();
        match key {
            "author" => value.clone_into(&mut origin.author),
            "author-time" => origin.time = value.parse().unwrap_or(0),
            "summary" => value.clone_into(&mut origin.summary),
            // Repeated for every group when a commit contains several names of the file
            "previous" => {
                origin.previous = value
                    .split_once(' ')
                    .map(|(commit, path)| (commit.to_owned(), unquote(path)));
            }
            _ => {}
        }
    }
    lines
}

/// Undoes Git's quoting of names with quotes, backslashes or control characters.
pub(crate) fn unquote(name: &str) -> String {
    let Some(quoted) = name.strip_prefix('"').and_then(|name| name.strip_suffix('"')) else {
        return name.to_owned();
    };
    let mut bytes = Vec::with_capacity(quoted.len());
    let mut rest = quoted.bytes();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match rest.next() {
            Some(b'a') => bytes.push(7),
            Some(b'b') => bytes.push(8),
            Some(b't') => bytes.push(b'\t'),
            Some(b'n') => bytes.push(b'\n'),
            Some(b'v') => bytes.push(11),
            Some(b'f') => bytes.push(12),
            Some(b'r') => bytes.push(b'\r'),
            Some(first @ b'0'..=b'7') => {
                let digits = rest
                    .by_ref()
                    .take(2)
                    .fold(u32::from(first - b'0'), |value, digit| {
                        value * 8 + u32::from(digit.wrapping_sub(b'0') & 7)
                    });
                bytes.push(digits as u8);
            }
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    lossy(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn attributes_lines_including_uncommitted_ones() {
        let repo = TestRepo::new();
        let one = repo.commit("文 件", "a\nb\n", "第一次");
        let two = repo.commit("文 件", "a\nb\n\tc", "second");
        repo.write("文 件", "a\nB\n\tc");
        let committed = repo.repo.blame("文 件", Some("HEAD")).unwrap();
        let ids: Vec<_> = committed.iter().map(|line| line.commit.as_str()).collect();
        assert_eq!(ids, [&one, &one, &two]);
        assert_eq!(committed[1].summary, "第一次");
        assert_eq!(committed[1].author, "测试者");
        assert!(committed[1].time > 0);
        assert_eq!((committed[2].line, committed[2].text.as_str()), (3, "\tc"));
        let current = repo.repo.blame("文 件", None).unwrap();
        assert_eq!(current[1].text, "B");
        assert!(current[1].commit.bytes().all(|byte| byte == b'0'));
        assert_eq!(current[0].commit, one);
    }

    #[test]
    fn earlier_versions_are_known_across_renames() {
        let repo = TestRepo::new();
        let tail = "a line that both versions share\n".repeat(8);
        let old = if cfg!(windows) { "old 名" } else { "old \"名\"\t" };
        let one = repo.commit(old, &format!("a\nb\nc\n{tail}"), "One");
        repo.git(&["mv", old, "new"]);
        let two = repo.commit("new", &format!("intro\na\nB\nc\n{tail}"), "Two");
        repo.write("new", format!("intro\na\nB\nC\n{tail}"));
        let lines = repo.repo.blame("new", None).unwrap();
        let commits: Vec<_> = lines.iter().map(|line| line.commit.as_str()).collect();
        assert_eq!(commits[..3], [&two, &one, &two]);
        assert_eq!(lines[1].previous, None);
        assert_eq!(lines[2].previous, Some((one.clone(), old.to_owned())));
        assert_eq!((lines[1].line, lines[1].original_line), (2, 1));
        // Uncommitted lines continue at HEAD
        assert_eq!(lines[3].previous, Some((two, "new".to_owned())));
        let before = repo.repo.blame(old, Some(&one)).unwrap();
        assert_eq!(before[1].text, "b");
    }

    #[test]
    fn stops_when_nobody_waits_for_it() {
        let repo = TestRepo::new();
        repo.commit("a", "a\n", "one");
        let cancel = Cancel::new();
        cancel.cancel();
        let error = repo.repo.blame_until("a", None, &cancel).unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
    }

    #[test]
    fn empty_and_missing_files() {
        let repo = TestRepo::new();
        repo.commit("empty", "", "one");
        assert!(repo.repo.blame("empty", None).unwrap().is_empty());
        assert_eq!(
            repo.repo.blame("nope", None).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            repo.repo.blame("../x", None).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }
}
