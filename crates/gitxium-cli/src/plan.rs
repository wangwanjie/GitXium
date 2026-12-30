//! Plans: a preview that can be carried out later, or not at all once anything it was based on has changed.
//!
//! A plan ID holds hashes of the call, of the worktree and of the state it was made for. Nothing is stored, because a
//! preview must not write to the repository. It is not a proof that a person agreed; see `approval` for that.

use std::time::{SystemTime, UNIX_EPOCH};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    fingerprint::{Fingerprint, digest},
    model::Risk,
};
use serde::Serialize;

use crate::ops::{Operation, Preview, REMOTE_UNDO_NOTE};

/// Seconds until a plan has to be made again.
pub const TTL: u64 = 600;

/// Changing the layout of plan IDs must change this, so old ones are refused instead of misread.
const FORMAT: &str = "gxp1";

#[derive(Debug, Clone, Serialize)]
pub struct Place {
    pub name: String,
    /// Folder of the worktree.
    pub worktree: String,
    /// Tells worktrees with the same name apart.
    pub git_dir: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Undo {
    pub possible: bool,
    pub limits: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    /// Pass back with otherwise identical arguments to carry out exactly this.
    pub plan_id: String,
    /// Unix seconds.
    pub expires_at: u64,
    pub expires_in_seconds: u64,
    pub repository: Place,
    pub targets: Vec<String>,
    pub scope: String,
    pub risk: Risk,
    /// What the preview could not or did not look at.
    pub not_covered: Vec<&'static str>,
    pub undo: Undo,
    /// What the plan depends on; it becomes stale when any of this changes.
    pub state: Fingerprint,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Identifies a call: the same worktree and the same arguments.
pub fn call_hash(repo: &Repository, params: &str) -> String {
    let place = (repo.root(), repo.git_dir());
    digest(format!("{place:?}\0{params}"))
}

fn state_hash(call: &str, state: &Fingerprint, expires: u64) -> String {
    digest(format!("{call} {expires} {:?}", state.0))[..32].to_owned()
}

fn part_hash(value: &str) -> String {
    digest(value)[..4].to_owned()
}

fn issue(call: &str, state: &Fingerprint, expires: u64) -> String {
    let parts: Vec<String> = state.0.values().map(|value| part_hash(value)).collect();
    format!(
        "{FORMAT}.{expires}.{}.{}.{}",
        &call[..16],
        state_hash(call, state, expires),
        parts.join("-")
    )
}

/// A plan ID that was passed back.
#[derive(Debug, Clone)]
pub struct Token {
    expires: u64,
    call: String,
    state: String,
    parts: Vec<String>,
}

impl Token {
    pub fn parse(text: &str) -> Result<Self> {
        let unknown = || {
            GitError::invalid("unknown plan_id").with_hint("Use plan_id exactly as a preview returned it.")
        };
        let fields: Vec<&str> = text.split('.').collect();
        let [FORMAT, expires, call, state, parts] = fields[..] else {
            return Err(unknown());
        };
        Ok(Self {
            expires: expires.parse().map_err(|_| unknown())?,
            call: call.to_owned(),
            state: state.to_owned(),
            parts: parts.split('-').map(str::to_owned).collect(),
        })
    }

    /// Whether it was made for this very call, and is still valid.
    pub fn check_call(&self, call: &str) -> Result<()> {
        if self.call != call[..16] {
            return Err(
                GitError::invalid("this plan_id belongs to another call, repository or worktree")
                    .with_hint("Repeat the previewed call with identical arguments, or preview the new one."),
            );
        }
        if self.expires <= now() {
            return Err(GitError::new(ErrorCode::StalePlan, "the plan has expired")
                .with_hint("Nothing was changed. Preview it again, then confirm."));
        }
        Ok(())
    }

    /// Whether the repository still is as previewed.
    pub fn check_state(&self, call: &str, state: &Fingerprint) -> Result<()> {
        if self.state == state_hash(call, state, self.expires) {
            return Ok(());
        }
        let changed: Vec<&str> = state
            .0
            .iter()
            .enumerate()
            .filter(|(index, (_, value))| self.parts.get(*index) != Some(&part_hash(value)))
            .map(|(_, (name, _))| name.as_str())
            .collect();
        Err(GitError::stale(if changed.is_empty() {
            "the state of the repository".to_owned()
        } else {
            changed.join(", ")
        }))
    }
}

fn scope(operation: &Operation, preview: &Preview) -> String {
    let files = preview.files.len();
    match operation {
        Operation::Commit { .. } => {
            let left = preview.candidate.as_ref().map_or(0, |info| info.left_out.len());
            format!(
                "{files} file(s) in the commit, {left} other staged file(s) left alone; nothing is pushed"
            )
        }
        Operation::Push { .. } | Operation::BranchDeleteRemote { .. } => {
            "only the listed refs on the remote; no local files".into()
        }
        Operation::Fetch { .. } => "remote-tracking branches and tags; no local branches or files".into(),
        Operation::BranchDeleteGone { .. } => "the listed local branches; no files, and nothing on a remote".into(),
        Operation::BranchPull { .. } => {
            "the listed local branches, and the files of those that are checked out; nothing is merged or pushed".into()
        }
        Operation::Checkpoint { .. } => "a snapshot; nothing else changes".into(),
        Operation::HandOver { .. } => "a note for the user; nothing else changes".into(),
        Operation::EditLines { .. } => "one file in the index; no file on disk changes".into(),
        Operation::RestoreFile { .. } => "one file; no branch moves and nothing is pushed".into(),
        Operation::TagCreate { .. } => "one new tag; nothing is pushed".into(),
        Operation::Rewrite { .. } => {
            "the listed commits, on the current branch only; other branches keep the old ones, and nothing is pushed".into()
        }
        Operation::TakeParts { .. } => format!(
            "{} file(s) in this worktree; no branch moves and nothing is staged or pushed",
            preview.taken.len()
        ),
        Operation::Step(step) if let Some(scope) = step.scope() => scope,
        _ if files > 0 => format!("{files} file(s) in this worktree; nothing is pushed"),
        _ => "this repository only; nothing is pushed".into(),
    }
}

fn not_covered(operation: &Operation, preview: &Preview) -> Vec<&'static str> {
    let mut gaps = vec![];
    match operation {
        Operation::Commit { options, .. } if !options.skip_hooks => {
            gaps.push("Repository hooks were not run; they can refuse the commit or change it.");
        }
        Operation::Push { .. } => {
            gaps.push("The pre-push hook and the rules of the remote were not run.");
        }
        Operation::Pull { .. } | Operation::BranchPull { .. } | Operation::Fetch { .. } => {
            gaps.push("Nothing was fetched, so commits that arrive with it are not listed.");
        }
        Operation::Merge { .. }
        | Operation::Rebase { .. }
        | Operation::StashApply { .. }
        | Operation::Integrate { .. }
        | Operation::Rewrite { .. }
        | Operation::Replay { .. }
        | Operation::Continue
        | Operation::Skip => gaps.push("Conflicts were not worked out in advance."),
        _ => {}
    }
    if matches!(
        operation,
        Operation::Integrate { .. }
            | Operation::Replay { .. }
            | Operation::Rewrite { .. }
            | Operation::TakeParts { .. }
    ) {
        gaps.push("The content was not checked for secrets.");
    }
    if preview.remote_error.is_some() {
        gaps.push("The current state of the remote is unknown.");
    }
    gaps
}

fn undo_limits(operation: &Operation, preview: &Preview) -> Vec<&'static str> {
    if operation.writes_remote() {
        return vec![REMOTE_UNDO_NOTE];
    }
    match operation {
        Operation::Rewrite { plan, .. } if plan.published() > 0 => {
            vec![
                "Undo brings the old commits back here; what others do with a published rewrite is out of reach.",
            ]
        }
        Operation::WorktreeRemove { force: true, .. } => {
            vec!["Uncommitted changes in that worktree are lost for good."]
        }
        Operation::Checkpoint { .. } | Operation::Fetch { .. } | Operation::HandOver { .. } => {
            vec!["There is nothing to undo."]
        }
        _ if preview.undoable => {
            vec!["Files too large to be saved, ignored files and other worktrees are not restored."]
        }
        _ => vec![],
    }
}

impl Plan {
    pub fn new(
        repo: &Repository,
        call: &str,
        operation: &Operation,
        preview: &Preview,
        state: &Fingerprint,
        ttl: u64,
    ) -> Self {
        let expires = now() + ttl;
        let targets = match (&preview.push, &preview.candidate) {
            (Some(push), _) => push
                .updates
                .iter()
                .take(50)
                .map(|update| format!("{} {} -> {}", push.remote, update.source, update.destination))
                .collect(),
            (None, Some(_)) => vec![format!(
                "branch {}",
                state.0.get("branch").map_or("(unknown)", String::as_str)
            )],
            (None, None) => Some(preview.target.clone())
                .filter(|target| !target.is_empty())
                .into_iter()
                .collect(),
        };
        Self {
            plan_id: issue(call, state, expires),
            expires_at: expires,
            expires_in_seconds: ttl,
            repository: Place {
                name: repo.name(),
                worktree: repo.root().display().to_string(),
                git_dir: repo.git_dir().display().to_string(),
            },
            targets,
            scope: scope(operation, preview),
            risk: preview.risk,
            not_covered: not_covered(operation, preview),
            undo: Undo {
                possible: preview.undoable
                    && !matches!(
                        operation,
                        Operation::Checkpoint { .. } | Operation::Fetch { .. } | Operation::HandOver { .. }
                    ),
                limits: undo_limits(operation, preview),
            },
            state: state.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(parts: &[(&str, &str)]) -> Fingerprint {
        Fingerprint(
            parts
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn a_token_fits_one_call_one_state_and_a_limited_time() {
        let call = digest("call");
        let before = state(&[("head", "1"), ("index", "2")]);
        let text = issue(&call, &before, now() + 60);
        let token = Token::parse(&text).unwrap();
        token.check_call(&call).unwrap();
        token.check_state(&call, &before).unwrap();
        let other = token.check_call(&digest("other")).unwrap_err();
        assert_eq!(other.code, ErrorCode::InvalidArgument);
        let after = token
            .check_state(&call, &state(&[("head", "1"), ("index", "3")]))
            .unwrap_err();
        assert_eq!(after.code, ErrorCode::StalePlan);
        assert!(after.message.ends_with("index"), "{}", after.message);

        let old = Token::parse(&issue(&call, &before, now() - 1)).unwrap();
        assert_eq!(old.check_call(&call).unwrap_err().code, ErrorCode::StalePlan);
        // A later date does not belong to the hashes
        let fields: Vec<&str> = text.split('.').collect();
        let later = format!("gxp1.{}.{}.{}.{}", now() + 9999, fields[2], fields[3], fields[4]);
        let later = Token::parse(&later).unwrap();
        later.check_call(&call).unwrap();
        assert!(later.check_state(&call, &before).is_err());
        for junk in ["", "gxp1", "gxp0.1.a.b.c", "gxp1.x.a.b.c"] {
            assert!(Token::parse(junk).is_err(), "{junk}");
        }
    }
}
