//! What a server session may change. Set by whoever starts the server; nothing a client sends can widen it.

use std::path::{Path, PathBuf};

use gitxium_core::{ErrorCode, GitError, Repository, Result, fingerprint::Fingerprint, model::Risk};
use serde_json::{Value, json};

use crate::{
    branches,
    ops::{Operation, Preview},
};

/// Tools that change something, for `--allow-tool`.
pub const WRITE_TOOLS: &[&str] = &[
    "stage_files",
    "commit_changes",
    "discard_changes",
    "save_checkpoint",
    "hand_over_task",
    "manage_branches",
    "sync_remote",
    "integrate_changes",
    "resolve_conflict",
    "stash_changes",
    "manage_worktrees",
    "undo_operation",
    "stage_blocks",
    "restore_file",
    "replay_commits",
    "create_tag",
    "rewrite_commits",
    "take_from_branch",
    "manage_projects",
    "manage_groups",
    "clone_repository",
    "create_repository",
    "update_projects",
    "manage_submodules",
    "manage_lfs",
    "manage_storage",
    "manage_flow",
    "manage_bisect",
    "archive_version",
    "manage_pull_request",
    "manage_issue",
    "manage_remotes",
    "delete_tags",
    "reset_branch",
    "split_commit",
    "amend_earlier_commit",
    "move_commits",
    "correct_author",
    "remove_file_from_commits",
    "ignore_files",
    "manage_local_files",
    "export_patch",
    "apply_patch",
    "export_file",
    "set_identity",
    "rescue_commit",
    "clean_snapshots",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Level {
    /// Reading and previews only.
    ReadOnly,
    /// Anything that stays on this computer, including fetching.
    LocalWrites,
    /// Pushing and deleting remote branches as well.
    #[default]
    RemoteWrites,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::LocalWrites => "local-writes",
            Self::RemoteWrites => "remote-writes",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub level: Level,
    /// Dangerous operations need the approval of a person, which the agent cannot give.
    pub strict: bool,
    /// Writing tools that may be used; `None` allows all.
    pub tools: Option<Vec<String>>,
    /// Branches that must not move, neither here nor on a remote.
    pub protected: Vec<String>,
    /// Repositories below these folders are read-only.
    pub read_only: Vec<PathBuf>,
}

fn denied(message: impl Into<String>, hint: &str) -> GitError {
    GitError::new(ErrorCode::NotPermitted, message).with_hint(hint)
}

const LEVEL_HINT: &str = "Previews with dry_run still work. Only the person who starts `gitxium mcp` can allow more, with --policy.";
const NARROW_HINT: &str =
    "Only the person who starts `gitxium mcp` can change this. Ask them to do it themselves.";

impl Policy {
    pub fn check_names(&self) -> Result<()> {
        match self
            .tools
            .iter()
            .flatten()
            .find(|name| !WRITE_TOOLS.contains(&name.as_str()))
        {
            Some(name) => Err(GitError::invalid(format!("{name:?} is not a writing tool"))
                .with_hint(format!("Choose from: {}.", WRITE_TOOLS.join(", ")))),
            None => Ok(()),
        }
    }

    /// Ignores case, because file systems that do so let another spelling reach the same branch.
    fn protects(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.protected.iter().any(|branch| branch.to_lowercase() == name)
    }

    pub fn is_read_only(&self, repo: &Repository) -> bool {
        self.level == Level::ReadOnly || self.covers(repo.root()) || self.covers(repo.common_dir())
    }

    fn covers(&self, path: &Path) -> bool {
        let path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        self.read_only.iter().any(|dir| path.starts_with(dir))
    }

    /// Everything that can be told without looking at the operation, before anything is stored.
    pub fn check_session(&self, repo: &Repository, tool: &str) -> Result<()> {
        if self.is_read_only(repo) {
            return Err(denied("this session may only read this repository", LEVEL_HINT));
        }
        self.check_tool(tool)
    }

    /// The same for what belongs to no repository.
    pub fn check_tool(&self, tool: &str) -> Result<()> {
        if self.level == Level::ReadOnly {
            return Err(denied("this session may not change anything", LEVEL_HINT));
        }
        if self
            .tools
            .as_ref()
            .is_some_and(|tools| !tools.iter().any(|name| name == tool))
        {
            return Err(denied(
                format!("{tool} is not enabled for this session"),
                NARROW_HINT,
            ));
        }
        Ok(())
    }

    pub fn check_folder(&self, path: &Path) -> Result<()> {
        if self.covers(path) {
            return Err(denied(
                format!("{} is in a read-only folder", path.display()),
                NARROW_HINT,
            ));
        }
        Ok(())
    }

    /// For moving several repositories forward, which only ever moves the branch that is checked out.
    pub fn check_current_branch(&self, repo: &Repository) -> Result<()> {
        if self.protected.is_empty() {
            return Ok(());
        }
        match repo.offline().glance()?.branch.filter(|name| self.protects(name)) {
            Some(name) => Err(denied(
                format!("the branch {name} is protected in this session"),
                "Leave this repository to a person.",
            )),
            None => Ok(()),
        }
    }

    /// Whether anything may be changed that other people see.
    pub fn check_publishing(&self) -> Result<()> {
        if self.level < Level::RemoteWrites {
            return Err(denied(
                "this session may not change anything on a remote",
                LEVEL_HINT,
            ));
        }
        Ok(())
    }

    /// Refuses a change that a platform makes to a protected branch.
    pub fn check_remote_branch(&self, name: &str) -> Result<()> {
        if self.protects(name) {
            return Err(denied(
                format!("the branch {name} is protected in this session"),
                "Leave the integration to a person.",
            ));
        }
        Ok(())
    }

    pub fn check_operation(&self, operation: &Operation) -> Result<()> {
        if operation.writes_remote() {
            self.check_publishing()?;
        }
        let folders = match operation {
            Operation::WorktreeAdd { path, .. } | Operation::WorktreeRemove { path, .. } => {
                vec![path.clone()]
            }
            Operation::Step(step) => step.folders(),
            _ => vec![],
        };
        if let Some(path) = folders.iter().find(|path| self.covers(path)) {
            return Err(denied(
                format!("{} is in a read-only folder", path.display()),
                NARROW_HINT,
            ));
        }
        Ok(())
    }

    /// Refuses operations that would move a protected branch. `state` must include the current branch.
    pub fn check_branches(
        &self,
        repo: &Repository,
        operation: &Operation,
        preview: &Preview,
        state: &Fingerprint,
    ) -> Result<()> {
        if self.protected.is_empty() {
            return Ok(());
        }
        let mut touched: Vec<String> = vec![];
        let mut current = || {
            touched.extend(state.0.get("branch").cloned());
            // A rebase detaches HEAD and moves the branch when it ends
            for name in ["rebase-merge/head-name", "rebase-apply/head-name"] {
                if let Ok(name) = std::fs::read_to_string(repo.git_dir().join(name)) {
                    touched.push(name.trim().trim_start_matches("refs/heads/").to_owned());
                }
            }
        };
        match operation {
            Operation::Step(step) => {
                let moves = step.moves();
                if moves.current {
                    current();
                }
                touched.extend(moves.names);
            }
            Operation::Commit { .. }
            | Operation::Merge { .. }
            | Operation::Rebase { .. }
            | Operation::Pull { .. }
            | Operation::Replay { .. }
            | Operation::Rewrite { .. }
            | Operation::Integrate { .. }
            | Operation::Continue
            | Operation::Skip
            | Operation::Abort => current(),
            Operation::BranchCreate { name, .. } | Operation::BranchDelete { name, .. } => {
                touched.push(name.clone());
            }
            Operation::BranchRename { from, to } => touched.extend([from.clone(), to.clone()]),
            Operation::BranchDeleteGone { gone } => {
                touched.extend(gone.delete.iter().map(|branch| branch.name.clone()));
            }
            Operation::BranchPull { .. } => touched.extend(branches::names(&preview.pulls)),
            Operation::BranchDeleteRemote { branch, .. } => touched.push(branch.clone()),
            Operation::WorktreeAdd {
                branch, create: true, ..
            } => touched.push(branch.clone()),
            Operation::Push { .. } => {
                let updates = preview.push.iter().flat_map(|plan| &plan.updates);
                touched.extend(
                    updates.filter_map(|update| Some(update.destination.strip_prefix("refs/heads/")?.into())),
                );
            }
            Operation::Undo | Operation::Redo | Operation::Restore { .. } => {
                let (id, restore) = match operation {
                    Operation::Restore { id } => (Some(id.clone()), true),
                    _ => (operation.reverted_id(repo)?, false),
                };
                if let Some(id) = id
                    && repo.reverting_moves(&id, restore, &self.protected)?
                {
                    return Err(denied(
                        format!(
                            "this would move a protected branch: {}",
                            self.protected.join(", ")
                        ),
                        NARROW_HINT,
                    ));
                }
            }
            _ => {}
        }
        match touched.iter().find(|name| self.protects(name)) {
            Some(name) => Err(denied(
                format!("the branch {name} is protected in this session"),
                "Work on another branch and leave the integration to a person.",
            )),
            None => Ok(()),
        }
    }

    pub fn describe(&self) -> Value {
        json!({
            "level": self.level.name(),
            "strict": self.strict,
            "write_tools": match (&self.tools, self.level) {
                (_, Level::ReadOnly) => vec![],
                (Some(tools), _) => tools.clone(),
                (None, _) => WRITE_TOOLS.iter().map(|&name| name.to_owned()).collect(),
            },
            "protected_branches": self.protected,
            "read_only_folders": self.read_only,
        })
    }

    /// Whether a person has to approve this, whatever the agent says.
    pub fn needs_approval(&self, operation: &Operation) -> bool {
        self.strict && operation.risk() == Risk::Danger
    }
}
