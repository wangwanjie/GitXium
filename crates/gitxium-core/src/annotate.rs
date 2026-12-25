//! Remarks on lines of a diff, collected to be given to whoever changes the code next, usually an agent. They are kept
//! next to the repository until they are cleared, so closing the window loses nothing.

use std::{fmt::Write as _, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    config::write_atomically,
    error::{ErrorCode, GitError, Result},
    handover::plain,
    journal,
    repo::Repository,
};

const FILE: &str = "annotations.json";
/// Remarks kept per folder; more would not be read anyway.
const KEPT: usize = 200;
const TEXT: usize = 4_000;
/// Lines of code quoted with one remark.
const QUOTED: usize = 60;
const QUOTED_LINE: usize = 400;

/// The state of a pull request on a platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// Address of the platform.
    pub base: String,
    pub project: String,
    /// The commit that was looked at.
    pub head: String,
}

/// What to remember about some lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remark {
    /// Which diff it was, such as `unstaged`, `commit 1a2b3c4d` or `pull request #3`.
    pub source: String,
    pub path: String,
    /// The numbers are those of the version before the change.
    pub old: bool,
    pub start: u32,
    pub end: u32,
    /// The lines with their marker (`+`, `-` or a space).
    pub code: Vec<String>,
    pub text: String,
    /// Where the diff came from when a platform sent it. Remarks of earlier versions do not have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: u64,
    /// Unix seconds.
    pub time: i64,
    #[serde(flatten)]
    pub remark: Remark,
}

fn check_text(text: &str) -> Result<String> {
    let text = plain(text.trim());
    if text.is_empty() {
        return Err(GitError::invalid("the remark is empty").with_hint("Write what should be different."));
    }
    if text.chars().count() > TEXT {
        return Err(GitError::invalid(format!(
            "the remark is longer than {TEXT} characters"
        )));
    }
    Ok(text)
}

impl Repository {
    fn annotation_dir(&self) -> PathBuf {
        self.git_dir().join("gitxium")
    }

    /// The remarks made in this folder, oldest first.
    pub fn annotations(&self) -> Result<Vec<Annotation>> {
        match std::fs::read(self.annotation_dir().join(FILE)) {
            Ok(data) => serde_json::from_slice(&data).map_err(|error| {
                GitError::new(ErrorCode::Io, format!("the remarks cannot be read: {error}"))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(error) => Err(error.into()),
        }
    }

    /// Nothing Git knows about changes, so there is no snapshot.
    fn change_annotations<T>(&self, change: impl FnOnce(&mut Vec<Annotation>) -> Result<T>) -> Result<T> {
        let _guard = self.exclusive();
        let mut all = self.annotations()?;
        let result = change(&mut all)?;
        let data = serde_json::to_vec(&all).map_err(|error| GitError::invalid(error.to_string()))?;
        write_atomically(&self.annotation_dir(), FILE, &data)?;
        Ok(result)
    }

    pub fn annotate(&self, mut remark: Remark) -> Result<Annotation> {
        remark.text = check_text(&remark.text)?;
        remark.source = plain(&remark.source);
        if remark.start == 0 || remark.end < remark.start || remark.path.is_empty() {
            return Err(GitError::invalid("the remark does not belong to any line"));
        }
        let more = remark.code.len().saturating_sub(QUOTED);
        remark.code.truncate(QUOTED);
        for line in &mut remark.code {
            *line = plain(line.trim_end_matches('\r'));
            if let Some((end, _)) = line.char_indices().nth(QUOTED_LINE) {
                line.truncate(end);
                line.push('…');
            }
        }
        if more > 0 {
            remark.code.push(format!(" … {more} more line(s)"));
        }
        self.change_annotations(|all| {
            if all.len() >= KEPT {
                return Err(GitError::invalid(format!("there are already {KEPT} remarks"))
                    .with_hint("Copy and clear them first."));
            }
            let now = journal::now();
            let annotation = Annotation {
                id: all.iter().map(|known| known.id).max().unwrap_or(0) + 1,
                time: i64::try_from(now.as_secs()).unwrap_or(i64::MAX),
                remark,
            };
            all.push(annotation.clone());
            Ok(annotation)
        })
    }

    pub fn edit_annotation(&self, id: u64, text: &str) -> Result<()> {
        let text = check_text(text)?;
        self.change_annotations(|all| match all.iter_mut().find(|known| known.id == id) {
            Some(known) => {
                known.remark.text = text;
                Ok(())
            }
            None => Err(GitError::new(ErrorCode::NotFound, "the remark is gone")),
        })
    }

    /// Removes these remarks. Those added meanwhile stay.
    pub fn remove_annotations(&self, ids: &[u64]) -> Result<()> {
        self.change_annotations(|all| {
            all.retain(|known| !ids.contains(&known.id));
            Ok(())
        })
    }
}

/// All remarks as text for any agent: file, lines, the code they are about, and what was said.
pub fn as_text(project: &str, branch: Option<&str>, annotations: &[Annotation]) -> String {
    let mut out = format!("Review remarks on {project}");
    if let Some(branch) = branch {
        let _ = write!(out, " (branch {branch})");
    }
    out.push_str(
        ".\nLine numbers are those at the time of the review; find the place by the quoted code if they moved.\n",
    );
    for (index, annotation) in annotations.iter().enumerate() {
        let remark = &annotation.remark;
        let lines = if remark.start == remark.end {
            remark.start.to_string()
        } else {
            format!("{}-{}", remark.start, remark.end)
        };
        let side = if remark.old { ", before the change" } else { "" };
        let _ = write!(
            out,
            "\n{}. {}:{lines} ({}{side})\n",
            index + 1,
            remark.path,
            remark.source
        );
        if !remark.code.is_empty() {
            // Code that contains a fence itself must not end the block early
            let longest = remark
                .code
                .iter()
                .flat_map(|line| line.split(|c| c != '`').map(str::len))
                .max()
                .unwrap_or(0);
            let fence = "`".repeat(longest.max(2) + 1);
            let _ = write!(out, "{fence}diff\n{}\n{fence}\n", remark.code.join("\n"));
        }
        out.push_str(&remark.text);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn remark(text: &str) -> Remark {
        Remark {
            source: "unstaged".into(),
            path: "src/日 x.rs".into(),
            old: false,
            start: 3,
            end: 4,
            code: vec!["+a\r".into(), "-```b".into()],
            text: text.into(),
            origin: None,
        }
    }

    #[test]
    fn remarks_of_earlier_versions_are_still_there() {
        let t = TestRepo::new();
        let dir = t.repo.annotation_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(FILE),
            r#"[{"id":4,"time":1,"source":"pull request #3","path":"a","old":false,"start":1,"end":1,"code":["+a"],"text":"x"}]"#,
        )
        .unwrap();
        assert_eq!(t.repo.annotations().unwrap()[0].remark.origin, None);
        let origin = Some(Origin {
            base: "https://h".into(),
            project: "o/app".into(),
            head: "1a".into(),
        });
        let new = Remark {
            origin: origin.clone(),
            ..remark("y")
        };
        assert_eq!(t.repo.annotate(new).unwrap().id, 5);
        let all = t.repo.annotations().unwrap();
        assert_eq!((all.len(), &all[1].remark.origin), (2, &origin));
    }

    #[test]
    fn remarks_survive_and_are_quoted_with_their_place() {
        let t = TestRepo::new();
        t.commit("a", "1\n", "First");
        assert!(t.repo.annotations().unwrap().is_empty());
        let first = t.repo.annotate(remark(" use a constant ")).unwrap();
        let second = t.repo.annotate(remark("why?")).unwrap();
        t.repo.edit_annotation(second.id, "remove this").unwrap();
        // Another handle, as after a restart
        let all = Repository::open(t.path()).unwrap().annotations().unwrap();
        assert_eq!(all.len(), 2);
        let text = as_text("app", Some("main"), &all);
        assert!(
            text.contains("1. src/日 x.rs:3-4 (unstaged)\n````diff\n+a\n-```b\n````\nuse a constant\n"),
            "{text}"
        );
        assert!(text.contains("remove this") && !text.contains("why?"));
        // Neither Git nor the journal notices
        assert_eq!(t.git(&["status", "--porcelain"]), "");
        assert!(t.repo.journal(10).unwrap().is_empty());

        t.repo.remove_annotations(&[first.id]).unwrap();
        let third = t.repo.annotate(remark("x")).unwrap();
        assert!(third.id > second.id);
        assert_eq!(t.repo.annotations().unwrap().len(), 2);
    }

    #[test]
    fn each_worktree_has_its_own() {
        let t = TestRepo::new();
        t.commit("a", "1\n", "First");
        let other = t.sibling("other");
        t.git(&["worktree", "add", "-q", &other.to_string_lossy()]);
        t.repo.annotate(remark("x")).unwrap();
        assert!(Repository::open(other).unwrap().annotations().unwrap().is_empty());
    }

    #[test]
    fn invalid_remarks_and_long_code_are_handled() {
        let t = TestRepo::new();
        assert!(t.repo.annotate(remark("  ")).is_err());
        assert!(
            t.repo
                .annotate(Remark {
                    start: 0,
                    ..remark("x")
                })
                .is_err()
        );
        assert_eq!(
            t.repo.edit_annotation(9, "x").unwrap_err().code,
            ErrorCode::NotFound
        );
        let long = Remark {
            code: vec!["+x".into(); 100],
            ..remark("x")
        };
        let kept = t.repo.annotate(long).unwrap();
        assert_eq!(kept.remark.code.len(), QUOTED + 1);
        assert_eq!(kept.remark.code.last().unwrap(), " … 40 more line(s)");
    }
}
