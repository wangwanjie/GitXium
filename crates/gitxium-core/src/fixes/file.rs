//! A file that should never have been committed, such as a key or a large binary.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{FixBlocker, MAX_REWRITTEN, refuse};
use crate::{
    error::{GitError, Result},
    ignore::{IgnoreKind, ignore_rule},
    index::{LITERAL, clean_paths, remove_file},
    journal::{Raw, index_entries, nul_split, unsaveable},
    model::Oid,
    rebuild::{Built, Entry, Obstacle, Rebuild, answer, texts, unpack},
    repo::Repository,
    rewrite::CommitTitle,
    runner::Git,
    safety::{FindingKind, name_note},
};

type Entries = BTreeMap<Raw, Entry>;

/// Files listed to choose from.
const MAX_FILES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalRequest {
    /// A file, or a folder with everything in it. Relative to the root of the repository.
    pub path: String,
    /// The file stays in the folder; Git merely does not know it any more.
    pub keep_file: bool,
    /// Adds a rule to `.gitignore`, so that it is not committed again.
    pub ignore: bool,
}

/// What does not depend on trying it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Basis {
    head: Oid,
    branch: Option<String>,
    /// Commits that touch the file, oldest first.
    touching: Vec<Oid>,
    /// These and all that build on them.
    all: Vec<Oid>,
    published: bool,
    blockers: Vec<FixBlocker>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalPlan {
    basis: Basis,
    pub request: RemovalRequest,
    /// The commits that touch the file, oldest first.
    pub commits: Vec<CommitTitle>,
    /// Those of them, and merges, that had nothing else in them. They disappear.
    pub dropped: Vec<CommitTitle>,
    /// How many commits get a new ID or disappear.
    pub rewritten: usize,
    pub signed: usize,
    /// Bytes of the largest version that goes.
    pub largest: u64,
    /// The same content is in the remaining commits under these names, too.
    pub still_in: Vec<String>,
    /// The latest version contains the file, so that the folder and the index are concerned as well.
    pub tracked: bool,
    /// Other branches, tags and folders that keep the commits with the file.
    pub kept_by: Vec<String>,
    pub blockers: Vec<FixBlocker>,
}

impl RemovalPlan {
    /// `None` when HEAD is detached.
    pub fn branch(&self) -> Option<&str> {
        self.basis.branch.as_deref()
    }

    /// The remote has a version of the file already. It stays there, and the commits here go back to it. A secret in it
    /// is known to others.
    pub fn is_published(&self) -> bool {
        self.basis.published
    }

    /// Whether a rule in `.gitignore` would do anything. Git follows files it knows whatever the rules say.
    pub fn can_ignore(&self) -> bool {
        !self.basis.published && !self.request.path.contains(['\n', '\r'])
    }
}

/// A file in commits that were not pushed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpushedFile {
    pub path: String,
    /// Bytes of the largest version.
    pub size: u64,
    /// How many commits touch it.
    pub commits: usize,
    /// Why it probably does not belong there, judged by name and size alone.
    pub note: Option<FindingKind>,
}

struct Prepared {
    rebuild: Rebuild,
    head: Oid,
    /// What the new version has in place of the file, which is something only when the remote knows it.
    left: Entries,
    dropped: Vec<Oid>,
    /// Content that is gone from the file.
    removed: HashSet<Oid>,
}

impl Repository {
    /// The files in commits that were not pushed yet. Suspicious ones come first, then the largest.
    pub fn unpushed_files(&self) -> Result<Vec<UnpushedFile>> {
        let head = self.resolve("HEAD")?;
        let commits = self.unpushed(&head)?;
        let output = self
            .git()
            // Merges bring in nothing that is not in a commit of its own, except for what was typed while merging
            .args(["diff-tree", "--stdin", "-r", "-z", "--raw", "--root", "-m"])
            .args(["--no-renames", "--no-abbrev", "--no-commit-id"])
            .stdin(commits.iter().map(|id| format!("{id}\n")).collect::<String>())
            .run()?;
        let mut found: BTreeMap<Raw, (usize, HashSet<Oid>)> = BTreeMap::new();
        let mut fields = nul_split(&output.stdout);
        while let (Some(info), Some(path)) = (fields.next(), fields.next()) {
            let info = info.text();
            let new = info.split(' ').nth(3).unwrap_or_default();
            let known = found.entry(path).or_default();
            known.0 += 1;
            if !new.is_empty() && !new.bytes().all(|byte| byte == b'0') {
                known.1.insert(new.to_owned());
            }
        }
        // Without any version they were only deleted
        found.retain(|_, (_, versions)| !versions.is_empty());
        let versions: HashSet<Oid> = found
            .values()
            .flat_map(|(_, versions)| versions.clone())
            .collect();
        let sizes = self.object_sizes(&versions)?;
        let mut files: Vec<UnpushedFile> = found
            .into_iter()
            .map(|(path, (commits, versions))| {
                let sizes = versions.iter().filter_map(|id| sizes.get(id).copied());
                let (path, size) = (path.text(), sizes.max().unwrap_or(0));
                UnpushedFile {
                    note: name_note(&path, size),
                    path,
                    size,
                    commits,
                }
            })
            .collect();
        files.sort_by_key(|file| (file.note.is_none(), std::cmp::Reverse(file.size)));
        files.truncate(MAX_FILES);
        Ok(files)
    }

    /// Bytes by object. Those that are missing here, as in a partial clone, are left out.
    fn object_sizes(&self, objects: &HashSet<Oid>) -> Result<HashMap<Oid, u64>> {
        if objects.is_empty() {
            return Ok(HashMap::new());
        }
        let output = self
            .offline()
            .git()
            .args(["cat-file", "--batch-check=%(objectname) %(objectsize)"])
            .stdin(objects.iter().map(|id| format!("{id}\n")).collect::<String>())
            .run()?
            .text();
        let parsed = output.lines().filter_map(|line| {
            let (id, size) = line.split_once(' ')?;
            Some((id.to_owned(), size.parse().ok()?))
        });
        Ok(parsed.collect())
    }

    /// Works out what taking the file out would do. Changes nothing.
    pub fn removal_plan(&self, request: &RemovalRequest) -> Result<RemovalPlan> {
        let path = removable(&request.path)?;
        let basis = self.removal_basis(&path)?;
        let mut plan = RemovalPlan {
            request: RemovalRequest {
                path: path.text(),
                ..request.clone()
            },
            commits: self.titles(&basis.touching)?,
            dropped: vec![],
            rewritten: 0,
            signed: 0,
            largest: 0,
            still_in: vec![],
            tracked: false,
            kept_by: vec![],
            blockers: basis.blockers.clone(),
            basis,
        };
        if !plan.blockers.is_empty() {
            return Ok(plan);
        }
        let prepared = match answer(self.prepare_removal(&plan.basis, &path))? {
            Ok(Some(prepared)) => prepared,
            Ok(None) => {
                plan.blockers.push(FixBlocker::NothingLeft);
                return Ok(plan);
            }
            Err(obstacle) => {
                plan.blockers.push(FixBlocker::Obstacle(obstacle));
                return Ok(plan);
            }
        };
        plan.dropped = self.titles(&prepared.dropped)?;
        for commit in prepared.rebuild.rewritten() {
            plan.rewritten += 1;
            plan.signed += usize::from(commit.is_signed());
        }
        plan.largest = self
            .object_sizes(&prepared.removed)?
            .into_values()
            .max()
            .unwrap_or(0);
        plan.still_in = prepared
            .rebuild
            .view
            .names_of(&prepared.removed, &prepared.head)?;
        plan.tracked = !self.indexed(&path)?.is_empty();
        if let Some(first) = plan.basis.touching.first() {
            plan.kept_by = self.other_holders(first, plan.branch())?;
        }
        Ok(plan)
    }

    fn removal_basis(&self, path: &Raw) -> Result<Basis> {
        let branch = self.current_branch()?;
        let head = self.resolve("HEAD")?;
        let mut basis = Basis {
            blockers: self.general_blockers(branch.as_deref())?,
            touching: vec![],
            all: vec![],
            published: false,
            branch,
            head,
        };
        let output = self
            .git()
            .args([LITERAL, "rev-list", "--topo-order", "--reverse", "--full-history"])
            .args([&basis.head, "--not", "--remotes", "--"])
            .arg(path.text())
            .run()?
            .text();
        basis.touching = output.lines().map(str::to_owned).collect();
        if basis.touching.is_empty() {
            basis.blockers.push(FixBlocker::NotInUnpushed);
            return Ok(basis);
        }
        let touching: HashSet<Oid> = basis.touching.iter().cloned().collect();
        basis.all = self
            .descendants(&touching, &basis.head)?
            .into_iter()
            .map(|node| node.id)
            .collect();
        if basis.all.len() > MAX_REWRITTEN {
            basis.blockers.push(FixBlocker::TooManyCommits);
            return Ok(basis);
        }
        let borders = self
            .git()
            .args(["rev-list", "--boundary", &basis.head, "--not", "--remotes"])
            .run()?
            .text();
        for border in borders.lines().filter_map(|line| line.strip_prefix('-')) {
            basis.published |= !self.entries_below(border, path)?.is_empty();
        }
        Ok(basis)
    }

    /// The file, or the files in the folder, in a tree.
    fn entries_below(&self, tree: &str, path: &Raw) -> Result<Entries> {
        let output = self
            .git()
            .args([LITERAL, "ls-tree", "-r", "-z", "--full-tree", tree, "--"])
            .arg(path.text())
            .run()?;
        let mut entries = Entries::new();
        for record in nul_split(&output.stdout) {
            // `mode type object<TAB>path`
            let Some(tab) = record.0.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let info = String::from_utf8_lossy(&record.0[..tab]).into_owned();
            let fields: Vec<&str> = info.split(' ').collect();
            if let [mode, _, oid] = fields[..] {
                entries.insert(
                    Raw::from(&record.0[tab + 1..]),
                    Entry {
                        mode: mode.to_owned(),
                        oid: oid.to_owned(),
                    },
                );
            }
        }
        Ok(entries)
    }

    /// What the index has of it.
    fn indexed(&self, path: &Raw) -> Result<Vec<Raw>> {
        let output = self
            .git()
            .args([LITERAL, "ls-files", "-z", "--"])
            .arg(path.text())
            .run()?;
        Ok(nul_split(&output.stdout).collect())
    }

    /// Where the objects still appear in commits up to `head` that were not pushed.
    fn names_of(&self, objects: &HashSet<Oid>, head: &str) -> Result<Vec<String>> {
        let output = self
            .git()
            .args(["rev-list", "--objects", head, "--not", "--remotes"])
            .run()?
            .text();
        let mut names: Vec<String> = output
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(id, name)| !name.is_empty() && objects.contains(*id))
            .map(|(_, name)| name.to_owned())
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Makes the commits without the file. `None` when nothing would be left of the branch.
    fn prepare_removal(&self, basis: &Basis, path: &Raw) -> Built<Option<Prepared>> {
        let mut rebuild = Rebuild::new(self, &basis.all)?;
        let mut done = Removal {
            path,
            dropped: vec![],
            removed: HashSet::new(),
            known: HashMap::new(),
        };
        for id in &basis.all {
            done.carry(&mut rebuild, id)?;
        }
        let Some(head) = rebuild.now(&basis.head) else {
            return Ok(None);
        };
        let tree = rebuild.tree(Some(&head))?;
        let left = rebuild.view.entries_below(&tree, path)?;
        // Every empty file has the same content, which gives nothing away
        let empty = rebuild.write_blob(vec![])?;
        done.removed.remove(&empty);
        for commit in done.known.values() {
            for entry in commit.values() {
                done.removed.remove(&entry.oid);
            }
        }
        Ok(Some(Prepared {
            head,
            left,
            dropped: done.dropped,
            removed: done.removed,
            rebuild,
        }))
    }

    /// Takes the file out of every commit that was not pushed yet, as planned. Where the remote already has a version of
    /// it, the commits keep that one.
    ///
    /// Fails with `StalePlan` when the branch is not as in `plan` any more. One step in the journal; until that is
    /// cleaned away, the old commits stay on this computer.
    pub fn remove_from_commits(&self, plan: &RemovalPlan) -> Result<()> {
        let path = removable(&plan.request.path)?;
        let recheck = {
            let (path, basis) = (path.clone(), plan.basis.clone());
            move |repo: &Repository| {
                if repo.removal_basis(&path)? == basis {
                    return Ok(());
                }
                Err(GitError::stale("the branch or its commits"))
            }
        };
        recheck(self)?;
        refuse(&plan.blockers)?;
        let ignore = plan.request.ignore && plan.can_ignore();
        let Some(prepared) = self.prepare_removal(&plan.basis, &path)? else {
            return refuse(&[FixBlocker::NothingLeft]);
        };
        let indexed = self.indexed(&path)?;
        let delete = !plan.request.keep_file && !self.is_bare();
        if delete {
            self.refuse_unsaveable(&indexed)?;
            let concerned: HashSet<&Raw> = indexed.iter().collect();
            // Its folder is a repository of its own, which no snapshot has
            if let Some(module) = index_entries(self)?
                .iter()
                .find(|entry| entry.mode == "160000" && concerned.contains(&entry.path))
            {
                return Err(
                    GitError::invalid(format!("{} is a submodule", module.path.text()))
                        .with_hint("Keep the folder on this computer, or remove the submodule first."),
                );
            }
        }
        let old = plan.basis.head.as_str();
        let pack = self.pack_from(&prepared.rebuild.view, &prepared.head, &[old])?;
        let rule = ignore.then(|| self.rule_for(&path, &indexed)).flatten();
        self.only_if(None, recheck)
            .mutate("commit.remove_file", &path.text(), |git| {
                unpack(&git, pack)?;
                // Refused by git if the branch is not at `old` any more
                git.clone()
                    .args(["update-ref", "-m", "gitxium: commit.remove_file", "HEAD"])
                    .args([prepared.head.as_str(), old])
                    .run()?;
                if !indexed.is_empty() {
                    self.replace_indexed(&git, &indexed, &prepared.left)?;
                }
                if delete {
                    for file in &indexed {
                        if !prepared.left.contains_key(file) {
                            remove_file(self.root(), file)?;
                        }
                    }
                    if !indexed.is_empty() && !prepared.left.is_empty() {
                        git.clone()
                            .args(["checkout-index", "-q", "-f", "-z", "--stdin"])
                            .stdin(crate::journal::nul_joined(prepared.left.keys()))
                            .run()?;
                    }
                }
                if let Some(rule) = &rule {
                    self.write_ignore_rule(rule)?;
                }
                Ok(())
            })
    }

    /// The line for `.gitignore`: a folder is left out as a folder, whatever is added to it later.
    fn rule_for(&self, path: &Raw, indexed: &[Raw]) -> Option<String> {
        let rule = ignore_rule(&path.text(), IgnoreKind::File)?;
        let is_folder = self.root().join(path.text()).is_dir() || indexed.iter().any(|file| file != path);
        Some(if is_folder { format!("{rule}/") } else { rule })
    }

    fn replace_indexed(&self, git: &Git, old: &[Raw], new: &Entries) -> Result<()> {
        let id_length = self.empty_tree()?.len();
        let mut input = vec![];
        let mut line = |info: String, path: &Raw| {
            input.extend(info.bytes());
            input.push(b'\t');
            input.extend(&path.0);
            input.push(0);
        };
        for path in old {
            // Mode 0 removes an entry, and any object is fine for that
            line(format!("0 {}", "0".repeat(id_length)), path);
        }
        for (path, entry) in new {
            line(format!("{} {} 0", entry.mode, entry.oid), path);
        }
        git.clone()
            .args(["update-index", "--add", "-z", "--index-info"])
            .stdin(input)
            .run()?;
        Ok(())
    }

    /// Whether deleting the file from the folder could be undone; very large files are not saved.
    pub fn can_delete_for_removal(&self, path: &str) -> bool {
        unsaveable(&self.root().join(path)).is_none()
    }
}

fn removable(path: &str) -> Result<Raw> {
    let path = path.trim_end_matches('/').to_owned();
    if path == "." {
        return Err(GitError::invalid("name a file or a folder in the repository"));
    }
    clean_paths(&[path])?
        .pop()
        .ok_or_else(|| GitError::invalid("name a file"))
}

/// One round of taking a file out.
struct Removal<'a> {
    path: &'a Raw,
    dropped: Vec<Oid>,
    removed: HashSet<Oid>,
    /// What the new versions, and the commits before them, have in place of the file.
    known: HashMap<Oid, Entries>,
}

impl Removal<'_> {
    fn entries(&mut self, rebuild: &Rebuild, commit: Option<&Oid>) -> Result<Entries> {
        let Some(commit) = commit else {
            return Ok(Entries::new());
        };
        if let Some(entries) = self.known.get(commit) {
            return Ok(entries.clone());
        }
        let entries = rebuild.view.entries_below(commit, self.path)?;
        self.known.insert(commit.clone(), entries.clone());
        Ok(entries)
    }

    fn carry(&mut self, rebuild: &mut Rebuild, id: &str) -> Built<()> {
        let commit = rebuild.commit(id)?.clone();
        let parents = remaining(rebuild, &commit.parents)?;
        let old = rebuild.view.entries_below(&commit.tree, self.path)?;
        // The commit does not touch the file any more, so it has what came before
        let new = match parents.as_slice() {
            [] => Entries::new(),
            [only] => self.entries(rebuild, Some(only))?,
            several => self.merged(rebuild, id, several)?,
        };
        let tree = if old == new {
            commit.tree.clone()
        } else {
            let paths: HashSet<&Raw> = old.keys().chain(new.keys()).collect();
            let changes: Vec<(Raw, Option<Entry>)> = paths
                .into_iter()
                .map(|path| (path.clone(), new.get(path).cloned()))
                .collect();
            match rebuild.with_entries(&commit.tree, &changes)? {
                Ok(tree) => tree,
                Err(others) => return Err(Obstacle::OtherResult(texts(&others)).into()),
            }
        };
        self.removed.extend(
            old.values()
                .filter(|entry| !new.values().any(|kept| kept.oid == entry.oid))
                .map(|entry| entry.oid.clone()),
        );
        if parents.len() < 2 {
            let onto = rebuild.tree(parents.first())?;
            let before = rebuild.tree(commit.parents.first())?;
            let merged = commit.parents.len() > 1;
            // One that was empty on purpose stays
            if tree == onto && (merged || commit.tree != before) {
                rebuild.becomes(id, parents.into_iter().next());
                self.dropped.push(id.to_owned());
                return Ok(());
            }
        }
        let now = rebuild.write(id, &tree, &parents, None, true)?;
        self.known.insert(now.clone(), new);
        rebuild.becomes(id, Some(now));
        Ok(())
    }

    /// What a merge has in place of the file. The sides only differ where the remote has versions of it.
    fn merged(&mut self, rebuild: &mut Rebuild, id: &str, parents: &[Oid]) -> Built<Entries> {
        let mut sides = vec![];
        for parent in parents {
            sides.push(self.entries(rebuild, Some(parent))?);
        }
        if sides.iter().all(|side| *side == sides[0]) {
            return Ok(sides.swap_remove(0));
        }
        let refuse = |rebuild: &Rebuild, files: Vec<Raw>| -> Built<Entries> {
            Err(Obstacle::MergeAgain {
                commit: rebuild.view.title(id)?,
                files: texts(&files),
            }
            .into())
        };
        let [ours, theirs] = &sides[..] else {
            return refuse(rebuild, vec![self.path.clone()]);
        };
        let base = rebuild
            .view
            .git()
            .args(["merge-base", parents[0].as_str(), parents[1].as_str()])
            .output()?;
        let base = (base.code == 0).then(|| base.line());
        let (ours, theirs) = (ours.clone(), theirs.clone());
        let base = self.entries(rebuild, base.as_ref())?;
        let paths: HashSet<&Raw> = ours.keys().chain(theirs.keys()).collect();
        let mut merged = Entries::new();
        for path in paths {
            let (own, other) = (ours.get(path), theirs.get(path));
            let result = if own == other || other == base.get(path) {
                own
            } else if own == base.get(path) {
                other
            } else {
                return refuse(rebuild, vec![path.clone()]);
            };
            if let Some(entry) = result {
                merged.insert(path.clone(), entry.clone());
            }
        }
        Ok(merged)
    }
}

/// The new versions of the parents, without those that nothing is left of: a side that only had the file in question
/// ends where the other one began.
fn remaining(rebuild: &Rebuild, old: &[Oid]) -> Result<Vec<Oid>> {
    let now: Vec<Option<Oid>> = old.iter().map(|parent| rebuild.now(parent)).collect();
    let mut kept: Vec<Oid> = vec![];
    for (ix, parent) in now.iter().enumerate() {
        let Some(parent) = parent else {
            continue;
        };
        let mut covered = kept.contains(parent);
        for (other_ix, other) in now.iter().enumerate() {
            let Some(other) = other.as_ref().filter(|other| other_ix != ix && *other != parent) else {
                continue;
            };
            covered |= rebuild.view.is_ancestor(parent, other)?
                && !rebuild.view.is_ancestor(&old[ix], &old[other_ix])?;
        }
        if !covered {
            kept.push(parent.clone());
        }
    }
    Ok(kept)
}
