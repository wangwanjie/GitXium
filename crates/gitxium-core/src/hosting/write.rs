//! Changes on a platform. Other people see them at once and nothing here can take them back, so each one is shown in
//! full first and bound to what was shown.

use serde::Serialize;

use super::{
    address::Platform,
    model::{MergeMethod, PullState},
};
use crate::{
    error::{GitError, Result},
    model::Risk,
};

/// Longest text that is sent; platforms refuse more anyway.
const MAX_TEXT: usize = 60_000;
const MAX_TITLE: usize = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewPull {
    pub title: String,
    pub body: String,
    pub source_branch: String,
    /// The repository the branch is in when it is a fork.
    pub source_project: Option<String>,
    pub target_branch: String,
    pub draft: bool,
}

/// A comment on one line of the diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineComment {
    pub path: String,
    pub line: u32,
    /// The line is in the version before the change.
    pub old: bool,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Write {
    CreatePull(NewPull),
    CommentPull {
        number: u64,
        body: String,
    },
    CommentIssue {
        id: String,
        body: String,
    },
    Review {
        number: u64,
        verdict: Verdict,
        body: String,
        /// The commit that was looked at.
        head: String,
        lines: Vec<LineComment>,
    },
    Merge {
        number: u64,
        method: MergeMethod,
        /// The commit that was looked at.
        head: String,
    },
}

/// Something to know before agreeing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Caution {
    /// It is visible at once and cannot be undone from here.
    Published,
    FailedChecks {
        count: usize,
    },
    PendingChecks {
        count: usize,
    },
    /// The platform could not tell the state of the checks.
    UnknownChecks,
    Draft,
    /// The platform says that it cannot be merged now.
    NotMergeable {
        reason: String,
    },
    /// This platform cannot make sure itself that nothing changes at the last moment.
    Unguarded,
}

/// Everything a person needs to decide, and what the decision is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WritePreview {
    /// Stable identifier, such as `pull.merge`.
    pub action: &'static str,
    pub risk: Risk,
    pub platform: Platform,
    pub host: String,
    pub project: String,
    /// Who does it.
    pub login: String,
    /// The pull request or issue: its number and title, or the branches of a new one.
    pub target: String,
    /// Exactly the text that is published; for a new pull request its title comes first.
    pub content: String,
    /// What a review decides.
    pub verdict: Option<Verdict>,
    /// Whether a new pull request is a draft.
    pub draft: Option<bool>,
    pub lines: Vec<LineComment>,
    pub cautions: Vec<Caution>,
    /// Changes with anything the preview was based on.
    pub state: String,
}

/// What the platform made of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Written {
    pub action: &'static str,
    /// Number of a new pull request.
    pub number: Option<u64>,
    /// Page to look at.
    pub page: Option<String>,
}

/// The verdicts a platform accepts from outside.
pub fn verdicts(platform: Platform) -> &'static [Verdict] {
    match platform {
        Platform::GitHub | Platform::Gitea => &[Verdict::Comment, Verdict::Approve, Verdict::RequestChanges],
        // Asking for changes is only possible on the page
        Platform::GitLab => &[Verdict::Comment, Verdict::Approve],
        Platform::Gitee => &[Verdict::Comment, Verdict::Approve],
        Platform::Bitbucket | Platform::AzureDevops => &[],
    }
}

/// Whether a review may carry comments on lines.
pub fn takes_line_comments(platform: Platform) -> bool {
    matches!(platform, Platform::GitHub | Platform::Gitea)
}

impl NewPull {
    /// The title as it is published. Some platforms have no field for drafts; there the title says it.
    pub(super) fn full_title(&self, platform: Platform) -> String {
        match platform {
            Platform::GitLab if self.draft => format!("Draft: {}", self.title),
            Platform::Gitea if self.draft => format!("WIP: {}", self.title),
            _ => self.title.clone(),
        }
    }
}

impl Write {
    pub fn action(&self) -> &'static str {
        match self {
            Self::CreatePull(_) => "pull.create",
            Self::CommentPull { .. } => "pull.comment",
            Self::CommentIssue { .. } => "issue.comment",
            Self::Review { .. } => "pull.review",
            Self::Merge { .. } => "pull.merge",
        }
    }

    /// Finds everything that can be wrong without asking the platform.
    pub(super) fn check(&self, platform: Platform) -> Result<()> {
        let filled = |text: &str| {
            if text.trim().is_empty() {
                return Err(GitError::invalid("the text is empty").with_hint("Write something first."));
            }
            Ok(())
        };
        let short = |text: &str| {
            if text.chars().count() > MAX_TEXT {
                return Err(GitError::invalid(format!(
                    "the text is longer than {MAX_TEXT} characters"
                )));
            }
            Ok(())
        };
        match self {
            Self::CreatePull(new) => {
                filled(&new.title)?;
                short(&new.body)?;
                if new.title.contains('\n') || new.title.chars().count() > MAX_TITLE {
                    return Err(GitError::invalid(format!(
                        "the title must be one line of at most {MAX_TITLE} characters"
                    )));
                }
                crate::repo::check_revision(&new.source_branch)?;
                crate::repo::check_revision(&new.target_branch)?;
                if new.source_branch == new.target_branch && new.source_project.is_none() {
                    return Err(GitError::invalid("both branches are the same")
                        .with_hint("Choose the branch the changes should go into."));
                }
                Ok(())
            }
            Self::CommentPull { body, .. } | Self::CommentIssue { body, .. } => {
                filled(body)?;
                short(body)
            }
            Self::Review {
                verdict,
                body,
                lines,
                head,
                ..
            } => {
                if !verdicts(platform).contains(verdict) {
                    return Err(GitError::invalid(format!(
                        "{} does not take this kind of review from outside",
                        platform.name()
                    ))
                    .with_hint("Write a comment here, or open the page in the browser."));
                }
                if !lines.is_empty() && !takes_line_comments(platform) {
                    return Err(GitError::invalid(format!(
                        "comments on lines cannot be sent to {} from here",
                        platform.name()
                    ))
                    .with_hint("Put them into the text of the review."));
                }
                // An approval there has no text, and sending two things could leave one of them behind
                let silent =
                    matches!(platform, Platform::GitLab | Platform::Gitee) && *verdict == Verdict::Approve;
                if silent && !body.trim().is_empty() {
                    return Err(
                        GitError::invalid(format!("an approval on {} has no text", platform.name()))
                            .with_hint("Send the text as a comment of its own."),
                    );
                }
                for line in lines {
                    filled(&line.body)?;
                    short(&line.body)?;
                    crate::diff::check_path(&line.path)?;
                }
                if *verdict != Verdict::Approve && lines.is_empty() {
                    filled(body)?;
                }
                short(body)?;
                known(head)
            }
            Self::Merge { head, .. } => known(head),
        }
    }

    pub(super) fn content(&self, platform: Platform) -> String {
        match self {
            Self::CreatePull(new) if new.body.trim().is_empty() => new.full_title(platform),
            Self::CreatePull(new) => format!("{}\n\n{}", new.full_title(platform), new.body),
            Self::CommentPull { body, .. } | Self::CommentIssue { body, .. } | Self::Review { body, .. } => {
                body.clone()
            }
            Self::Merge { method, .. } => method.id().to_owned(),
        }
    }
}

fn known(head: &str) -> Result<()> {
    if super::address::is_commit(head) {
        return Ok(());
    }
    Err(GitError::invalid("the commit that was looked at is not known")
        .with_hint("Load the pull request again."))
}

pub(super) fn check_open(state: PullState) -> Result<()> {
    if state == PullState::Open {
        return Ok(());
    }
    Err(GitError::invalid("the pull request is not open any more")
        .with_hint("Load it again and look at its state."))
}
