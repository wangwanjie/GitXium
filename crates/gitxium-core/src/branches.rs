//! Many branches and tags at once: recently used ones, tidying up those that are done with, and deleting, fetching or
//! pulling a selection.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::PathBuf,
};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    flow::FlowConfig,
    journal,
    model::{Oid, RecentBranch, RefInfo, RefKind},
    remote::{FetchOptions, Progress, run_network},
    repo::Repository,
    runner::Cancel,
};

mod absorbed;
mod pull;

pub use absorbed::Absorbed;
pub use pull::{BranchPull, BranchPullOptions};

/// Branches that hold a project together under these names, whether or not they are merged.
const LONG_LIVED: [&str; 6] = ["main", "master", "trunk", "develop", "development", "dev"];
/// Names per command, so that long lists fit on a command line.
const CHUNK: usize = 100;
/// Switches looked at when searching for recently used branches.
const SWITCHES: &str = "--max-count=1000";

/// Why a branch is not deleted together with others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Protection {
    Current,
    /// The main branch, or one that is long-lived by its name.
    Main,
    Worktree {
        path: PathBuf,
    },
    /// An unfinished rebase or bisect there comes back to it.
    InUse {
        path: PathBuf,
    },
}

/// A branch that tidying up may delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TidyBranch {
    pub name: String,
    pub target: Oid,
    /// First line of the latest commit.
    pub subject: String,
    pub time: i64,
    /// Everything in it is in the main branch.
    pub merged: bool,
    /// Its commits are not in the main branch, but everything they change is, as of the last fetch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absorbed: Option<Absorbed>,
    /// The branch it tracked was deleted on the remote.
    pub upstream_gone: bool,
    /// Commits that no other branch or tag leads to; always 0 for merged branches.
    pub lonely_commits: usize,
    /// Its commits stay reachable even when every branch of this list that may be deleted is.
    pub kept: bool,
    pub protection: Option<Protection>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TidyPlan {
    /// The branch the others are compared with; `None` when there is no obvious one.
    pub main: Option<String>,
    pub branches: Vec<TidyBranch>,
    /// The remotes that local branches track. Whether an upstream is gone is only as fresh as this.
    pub remotes: Vec<RemoteCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteCheck {
    pub remote: String,
    /// When it was last fetched from, in Unix seconds.
    pub checked: Option<i64>,
}

impl TidyBranch {
    /// Whether nothing is missed when it goes: its commits stay reachable, or the main branch has the same changes.
    pub fn is_safe(&self) -> bool {
        self.kept || self.absorbed.is_some()
    }
}

/// What `refs` does not tell about a local branch.
struct Head {
    /// The remote it tracks a branch of; `.` stands for this repository.
    remote: Option<String>,
    subject: String,
}

/// Decides which branches must stay.
#[derive(Default)]
struct Guard {
    main: Option<String>,
    develop: Option<String>,
    /// Branches that something unfinished comes back to, with the folder where it was started.
    in_use: HashMap<String, PathBuf>,
}

impl Guard {
    fn protection(&self, info: &RefInfo) -> Option<Protection> {
        if info.is_head {
            return Some(Protection::Current);
        }
        if let Some(path) = &info.worktree {
            return Some(Protection::Worktree { path: path.clone() });
        }
        if let Some(path) = self.in_use.get(&info.full_name) {
            return Some(Protection::InUse { path: path.clone() });
        }
        let name = info.name.as_str();
        (self.main.as_deref() == Some(name)
            || self.develop.as_deref() == Some(name)
            || LONG_LIVED.contains(&name))
        .then_some(Protection::Main)
    }
}

/// Which of the examined branches lead to a commit.
#[derive(Clone, Copy)]
struct Mark {
    /// The only one, or `None` when there are several.
    only: Option<usize>,
    /// One of them stays.
    kept: bool,
}

/// What would be lost with a branch.
#[derive(Debug, Clone, Copy, Default)]
struct Loss {
    lonely: usize,
    kept: bool,
}

/// A branch or tag as it was when the user picked it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Picked {
    pub full_name: String,
    /// The commit; tags are peeled.
    pub target: Oid,
}

impl From<&RefInfo> for Picked {
    fn from(info: &RefInfo) -> Self {
        Self {
            full_name: info.full_name.clone(),
            target: info.target.clone(),
        }
    }
}

impl From<&TidyBranch> for Picked {
    fn from(branch: &TidyBranch) -> Self {
        Self {
            full_name: format!("refs/heads/{}", branch.name),
            target: branch.target.clone(),
        }
    }
}

/// What deleting a selection means.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Deletion {
    /// Commits that no other branch or tag leads to.
    pub lonely_commits: usize,
    /// Branches that cannot go, by name.
    pub blocked: BTreeMap<String, Protection>,
}

/// A ref on a remote, by its full name there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteRef {
    pub name: String,
    /// The object it points to; the remote refuses when it points elsewhere by now.
    pub object: Oid,
}

/// Names a selection in the journal.
pub(crate) fn label<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.map(short).collect();
    match names.len() {
        0..=3 => names.join(", "),
        count => format!("{} (+{})", names[..3].join(", "), count - 3),
    }
}

fn short(name: &str) -> &str {
    ["refs/heads/", "refs/tags/", "refs/remotes/"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

/// The ref a branch tracks. Git lengthens a short name that would be ambiguous.
fn upstream_of<'a>(info: &RefInfo, find: impl Fn(&str) -> Option<&'a RefInfo>) -> Option<&'a RefInfo> {
    let short = info.upstream.as_deref()?;
    ["refs/remotes/", "refs/heads/", "refs/"]
        .iter()
        .find_map(|prefix| find(&format!("{prefix}{short}")))
}

/// The main branch and what it tracks. Merged on the remote counts as well when the local main branch is behind.
fn main_refs<'a>(main: &str, refs: &'a [RefInfo]) -> Vec<&'a RefInfo> {
    let find = |name: &str| refs.iter().find(|info| info.full_name == name);
    let local = find(&format!("refs/heads/{main}"));
    let upstream = local.and_then(|info| upstream_of(info, find));
    local.into_iter().chain(upstream).collect()
}

/// Input for `rev-list`: what `tips` lead to and no ref outside of `gone` does.
fn walk<'a>(tips: impl Iterator<Item = &'a str>, refs: &[RefInfo], gone: &HashSet<&str>) -> String {
    let mut input: String = tips.map(|tip| format!("{tip}\n")).collect();
    let others: HashSet<&str> = refs
        .iter()
        .filter(|info| !gone.contains(info.full_name.as_str()))
        .map(|info| info.target.as_str())
        .collect();
    for target in others {
        input.push('^');
        input.push_str(target);
        input.push('\n');
    }
    input
}

/// Passes a mark on to a commit, which may have one from another child.
fn spread(marks: &mut HashMap<String, Mark>, commit: &str, mark: Mark) {
    match marks.get_mut(commit) {
        Some(known) => {
            if known.only != mark.only {
                known.only = None;
            }
            known.kept |= mark.kept;
        }
        None => {
            marks.insert(commit.to_owned(), mark);
        }
    }
}

/// Time, start and destination of an entry of HEAD's record that is a switch.
fn parse_switch(line: &str) -> Option<(i64, &str, &str)> {
    let (time, rest) = line.strip_prefix("HEAD@{")?.split_once("} ")?;
    let (from, to) = rest.strip_prefix("checkout: moving from ")?.split_once(" to ")?;
    Some((time.parse().ok()?, from, to))
}

impl Repository {
    /// Branches switched to most recently, latest first, without the current one and without deleted ones.
    pub fn recent_branches(&self, limit: usize) -> Result<Vec<RecentBranch>> {
        let output = self
            .git()
            // The selector ends with the time of the entry, such as `HEAD@{1700000000}`
            .args([
                "log",
                "-g",
                "--no-show-signature",
                "--date=unix",
                "--format=%gd %gs",
            ])
            .args([SWITCHES, "HEAD", "--"])
            .output()?;
        if output.code != 0 {
            // Before the first commit
            return Ok(vec![]);
        }
        let branches = self
            .git()
            .args(["for-each-ref", "--format=%(HEAD)%(refname)", "refs/heads"])
            .run()?
            .text();
        // The current one has a star in front instead of a space
        let mut known: HashSet<&str> = branches
            .lines()
            .filter_map(|line| line.strip_prefix(" refs/heads/"))
            .collect();
        let mut recent: Vec<RecentBranch> = vec![];
        // Those of which only the end of their use was seen so far
        let mut only_left: HashSet<String> = HashSet::new();
        for line in output.text().lines() {
            let Some((time, from, to)) = parse_switch(line) else {
                continue;
            };
            if only_left.remove(to)
                && let Some(branch) = recent.iter_mut().find(|branch| branch.name == to)
            {
                branch.time = time;
            }
            for name in [to, from] {
                if recent.len() < limit && known.remove(name) {
                    recent.push(RecentBranch {
                        name: name.to_owned(),
                        time,
                    });
                    if name == from {
                        only_left.insert(name.to_owned());
                    }
                }
            }
            if recent.len() >= limit && only_left.is_empty() {
                break;
            }
        }
        Ok(recent)
    }

    /// The branch a remote treats as its main one, as of the last time it was asked.
    pub fn default_branch_of(&self, remote: &str) -> Result<Option<String>> {
        let head = format!("refs/remotes/{remote}/HEAD");
        let output = self.git().args(["symbolic-ref", "-q", &head]).output()?;
        Ok(output
            .line()
            .strip_prefix(&format!("refs/remotes/{remote}/"))
            .map(str::to_owned))
    }

    /// The local branch everything else is merged into.
    pub fn main_branch(&self) -> Result<Option<String>> {
        self.main_branch_among(&self.refs()?, self.flow_config()?.as_ref())
    }

    fn main_branch_among(&self, refs: &[RefInfo], flow: Option<&FlowConfig>) -> Result<Option<String>> {
        let exists = |name: &str| {
            refs.iter()
                .any(|info| info.kind == RefKind::LocalBranch && info.name == name)
        };
        if let Some(flow) = flow
            && exists(&flow.main)
        {
            return Ok(Some(flow.main.clone()));
        }
        let mut remotes = self.remote_names()?;
        remotes.sort_by_key(|name| *name != "origin");
        for remote in remotes {
            if let Some(name) = self.default_branch_of(&remote)?
                && exists(&name)
            {
                return Ok(Some(name));
            }
        }
        let configured = self
            .git()
            .args(["config", "--get", "init.defaultBranch"])
            .output()?
            .line();
        Ok([configured.as_str(), "main", "master", "trunk"]
            .into_iter()
            .find(|name| exists(name))
            .map(str::to_owned))
    }

    /// Local branches by full name, without those that only stand for another one.
    fn heads(&self) -> Result<BTreeMap<String, Head>> {
        let format = "--format=%(refname)%00%(symref)%00%(upstream:remotename)%00%(contents:subject)";
        let output = self
            .git()
            .args(["for-each-ref", format, "refs/heads"])
            .run()?
            .text();
        let heads = output.lines().filter_map(|line| {
            let mut fields = line.splitn(4, '\0');
            let (name, symbolic) = (fields.next()?, fields.next()?);
            let (remote, subject) = (fields.next()?, fields.next()?);
            if !symbolic.is_empty() {
                return None;
            }
            let head = Head {
                remote: (!remote.is_empty()).then(|| remote.to_owned()),
                subject: subject.to_owned(),
            };
            Some((name.to_owned(), head))
        });
        Ok(heads.collect())
    }

    /// Branches that an unfinished rebase or bisect in any worktree comes back to. HEAD is detached meanwhile, so
    /// nothing else tells that they are in use.
    fn branches_in_use(&self) -> HashMap<String, PathBuf> {
        let main = if self.is_bare() {
            self.common_dir()
        } else {
            self.common_dir().parent().unwrap_or(self.common_dir())
        };
        let mut places = vec![(self.common_dir().to_owned(), main.to_owned())];
        let linked = journal::linked_worktrees(self).into_iter();
        places.extend(linked.map(|(name, path)| (self.common_dir().join("worktrees").join(name), path)));
        let mut found = HashMap::new();
        for (dir, path) in places {
            let mut note = |name: &str| {
                found.insert(name.to_owned(), path.clone());
            };
            // The last one lists the branches a rebase takes along
            for file in [
                "rebase-merge/head-name",
                "rebase-apply/head-name",
                "rebase-merge/update-refs",
            ] {
                let text = fs::read_to_string(dir.join(file)).unwrap_or_default();
                text.lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with("refs/heads/"))
                    .for_each(&mut note);
            }
            // A commit ID when it was started without a branch, which then names no branch either
            if let Ok(name) = fs::read_to_string(dir.join("BISECT_START")) {
                note(&format!("refs/heads/{}", name.trim()));
            }
        }
        found
    }

    /// Lists branches that are merged, also as one commit or rebased, or whose remote branch is gone. Reads only.
    pub fn tidy_plan(&self) -> Result<TidyPlan> {
        self.tidy_plan_with(&Cancel::new())
    }

    /// Like `tidy_plan`, for a caller that may lose interest.
    pub fn tidy_plan_with(&self, cancel: &Cancel) -> Result<TidyPlan> {
        self.plan_tidying(false, cancel)
    }

    /// Lists branches whose remote branch is gone, as of the last fetch. Reads only.
    pub fn gone_plan(&self) -> Result<TidyPlan> {
        self.gone_plan_with(&Cancel::new())
    }

    /// Like `gone_plan`, for a caller that may lose interest.
    pub fn gone_plan_with(&self, cancel: &Cancel) -> Result<TidyPlan> {
        self.plan_tidying(true, cancel)
    }

    fn plan_tidying(&self, only_gone: bool, cancel: &Cancel) -> Result<TidyPlan> {
        let refs = self.refs()?;
        let flow = self.flow_config()?;
        let main = self.main_branch_among(&refs, flow.as_ref())?;
        let bases = main
            .as_deref()
            .map(|main| main_refs(main, &refs))
            .unwrap_or_default();
        let merged = self.merged_into(&bases)?;
        let guard = Guard {
            main: main.clone(),
            develop: flow.map(|flow| flow.develop),
            in_use: self.branches_in_use(),
        };
        let others: Vec<&RefInfo> = refs
            .iter()
            .filter(|info| info.kind == RefKind::LocalBranch && main.as_ref() != Some(&info.name))
            .filter(|info| !only_gone || info.upstream_gone)
            .collect();
        let mut open: Vec<&RefInfo> = others
            .iter()
            .copied()
            .filter(|info| !merged.contains(&info.full_name) && guard.protection(info).is_none())
            .collect();
        // Platforms delete the branch after merging it, so these are the most promising
        open.sort_by_key(|info| (!info.upstream_gone, std::cmp::Reverse(info.time)));
        let open: Vec<(&str, &Oid)> = open
            .into_iter()
            .map(|info| (info.full_name.as_str(), &info.target))
            .collect();
        let mains: Vec<Oid> = bases.iter().map(|info| info.target.clone()).collect();
        let mut absorbed = self.absorbed(&open, &mains, cancel)?;
        let listed: Vec<&RefInfo> = others
            .into_iter()
            .filter(|info| {
                info.upstream_gone
                    || merged.contains(&info.full_name)
                    || absorbed.contains_key(&info.full_name)
            })
            .collect();
        let open: Vec<(&RefInfo, bool)> = listed
            .iter()
            .filter(|info| !merged.contains(&info.full_name))
            .map(|info| (*info, guard.protection(info).is_some()))
            .collect();
        let losses = self.losses(&refs, &open)?;
        let mut heads = self.heads()?;
        let tracked: BTreeSet<String> = heads
            .values()
            .filter_map(|head| head.remote.clone())
            .filter(|remote| remote != ".")
            .collect();
        let mut branches: Vec<TidyBranch> = listed
            .into_iter()
            .map(|info| {
                let is_merged = merged.contains(&info.full_name);
                let loss = losses.get(info.full_name.as_str()).copied().unwrap_or(Loss {
                    lonely: 0,
                    kept: is_merged,
                });
                TidyBranch {
                    name: info.name.clone(),
                    target: info.target.clone(),
                    subject: heads
                        .remove(&info.full_name)
                        .map(|head| head.subject)
                        .unwrap_or_default(),
                    time: info.time,
                    merged: is_merged,
                    absorbed: absorbed.remove(&info.full_name),
                    upstream_gone: info.upstream_gone,
                    lonely_commits: loss.lonely,
                    kept: loss.kept,
                    protection: guard.protection(info),
                }
            })
            .collect();
        let rank = |branch: &TidyBranch| (!branch.merged, branch.absorbed.is_none());
        branches.sort_by(|a, b| rank(a).cmp(&rank(b)).then(b.time.cmp(&a.time)));
        let remotes = tracked
            .into_iter()
            .map(|remote| RemoteCheck {
                checked: self.last_check(&remote),
                remote,
            })
            .collect();
        Ok(TidyPlan {
            main,
            branches,
            remotes,
        })
    }

    /// Full names of the local branches that these contain.
    fn merged_into(&self, bases: &[&RefInfo]) -> Result<HashSet<String>> {
        if bases.is_empty() {
            return Ok(HashSet::new());
        }
        let output = self
            .git()
            .args(["for-each-ref", "--format=%(refname)"])
            .args(bases.iter().map(|base| format!("--merged={}", base.full_name)))
            .arg("refs/heads")
            .output()?;
        Ok(output.text().lines().map(str::to_owned).collect())
    }

    /// Works out for many branches at once what only they hold; each comes with whether it stays. One walk through
    /// the history they do not share with any other ref answers it for all of them.
    fn losses<'a>(
        &self,
        refs: &[RefInfo],
        branches: &[(&'a RefInfo, bool)],
    ) -> Result<HashMap<&'a str, Loss>> {
        if branches.is_empty() {
            return Ok(HashMap::new());
        }
        let mut marks: HashMap<String, Mark> = HashMap::new();
        for (ix, (info, stays)) in branches.iter().enumerate() {
            let mark = Mark {
                only: Some(ix),
                kept: *stays,
            };
            spread(&mut marks, &info.target, mark);
        }
        let tips: HashSet<&str> = branches.iter().map(|(info, _)| info.target.as_str()).collect();
        let names: HashSet<&str> = branches.iter().map(|(info, _)| info.full_name.as_str()).collect();
        let input = walk(tips.iter().copied(), refs, &names);
        let mut lonely = vec![0; branches.len()];
        let mut at_risk: HashSet<String> = HashSet::new();
        self.git()
            // Children come first, so a commit is complete once it is reached
            .args([
                "rev-list",
                "--topo-order",
                "--parents",
                "--ignore-missing",
                "--stdin",
            ])
            .stdin(input)
            .stream(b'\n', |line| {
                let line = String::from_utf8_lossy(line);
                let mut ids = line.split_whitespace();
                let Some(id) = ids.next() else {
                    return true;
                };
                if let Some(mark) = marks.remove(id) {
                    if let Some(ix) = mark.only {
                        lonely[ix] += 1;
                    }
                    if !mark.kept && tips.contains(id) {
                        at_risk.insert(id.to_owned());
                    }
                    for parent in ids {
                        spread(&mut marks, parent, mark);
                    }
                }
                true
            })?;
        let losses = branches.iter().zip(lonely).map(|((info, _), lonely)| {
            let kept = !at_risk.contains(&info.target);
            (info.full_name.as_str(), Loss { lonely, kept })
        });
        Ok(losses.collect())
    }

    /// Commits that only these refs lead to.
    fn only_in(&self, refs: &[RefInfo], picked: &[Picked]) -> Result<usize> {
        if picked.is_empty() {
            return Ok(0);
        }
        let gone: HashSet<&str> = picked.iter().map(|item| item.full_name.as_str()).collect();
        let input = walk(picked.iter().map(|item| item.target.as_str()), refs, &gone);
        let output = self
            .git()
            .args(["rev-list", "--count", "--ignore-missing", "--stdin"])
            .stdin(input)
            .run()?;
        // Not knowing must never look like "nothing is lost"
        let count = output.line();
        count
            .parse()
            .map_err(|_| GitError::invalid(format!("unexpected count: {count}")))
    }

    /// Works out what deleting these local branches and tags would lose. Reads only.
    pub fn inspect_deletion(&self, picked: &[Picked]) -> Result<Deletion> {
        self.inspect_deletion_among(&self.refs()?, picked)
    }

    fn inspect_deletion_among(&self, refs: &[RefInfo], picked: &[Picked]) -> Result<Deletion> {
        let guard = Guard {
            in_use: self.branches_in_use(),
            ..Guard::default()
        };
        let names: HashSet<&str> = picked.iter().map(|item| item.full_name.as_str()).collect();
        let blocked = refs
            .iter()
            .filter(|info| info.kind == RefKind::LocalBranch && names.contains(info.full_name.as_str()))
            .filter_map(|info| Some((info.name.clone(), guard.protection(info)?)))
            // Whoever picks a long-lived branch by itself means it
            .filter(|(_, protection)| *protection != Protection::Main)
            .collect();
        Ok(Deletion {
            lonely_commits: self.only_in(refs, picked)?,
            blocked,
        })
    }

    /// Deletes local branches and tags as one step that one undo takes back. Nothing is deleted when one of them
    /// moved since it was picked, or is checked out somewhere.
    pub fn delete_refs(&self, picked: &[Picked]) -> Result<()> {
        self.delete_refs_checked(picked, None)
    }

    /// Like `delete_refs`, but only while it still loses exactly what the user agreed to.
    pub fn delete_refs_planned(&self, picked: &[Picked], agreed: &Deletion) -> Result<()> {
        self.delete_refs_checked(picked, Some(agreed))
    }

    fn delete_refs_checked(&self, picked: &[Picked], agreed: Option<&Deletion>) -> Result<()> {
        if picked.is_empty() {
            return Err(GitError::invalid("nothing is selected"));
        }
        let (mut branches, mut tags) = (vec![], vec![]);
        for item in picked {
            if let Some(name) = item.full_name.strip_prefix("refs/heads/") {
                self.check_ref_name("refs/heads/", name)?;
                branches.push(name);
            } else if let Some(name) = item.full_name.strip_prefix("refs/tags/") {
                self.check_ref_name("refs/tags/", name)?;
                tags.push(name);
            } else {
                return Err(GitError::invalid(format!(
                    "not a local branch or tag: {:?}",
                    item.full_name
                )));
            }
        }
        let action = match (branches.is_empty(), tags.is_empty()) {
            (false, true) => "branch.delete",
            (true, false) => "tag.delete",
            _ => "refs.delete",
        };
        let target = label(picked.iter().map(|item| item.full_name.as_str()));
        self.mutate(action, &target, |git| {
            let refs = self.refs()?;
            let targets: HashMap<&str, &Oid> = refs
                .iter()
                .map(|info| (info.full_name.as_str(), &info.target))
                .collect();
            for item in picked {
                if targets.get(item.full_name.as_str()) != Some(&&item.target) {
                    return Err(GitError::stale(short(&item.full_name)));
                }
            }
            let now = self.inspect_deletion_among(&refs, picked)?;
            if let Some((name, protection)) = now.blocked.first_key_value() {
                let (message, hint) = match protection {
                    Protection::InUse { .. } => (
                        format!("an unfinished rebase or bisect needs {name}"),
                        "Nothing was deleted. Finish or abort it first.",
                    ),
                    _ => (
                        format!("{name} is checked out"),
                        "Nothing was deleted. Switch to another branch there first.",
                    ),
                };
                return Err(GitError::new(ErrorCode::ConfirmationRequired, message).with_hint(hint));
            }
            if agreed.is_some_and(|agreed| agreed.lonely_commits != now.lonely_commits) {
                return Err(GitError::stale("the commits that only these branches hold"));
            }
            for names in branches.chunks(CHUNK) {
                git.clone().args(["branch", "-q", "-D", "--"]).args(names).run()?;
            }
            for names in tags.chunks(CHUNK) {
                git.clone().args(["tag", "-d", "--"]).args(names).run()?;
            }
            Ok(())
        })
    }

    /// Deletes branches and tags on a remote, for everyone who uses it; undo does not reach there. The remote checks
    /// that each of them is still what was shown, and refuses all of them otherwise where it can.
    pub fn delete_remote_refs(
        &self,
        remote: &str,
        refs: &[RemoteRef],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        self.check_remote(remote)?;
        if refs.is_empty() {
            return Err(GitError::invalid("nothing is selected"));
        }
        let mut arguments = vec![];
        for item in refs {
            let namespace = ["refs/heads/", "refs/tags/"]
                .into_iter()
                .find(|namespace| item.name.starts_with(namespace))
                .ok_or_else(|| GitError::invalid(format!("not a branch or tag: {:?}", item.name)))?;
            self.check_ref_name(namespace, &item.name[namespace.len()..])?;
            crate::repo::check_revision(&item.object)?;
            arguments.push(format!("--force-with-lease={}:{}", item.name, item.object));
        }
        let action = if refs.iter().all(|item| item.name.starts_with("refs/tags/")) {
            "remote.tag.delete"
        } else {
            "remote.branch.delete"
        };
        let target = format!("{remote}: {}", label(refs.iter().map(|item| item.name.as_str())));
        self.mutate(action, &target, |git| {
            let git = git
                .args(["-c", &format!("remote.{remote}.mirror=false")])
                .args(["push", "--progress", "--delete"])
                .args(&arguments)
                .args(["--", remote])
                .args(refs.iter().map(|item| &item.name));
            run_network(git, cancel, on_progress).map_err(|error| {
                if error.message.contains("stale info") {
                    return GitError::stale(format!("what is on {remote}"))
                        .with_hint("Fetch, look at them, then try again. Others in the selection may be deleted already.");
                }
                error
            })
        })
    }

    /// Updates only these branches of a remote.
    pub fn fetch_branches(
        &self,
        remote: &str,
        branches: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        self.check_remote(remote)?;
        let mut specs = vec![];
        for branch in branches {
            self.check_ref_name("refs/heads/", branch)?;
            specs.push(format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}"));
        }
        if specs.is_empty() {
            return Err(GitError::invalid("nothing is selected"));
        }
        let target = format!("{remote}: {}", label(branches.iter().map(String::as_str)));
        self.mutate("fetch", &target, |git| {
            let git = self
                .keep_snapshots(git)?
                .args(["fetch", "--no-prune", "--progress", "--", remote])
                .args(&specs);
            run_network(git, cancel, on_progress)
        })
    }

    /// Fetches every remote without a journal entry when there is nothing new.
    pub(crate) fn fetch_if_news(
        &self,
        remote: &str,
        git: impl Fn(crate::runner::Git) -> crate::runner::Git,
        cancel: &Cancel,
    ) -> Result<bool> {
        let look = self
            .keep_snapshots(git(self.git().writes()))?
            .args(["fetch", "--dry-run", "--prune", "--", remote])
            .cancel(cancel)
            .run()?;
        let news = String::from_utf8_lossy(&look.stderr)
            .lines()
            .filter_map(|line| line.rsplit_once(" -> "))
            // Without a refspec Git only notes down what it saw, every time, and no ref changes
            .any(|(_, place)| place.trim() != "FETCH_HEAD");
        if news {
            self.mutate("fetch", remote, |writer| {
                self.fetch_one(git(writer), remote, &FetchOptions::default(), cancel, &mut |_| {})
            })?;
        } else {
            self.note_check(remote);
        }
        Ok(news)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{remote::PushOptions, runner::Git, testing::TestRepo};

    fn quiet(_: Progress) {}

    fn pick(repo: &TestRepo, full_name: &str) -> Picked {
        Picked {
            full_name: full_name.into(),
            target: repo.repo.resolve(full_name).unwrap(),
        }
    }

    #[test]
    fn lists_recently_used_branches() {
        let repo = TestRepo::new();
        assert!(repo.repo.recent_branches(5).unwrap().is_empty());
        repo.commit("a", "a", "one");
        for name in ["一", "two", "gone"] {
            repo.repo.create_branch(name, None, true).unwrap();
        }
        repo.repo.switch("main").unwrap();
        repo.repo.checkout_detached("HEAD").unwrap();
        repo.repo.switch("一").unwrap();
        repo.git(&["branch", "-D", "gone"]);
        let names = |limit| {
            let recent = repo.repo.recent_branches(limit).unwrap().into_iter();
            recent.map(|branch| branch.name).collect::<Vec<_>>()
        };
        assert_eq!(names(5), ["main", "two"]);
        assert_eq!(names(1), ["main"]);
        assert!(names(0).is_empty());
    }

    #[test]
    fn recent_branches_tell_when_they_were_checked_out() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let switch = |time: i64, args: &[&str]| {
            let git = Git::at(repo.path()).writes();
            let git = git.env("GIT_COMMITTER_DATE", format!("{time} +0000"));
            git.args(["switch", "-q"]).args(args).run().unwrap();
        };
        switch(1_800_000_100, &["-c", "one"]);
        switch(1_800_000_200, &["-c", "two"]);
        switch(1_800_000_300, &["--detach"]);
        switch(1_800_000_400, &["one"]);
        switch(1_800_000_500, &["-c", "three"]);
        let times = |limit| {
            let recent = repo.repo.recent_branches(limit).unwrap().into_iter();
            recent
                .map(|branch| (branch.name, branch.time - 1_800_000_000))
                .collect::<Vec<_>>()
        };
        let known = |name: &str, time: i64| (name.to_owned(), time);
        // Not when they were left. Of the first branch nothing else is known
        assert_eq!(
            times(5),
            [known("one", 400), known("two", 200), known("main", 100)]
        );
        assert_eq!(times(1), [known("one", 400)]);

        std::fs::write(repo.repo.git_dir().join("logs/HEAD"), "").unwrap();
        assert!(times(5).is_empty());
        std::fs::remove_file(repo.repo.git_dir().join("logs/HEAD")).unwrap();
        assert!(times(5).is_empty());
    }

    #[test]
    fn tidying_lists_merged_and_abandoned_branches_and_protects_the_rest() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        for name in ["merged/a", "develop", "elsewhere"] {
            repo.git(&["branch", name]);
        }
        repo.repo.create_branch("squashed", None, true).unwrap();
        repo.commit("b", "b", "only here");
        repo.git(&["push", "-q", "-u", "origin", "squashed"]);
        repo.git(&["-C", &origin.to_string_lossy(), "branch", "-D", "squashed"]);
        repo.git(&["fetch", "-q", "--prune"]);
        repo.repo.create_branch("open", None, true).unwrap();
        repo.commit("c", "c", "not merged");
        repo.repo.switch("main").unwrap();
        repo.repo.create_branch("here", None, true).unwrap();
        let path = repo.sibling("wt");
        repo.repo.add_worktree(&path, "elsewhere", false).unwrap();

        let plan = repo.repo.tidy_plan().unwrap();
        assert_eq!(plan.main.as_deref(), Some("main"));
        let find = |name: &str| plan.branches.iter().find(|branch| branch.name == name);
        assert!(find("main").is_none() && find("open").is_none());
        assert_eq!(find("merged/a").unwrap().protection, None);
        assert_eq!(find("develop").unwrap().protection, Some(Protection::Main));
        assert_eq!(find("here").unwrap().protection, Some(Protection::Current));
        assert!(matches!(
            find("elsewhere").unwrap().protection,
            Some(Protection::Worktree { .. })
        ));
        let squashed = find("squashed").unwrap();
        assert!(!squashed.merged && squashed.upstream_gone);
        assert_eq!(squashed.lonely_commits, 0, "the open branch contains it");
        assert!(squashed.kept);
        assert_eq!(squashed.subject, "only here");
        assert!(matches!(&plan.remotes[..], [origin] if origin.remote == "origin"));

        let gone = repo.repo.gone_plan().unwrap();
        let names: Vec<&str> = gone.branches.iter().map(|branch| branch.name.as_str()).collect();
        assert_eq!(names, ["squashed"]);
    }

    /// Branches whose upstream was deleted: `a` and `b` share a commit nobody else has, `b` has one of its own.
    fn abandoned() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.repo.create_branch("a", None, true).unwrap();
        repo.commit("b", "b", "shared");
        repo.repo.create_branch("b", None, true).unwrap();
        repo.commit("c", "c", "only b");
        repo.repo.switch("main").unwrap();
        repo.git(&["branch", "done"]);
        repo.git(&["push", "-q", "-u", "origin", "a", "b", "done"]);
        for name in ["a", "b", "done"] {
            repo.git(&["-C", &origin.to_string_lossy(), "branch", "-D", name]);
        }
        repo.repo.fetch(None, &Cancel::new(), &mut quiet).unwrap();
        repo
    }

    #[test]
    fn commits_that_only_listed_branches_share_count_as_a_loss() {
        let repo = abandoned();
        let plan = || {
            let mut plan = repo.repo.gone_plan().unwrap();
            plan.branches.sort_by(|a, b| a.name.cmp(&b.name));
            let facts = plan.branches.iter();
            facts
                .map(|branch| (branch.name.clone(), branch.lonely_commits, branch.kept))
                .collect::<Vec<_>>()
        };
        let expect = |a: (usize, bool), b: (usize, bool)| {
            vec![
                ("a".to_owned(), a.0, a.1),
                ("b".to_owned(), b.0, b.1),
                ("done".to_owned(), 0, true),
            ]
        };
        // Either of them keeps the shared commit, but deleting both would lose it
        assert_eq!(plan(), expect((0, false), (1, false)));
        assert!(repo.repo.gone_plan().unwrap().remotes[0].checked.is_some());
        repo.git(&["tag", "keep", "a"]);
        assert_eq!(plan(), expect((0, true), (1, false)));
        repo.git(&["tag", "-d", "keep"]);
        // A listed branch that cannot be deleted keeps its commits as well
        repo.repo.switch("b").unwrap();
        assert_eq!(plan(), expect((0, true), (1, true)));
    }

    #[test]
    fn agreed_deletions_are_refused_once_they_would_lose_more() {
        let repo = abandoned();
        let picked = [pick(&repo, "refs/heads/a")];
        let agreed = repo.repo.inspect_deletion(&picked).unwrap();
        assert_eq!(agreed.lonely_commits, 0);
        repo.git(&["branch", "-D", "b"]);
        let refused = repo.repo.delete_refs_planned(&picked, &agreed).unwrap_err();
        assert_eq!(refused.code, ErrorCode::StalePlan);
        let agreed = repo.repo.inspect_deletion(&picked).unwrap();
        assert_eq!(agreed.lonely_commits, 1);
        repo.repo.delete_refs_planned(&picked, &agreed).unwrap();
        assert!(repo.repo.resolve("refs/heads/a").is_err());
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "a"]), picked[0].target);
        assert_eq!(
            repo.git(&["config", "branch.a.merge"]),
            "refs/heads/a",
            "what it tracked comes back too"
        );
    }

    #[test]
    fn a_branch_in_the_middle_of_a_rebase_stays() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.repo.create_branch("topic", None, true).unwrap();
        repo.commit("a", "b", "mine");
        repo.repo.switch("main").unwrap();
        repo.commit("a", "c", "theirs");
        repo.repo.switch("topic").unwrap();
        assert!(repo.repo.rebase("main").is_err());
        let picked = [pick(&repo, "refs/heads/topic")];
        let deletion = repo.repo.inspect_deletion(&picked).unwrap();
        assert!(matches!(deletion.blocked["topic"], Protection::InUse { .. }));
        assert_eq!(
            repo.repo.delete_refs(&picked).unwrap_err().code,
            ErrorCode::ConfirmationRequired
        );
        assert!(repo.repo.resolve("refs/heads/topic").is_ok());
        repo.repo.abort_ongoing().unwrap();
        assert!(
            repo.repo
                .inspect_deletion(&picked)
                .unwrap()
                .blocked
                .contains_key("topic")
        );
    }

    #[test]
    fn deletes_a_selection_in_one_step() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.repo.create_branch("topic", None, true).unwrap();
        repo.commit("a", "b", "lonely");
        repo.repo.switch("main").unwrap();
        repo.git(&["branch", "other"]);
        repo.repo.create_tag("v1", "HEAD", Some("tag")).unwrap();
        let picked = ["refs/heads/topic", "refs/heads/other", "refs/tags/v1"].map(|name| pick(&repo, name));
        let deletion = repo.repo.inspect_deletion(&picked).unwrap();
        assert_eq!((deletion.lonely_commits, deletion.blocked.len()), (1, 0));
        let names = || repo.git(&["for-each-ref", "--format=%(refname)", "refs/heads", "refs/tags"]);
        let before = names();

        // One that is checked out or moved keeps all of them
        let with_head = [picked[0].clone(), pick(&repo, "refs/heads/main")];
        assert!(
            repo.repo
                .inspect_deletion(&with_head)
                .unwrap()
                .blocked
                .contains_key("main")
        );
        assert_eq!(
            repo.repo.delete_refs(&with_head).unwrap_err().code,
            ErrorCode::ConfirmationRequired
        );
        let mut stale = picked.clone();
        stale[1].target = stale[0].target.clone();
        assert_eq!(
            repo.repo.delete_refs(&stale).unwrap_err().code,
            ErrorCode::StalePlan
        );
        assert_eq!(names(), before);

        repo.repo.delete_refs(&picked).unwrap();
        assert_eq!(names(), "refs/heads/main");
        repo.repo.undo().unwrap();
        assert_eq!(names(), before);
        assert!(repo.repo.delete_refs(&[]).is_err());
        let internal = Picked {
            full_name: "refs/gitxium/snapshots/1".into(),
            target: picked[0].target.clone(),
        };
        assert!(repo.repo.delete_refs(&[internal]).is_err());
    }

    #[test]
    fn pushes_fetches_and_deletes_a_selection_on_the_remote() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.git(&["branch", "x/1"]);
        repo.git(&["branch", "x/2"]);
        repo.git(&["branch", "private"]);
        repo.repo.create_tag("v1", "HEAD", Some("tag")).unwrap();
        repo.repo.create_tag("v2", "HEAD", None).unwrap();
        let remote_names = || {
            Git::at(&origin)
                .args(["for-each-ref", "--format=%(refname:short)"])
                .run()
                .unwrap()
                .line()
        };
        let options = PushOptions {
            remote: Some("origin".into()),
            refs: ["refs/heads/x/1", "refs/heads/x/2", "refs/tags/v1"]
                .map(str::to_owned)
                .to_vec(),
            ..PushOptions::default()
        };
        let plan = repo.repo.inspect_push(&options, &Cancel::new()).unwrap();
        assert_eq!(plan.updates.len(), 3);
        repo.repo
            .push_planned(&options, &plan, &Cancel::new(), &mut quiet)
            .unwrap();
        assert_eq!(remote_names(), "main\nx/1\nx/2\nv1");
        assert_eq!(repo.git(&["rev-parse", "--abbrev-ref", "x/1@{u}"]), "origin/x/1");

        // Only the chosen branch is updated
        let path = origin.to_string_lossy().into_owned();
        let after = repo.commit("a", "b", "two");
        repo.git(&[
            "-C",
            &path,
            "fetch",
            "-q",
            "--no-tags",
            &repo.path().to_string_lossy(),
            "main:x/1",
            "main:x/2",
        ]);
        repo.repo
            .fetch_branches("origin", &["x/1".into()], &Cancel::new(), &mut quiet)
            .unwrap();
        assert_eq!(repo.repo.resolve("origin/x/1").unwrap(), after);
        assert_ne!(repo.repo.resolve("origin/x/2").unwrap(), after);

        let names = ["refs/heads/x/1", "refs/heads/x/2", "refs/tags/v1"];
        let there = repo.repo.remote_refs("origin", &names, &Cancel::new()).unwrap();
        let mut refs: Vec<RemoteRef> = names
            .iter()
            .map(|name| RemoteRef {
                name: (*name).into(),
                object: there[*name].clone(),
            })
            .collect();
        let tag = refs.pop().unwrap();
        let moved = RemoteRef {
            object: after.clone(),
            ..tag.clone()
        };
        let delete = |refs: &[RemoteRef]| {
            repo.repo
                .delete_remote_refs("origin", refs, &Cancel::new(), &mut quiet)
        };
        assert_eq!(delete(&[moved]).unwrap_err().code, ErrorCode::StalePlan);
        delete(&refs).unwrap();
        delete(&[tag]).unwrap();
        assert_eq!(remote_names(), "main");
        let entry = repo.repo.journal(1).unwrap().remove(0);
        assert_eq!(
            (entry.action.as_str(), entry.undoable),
            ("remote.tag.delete", false)
        );
        assert!(repo.repo.resolve("v1").is_ok(), "the local tag stays");
        assert!(delete(&[]).is_err());
    }
}
