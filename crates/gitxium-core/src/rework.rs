//! Changing single commits of the current branch: another message, combining neighbours, or leaving some out.
//! Splitting is in `edit_commit`.
//!
//! All but the last keep the files of every later commit as they are. So the later commits are copied with new parents
//! instead of being applied again: there can be no conflict, merges keep their shape, and neither the index nor the
//! worktree is touched.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use crate::{
    error::{GitError, Result},
    integrate::{RebaseAction, RebaseStep},
    integration::RebaseOptions,
    model::Oid,
    prediction::Prediction,
    repo::Repository,
    rewrite::{RebaseCommit, Rewritten},
    runner::Cancel,
};

/// Later commits that are copied at most.
pub const MAX_COPIED: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReworkKind {
    Reword,
    /// Several neighbours become one; a single commit goes into the one before it.
    Combine,
    Drop,
}

/// Why it cannot be done now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReworkBlocker {
    /// Not part of the current branch.
    NotIncluded,
    /// Another merge, rebase or similar operation is unfinished.
    Ongoing,
    /// Uncommitted changes to tracked files. Only leaving out a commit minds them.
    Dirty,
    /// It joins two lines of history.
    Merge,
    /// Nothing comes before it.
    First,
    /// Another line of history begins at one of the commits.
    Branches,
    /// The commits do not follow each other directly.
    NotNeighbours,
    TooManyCommits,
    /// The branch is checked out in `ReworkPlan::elsewhere`, too, whose files would no longer fit.
    OtherWorktree,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReworkPlan {
    pub kind: ReworkKind,
    /// The commits that are changed, oldest first. For `Combine`, the first one takes in the others.
    pub commits: Vec<RebaseCommit>,
    pub branch: Option<String>,
    pub head: Oid,
    /// How many commits get a new ID, or disappear.
    pub rewritten: usize,
    /// How many of them some remote-tracking branch contained at the last fetch.
    pub published: usize,
    /// Merges among them.
    pub merges: usize,
    /// For `Drop`: whether later commits still fit without it.
    pub prediction: Option<Prediction>,
    pub blockers: Vec<ReworkBlocker>,
    /// Another worktree with the same branch.
    pub elsewhere: Option<PathBuf>,
}

impl ReworkPlan {
    /// Whether uncommitted changes can be put aside. A history with merges is rebuilt in one go instead.
    pub fn can_autostash(&self) -> bool {
        self.merges == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rework {
    Reword(String),
    /// `None` keeps the message of the first commit.
    Combine(Option<String>),
    Drop,
}

/// A commit object being put together. Only what every commit has is kept: signatures and copies of signed tags would
/// no longer be true.
pub(crate) struct Draft {
    tree: Oid,
    parents: Vec<Oid>,
    author: Vec<u8>,
    committer: Vec<u8>,
    encoding: Option<Vec<u8>>,
    message: Vec<u8>,
}

impl Draft {
    /// Reads the raw form of a commit.
    pub fn of(data: &[u8]) -> Self {
        let end = data
            .windows(2)
            .position(|pair| pair == b"\n\n")
            .unwrap_or(data.len());
        let mut draft = Self {
            tree: String::new(),
            parents: vec![],
            author: vec![],
            committer: vec![],
            encoding: None,
            message: data.get(end + 2..).unwrap_or_default().to_vec(),
        };
        // Lines that go on with the header before them start with a blank, so they match nothing here
        for line in data[..end].split(|byte| *byte == b'\n') {
            let text = |prefix: &str| String::from_utf8_lossy(&line[prefix.len()..]).into_owned();
            if line.starts_with(b"tree ") {
                draft.tree = text("tree ");
            } else if line.starts_with(b"parent ") {
                draft.parents.push(text("parent "));
            } else if line.starts_with(b"author ") {
                draft.author = line[7..].to_vec();
            } else if line.starts_with(b"committer ") {
                draft.committer = line[10..].to_vec();
            } else if line.starts_with(b"encoding ") {
                draft.encoding = Some(line[9..].to_vec());
            }
        }
        draft
    }

    /// Replaces the message, which is UTF-8 from then on.
    pub fn message(mut self, message: &str) -> Self {
        self.message = message.trim_end().as_bytes().to_vec();
        self.message.push(b'\n');
        self.encoding = None;
        self
    }

    fn bytes(&self) -> Vec<u8> {
        let mut data = format!("tree {}\n", self.tree).into_bytes();
        for parent in &self.parents {
            data.extend_from_slice(format!("parent {parent}\n").as_bytes());
        }
        let encoding = self.encoding.as_ref();
        for (name, value) in [
            ("author", Some(&self.author)),
            ("committer", Some(&self.committer)),
        ]
        .into_iter()
        .chain([("encoding", encoding)])
        {
            if let Some(value) = value {
                data.extend_from_slice(name.as_bytes());
                data.push(b' ');
                data.extend_from_slice(value);
                data.push(b'\n');
            }
        }
        data.push(b'\n');
        data.extend_from_slice(&self.message);
        data
    }
}

/// `Name <email> time zone` as name, email and a date Git accepts.
fn split_identity(line: &[u8]) -> Option<(String, String, String)> {
    let text = String::from_utf8_lossy(line);
    let (name, rest) = text.split_once('<')?;
    let (email, time) = rest.rsplit_once('>')?;
    Some((
        name.trim().to_owned(),
        email.to_owned(),
        format!("@{}", time.trim()),
    ))
}

impl Repository {
    pub(crate) fn write_commit(&self, draft: &Draft) -> Result<Oid> {
        Ok(self
            .git()
            .writes()
            .args(["hash-object", "-t", "commit", "-w", "--stdin"])
            .stdin(draft.bytes())
            .run()?
            .line())
    }

    /// Like `write_commit`, with a signature by whoever is committing.
    fn write_signed(&self, draft: &Draft) -> Result<Oid> {
        let (name, email, date) = split_identity(&draft.author)
            .ok_or_else(|| GitError::invalid("a commit has no usable author"))?;
        let encoding = draft.encoding.as_ref().map(|encoding| {
            let encoding = String::from_utf8_lossy(encoding);
            ["-c".to_owned(), format!("i18n.commitEncoding={encoding}")]
        });
        let parents = draft.parents.iter().flat_map(|parent| ["-p", parent.as_str()]);
        Ok(self
            .git()
            .writes()
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_AUTHOR_DATE", date)
            .args(encoding.into_iter().flatten())
            .args(["commit-tree", "-S", &draft.tree])
            .args(parents)
            .args(["-F", "-"])
            .stdin(draft.message.clone())
            .run()?
            .line())
    }

    pub(crate) fn signs_commits(&self) -> Result<bool> {
        let output = self
            .git()
            .args(["config", "--type=bool", "--get", "commit.gpgSign"])
            .output()?;
        Ok(output.code == 0 && output.line() == "true")
    }

    fn draft_of(&self, commit: &str) -> Result<Draft> {
        let data = self.git().args(["cat-file", "commit", commit]).run()?.stdout;
        Ok(Draft::of(&data))
    }

    /// Looks at what changing these commits would mean. Changes nothing.
    pub fn rework_plan(&self, kind: ReworkKind, commits: &[String]) -> Result<ReworkPlan> {
        if commits.is_empty() || commits.len() > 1 && !matches!(kind, ReworkKind::Combine | ReworkKind::Drop)
        {
            return Err(GitError::invalid("select one commit"));
        }
        let head = self.resolve("HEAD")?;
        let mut wanted: HashSet<Oid> = HashSet::new();
        for commit in commits {
            wanted.insert(self.resolve(commit)?);
        }
        let mut plan = ReworkPlan {
            kind,
            commits: vec![],
            branch: self.current_branch()?,
            head: head.clone(),
            rewritten: 0,
            published: 0,
            merges: 0,
            prediction: None,
            blockers: vec![],
            elsewhere: None,
        };
        plan.elsewhere = self.branch_elsewhere(plan.branch.as_deref())?;
        if plan.elsewhere.is_some() {
            plan.blockers.push(ReworkBlocker::OtherWorktree);
        }
        if self.ongoing_blocks() {
            plan.blockers.push(ReworkBlocker::Ongoing);
        }
        if kind == ReworkKind::Drop && self.has_tracked_changes()? {
            plan.blockers.push(ReworkBlocker::Dirty);
        }
        for commit in &wanted {
            if !self.is_ancestor(commit, &head)? {
                plan.blockers.push(ReworkBlocker::NotIncluded);
                return Ok(plan);
            }
        }
        if kind == ReworkKind::Combine && wanted.len() == 1 {
            // The commit before takes it in
            let own: Vec<Oid> = wanted.iter().cloned().collect();
            match self.parents(&own[0])?.first() {
                Some(parent) => {
                    wanted.insert(parent.clone());
                }
                None => plan.blockers.push(ReworkBlocker::First),
            }
        }
        let nodes = self.descendants(&wanted, &head)?;
        if nodes.len() > MAX_COPIED {
            plan.blockers.push(ReworkBlocker::TooManyCommits);
            return Ok(plan);
        }
        let output = self
            .git()
            .args(["rev-list", "--stdin", "--not", "--remotes"])
            .arg(format!("--max-count={}", MAX_COPIED + 1))
            .stdin(format!("{head}\n"))
            .run()?
            .text();
        let unpublished: HashSet<&str> = output.lines().collect();
        plan.rewritten = nodes.len();
        plan.published = nodes
            .iter()
            .filter(|node| !unpublished.contains(node.id.as_str()))
            .count();
        plan.merges = nodes.iter().filter(|node| node.parents.len() > 1).count();
        let own: Vec<Oid> = wanted.iter().cloned().collect();
        let signed: HashSet<Oid> = self
            .raw_commits(&own)?
            .into_iter()
            .filter(|commit| commit.is_signed())
            .map(|commit| commit.id)
            .collect();
        for node in nodes.iter().filter(|node| wanted.contains(&node.id)) {
            plan.commits.push(RebaseCommit {
                id: node.id.clone(),
                message: self.message_of(&node.id)?,
                parents: node.parents.clone(),
                published: !unpublished.contains(node.id.as_str()),
                signed: signed.contains(&node.id),
            });
        }
        let is_merge = plan.commits.iter().any(RebaseCommit::is_merge);
        match kind {
            ReworkKind::Reword => {}
            ReworkKind::Combine => {
                // Others may well join two lines, but then it is not clear what one commit would stand for
                if is_merge {
                    plan.blockers.push(ReworkBlocker::Merge);
                } else {
                    plan.blockers.extend(line_problem(&nodes, &plan.commits));
                }
            }
            ReworkKind::Drop => {
                if is_merge {
                    plan.blockers.push(ReworkBlocker::Merge);
                } else if nodes[0].parents.is_empty() {
                    plan.blockers.push(ReworkBlocker::First);
                } else if plan.merges == 0 {
                    let kept: Vec<Oid> = nodes
                        .iter()
                        .filter(|node| !wanted.contains(&node.id))
                        .map(|node| node.id.clone())
                        .collect();
                    plan.prediction =
                        Some(self.predict_replay(&nodes[0].parents[0], &kept, &Cancel::new())?);
                }
            }
        }
        Ok(plan)
    }

    /// The given commits and everything on the way from them to `head`, oldest first.
    pub(crate) fn descendants(&self, wanted: &HashSet<Oid>, head: &str) -> Result<Vec<Node>> {
        let oldest = self
            .git()
            .args(["merge-base", "--octopus"])
            .args(wanted)
            .run()?
            .line();
        // Whatever comes before all of them cannot be a descendant
        let before = self.parents(&oldest)?;
        let output = self
            .git()
            .args(["rev-list", "--topo-order", "--reverse", "--parents", head])
            .args(before.iter().map(|parent| format!("^{parent}")))
            .run()?
            .text();
        let mut reached: HashSet<Oid> = HashSet::new();
        let mut nodes = vec![];
        for line in output.lines() {
            let mut ids = line.split(' ').map(str::to_owned);
            let Some(id) = ids.next() else {
                continue;
            };
            let parents: Vec<Oid> = ids.collect();
            if wanted.contains(&id) || parents.iter().any(|parent| reached.contains(parent)) {
                reached.insert(id.clone());
                nodes.push(Node { id, parents });
            }
        }
        Ok(nodes)
    }

    /// Carries out the change if everything still is as in `plan`, and fails with `StalePlan` otherwise. `autostash`
    /// only matters for leaving out a commit, which may stop at a conflict like any rebase.
    pub fn rework(&self, plan: &ReworkPlan, change: &Rework, autostash: bool) -> Result<Rewritten> {
        let kind = match change {
            Rework::Reword(_) => ReworkKind::Reword,
            Rework::Combine(_) => ReworkKind::Combine,
            Rework::Drop => ReworkKind::Drop,
        };
        if kind != plan.kind {
            return Err(GitError::invalid("the preview was made for another change"));
        }
        let selected: Vec<Oid> = plan.commits.iter().map(|commit| commit.id.clone()).collect();
        let recheck = || {
            if self.rework_plan(kind, &selected)? == *plan {
                return Ok(());
            }
            Err(GitError::stale("the branch, its commits or the worktree"))
        };
        // Refused before anything is recorded
        recheck()?;
        let blocked = plan
            .blockers
            .iter()
            .any(|blocker| !(autostash && plan.can_autostash() && *blocker == ReworkBlocker::Dirty));
        let Some(first) = plan.commits.first().filter(|_| !blocked) else {
            return Err(GitError::invalid("this cannot be changed now")
                .with_hint("Preview it again to see what is in the way."));
        };
        let message = match change {
            Rework::Reword(message) | Rework::Combine(Some(message)) => Some(message.trim()),
            _ => None,
        };
        if message.is_some_and(str::is_empty) {
            return Err(GitError::invalid("the commit message is empty"));
        }
        let before = self.parents(&first.id)?.into_iter().next();
        let (action, target) = match change {
            Rework::Reword(_) => ("commit.reword", first.subject()),
            Rework::Combine(_) => ("commit.combine", first.subject()),
            Rework::Drop => {
                let base = before.ok_or_else(|| GitError::invalid("the first commit cannot be left out"))?;
                let whole = self.rebase_plan(&base)?;
                let steps: Vec<RebaseStep> = whole
                    .commits
                    .iter()
                    .map(|commit| RebaseStep {
                        action: if selected.contains(&commit.id) {
                            RebaseAction::Drop
                        } else {
                            RebaseAction::Pick
                        },
                        commit: commit.id.clone(),
                        message: None,
                    })
                    .collect();
                if steps.is_empty() {
                    return Err(GitError::invalid("too many commits come after it"));
                }
                if whole.head != plan.head {
                    return Err(GitError::stale("the branch"));
                }
                let options = RebaseOptions {
                    autostash,
                    keep_merges: true,
                };
                return self.rebase_planned_with(&whole, &steps, options);
            }
        };
        self.mutate(action, target, |git| {
            recheck()?;
            let tip = self.copy_descendants(plan, change, message)?;
            // Same files as before, so only the branch has to move
            git.args(["reset", "-q", "--soft", &tip, "--"]).run()?;
            Ok(())
        })?;
        match before {
            Some(before) => self.rewritten(&before, &plan.head),
            None => Ok(Rewritten {
                before: self.titles(std::slice::from_ref(&plan.head))?,
                after: self.titles(&[self.resolve("HEAD")?])?,
                same_files: true,
            }),
        }
    }

    /// Writes the changed commits and copies of all that follow. Returns the new tip.
    fn copy_descendants(&self, plan: &ReworkPlan, change: &Rework, message: Option<&str>) -> Result<Oid> {
        let committer = self
            .git()
            .args(["var", "GIT_COMMITTER_IDENT"])
            .run()?
            .line()
            .into_bytes();
        let signs = self.signs_commits()?;
        let write = |mut draft: Draft| {
            draft.committer.clone_from(&committer);
            if signs {
                self.write_signed(&draft)
            } else {
                self.write_commit(&draft)
            }
        };
        let own: Vec<&Oid> = plan.commits.iter().map(|commit| &commit.id).collect();
        let wanted: HashSet<Oid> = own.iter().map(|id| (*id).clone()).collect();
        let mut copies: HashMap<Oid, Oid> = HashMap::new();
        let mut tip = plan.head.clone();
        for node in self.descendants(&wanted, &plan.head)? {
            if copies.contains_key(&node.id) {
                continue;
            }
            let mut draft = self.draft_of(&node.id)?;
            for parent in &mut draft.parents {
                if let Some(copy) = copies.get(parent) {
                    parent.clone_from(copy);
                }
            }
            if node.id != *own[0] {
                tip = write(draft)?;
                copies.insert(node.id, tip.clone());
                continue;
            }
            if let Some(message) = message {
                draft = draft.message(message);
            }
            tip = match change {
                Rework::Combine(_) => {
                    if let Some(newest) = own.last() {
                        draft.tree = self.draft_of(newest)?.tree;
                    }
                    write(draft)?
                }
                _ => write(draft)?,
            };
            for id in &own {
                copies.insert((*id).clone(), tip.clone());
            }
        }
        Ok(tip)
    }
}

/// A commit with its parents.
pub(crate) struct Node {
    pub id: Oid,
    pub parents: Vec<Oid>,
}

/// Why these commits, oldest first, are not one uninterrupted stretch.
fn line_problem(nodes: &[Node], commits: &[RebaseCommit]) -> Option<ReworkBlocker> {
    let parents = |id: &str| {
        nodes
            .iter()
            .find(|node| node.id == id)
            .and_then(|node| node.parents.first())
    };
    for pair in commits.windows(2) {
        if parents(&pair[1].id) != Some(&pair[0].id) {
            return Some(ReworkBlocker::NotNeighbours);
        }
        // Whatever else continues from here would suddenly contain the changes of the next commit, too
        let children = nodes.iter().filter(|node| node.parents.contains(&pair[0].id));
        if children.count() > 1 {
            return Some(ReworkBlocker::Branches);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::ErrorCode, testing::TestRepo};

    /// `base` is published. Then `a`, `b` with three files and a rename, a merged side branch, and `c`.
    fn history() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("old name", "1\n2\n3\n4\n5\n", "base");
        repo.add_origin();
        repo.commit("a", "a", "a\n\nBody.");
        repo.git(&["mv", "old name", "new name"]);
        repo.write("目录/x", "x");
        repo.write("a", "changed");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "b"]);
        repo.git(&["switch", "-qc", "side"]);
        repo.commit("s", "s", "s");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "m");
        repo.git(&["merge", "-q", "--no-edit", "side"]);
        repo.commit("c", "c", "c");
        repo
    }

    fn at(repo: &TestRepo, subject: &str) -> String {
        repo.git(&["log", "-1", "--format=%H", &format!("--grep=^{subject}$")])
    }

    fn subjects(repo: &TestRepo) -> String {
        repo.git(&["log", "--topo-order", "--reverse", "--format=%s"])
            .replace('\n', ",")
            // Made within the same second, the two lines come in any order
            .replace(",m,s,", ",s,m,")
    }

    fn plan(repo: &TestRepo, kind: ReworkKind, subjects: &[&str]) -> ReworkPlan {
        let commits: Vec<String> = subjects.iter().map(|subject| at(repo, subject)).collect();
        repo.repo.rework_plan(kind, &commits).unwrap()
    }

    /// Uncommitted work of every kind, which nothing here may touch.
    fn dirty(repo: &TestRepo) -> impl Fn() -> (String, String, String) + '_ {
        repo.write("c", "staged");
        repo.git(&["add", "c"]);
        repo.write("c", "staged and edited");
        repo.write("untracked", "mine");
        || {
            (
                repo.git(&["status", "--porcelain"]),
                repo.git(&["diff"]),
                repo.git(&["diff", "--cached"]),
            )
        }
    }

    #[test]
    fn another_message_keeps_merges_and_unfinished_work() {
        let repo = history();
        let state = dirty(&repo);
        let before = state();
        let (head, tree) = (
            repo.git(&["rev-parse", "HEAD"]),
            repo.git(&["rev-parse", "HEAD^{tree}"]),
        );
        let author = repo.git(&["log", "-1", "--format=%an %ae %ad", &at(&repo, "b")]);
        let plan = plan(&repo, ReworkKind::Reword, &["b"]);
        assert_eq!((plan.rewritten, plan.published, plan.merges), (5, 0, 1));
        assert_eq!(plan.blockers, []);
        let change = Rework::Reword("改写 b\n\n# kept".into());
        let done = repo.repo.rework(&plan, &change, false).unwrap();
        assert!(done.same_files);
        assert_eq!(subjects(&repo), "base,a,改写 b,s,m,Merge branch 'side',c");
        assert_eq!(repo.git(&["rev-parse", "HEAD^{tree}"]), tree);
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
        assert_eq!(
            repo.git(&["log", "-1", "--format=%an %ae %ad", &at(&repo, "改写 b")]),
            author
        );
        assert_eq!(state(), before);
        repo.git(&["fsck", "--strict"]);
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(state(), before);
        repo.repo.redo().unwrap();
        assert!(subjects(&repo).contains("改写 b"));
        assert_eq!(state(), before);
    }

    #[test]
    fn the_latest_and_the_very_first_commit_and_a_detached_head() {
        let repo = history();
        repo.git(&["switch", "-q", "--detach"]);
        let branch = repo.git(&["rev-parse", "main"]);
        for (name, count) in [("c", 1), ("base", 7)] {
            let plan = plan(&repo, ReworkKind::Reword, &[name]);
            assert_eq!(plan.rewritten, count);
            assert_eq!(plan.published, usize::from(name == "base"));
            repo.repo
                .rework(&plan, &Rework::Reword(format!("new {name}")), false)
                .unwrap();
        }
        assert_eq!(subjects(&repo), "new base,a,b,s,m,Merge branch 'side',new c");
        assert_eq!(repo.git(&["rev-parse", "main"]), branch);
    }

    #[test]
    fn neighbours_become_one() {
        let repo = history();
        let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
        let single = plan(&repo, ReworkKind::Combine, &["b"]);
        assert_eq!(single.commits.len(), 2);
        assert_eq!(single, plan(&repo, ReworkKind::Combine, &["b", "a"]));
        repo.repo.rework(&single, &Rework::Combine(None), false).unwrap();
        assert_eq!(subjects(&repo), "base,a,s,m,Merge branch 'side',c");
        assert_eq!(
            repo.git(&["log", "-1", "--format=%b", &at(&repo, "a")]).trim(),
            "Body."
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD^{tree}"]), tree);
        repo.repo.undo().unwrap();
        repo.repo
            .rework(&single, &Rework::Combine(Some("both".into())), false)
            .unwrap();
        assert_eq!(subjects(&repo), "base,both,s,m,Merge branch 'side',c");
    }

    #[test]
    fn what_cannot_be_combined_is_explained() {
        let repo = history();
        let blockers = |kind, names: &[&str]| plan(&repo, kind, names).blockers;
        assert_eq!(blockers(ReworkKind::Combine, &["base"]), [ReworkBlocker::First]);
        // `b` also is where the side branch begins
        assert_eq!(blockers(ReworkKind::Combine, &["m"]), [ReworkBlocker::Branches]);
        assert_eq!(blockers(ReworkKind::Combine, &["c"]), [ReworkBlocker::Merge]);
        assert_eq!(
            blockers(ReworkKind::Combine, &["a", "m"]),
            [ReworkBlocker::NotNeighbours]
        );
        repo.git(&["switch", "-q", "side"]);
        let main = repo.git(&["rev-parse", "main"]);
        let elsewhere = repo.repo.rework_plan(ReworkKind::Reword, &[main]).unwrap();
        assert_eq!(elsewhere.blockers, [ReworkBlocker::NotIncluded]);
        assert!(
            repo.repo
                .rework(&elsewhere, &Rework::Reword("x".into()), false)
                .is_err()
        );
        assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    }

    #[test]
    fn a_commit_is_left_out() {
        let repo = history();
        let head = repo.git(&["rev-parse", "HEAD"]);
        // The merge would have nothing left to join
        let only = plan(&repo, ReworkKind::Drop, &["m"]);
        assert_eq!((only.rewritten, only.merges), (3, 1));
        assert!(repo.repo.rework(&only, &Rework::Drop, false).is_err());
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.read("m"), "m");
        repo.commit("d", "d", "d");
        let last = plan(&repo, ReworkKind::Drop, &["c"]);
        repo.repo.rework(&last, &Rework::Drop, false).unwrap();
        assert_eq!(subjects(&repo), "base,a,b,s,m,Merge branch 'side',d");
        assert!(!repo.path().join("c").exists());
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("c"), "c");
        // Before a merge, everything after it is made again
        let early = plan(&repo, ReworkKind::Drop, &["b"]);
        assert!(!early.can_autostash());
        repo.repo.rework(&early, &Rework::Drop, false).unwrap();
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
    }

    #[test]
    fn a_conflict_after_leaving_out_is_foretold_and_can_be_aborted() {
        let repo = TestRepo::new();
        for text in ["1", "2", "3"] {
            repo.commit("f", text, text);
        }
        repo.commit("g", "g", "g");
        let head = repo.git(&["rev-parse", "HEAD"]);
        repo.write("g", "edited");
        let plan = plan(&repo, ReworkKind::Drop, &["2"]);
        assert_eq!(plan.blockers, [ReworkBlocker::Dirty]);
        let Some(Prediction::Conflicts { files, at }) = &plan.prediction else {
            panic!("{plan:?}");
        };
        assert_eq!(
            (files[0].as_str(), at.as_ref().unwrap().subject.as_str()),
            ("f", "3")
        );
        assert_eq!(
            repo.repo.rework(&plan, &Rework::Drop, false).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            repo.repo.rework(&plan, &Rework::Drop, true).unwrap_err().code,
            ErrorCode::Conflict
        );
        repo.repo.abort_ongoing().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.read("g"), "edited");
        assert_eq!(repo.git(&["stash", "list"]), "");
    }

    #[test]
    fn an_outdated_preview_changes_nothing() {
        let repo = history();
        let old = plan(&repo, ReworkKind::Reword, &["b"]);
        repo.git(&["push", "-q", "origin", "main"]);
        let head = repo.git(&["rev-parse", "HEAD"]);
        let error = repo
            .repo
            .rework(&old, &Rework::Reword("x".into()), false)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(plan(&repo, ReworkKind::Reword, &["b"]).published, 5);
        assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    }

    #[test]
    fn a_draft_keeps_what_matters() {
        let raw = b"tree t\nparent p\nauthor A <a@b> 1 +0100\ncommitter C <c@d> 2 +0000\nencoding GBK\n\
            gpgsig -----BEGIN\n more\n tree fake\n\nmessage \xff\n";
        let draft = Draft::of(raw);
        assert_eq!((draft.tree.as_str(), draft.parents.len()), ("t", 1));
        let copy = draft.bytes();
        let has = |needle: &[u8]| copy.windows(needle.len()).any(|part| part == needle);
        assert!(has(b"encoding GBK") && has(b"message \xff") && !has(b"gpgsig") && !has(b"fake"));
        let text = String::from_utf8(draft.message("new\n\n").bytes()).unwrap();
        assert!(text.ends_with("+0000\n\nnew\n"), "{text}");
        let (name, email, date) = split_identity("名 字 <x@y> 5 -0300".as_bytes()).unwrap();
        assert_eq!(
            (name.as_str(), email.as_str(), date.as_str()),
            ("名 字", "x@y", "@5 -0300")
        );
    }
}
