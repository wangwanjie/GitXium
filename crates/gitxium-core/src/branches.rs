//! Many branches and tags at once: recently used ones, tidying up merged ones, and deleting or fetching a selection.

use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    model::{Oid, RefInfo, RefKind},
    remote::{FetchOptions, Progress, run_network},
    repo::Repository,
    runner::Cancel,
};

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
}

/// A branch that tidying up may delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TidyBranch {
    pub name: String,
    pub target: Oid,
    pub time: i64,
    /// Everything in it is in the main branch.
    pub merged: bool,
    /// The branch it tracked was deleted on the remote.
    pub upstream_gone: bool,
    /// Commits that would be left without any branch or tag; always 0 for merged branches.
    pub lonely_commits: usize,
    pub protection: Option<Protection>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TidyPlan {
    /// The branch the others are compared with; `None` when there is no obvious one.
    pub main: Option<String>,
    pub branches: Vec<TidyBranch>,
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

impl Repository {
    /// Branches switched to most recently, latest first, without the current one and without deleted ones.
    pub fn recent_branches(&self, limit: usize) -> Result<Vec<String>> {
        let output = self
            .git()
            .args(["log", "-g", "--no-show-signature", "--format=%gs", SWITCHES])
            .args(["HEAD", "--"])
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
        let mut recent = vec![];
        for line in output.text().lines() {
            let Some((from, to)) = line
                .strip_prefix("checkout: moving from ")
                .and_then(|rest| rest.split_once(" to "))
            else {
                continue;
            };
            for name in [to, from] {
                if known.remove(name) {
                    recent.push(name.to_owned());
                }
            }
            if recent.len() >= limit {
                break;
            }
        }
        recent.truncate(limit);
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
        let refs = self.refs()?;
        let exists = |name: &str| {
            refs.iter()
                .any(|info| info.kind == RefKind::LocalBranch && info.name == name)
        };
        if let Some(flow) = self.flow_config()?
            && exists(&flow.main)
        {
            return Ok(Some(flow.main));
        }
        let remotes = self.git().arg("remote").run()?.text();
        let mut remotes: Vec<&str> = remotes.lines().collect();
        remotes.sort_by_key(|name| *name != "origin");
        for remote in remotes {
            if let Some(name) = self.default_branch_of(remote)?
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

    fn protection(&self, info: &RefInfo, main: Option<&str>, develop: Option<&str>) -> Option<Protection> {
        if info.is_head {
            return Some(Protection::Current);
        }
        if let Some(path) = &info.worktree {
            return Some(Protection::Worktree { path: path.clone() });
        }
        let name = info.name.as_str();
        (main == Some(name) || develop == Some(name) || LONG_LIVED.contains(&name))
            .then_some(Protection::Main)
    }

    /// Lists branches that are merged or whose remote branch is gone. Reads only.
    pub fn tidy_plan(&self) -> Result<TidyPlan> {
        let main = self.main_branch()?;
        let develop = self.flow_config()?.map(|flow| flow.develop);
        let refs = self.refs()?;
        let mut merged: HashSet<String> = HashSet::new();
        if let Some(main) = &main {
            let tip = |name: &str| refs.iter().find(|info| info.name == name);
            // Merged on the remote counts as well when the local main branch is behind
            let upstream = tip(main)
                .and_then(|info| info.upstream.as_deref())
                .filter(|name| tip(name).is_some());
            let bases = [
                Some(format!("refs/heads/{main}")),
                upstream.map(|name| format!("refs/remotes/{name}")),
            ];
            for base in bases.into_iter().flatten() {
                let output = self
                    .git()
                    .args([
                        "for-each-ref",
                        "--format=%(refname)",
                        &format!("--merged={base}"),
                        "refs/heads",
                    ])
                    .output()?;
                merged.extend(output.text().lines().map(str::to_owned));
            }
        }
        let mut branches = vec![];
        for info in &refs {
            let is_merged = merged.contains(&info.full_name);
            let listed = info.kind == RefKind::LocalBranch
                && main.as_ref() != Some(&info.name)
                && (is_merged || info.upstream_gone);
            if !listed {
                continue;
            }
            branches.push(TidyBranch {
                name: info.name.clone(),
                target: info.target.clone(),
                time: info.time,
                merged: is_merged,
                upstream_gone: info.upstream_gone,
                lonely_commits: if is_merged {
                    0
                } else {
                    self.only_in(&[Picked::from(info)])?
                },
                protection: self.protection(info, main.as_deref(), develop.as_deref()),
            });
        }
        branches.sort_by(|a, b| b.merged.cmp(&a.merged).then(b.time.cmp(&a.time)));
        Ok(TidyPlan { main, branches })
    }

    /// Commits that only these refs lead to. HEAD and other worktrees count as places that keep commits.
    fn only_in(&self, picked: &[Picked]) -> Result<usize> {
        let mut input: String = picked.iter().map(|item| format!("{}\n", item.target)).collect();
        let gone: HashSet<&str> = picked.iter().map(|item| item.full_name.as_str()).collect();
        for info in self.refs()? {
            if !gone.contains(info.full_name.as_str()) {
                input.push_str(&format!("^{}\n", info.target));
            }
        }
        let output = self
            .git()
            .args(["rev-list", "--count", "--ignore-missing", "--stdin"])
            .stdin(input)
            .output()?;
        // A tag may name a file, which has no history
        Ok(output.line().parse().unwrap_or(0))
    }

    /// Works out what deleting these local branches and tags would lose. Reads only.
    pub fn inspect_deletion(&self, picked: &[Picked]) -> Result<Deletion> {
        let refs = self.refs()?;
        let mut blocked = BTreeMap::new();
        for item in picked {
            let info = refs.iter().find(|info| info.full_name == item.full_name);
            if let Some(info) = info.filter(|info| info.kind == RefKind::LocalBranch)
                && let Some(protection) = self.protection(info, None, None)
                && protection != Protection::Main
            {
                blocked.insert(info.name.clone(), protection);
            }
        }
        Ok(Deletion {
            lonely_commits: self.only_in(picked)?,
            blocked,
        })
    }

    /// Deletes local branches and tags as one step that one undo takes back. Nothing is deleted when one of them
    /// moved since it was picked, or is checked out somewhere.
    pub fn delete_refs(&self, picked: &[Picked]) -> Result<()> {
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
            for item in picked {
                let now = refs.iter().find(|info| info.full_name == item.full_name);
                if now.map(|info| &info.target) != Some(&item.target) {
                    return Err(GitError::stale(short(&item.full_name)));
                }
            }
            if let Some((name, _)) = self.inspect_deletion(picked)?.blocked.first_key_value() {
                return Err(
                    GitError::new(ErrorCode::ConfirmationRequired, format!("{name} is checked out"))
                        .with_hint("Nothing was deleted. Switch to another branch there first."),
                );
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
        assert_eq!(repo.repo.recent_branches(5).unwrap(), ["main", "two"]);
        assert_eq!(repo.repo.recent_branches(1).unwrap(), ["main"]);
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
