//! Commits that were made on the wrong branch.

use std::collections::HashSet;

use super::{FixBlocker, MAX_REWRITTEN, refuse};
use crate::{
    error::{ErrorCode, GitError, Result},
    journal::{Raw, nul_split},
    model::Oid,
    rebuild::{Built, Halt, Obstacle, Rebuild, answer, unpack},
    repo::Repository,
    rewrite::{CommitTitle, MAX_COMMITS},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveTarget {
    /// A branch that is created where the current one is now.
    New(String),
    /// A local branch that gets copies of the commits on top.
    Existing(String),
}

impl MoveTarget {
    pub fn name(&self) -> &str {
        match self {
            Self::New(name) | Self::Existing(name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveRequest {
    /// The oldest of them decides: everything up to the latest commit goes along, because it builds on them. Empty
    /// stands for all that were not pushed yet, or the latest one where nothing ever was.
    pub commits: Vec<String>,
    pub target: MoveTarget,
    /// Goes on working on the other branch, with all uncommitted changes.
    pub switch: bool,
}

/// What does not depend on trying it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Basis {
    /// `None` when HEAD is detached.
    branch: Option<String>,
    head: Oid,
    base: Option<Oid>,
    commits: Vec<Oid>,
    along: usize,
    published: usize,
    target: Option<Oid>,
    blockers: Vec<FixBlocker>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovePlan {
    basis: Basis,
    pub request: MoveRequest,
    /// The commits that leave the current branch, oldest first.
    pub commits: Vec<CommitTitle>,
    /// Where the current branch goes back to.
    pub base: Option<CommitTitle>,
    /// Those the other branch has already, in the same form or as the same change. They are not copied again.
    pub present: Vec<CommitTitle>,
    /// How many of the commits are signed. Copies are not; a new branch keeps the very same commits.
    pub signed: usize,
    pub blockers: Vec<FixBlocker>,
}

impl MovePlan {
    /// `None` when HEAD is detached.
    pub fn branch(&self) -> Option<&str> {
        self.basis.branch.as_deref()
    }

    /// How many commits come along although only older ones were chosen.
    pub fn along(&self) -> usize {
        self.basis.along
    }

    /// How many of the commits the remote has on the branch they leave. Going back then means to rewrite what others
    /// may have, and `move_commits` wants to be told that this is known.
    pub fn published(&self) -> usize {
        self.basis.published
    }

    /// Whether the other branch gets copies with new IDs. On a new branch, the commits simply stay what they are.
    pub fn copies(&self) -> bool {
        matches!(self.request.target, MoveTarget::Existing(_))
    }
}

/// A commit in the direct line of the current branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovableCommit {
    pub title: CommitTitle,
    /// The remote has it on this branch.
    pub published: bool,
}

/// The other branch as it would be.
struct Prepared {
    rebuild: Rebuild,
    tip: Oid,
    present: Vec<Oid>,
}

impl Repository {
    /// The latest commits in the direct line of the current branch, newest first, to choose from.
    pub fn movable_commits(&self, limit: usize) -> Result<Vec<MovableCommit>> {
        let branch = self.current_branch()?;
        let read = |without: &[String]| -> Result<Vec<Oid>> {
            let output = self
                .git()
                .args(["rev-list", "--first-parent"])
                .args([&format!("--max-count={limit}"), "HEAD", "--not"])
                .args(without)
                .run()?
                .text();
            Ok(output.lines().map(str::to_owned).collect())
        };
        let own: HashSet<Oid> = read(&self.published_as(branch.as_deref())?)?
            .into_iter()
            .collect();
        let titles = self.titles(&read(&[])?)?;
        Ok(titles
            .into_iter()
            .map(|title| MovableCommit {
                published: !own.contains(&title.id),
                title,
            })
            .collect())
    }

    /// The copies of a branch on remotes, by the name it is pushed to and by its own.
    fn published_as(&self, branch: Option<&str>) -> Result<Vec<String>> {
        let Some(branch) = branch else {
            return Ok(vec![]);
        };
        let local = format!("refs/heads/{branch}");
        let upstream = self
            .git()
            .args(["for-each-ref", "--format=%(upstream)", &local])
            .run()?
            .line();
        let mut names: Vec<String> = self
            .remote_names()?
            .iter()
            .map(|remote| format!("refs/remotes/{remote}/{branch}"))
            .collect();
        if upstream.starts_with("refs/remotes/") && !names.contains(&upstream) {
            names.push(upstream);
        }
        let known = self
            .git()
            .args(["for-each-ref", "--format=%(refname)"])
            .arg("refs/remotes")
            .run()?
            .text();
        let known: HashSet<&str> = known.lines().collect();
        names.retain(|name| known.contains(name.as_str()));
        Ok(names)
    }

    /// Works out what moving the commits would do. Changes nothing.
    pub fn move_plan(&self, request: &MoveRequest) -> Result<MovePlan> {
        self.require_worktree()?;
        let basis = self.move_basis(request)?;
        let mut plan = MovePlan {
            request: request.clone(),
            commits: self.titles(&basis.commits)?,
            base: basis.base.as_ref().map(|base| self.title(base)).transpose()?,
            present: vec![],
            signed: self
                .raw_commits(&basis.commits)?
                .iter()
                .filter(|commit| commit.is_signed())
                .count(),
            blockers: basis.blockers.clone(),
            basis,
        };
        if plan.blockers.is_empty() {
            match answer(self.prepare_move(&plan))? {
                Ok(prepared) => {
                    plan.present = self.titles(&prepared.present)?;
                    let after = if request.switch {
                        Some(&prepared.tip)
                    } else {
                        plan.basis.base.as_ref()
                    };
                    if let Some(after) = after {
                        let files = self.in_the_way(&prepared.rebuild.view, &plan.basis.head, after)?;
                        if !files.is_empty() {
                            plan.blockers.push(FixBlocker::InTheWay(files));
                        }
                    }
                }
                Err(obstacle) => plan.blockers.push(FixBlocker::Obstacle(obstacle)),
            }
        }
        Ok(plan)
    }

    fn move_basis(&self, request: &MoveRequest) -> Result<Basis> {
        let branch = self.current_branch()?;
        let head = self.resolve("HEAD")?;
        let mut blockers = self.general_blockers(branch.as_deref())?;
        if branch.is_none() {
            blockers.push(FixBlocker::Detached);
        }
        let name = request.target.name();
        self.check_ref_name("refs/heads/", name)?;
        let full = format!("refs/heads/{name}");
        let found = self.git().args(["rev-parse", "--verify", "-q", &full]).output()?;
        let target = (found.code == 0).then(|| found.line());
        match (&request.target, &target) {
            // Also right after `git init`, when the current branch exists in name only
            _ if branch.as_deref() == Some(name) => blockers.push(FixBlocker::SameBranch),
            (MoveTarget::New(_), Some(_)) => {
                return Err(
                    GitError::new(ErrorCode::AlreadyExists, format!("a branch named {name} exists"))
                        .with_hint("Choose another name, or move the commits to the existing branch."),
                );
            }
            (MoveTarget::Existing(_), None) => {
                return Err(
                    GitError::new(ErrorCode::NotFound, format!("no local branch named {name}"))
                        .with_hint("Check the name, or create it as a new branch."),
                );
            }
            (MoveTarget::Existing(_), Some(_)) => {
                if let Some(path) = self.branch_elsewhere(Some(name))? {
                    blockers.push(FixBlocker::TargetElsewhere(path));
                }
            }
            (MoveTarget::New(_), None) => {}
        }
        let published_as = self.published_as(branch.as_deref())?;
        let mut basis = Basis {
            branch,
            head,
            base: None,
            commits: vec![],
            along: 0,
            published: 0,
            target,
            blockers,
        };
        let line = self
            .git()
            .args(["rev-list", "--first-parent"])
            .arg(format!("--max-count={}", MAX_REWRITTEN + 1))
            .arg(&basis.head)
            .run()?
            .text();
        let line: Vec<&str> = line.lines().collect();
        let chosen: Vec<Oid> = if request.commits.is_empty() {
            let own = self
                .git()
                .args(["rev-list", "--first-parent"])
                .arg(format!("--max-count={}", MAX_REWRITTEN + 1))
                .args([&basis.head, "--not"])
                .args(&published_as)
                .run()?
                .text();
            match own.lines().next_back() {
                Some(_) if published_as.is_empty() => vec![basis.head.clone()],
                Some(oldest) => vec![oldest.to_owned()],
                None => {
                    basis.blockers.push(FixBlocker::NothingUnpushed);
                    return Ok(basis);
                }
            }
        } else {
            let commits = request.commits.iter();
            commits
                .map(|commit| self.resolve(commit))
                .collect::<Result<_>>()?
        };
        let oldest = chosen
            .iter()
            .filter_map(|id| line.iter().position(|known| known == id))
            .max();
        let Some(oldest) = oldest else {
            basis.blockers.push(FixBlocker::NotIncluded);
            return Ok(basis);
        };
        if oldest >= MAX_REWRITTEN {
            basis.blockers.push(FixBlocker::TooManyCommits);
            return Ok(basis);
        }
        let Some(base) = line.get(oldest + 1) else {
            basis.blockers.push(FixBlocker::First);
            return Ok(basis);
        };
        basis.base = Some((*base).to_owned());
        let range = format!("{base}..{}", basis.head);
        let limit = if matches!(request.target, MoveTarget::Existing(_)) {
            MAX_COMMITS
        } else {
            MAX_REWRITTEN
        };
        let output = self
            .git()
            .args(["rev-list", "--topo-order", "--reverse", &range])
            .run()?
            .text();
        basis.commits = output.lines().map(str::to_owned).collect();
        if basis.commits.len() > limit {
            basis.blockers.push(FixBlocker::TooManyCommits);
            basis.commits.clear();
            return Ok(basis);
        }
        if chosen.iter().any(|id| !basis.commits.contains(id)) {
            basis.blockers.push(FixBlocker::NotIncluded);
        }
        if !request.commits.is_empty() {
            basis.along = basis.commits.len()
                - chosen
                    .iter()
                    .collect::<HashSet<_>>()
                    .len()
                    .min(basis.commits.len());
        }
        if !published_as.is_empty() {
            let own = self
                .git()
                .args(["rev-list", "--count", &range, "--not"])
                .args(&published_as)
                .run()?
                .line();
            basis.published =
                basis.commits.len() - own.parse::<usize>().unwrap_or(0).min(basis.commits.len());
        }
        Ok(basis)
    }

    fn prepare_move(&self, plan: &MovePlan) -> Built<Prepared> {
        let basis = &plan.basis;
        let Some(base) = &basis.base else {
            return Err(GitError::invalid("there is nothing to go back to").into());
        };
        let Some(target) = basis.target.as_ref().filter(|_| plan.copies()) else {
            return Ok(Prepared {
                rebuild: Rebuild::new(self, &[])?,
                tip: basis.head.clone(),
                present: vec![],
            });
        };
        let missing = self
            .git()
            .args(["rev-list", "--cherry-pick", "--right-only"])
            .arg(format!("{target}...{}", basis.head))
            .run()?
            .text();
        let missing: HashSet<&str> = missing.lines().collect();
        let mut rebuild = Rebuild::new(self, &basis.commits)?;
        let mut present = vec![];
        rebuild.becomes(base, Some(target.clone()));
        for id in &basis.commits {
            let parent = rebuild.commit(id)?.parents.first().cloned();
            let before = parent.and_then(|parent| rebuild.now(&parent));
            if !missing.contains(id.as_str()) {
                rebuild.becomes(id, before);
                present.push(id.clone());
                continue;
            }
            match rebuild.carry(id) {
                // Several commits there may add up to the same change
                Err(Halt::Blocked(Obstacle::Emptied(_))) => {
                    rebuild.becomes(id, before);
                    present.push(id.clone());
                }
                carried => carried?,
            }
        }
        let tip = rebuild
            .now(&basis.head)
            .ok_or_else(|| GitError::invalid("nothing would be left"))?;
        Ok(Prepared {
            rebuild,
            tip,
            present,
        })
    }

    /// Files with uncommitted changes, and untracked ones, that differ between two versions. Bringing the folder from
    /// one to the other would have to overwrite them. `view` knows both versions.
    fn in_the_way(&self, view: &Repository, from: &str, to: &str) -> Result<Vec<String>> {
        const SHOWN: usize = 20;
        let changes = view.tree_changes(from, to)?;
        if changes.is_empty() {
            return Ok(vec![]);
        }
        let mut dirty: HashSet<Raw> = HashSet::new();
        for staged in [&[][..], &["--cached"]] {
            let output = self
                .git()
                .args(["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff"])
                // What changed inside of a submodule stays there
                .arg("--ignore-submodules=dirty")
                .args(staged)
                .args([from, "--"])
                .run()?;
            dirty.extend(nul_split(&output.stdout));
        }
        let tracked = self.git().args(["ls-files", "-z"]).run()?;
        let tracked: HashSet<Raw> = nul_split(&tracked.stdout).collect();
        let mut files: Vec<String> = changes
            .into_iter()
            .filter(|change| {
                let untracked = || {
                    change.new.is_some()
                        && !tracked.contains(&change.path)
                        && std::fs::symlink_metadata(change.path.under(self.root()))
                            .is_ok_and(|entry| !entry.is_dir())
                };
                dirty.contains(&change.path) || untracked()
            })
            .map(|change| change.path.text())
            .collect();
        files.truncate(SHOWN);
        Ok(files)
    }

    /// Moves the commits as planned: the other branch gets them, the current one goes back to before them. Uncommitted
    /// changes stay in the folder, and what is staged stays staged.
    ///
    /// Commits the remote has on this branch only go with `accept_published`, since the branch then has to be pushed by
    /// force. Fails with `StalePlan` when anything the plan is based on has changed. One step in the journal.
    pub fn move_commits(&self, plan: &MovePlan, accept_published: bool) -> Result<()> {
        let recheck = {
            let (request, basis) = (plan.request.clone(), plan.basis.clone());
            move |repo: &Repository| {
                if repo.move_basis(&request).is_ok_and(|now| now == basis) {
                    return Ok(());
                }
                Err(GitError::stale("the branches or their commits"))
            }
        };
        recheck(self)?;
        refuse(&plan.blockers)?;
        if plan.published() > 0 && !accept_published {
            return Err(GitError::new(
                ErrorCode::ConfirmationRequired,
                format!("{} of the commits are on the remote already", plan.published()),
            )
            .with_hint(
                "Nothing was changed. Others may have them, and the branch would have to be pushed by force. Confirm that, or copy the commits instead.",
            ));
        }
        let (Some(branch), Some(base)) = (plan.branch(), &plan.basis.base) else {
            return Err(GitError::invalid("there is no branch to go back"));
        };
        let prepared = self.prepare_move(plan)?;
        let (head, tip) = (&plan.basis.head, &prepared.tip);
        let view = &prepared.rebuild.view;
        let after = if plan.request.switch { tip } else { base };
        let files = self.in_the_way(view, head, after)?;
        if !files.is_empty() {
            refuse(&[FixBlocker::InTheWay(files)])?;
        }
        let mut known = vec![head.as_str()];
        known.extend(plan.basis.target.as_deref());
        let pack = self.pack_from(view, tip, &known)?;
        let name = plan.request.target.name();
        let label = format!("{branch} → {name}");
        self.only_if(None, recheck).mutate("commit.move", &label, |git| {
            unpack(&git, pack)?;
            self.guard_ignored_since(Some(head), after)?;
            // The way `git switch` brings uncommitted and staged changes along: it writes only what differs between
            // the two versions, and refuses before the first file when one of those was changed
            let bring = |from: &str, to: &str| -> Result<()> {
                if self.tree_id(from)? == self.tree_id(to)? {
                    return Ok(());
                }
                // Files that only look changed would be refused as well. The result says which ones really are
                git.clone().args(["update-index", "-q", "--refresh"]).output()?;
                git.clone()
                    .args(["read-tree", "-m", "-u", "--no-recurse-submodules", from, to])
                    .run()?;
                Ok(())
            };
            bring(head, after)?;
            let mut steps = format!("update refs/heads/{branch} {base} {head}\n");
            let known = plan
                .basis
                .target
                .clone()
                .unwrap_or_else(|| "0".repeat(head.len()));
            if known != *tip {
                steps.push_str(&format!("update refs/heads/{name} {tip} {known}\n"));
            }
            let moved = git
                .clone()
                .args(["update-ref", "-m", "gitxium: commit.move", "--stdin"])
                .stdin(steps)
                .run();
            if let Err(error) = moved {
                // Neither branch has moved, so the files go back as well
                bring(after, head)?;
                return Err(error);
            }
            if plan.request.switch {
                git.args(["symbolic-ref", "-m", "gitxium: commit.move", "HEAD"])
                    .arg(format!("refs/heads/{name}"))
                    .run()?;
            }
            Ok(())
        })
    }
}
