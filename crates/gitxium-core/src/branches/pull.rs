//! Bringing many local branches forward at once. Only fast-forwards happen; whatever takes a decision is left alone
//! and says why.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde::{Serialize, Serializer};

use super::{label, upstream_of};
use crate::{
    error::{ErrorCode, GitError, Result},
    model::{Oid, RefInfo, RefKind},
    projects::{Advance, Skip},
    remote::{FetchOptions, Progress, PullOptions, summarize},
    repo::Repository,
    runner::{Cancel, Git},
};

/// Which branches are pulled, and how far that may reach.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchPullOptions {
    /// Without names, all local branches are meant.
    pub names: Vec<String>,
    /// Leaves branches alone that are checked out in another worktree, because their files are there.
    pub this_worktree_only: bool,
}

/// What became of one branch.
#[derive(Debug, Clone, Serialize)]
pub struct BranchPull {
    pub branch: String,
    pub upstream: Option<String>,
    /// The other worktree that has it checked out. An update there is a step of that worktree, which undoes it.
    pub worktree: Option<PathBuf>,
    /// Without its turn before the run was cancelled it holds that error.
    #[serde(flatten, serialize_with = "flat")]
    pub result: Result<Advance>,
}

/// Gives a failure the same shape as the other results.
fn flat<S: Serializer>(result: &Result<Advance>, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "snake_case", tag = "result")]
    enum Failure<'a> {
        Failed { error: &'a GitError },
    }
    match result {
        Ok(advance) => advance.serialize(serializer),
        Err(error) => Failure::Failed { error }.serialize(serializer),
    }
}

/// How a branch gets to its upstream.
enum Way {
    /// Nobody has it checked out, so only the ref moves.
    Ref { from: Oid },
    /// It is checked out here.
    Here,
    /// It is checked out in the other worktree.
    There(PathBuf),
}

struct Move {
    /// Position in the list of branches.
    place: usize,
    branch: String,
    way: Way,
    /// The commit its upstream points to. Names are not passed on: a tag or local branch may have the same one.
    to: Oid,
    commits: u32,
}

impl Move {
    fn done(&self) -> Advance {
        Advance::Updated {
            branch: self.branch.clone(),
            commits: self.commits,
        }
    }
}

fn cancelled() -> GitError {
    GitError::new(ErrorCode::Cancelled, "operation cancelled")
}

fn skipped(reason: Skip) -> Result<Advance> {
    Ok(Advance::Skipped { reason })
}

/// Opens the other worktree that has a branch checked out, unless something there speaks against changing its files.
fn open_clean(path: &Path, branch: &str) -> std::result::Result<Repository, Skip> {
    let other = Repository::open(path).map_err(|_| Skip::WorktreeMissing)?;
    let glance = other.glance().map_err(|_| Skip::WorktreeMissing)?;
    if other.ongoing_blocks() || glance.conflicts > 0 {
        return Err(Skip::Ongoing);
    }
    // A folder that lost its link to the repository may lie inside of another one
    if glance.branch.as_deref() != Some(branch) {
        return Err(Skip::WorktreeMissing);
    }
    if glance.changes > 0 {
        return Err(Skip::WorktreeChanged);
    }
    Ok(other)
}

/// Moves branches that are not checked out, provided that each still is where it was. All at once, and one by one
/// when that fails, to find out which of them it is about.
fn move_refs(git: &Git, moves: &[Move], branches: &mut [BranchPull]) {
    let run = |moves: &[Move]| {
        let mut input = vec![];
        for step in moves {
            if let Way::Ref { from } = &step.way {
                let line = format!("update refs/heads/{}\0{}\0{from}\0", step.branch, step.to);
                input.extend_from_slice(line.as_bytes());
            }
        }
        git.clone()
            .args(["update-ref", "-m", "pull: Fast-forward", "-z", "--stdin"])
            .stdin(input)
            .run()
            .map(drop)
    };
    let together = moves.is_empty() || run(moves).is_ok();
    for step in moves {
        let moved = if together {
            Ok(())
        } else {
            run(std::slice::from_ref(step))
        };
        branches[step.place].result = moved.map(|()| step.done());
    }
}

impl Repository {
    /// What `pull_branches` would do as far as the last fetch tells. Reads only.
    pub fn inspect_branch_pull(&self, options: &BranchPullOptions) -> Result<Vec<BranchPull>> {
        let names = self.branches_to_pull(&options.names)?.0;
        let (mut branches, moves) = self.plan_moves(&names, options, &HashMap::new())?;
        for step in moves {
            let obstacle = match &step.way {
                Way::Here => self.ongoing_blocks().then_some(Skip::Ongoing),
                Way::There(path) => open_clean(path, &step.branch).err(),
                Way::Ref { .. } => None,
            };
            branches[step.place].result = obstacle.map_or_else(|| Ok(step.done()), skipped);
        }
        Ok(branches)
    }

    /// Fetches the remotes these local branches track, each once, and moves every branch forward that only has to
    /// catch up.
    ///
    /// Nothing is ever merged or rebased, and one branch or remote that fails does not stop the others. Everything
    /// that moves in this worktree is one step for undo. A branch that is checked out in another worktree is updated
    /// there, files included, as a step of that worktree; moving it from here would leave its files behind.
    pub fn pull_branches(
        &self,
        options: &BranchPullOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Vec<BranchPull>> {
        let (names, tracked) = self.branches_to_pull(&options.names)?;
        let mut remotes: Vec<String> = tracked
            .values()
            .filter(|remote| *remote != ".")
            .cloned()
            .collect();
        remotes.sort();
        remotes.dedup();
        let target = label(names.iter().map(String::as_str));
        let (mut branches, elsewhere) = self.mutate("branch.pull", &target, |git| {
            let reports = self.fetch_each(&git, &remotes, &FetchOptions::default(), cancel, on_progress)?;
            if !reports.is_empty() && reports.iter().all(|report| report.error.is_some()) {
                // With nothing new from anywhere the reason matters more than a list of branches
                summarize(&reports)?;
            }
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            let failed: HashMap<&str, &GitError> = reports
                .iter()
                .filter_map(|report| Some((report.remote.as_str(), report.error.as_ref()?)))
                .collect();
            let unreachable = tracked
                .iter()
                .filter_map(|(name, remote)| Some((name.as_str(), *failed.get(remote.as_str())?)))
                .collect();
            let (mut branches, moves) = self.plan_moves(&names, options, &unreachable)?;
            let (mut refs, mut elsewhere) = (vec![], vec![]);
            for step in moves {
                match step.way {
                    Way::Ref { .. } => refs.push(step),
                    Way::There(_) => elsewhere.push(step),
                    Way::Here => branches[step.place].result = self.forward(&step),
                }
            }
            move_refs(&git, &refs, &mut branches);
            Ok((branches, elsewhere))
        })?;
        // Each of them locks the journal itself
        for step in elsewhere {
            branches[step.place].result = if cancel.is_cancelled() {
                Err(cancelled())
            } else {
                self.forward_elsewhere(&step)
            };
        }
        Ok(branches)
    }

    /// The branches that are meant, and the remotes of those that track one.
    fn branches_to_pull(&self, names: &[String]) -> Result<(Vec<String>, HashMap<String, String>)> {
        for name in names {
            self.check_ref_name("refs/heads/", name)?;
        }
        let heads = self.heads()?;
        let mut seen = HashSet::new();
        let chosen: Vec<String> = if names.is_empty() {
            let short = heads.keys().filter_map(|name| name.strip_prefix("refs/heads/"));
            short.map(str::to_owned).collect()
        } else {
            names.iter().filter(|name| seen.insert(*name)).cloned().collect()
        };
        if chosen.is_empty() {
            return Err(GitError::new(ErrorCode::NotFound, "there are no local branches")
                .with_hint("Create a commit or a branch first."));
        }
        let mut remotes = HashMap::new();
        for name in &chosen {
            let head = heads.get(&format!("refs/heads/{name}")).ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("no local branch {name}"))
                    .with_hint("Refresh the list; it may have been deleted.")
            })?;
            if let Some(remote) = &head.remote {
                remotes.insert(name.clone(), remote.clone());
            }
        }
        Ok((chosen, remotes))
    }

    /// Compares the branches with their upstreams as they are now. Those in `failed` could not be fetched.
    fn plan_moves(
        &self,
        names: &[String],
        options: &BranchPullOptions,
        failed: &HashMap<&str, &GitError>,
    ) -> Result<(Vec<BranchPull>, Vec<Move>)> {
        let refs = self.refs()?;
        let known: HashMap<&str, &RefInfo> =
            refs.iter().map(|info| (info.full_name.as_str(), info)).collect();
        let in_use = self.branches_in_use();
        let (mut branches, mut moves) = (vec![], vec![]);
        for name in names {
            let full = format!("refs/heads/{name}");
            let info = known
                .get(full.as_str())
                .copied()
                .filter(|info| info.kind == RefKind::LocalBranch);
            let mut result = Ok(Advance::UpToDate);
            if let Some(error) = failed.get(name.as_str()) {
                result = Err((*error).clone());
            } else if let Some(info) = info {
                let upstream = upstream_of(info, |name| known.get(name).copied());
                match upstream {
                    None if info.upstream.is_some() => result = skipped(Skip::UpstreamGone),
                    None => result = skipped(Skip::NoUpstream),
                    Some(_) if info.behind == 0 => {}
                    Some(_) if info.ahead > 0 => result = skipped(Skip::Diverged),
                    Some(_) if in_use.contains_key(&full) => result = skipped(Skip::InUse),
                    Some(_) if options.this_worktree_only && info.worktree.is_some() => {
                        result = skipped(Skip::OtherWorktree);
                    }
                    Some(upstream) => moves.push(Move {
                        place: branches.len(),
                        branch: name.clone(),
                        way: self.way_to(info),
                        to: upstream.target.clone(),
                        commits: info.behind,
                    }),
                }
            } else {
                result = Err(GitError::new(
                    ErrorCode::NotFound,
                    format!("no local branch {name}"),
                ));
            }
            branches.push(BranchPull {
                branch: name.clone(),
                upstream: info.and_then(|info| info.upstream.clone()),
                worktree: info.and_then(|info| info.worktree.clone()),
                result,
            });
        }
        Ok((branches, moves))
    }

    fn way_to(&self, info: &RefInfo) -> Way {
        match &info.worktree {
            // A bare repository has a branch but no files that could fall behind
            Some(path) if path != self.common_dir() => Way::There(path.clone()),
            None if info.is_head && !self.is_bare() => Way::Here,
            _ => Way::Ref {
                from: info.target.clone(),
            },
        }
    }

    /// Moves the checked out branch and its files. Called inside `mutate`.
    fn forward(&self, step: &Move) -> Result<Advance> {
        if self.ongoing_blocks() {
            return skipped(Skip::Ongoing);
        }
        if let Err(error) = self.integrate_upstream(&step.to, &step.to, PullOptions::default()) {
            return Skip::of(&error).map_or(Err(error), skipped);
        }
        // Git is also content when the branch has moved past that commit since it was looked at
        if self.head_commit()?.as_ref() != Some(&step.to) {
            return Err(GitError::stale(&step.branch));
        }
        Ok(step.done())
    }

    /// Moves a branch together with the files of the worktree that has it checked out.
    fn forward_elsewhere(&self, step: &Move) -> Result<Advance> {
        let Way::There(path) = &step.way else {
            return Err(GitError::invalid("not checked out in another worktree"));
        };
        let other = match open_clean(path, &step.branch) {
            Ok(other) => other.with_actor(self.actor()),
            Err(reason) => return skipped(reason),
        };
        other.mutate("branch.pull", &step.branch, |_| {
            if other.current_branch()?.as_ref() != Some(&step.branch) {
                return Err(GitError::stale(format!(
                    "what is checked out in {}",
                    path.display()
                )));
            }
            other.forward(step)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn pull(repo: &TestRepo, names: &[&str]) -> Result<Vec<BranchPull>> {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let options = BranchPullOptions {
            names,
            ..BranchPullOptions::default()
        };
        repo.repo.pull_branches(&options, &Cancel::new(), &mut |_| {})
    }

    fn all() -> BranchPullOptions {
        BranchPullOptions::default()
    }

    /// One word per branch, such as `side: updated 1`.
    fn told(branches: &[BranchPull]) -> Vec<String> {
        let word = |result: &Result<Advance>| match result {
            Ok(Advance::UpToDate) => "current".to_owned(),
            Ok(Advance::Updated { commits, .. }) => format!("updated {commits}"),
            Ok(Advance::Skipped { reason }) => format!("{reason:?}"),
            Err(error) => format!("failed {:?}", error.code),
        };
        branches
            .iter()
            .map(|branch| format!("{}: {}", branch.branch, word(&branch.result)))
            .collect()
    }

    /// `main` and the branches in `names` are one commit behind `origin`.
    fn behind(names: &[&str]) -> TestRepo {
        let repo = TestRepo::new();
        let old = repo.commit("a.txt", "1\n", "First");
        repo.add_origin();
        repo.commit("a.txt", "2\n", "Second");
        for name in names {
            repo.git(&["branch", name]);
            repo.git(&["push", "-q", "-u", "origin", name]);
            repo.git(&["update-ref", &format!("refs/heads/{name}"), &old]);
        }
        repo.git(&["push", "-q"]);
        repo.git(&["reset", "-q", "--hard", &old]);
        repo
    }

    fn heads(repo: &TestRepo) -> String {
        repo.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"])
    }

    #[test]
    fn moves_what_only_has_to_catch_up_and_says_why_the_rest_stays() {
        let repo = behind(&["side", "diverged", "gone", "ahead"]);
        let origin = repo.sibling("origin.git").to_string_lossy().into_owned();
        let (old, new) = (
            repo.git(&["rev-parse", "main"]),
            repo.git(&["rev-parse", "origin/main"]),
        );
        repo.git(&["checkout", "-q", "diverged"]);
        repo.commit("b.txt", "mine\n", "Mine");
        repo.git(&["checkout", "-q", "ahead"]);
        repo.git(&["reset", "-q", "--hard", &new]);
        repo.commit("b.txt", "mine\n", "Mine");
        repo.git(&["checkout", "-q", "main"]);
        repo.git(&["branch", "local"]);
        // Only the fetch finds out about this one
        repo.git(&["-C", &origin, "branch", "-D", "gone"]);
        repo.write("untracked.txt", "stays");
        let before = heads(&repo);
        let expected = |updated: &str| {
            [
                "ahead: current",
                "diverged: Diverged",
                "gone: UpstreamGone",
                "local: NoUpstream",
                &format!("main: {updated}"),
                &format!("side: {updated}"),
            ]
            .map(str::to_owned)
        };
        let pulled = pull(&repo, &[]).unwrap();
        assert_eq!(told(&pulled), expected("updated 1"));
        assert_eq!(repo.git(&["rev-parse", "side"]), new);
        assert_eq!(repo.read("a.txt"), "2\n");
        assert_eq!(repo.read("untracked.txt"), "stays");
        assert_eq!(told(&pull(&repo, &[]).unwrap()), expected("current"));

        let entry = repo.repo.undo().unwrap();
        assert_eq!(
            (entry.action.as_str(), entry.target.as_str()),
            ("undo", "branch.pull")
        );
        assert_eq!(heads(&repo), before, "one step takes all of them back");
        assert_eq!(repo.git(&["rev-parse", "main"]), old);
        assert_eq!(repo.read("a.txt"), "1\n");
    }

    #[test]
    fn a_preview_tells_the_same_and_changes_nothing() {
        let repo = behind(&["side"]);
        repo.repo.fetch(None, &Cancel::new(), &mut |_| {}).unwrap();
        let before = heads(&repo);
        let entries = repo.repo.journal(10).unwrap().len();
        let preview = repo.repo.inspect_branch_pull(&all()).unwrap();
        assert_eq!(told(&preview), ["main: updated 1", "side: updated 1"]);
        assert_eq!(
            (heads(&repo), repo.repo.journal(10).unwrap().len()),
            (before, entries)
        );
        let json = serde_json::to_value(&preview[1]).unwrap();
        assert_eq!(
            (json["result"].as_str(), json["commits"].as_u64()),
            (Some("updated"), Some(1))
        );
    }

    #[test]
    fn only_the_chosen_branches_move() {
        let repo = behind(&["one", "two"]);
        assert_eq!(told(&pull(&repo, &["two", "two"]).unwrap()), ["two: updated 1"]);
        assert_ne!(repo.git(&["rev-parse", "one"]), repo.git(&["rev-parse", "two"]));
        assert_eq!(pull(&repo, &["missing"]).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(pull(&repo, &["-f"]).unwrap_err().code, ErrorCode::InvalidArgument);
        assert_eq!(pull(&TestRepo::new(), &[]).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn uncommitted_changes_only_hold_back_the_branch_they_belong_to() {
        let repo = behind(&["side"]);
        repo.write("a.txt", "mine\n");
        assert_eq!(
            told(&pull(&repo, &[]).unwrap()),
            ["main: ChangesInTheWay", "side: updated 1"]
        );
        assert_eq!(repo.read("a.txt"), "mine\n");
    }

    #[test]
    fn branches_of_other_worktrees_move_there_with_their_files() {
        let repo = behind(&["clean", "dirty", "missing", "side"]);
        let add = |name: &str| {
            let path = repo.sibling(name);
            repo.repo.add_worktree(&path, name, false).unwrap();
            path
        };
        let (clean, dirty, missing) = (add("clean"), add("dirty"), add("missing"));
        std::fs::write(dirty.join("new.txt"), "mine").unwrap();
        std::fs::remove_dir_all(&missing).unwrap();
        let before = heads(&repo);
        let expected = [
            "clean: updated 1",
            "dirty: WorktreeChanged",
            "main: updated 1",
            "missing: WorktreeMissing",
            "side: updated 1",
        ];
        assert_eq!(told(&repo.repo.inspect_branch_pull(&all()).unwrap()), expected);
        let here = BranchPullOptions {
            this_worktree_only: true,
            ..all()
        };
        assert_eq!(
            told(&repo.repo.inspect_branch_pull(&here).unwrap())[0],
            "clean: OtherWorktree"
        );
        let pulled = pull(&repo, &[]).unwrap();
        assert_eq!(told(&pulled), expected);
        assert!(pulled[0].worktree.is_some() && pulled[4].worktree.is_none());
        let read = |path: &Path| std::fs::read_to_string(path.join("a.txt")).unwrap();
        assert_eq!((read(&clean), read(&dirty)), ("2\n".into(), "1\n".into()));
        let status = |path: &Path| repo.git(&["-C", &path.to_string_lossy(), "status", "--porcelain"]);
        assert_eq!(
            (status(&clean), status(&dirty)),
            (String::new(), "?? new.txt".into())
        );

        // Undo here leaves the other worktree alone, and works there by itself
        repo.repo.undo().unwrap();
        assert_eq!((read(&clean), status(&clean)), ("2\n".into(), String::new()));
        let other = Repository::open(&clean).unwrap();
        other.undo().unwrap();
        assert_eq!((read(&clean), status(&clean)), ("1\n".into(), String::new()));
        assert_eq!(heads(&repo), before);
    }

    #[test]
    fn a_branch_that_a_rebase_comes_back_to_is_left_alone() {
        let repo = behind(&["side"]);
        let old = repo.git(&["rev-parse", "side"]);
        // As a rebase in this folder leaves it: HEAD is detached
        repo.git(&["checkout", "-q", "--detach"]);
        std::fs::create_dir(repo.repo.git_dir().join("rebase-merge")).unwrap();
        std::fs::write(
            repo.repo.git_dir().join("rebase-merge/head-name"),
            "refs/heads/side\n",
        )
        .unwrap();
        assert_eq!(
            told(&pull(&repo, &[]).unwrap()),
            ["main: updated 1", "side: InUse"]
        );
        assert_eq!(repo.git(&["rev-parse", "side"]), old);
    }

    #[test]
    fn one_remote_out_of_reach_does_not_stop_the_other() {
        let repo = behind(&["side", "other"]);
        let gone = repo.sibling("gone.git").to_string_lossy().into_owned();
        repo.git(&["remote", "add", "backup", &gone]);
        repo.git(&["update-ref", "refs/remotes/backup/other", "origin/main"]);
        repo.git(&["branch", "-q", "--set-upstream-to=backup/other", "other"]);
        let old = repo.git(&["rev-parse", "other"]);
        let pulled = pull(&repo, &[]).unwrap();
        assert_eq!(told(&pulled)[0], "main: updated 1");
        assert!(pulled[1].branch == "other" && pulled[1].result.is_err());
        assert_eq!(told(&pulled)[2], "side: updated 1");
        assert_eq!(repo.git(&["rev-parse", "other"]), old);
        let json = serde_json::to_value(&pulled[1]).unwrap();
        assert!(json["result"] == "failed" && json["error"]["message"].is_string());

        // With nothing to tell from anywhere it is an error
        assert!(pull(&repo, &["other"]).is_err());
    }

    #[test]
    fn a_branch_can_follow_another_local_one() {
        let repo = TestRepo::new();
        let old = repo.commit("a.txt", "1\n", "First");
        repo.git(&["branch", "follower"]);
        repo.git(&["branch", "-q", "--set-upstream-to=main", "follower"]);
        repo.commit("a.txt", "2\n", "Second");
        assert_ne!(repo.git(&["rev-parse", "main"]), old);
        assert_eq!(
            told(&pull(&repo, &["follower"]).unwrap()),
            ["follower: updated 1"]
        );
    }

    #[test]
    fn names_are_taken_literally() {
        let repo = behind(&["refs/heads/odd", "origin/main"]);
        repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
        let expected = [
            "main: updated 1",
            "origin/main: updated 1",
            "refs/heads/odd: updated 1",
        ];
        assert_eq!(told(&pull(&repo, &[]).unwrap()), expected);
    }

    /// Git looks for tags and local branches before remote ones, so either can take the short name of an upstream.
    #[test]
    fn a_tag_or_branch_named_like_the_upstream_is_not_mistaken_for_it() {
        let names = ["main", "side", "elsewhere"];
        for namespace in ["refs/tags", "refs/heads"] {
            // The other thing is ahead in a direction of its own, or where the branches are already
            for ahead in [true, false] {
                let repo = behind(&["side", "elsewhere"]);
                let path = repo.sibling("elsewhere");
                repo.repo.add_worktree(&path, "elsewhere", false).unwrap();
                let old = repo.git(&["rev-parse", "main"]);
                let new = repo.git(&["rev-parse", "refs/remotes/origin/main"]);
                let other = if ahead {
                    repo.git(&["commit-tree", "-p", &old, "-m", "Other", "main^{tree}"])
                } else {
                    old.clone()
                };
                for name in names {
                    repo.git(&["update-ref", &format!("{namespace}/origin/{name}"), &other]);
                }
                let pulled = pull(&repo, &names).unwrap();
                let expected = names.map(|name| format!("{name}: updated 1"));
                assert_eq!(told(&pulled), expected, "{namespace} {ahead}");
                for name in names {
                    let tip = repo.git(&["rev-parse", &format!("refs/heads/{name}")]);
                    assert_eq!(tip, new, "{name} {namespace} {ahead}");
                    let kept = repo.git(&["rev-parse", &format!("{namespace}/origin/{name}")]);
                    assert_eq!(kept, other);
                }
                assert_eq!(repo.read("a.txt"), "2\n");
                assert_eq!(std::fs::read_to_string(path.join("a.txt")).unwrap(), "2\n");
            }
        }
    }

    #[test]
    fn cancelling_moves_nothing() {
        let repo = behind(&["side"]);
        let before = heads(&repo);
        let cancel = Cancel::new();
        cancel.cancel();
        let error = repo.repo.pull_branches(&all(), &cancel, &mut |_| {}).unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert_eq!(heads(&repo), before);
    }

    #[test]
    fn a_branch_that_moved_meanwhile_does_not_hold_back_the_others() {
        let repo = behind(&["one", "two"]);
        let names = ["one", "two"].map(str::to_owned);
        let (mut branches, moves) = repo.repo.plan_moves(&names, &all(), &HashMap::new()).unwrap();
        repo.git(&["checkout", "-q", "one"]);
        let moved = repo.commit("b.txt", "mine\n", "Mine");
        repo.git(&["checkout", "-q", "main"]);
        move_refs(&repo.repo.git().writes(), &moves, &mut branches);
        assert!(branches[0].result.is_err());
        assert_eq!(told(&branches)[1], "two: updated 1");
        assert_eq!(repo.git(&["rev-parse", "one"]), moved);
    }

    #[test]
    fn a_bare_repository_only_has_refs_to_move() {
        let repo = behind(&["side"]);
        let bare = repo.sibling("bare.git");
        repo.git(&[
            "clone",
            "-q",
            "--bare",
            &repo.path().to_string_lossy(),
            &bare.to_string_lossy(),
        ]);
        let path = bare.to_string_lossy().into_owned();
        let origin = repo.sibling("origin.git").to_string_lossy().into_owned();
        for args in [
            ["remote.origin.url", &origin],
            ["remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"],
            ["branch.main.remote", "origin"],
            ["branch.main.merge", "refs/heads/main"],
        ] {
            repo.git(&["-C", &path, "config", args[0], args[1]]);
        }
        let other = Repository::open(&bare).unwrap();
        let pulled = other
            .pull_branches(
                &BranchPullOptions {
                    names: vec!["main".into()],
                    ..all()
                },
                &Cancel::new(),
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(told(&pulled), ["main: updated 1"]);
    }
}
