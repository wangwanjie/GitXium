//! Starting points for a commit message: the template, earlier messages, and the commits a fix can belong to.

use serde::Serialize;

use crate::{error::Result, model::Oid, repo::Repository};

/// Templates are short; anything longer is a wrong path in the settings.
const LONGEST: u64 = 64 << 10;

/// A commit that has not been published, so a fix can still be folded into it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixupTarget {
    pub id: Oid,
    pub subject: String,
}

impl FixupTarget {
    /// The message by which "organize history" and `git rebase --autosquash` recognize a fix.
    pub fn message(&self) -> String {
        // A fix of a fix belongs to the same commit
        let subject = self.subject.strip_prefix("fixup! ").unwrap_or(&self.subject);
        format!("fixup! {subject}")
    }
}

impl Repository {
    /// The configured message template without its comments; `None` when there is none or it cannot be read.
    pub fn commit_template(&self) -> Result<Option<String>> {
        let read = |args: &[&str]| -> Result<Option<String>> {
            let output = self.git().arg("config").args(args).output()?;
            Ok((output.code == 0)
                .then(|| output.line())
                .filter(|value| !value.is_empty()))
        };
        let Some(path) = read(&["--type=path", "--get", "commit.template"])? else {
            return Ok(None);
        };
        // Relative paths start at the top of the worktree, as for git itself
        let path = self.root().join(path);
        if !path
            .metadata()
            .is_ok_and(|file| file.is_file() && file.len() <= LONGEST)
        {
            return Ok(None);
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return Ok(None);
        };
        let comment = read(&["--get", "core.commentChar"])?
            .filter(|character| character != "auto")
            .unwrap_or_else(|| "#".into());
        // Git would drop these lines after editing; here nothing else does
        let lines: Vec<&str> = text.lines().filter(|line| !line.starts_with(&comment)).collect();
        Ok(Some(lines.join("\n").trim_end().to_owned()).filter(|text| !text.trim().is_empty()))
    }

    /// Full messages of the latest commits on this branch, newest first and without repetitions.
    pub fn recent_messages(&self, limit: usize) -> Result<Vec<String>> {
        if self.head_commit()?.is_none() {
            return Ok(vec![]);
        }
        let output = self
            .git()
            .args(["log", "-z", "--no-merges", "--no-show-signature", "--format=%B"])
            .arg(format!("--max-count={limit}"))
            .args(["HEAD", "--"])
            .run()?
            .text();
        let mut messages: Vec<String> = vec![];
        for message in output.split('\0').map(str::trim).filter(|text| !text.is_empty()) {
            if !messages.iter().any(|known| known == message) {
                messages.push(message.to_owned());
            }
        }
        Ok(messages)
    }

    /// Commits of this branch that no remote has yet, newest first. Merges cannot take a fix.
    pub fn fixup_targets(&self, limit: usize) -> Result<Vec<FixupTarget>> {
        if self.head_commit()?.is_none() {
            return Ok(vec![]);
        }
        let output = self
            .git()
            .args([
                "log",
                "-z",
                "--no-merges",
                "--no-show-signature",
                "--format=%H%x1f%s",
            ])
            .arg(format!("--max-count={limit}"))
            .args(["HEAD", "--not", "--remotes", "--"])
            .run()?
            .text();
        Ok(output
            .split('\0')
            .filter_map(|record| record.split_once('\x1f'))
            .map(|(id, subject)| FixupTarget {
                id: id.trim().to_owned(),
                subject: subject.to_owned(),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use crate::testing::TestRepo;

    #[test]
    fn templates_lose_their_comments() {
        let repo = TestRepo::new();
        // Hides a template of the person running the test
        repo.git(&["config", "commit.template", ""]);
        assert_eq!(repo.repo.commit_template().unwrap(), None);
        repo.write("empty.txt", "# only a comment\n");
        repo.git(&["config", "commit.template", "empty.txt"]);
        assert_eq!(repo.repo.commit_template().unwrap(), None);
        repo.write("docs/message.txt", "Why:\n\n# explain\nTicket:\n\n");
        repo.git(&["config", "commit.template", "docs/message.txt"]);
        assert_eq!(
            repo.repo.commit_template().unwrap().as_deref(),
            Some("Why:\n\nTicket:")
        );
        repo.git(&["config", "commit.template", "missing"]);
        assert_eq!(repo.repo.commit_template().unwrap(), None);
    }

    #[test]
    fn earlier_messages_and_unpublished_targets() {
        let repo = TestRepo::new();
        assert!(repo.repo.recent_messages(5).unwrap().is_empty());
        assert!(repo.repo.fixup_targets(5).unwrap().is_empty());
        repo.commit("a", "1", "Published");
        repo.add_origin();
        repo.commit("a", "2", "Local\n\nWith a body");
        repo.commit("a", "3", "fixup! Local");
        assert_eq!(
            repo.repo.recent_messages(5).unwrap(),
            ["fixup! Local", "Local\n\nWith a body", "Published"]
        );
        let targets = repo.repo.fixup_targets(5).unwrap();
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().all(|target| target.message() == "fixup! Local"));
    }
}
