//! What is known about pull requests, issues and repositories on a platform. All text in here was written by others:
//! it is shown as plain text and never interpreted.

use serde::{Deserialize, Serialize};

use crate::model::{ChangeKind, FileChange, FileDiff, Oid};

/// One page of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Ask for this page to go on.
    pub next: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    pub login: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteRepo {
    /// Such as `owner/name`.
    pub path: String,
    pub description: String,
    pub private: bool,
    pub fork: bool,
    pub archived: bool,
    pub default_branch: Option<String>,
    pub https_url: Option<String>,
    pub ssh_url: Option<String>,
    /// Unix seconds.
    pub updated: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    #[default]
    Open,
    Merged,
    Closed,
}

/// `None` in `state` lists all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub state: Option<PullState>,
    /// Login of the author.
    pub author: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pull {
    pub number: u64,
    pub title: String,
    pub state: PullState,
    pub draft: bool,
    pub author: String,
    pub source_branch: String,
    /// The repository the branch is in, such as a fork; `None` when it is gone or not told.
    pub source_project: Option<String>,
    pub target_branch: String,
    /// The latest commit; empty when a list does not tell.
    pub head: Oid,
    pub labels: Vec<String>,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub const ALL: [Self; 3] = [Self::Merge, Self::Squash, Self::Rebase];

    pub fn id(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullDetail {
    #[serde(flatten)]
    pub pull: Pull,
    pub body: String,
    /// `None` while the platform is still working it out.
    pub mergeable: Option<bool>,
    /// Why it cannot be merged, in the platform's own word.
    pub blocked: Option<String>,
    /// What the project allows.
    pub methods: Vec<MergeMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullCommit {
    pub id: Oid,
    pub subject: String,
    pub author: String,
    pub time: i64,
}

/// A changed file with the patch the platform sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullFile {
    #[serde(flatten)]
    pub change: FileChange,
    /// `None` for binary files, and for changes the platform finds too large to send.
    pub patch: Option<String>,
}

impl PullFile {
    /// The patch in the form every other diff has.
    pub fn diff(&self) -> FileDiff {
        crate::diff::parse_file_patch(self.change.clone(), self.patch.as_deref().unwrap_or_default(), 0)
    }

    pub(super) fn new(path: String, old_path: Option<String>, kind: ChangeKind) -> Self {
        let old_path = old_path.filter(|old| *old != path && !old.is_empty());
        Self {
            change: FileChange {
                path,
                old_path,
                kind,
                additions: None,
                deletions: None,
                is_submodule: false,
            },
            patch: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Pending,
    Passed,
    Failed,
    /// Not run, or without a verdict.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    pub summary: String,
    /// Set by a third party.
    pub link: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemarkKind {
    Comment,
    Approved,
    ChangesRequested,
    Dismissed,
}

/// Something said about a pull request or issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Remark {
    pub kind: RemarkKind,
    pub author: String,
    pub body: String,
    pub time: i64,
    /// File and line it is about.
    pub path: Option<String>,
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    /// A number on most platforms, letters and digits on Gitee.
    pub id: String,
    pub title: String,
    pub open: bool,
    pub author: String,
    pub labels: Vec<String>,
    pub created: i64,
    pub updated: i64,
    /// Lists leave it out where the platform does.
    pub body: String,
}

impl Issue {
    /// A branch name such as `12-fix-the-login`. Letters of every script are kept; Git allows them.
    pub fn branch_name(&self) -> String {
        let mut name = self.id.to_lowercase();
        let mut gap = true;
        for character in self.title.to_lowercase().chars() {
            if name.chars().count() >= 50 {
                break;
            }
            if character.is_alphanumeric() {
                if gap {
                    name.push('-');
                }
                name.push(character);
                gap = false;
            } else {
                gap = true;
            }
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_come_from_the_title() {
        let name = |id: &str, title: &str| {
            Issue {
                id: id.into(),
                title: title.into(),
                open: true,
                author: String::new(),
                labels: vec![],
                created: 0,
                updated: 0,
                body: String::new(),
            }
            .branch_name()
        };
        assert_eq!(name("12", "Fix: the *login*, again!"), "12-fix-the-login-again");
        assert_eq!(name("I5X", "登录 失败"), "i5x-登录-失败");
        assert_eq!(name("3", "../..\u{202e}--"), "3");
        assert!(name("3", &"long ".repeat(50)).chars().count() <= 51);
    }
}
