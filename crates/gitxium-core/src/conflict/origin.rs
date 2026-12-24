//! Which operation left a conflict, and where its two sides really come from.
//!
//! Everything is read from the repository, so it does not matter which program started the operation.

use std::fs;

use crate::{integrate::OngoingKind, model::Oid, repo::Repository, rewrite::CommitTitle};

/// More stashes than this are not compared with a conflict.
const MAX_STASHES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictCause {
    Merge,
    /// A merge whose result is to be saved as one ordinary commit.
    Squash,
    Rebase,
    CherryPick,
    Revert,
    Stash,
    /// Git keeps no record, for example after `cherry-pick --no-commit`.
    Unknown,
}

/// Where one side comes from, as far as Git knows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictSource {
    /// A branch name.
    pub name: Option<String>,
    pub commit: Option<CommitTitle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictOrigin {
    pub cause: ConflictCause,
    /// The branch that changes; `None` when HEAD is detached.
    pub branch: Option<String>,
    /// During a rebase, what the replayed commit is put on. Otherwise the current branch.
    pub ours: ConflictSource,
    /// The merged, replayed or reverted commit, or the stash. For a revert the content of this side is that of its
    /// parent.
    pub theirs: ConflictSource,
    /// The common ancestor, when it is one commit.
    pub base: Option<CommitTitle>,
    /// Commits a rebase already put on top of `ours`.
    pub replayed: usize,
}

/// The complete versions of the project that were merged. Unknown ones are `None`.
#[derive(Debug, Default)]
pub(super) struct Trees {
    pub base: Option<Oid>,
    pub ours: Option<Oid>,
    pub theirs: Option<Oid>,
}

impl Repository {
    /// `theirs` is the object of the other side at `path`, by which a stash is recognized.
    pub(super) fn conflict_origin(&self, path: &str, theirs: Option<&str>) -> (ConflictOrigin, Trees) {
        let find = |revision: &str| self.resolve(revision).ok();
        let title = |id: &Option<Oid>| id.as_ref().and_then(|id| self.title(id).ok());
        let head = find("HEAD");
        let mut trees = Trees {
            ours: head.clone(),
            ..Trees::default()
        };
        let mut origin = ConflictOrigin {
            cause: ConflictCause::Unknown,
            branch: self.current_branch().ok().flatten(),
            ours: ConflictSource::default(),
            theirs: ConflictSource::default(),
            base: None,
            replayed: 0,
        };
        origin.ours = ConflictSource {
            name: origin.branch.clone(),
            commit: title(&head),
        };
        match self.ongoing_kind() {
            Some(OngoingKind::Merge) => {
                origin.cause = ConflictCause::Merge;
                trees.theirs = find("MERGE_HEAD");
                trees.base = self.merge_base(&trees.theirs);
                origin.theirs.name = self
                    .merged_name(&trees.theirs)
                    .or_else(|| self.branch_at("MERGE_HEAD"));
            }
            Some(OngoingKind::Rebase) => {
                origin.cause = ConflictCause::Rebase;
                let read = |name: &str| {
                    ["rebase-merge", "rebase-apply"]
                        .iter()
                        .find_map(|dir| fs::read_to_string(self.git_dir().join(dir).join(name)).ok())
                        .map(|text| text.trim().to_owned())
                };
                origin.branch =
                    read("head-name").and_then(|name| name.strip_prefix("refs/heads/").map(str::to_owned));
                let onto = read("onto").and_then(|onto| find(&onto));
                if let (Some(onto), Some(head)) = (&onto, &head) {
                    origin.replayed = self.count_between(onto, head);
                }
                origin.ours = ConflictSource {
                    name: onto.as_ref().and_then(|onto| self.branch_at(onto)),
                    commit: title(&onto),
                };
                trees.theirs = find("REBASE_HEAD");
                trees.base = self.only_parent(&trees.theirs);
            }
            Some(OngoingKind::CherryPick) => {
                origin.cause = ConflictCause::CherryPick;
                trees.theirs = find("CHERRY_PICK_HEAD");
                trees.base = self.only_parent(&trees.theirs);
            }
            Some(OngoingKind::Revert) => {
                // The other side is the project without the commit, so its parent
                origin.cause = ConflictCause::Revert;
                trees.base = find("REVERT_HEAD");
                trees.theirs = self.only_parent(&trees.base);
                origin.theirs.commit = title(&trees.base);
            }
            Some(OngoingKind::Mailbox) => {}
            Some(OngoingKind::Bisect) | None => {
                if let Some((id, message)) = theirs.and_then(|object| self.stash_containing(path, object)) {
                    origin.cause = ConflictCause::Stash;
                    // The other side is what is here now, which need not be committed
                    origin.ours.commit = None;
                    trees.base = find(&format!("{id}^1"));
                    trees.theirs = Some(id.clone());
                    origin.theirs.commit = Some(CommitTitle { id, subject: message });
                } else if let Some(id) = self.squashed() {
                    origin.cause = ConflictCause::Squash;
                    origin.theirs.name = self.branch_at(&id);
                    trees.theirs = Some(id);
                    trees.base = self.merge_base(&trees.theirs);
                }
            }
        }
        if origin.theirs.commit.is_none() {
            origin.theirs.commit = title(&trees.theirs);
        }
        origin.base = title(&trees.base);
        (origin, trees)
    }

    pub(super) fn branch_at(&self, revision: &str) -> Option<String> {
        let output = self
            .git()
            .args(["for-each-ref", "--count=1", "--format=%(refname:short)"])
            .args([&format!("--points-at={revision}"), "refs/heads", "refs/remotes"])
            .output()
            .ok()?;
        Some(output.line()).filter(|name| output.code == 0 && !name.is_empty())
    }

    /// The branch named in the prepared message. Several branches may point at the same commit.
    pub(super) fn merged_name(&self, commit: &Option<Oid>) -> Option<String> {
        let message = fs::read_to_string(self.git_dir().join("MERGE_MSG")).ok()?;
        let line = message.lines().next()?.strip_prefix("Merge ")?;
        let name = line.split('\'').nth(1)?;
        (self.resolve(name).ok() == *commit).then(|| name.to_owned())
    }

    fn merge_base(&self, other: &Option<Oid>) -> Option<Oid> {
        let output = self
            .git()
            .args(["merge-base", "--all", "HEAD", other.as_ref()?])
            .output()
            .ok()?;
        let line = output.line();
        // Several common ancestors are merged into a version that no commit has
        (output.code == 0 && !line.is_empty() && !line.contains('\n')).then_some(line)
    }

    /// `None` for merges: which parent was used is not recorded in one place.
    fn only_parent(&self, commit: &Option<Oid>) -> Option<Oid> {
        let commit = commit.as_ref()?;
        if self.resolve(&format!("{commit}^2")).is_ok() {
            return None;
        }
        self.resolve(&format!("{commit}^1")).ok()
    }

    fn count_between(&self, from: &str, to: &str) -> usize {
        self.git()
            .args(["rev-list", "--count", &format!("{from}..{to}")])
            .run()
            .ok()
            .and_then(|output| output.line().parse().ok())
            .unwrap_or(0)
    }

    /// The newest stash that has exactly this object at `path`.
    pub(super) fn stash_containing(&self, path: &str, object: &str) -> Option<(Oid, String)> {
        // The request is one line per object
        if path.contains('\n') {
            return None;
        }
        let stashes = self.stashes().ok()?;
        let request: String = stashes
            .iter()
            .take(MAX_STASHES)
            .map(|stash| format!("{}:{path}\n", stash.id))
            .collect();
        let output = self
            .git()
            .args(["cat-file", "--batch-check=%(objectname)"])
            .stdin(request)
            .run()
            .ok()?
            .text();
        let ix = output.lines().position(|line| line == object)?;
        stashes.into_iter().nth(ix).map(|stash| (stash.id, stash.message))
    }

    /// The commit a squashing merge was asked to bring in.
    pub(super) fn squashed(&self) -> Option<Oid> {
        let message = fs::read_to_string(self.git_dir().join("SQUASH_MSG")).ok()?;
        let id = message.lines().find_map(|line| line.strip_prefix("commit "))?;
        self.resolve(id.split(' ').next()?).ok()
    }
}
