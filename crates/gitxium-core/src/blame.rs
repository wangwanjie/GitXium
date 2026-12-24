//! Line-by-line blame.

use std::collections::HashMap;

use crate::{
    diff::{check_path, lossy},
    error::{ErrorCode, Result},
    model::BlameLine,
    repo::Repository,
};

#[derive(Default)]
struct Origin {
    author: String,
    time: i64,
    summary: String,
}

impl Repository {
    /// When `revision` is empty, includes uncommitted worktree lines; their commit ID is all zeros.
    pub fn blame(&self, path: &str, revision: Option<&str>) -> Result<Vec<BlameLine>> {
        check_path(path)?;
        let mut git = self
            .git()
            .args(["blame", "--porcelain", "--no-textconv", "--encoding=UTF-8"]);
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
    let mut number = 0;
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
            });
            expect_header = true;
            continue;
        }
        let record = String::from_utf8_lossy(record);
        if expect_header {
            // <commit> <original line> <final line> [<lines in group>]
            let mut parts = record.split(' ');
            commit = parts.next().unwrap_or_default().to_owned();
            number = parts.nth(1).and_then(|part| part.parse().ok()).unwrap_or(0);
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
            _ => {}
        }
    }
    lines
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
