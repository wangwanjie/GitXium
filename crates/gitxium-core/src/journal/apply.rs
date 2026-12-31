//! Moves the repository to an earlier state.
//!
//! Undo reverts only what the operation itself changed, so edits made afterwards survive. When something the
//! operation changed was changed again, undo refuses instead of overwriting newer work. Restoring a snapshot goes back
//! to the exact state.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};

use super::{
    raw::{Blockers, Raw, nul_joined, nul_split},
    shadow::{self, Shadow},
    state::{self, Captured, Special, Stashed, State},
    trash,
};
use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
    runner::Git,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// Revert one operation.
    Undo,
    /// Go back to a complete snapshot.
    Restore,
}

/// `(mode, object)` of a tree entry.
pub(super) type Entry = (String, Oid);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum IndexValue {
    Normal(Entry),
    Special(Special),
}

/// `None` removes the item.
pub(super) type Changes<K, V> = BTreeMap<K, Option<V>>;

#[derive(Debug)]
pub(super) struct Plan {
    pub(super) index: Changes<Raw, IndexValue>,
    flags: BTreeMap<Raw, String>,
    pub(super) worktree: Option<WorktreePlan>,
    pub(super) refs: Changes<String, String>,
    pub(super) current_refs: BTreeMap<String, String>,
    pub(super) head: Option<String>,
    stashes: Option<(Vec<Stashed>, Vec<Stashed>)>,
    ongoing: Option<BTreeMap<String, Raw>>,
    sparse: Option<BTreeMap<String, Raw>>,
    config: Option<ConfigPlan>,
    pub(super) linked: Changes<String, String>,
    pub(super) current_linked: BTreeMap<String, String>,
    tags_from: Oid,
    /// Branches that stay where they are, because another worktree has them checked out.
    pub(super) kept: Vec<String>,
}

impl Plan {
    /// Whether stashes, settings or an unfinished operation change as well.
    pub(super) fn has_other_changes(&self) -> bool {
        self.stashes.is_some() || self.ongoing.is_some() || self.sparse.is_some() || self.config.is_some()
    }

    /// Everything besides files and branches, for telling whether two plans do the same.
    pub(super) fn other_changes(&self) -> String {
        format!(
            "{:?}",
            (
                &self.flags,
                &self.stashes,
                &self.ongoing,
                &self.sparse,
                &self.config
            )
        )
    }
}

#[derive(Debug)]
pub(super) struct WorktreePlan {
    pub(super) from: Oid,
    pub(super) to: Oid,
    /// See `Captured`.
    overrides: Vec<String>,
}

#[derive(Debug)]
enum ConfigPlan {
    Replace(String),
    Keys(Changes<String, Vec<String>>),
}

/// Changes that turn `after` back into `before`, applied on top of `current`.
/// Fails with the keys that no longer hold their `after` value.
fn three_way<K: Ord + Clone, V: Clone + PartialEq>(
    before: &BTreeMap<K, V>,
    after: &BTreeMap<K, V>,
    current: &BTreeMap<K, V>,
) -> std::result::Result<Changes<K, V>, Vec<K>> {
    let keys: BTreeSet<&K> = before.keys().chain(after.keys()).collect();
    let mut changes = Changes::new();
    let mut conflicts = vec![];
    for key in keys {
        let (old, new, now) = (before.get(key), after.get(key), current.get(key));
        if old == new || now == old {
            continue;
        }
        if now == new {
            changes.insert(key.clone(), old.cloned());
        } else {
            conflicts.push(key.clone());
        }
    }
    if conflicts.is_empty() {
        Ok(changes)
    } else {
        Err(conflicts)
    }
}

fn changed_since(names: impl IntoIterator<Item = String>) -> GitError {
    let names: Vec<String> = names.into_iter().collect();
    let shown = names.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    let more = names.len().saturating_sub(5);
    let suffix = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    GitError::new(
        ErrorCode::ConfirmationRequired,
        format!("changed again after this operation: {shown}{suffix}"),
    )
    .with_hint("Undo would overwrite newer work. Restore the snapshot of this operation to go back anyway.")
}

pub(super) type Delta = BTreeMap<Raw, (Option<Entry>, Option<Entry>)>;

pub(super) fn tree_delta(repo: &Repository, from: &str, to: &str) -> Result<Delta> {
    let mut delta = Delta::new();
    if from == to {
        return Ok(delta);
    }
    let output = repo
        .git()
        .args(["diff-tree", "-r", "-z", "--raw", "--no-abbrev", "--no-renames"])
        .args([from, to])
        .run()?;
    let mut records = output.stdout.split(|byte| *byte == 0);
    while let (Some(head), Some(path)) = (records.next(), records.next()) {
        let head = String::from_utf8_lossy(head);
        let fields: Vec<&str> = head.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old, new, _] = fields[..] else {
            continue;
        };
        let entry = |mode: &str, oid: &str| (mode != "000000").then(|| (mode.to_owned(), oid.to_owned()));
        delta.insert(path.into(), (entry(old_mode, old), entry(new_mode, new)));
    }
    Ok(delta)
}

/// Values of every path that differs between `before` and `after`, for all three trees.
fn tree_values(
    repo: &Repository,
    before: &str,
    after: &str,
    current: &str,
) -> Result<[BTreeMap<Raw, Entry>; 3]> {
    let changed = tree_delta(repo, before, after)?;
    let later = tree_delta(repo, after, current)?;
    let mut values = [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()];
    for (path, (old, new)) in changed {
        let now = match later.get(&path) {
            Some((_, now)) => now.clone(),
            None => new.clone(),
        };
        for (map, value) in values.iter_mut().zip([old, new, now]) {
            if let Some(value) = value {
                map.insert(path.clone(), value);
            }
        }
    }
    Ok(values)
}

/// Works out all changes and refuses early, before anything is touched.
pub(super) fn plan(
    repo: &Repository,
    before: &super::state::Snapshot,
    after: &State,
    captured: &Captured,
    mode: Mode,
) -> Result<Plan> {
    let current = &captured.state;
    let target = &before.state;
    let mut conflicts: Vec<String> = vec![];

    let worktrees = [&target.worktree, &after.worktree, &current.worktree];
    // Without anything unsaved both are the same trees
    let mut compared = None;

    let mut index = Changes::new();
    let mut flags = BTreeMap::new();
    if let (Some(old), Some(new), Some(now)) = (&target.index, &after.index, &current.index) {
        let trees = tree_values(repo, &old.tree, &new.tree, &now.tree)?;
        if worktrees
            == [&old.tree, &new.tree, &now.tree]
                .map(|tree| Some(tree.clone()))
                .each_ref()
        {
            compared = Some(trees.clone());
        }
        let mut values = trees.map(|tree| {
            tree.into_iter()
                .map(|(path, entry)| (path, IndexValue::Normal(entry)))
                .collect::<BTreeMap<_, _>>()
        });
        for (map, special) in values.iter_mut().zip([&old.special, &new.special, &now.special]) {
            for (path, value) in special {
                map.insert(path.clone(), IndexValue::Special(value.clone()));
            }
        }
        match three_way(&values[0], &values[1], &values[2]) {
            Ok(changes) => index = changes,
            Err(paths) => conflicts.extend(paths.iter().map(Raw::text)),
        }
        if let Ok(changes) = three_way(&old.flags, &new.flags, &now.flags) {
            for (path, flag) in changes {
                flags.insert(path, flag.unwrap_or_default());
            }
        }
        // Rewritten entries lose their flags
        for path in index.keys() {
            if let Some(flag) = old.flags.get(path) {
                flags.insert(path.clone(), flag.clone());
            }
        }
    }

    let mut files = Changes::new();
    if let (Some(old), Some(new), Some(now)) = (&target.worktree, &after.worktree, &current.worktree) {
        let [old, new, now] = match compared {
            Some(values) => values,
            None => tree_values(repo, old, new, now)?,
        };
        match three_way(&old, &new, &now) {
            Ok(changes) => files = changes,
            Err(paths) => conflicts.extend(paths.iter().map(Raw::text)),
        }
    }

    let mut refs = Changes::new();
    match three_way(
        &target.refs,
        &settled(&after.refs, &target.refs, &current.refs),
        &current.refs,
    ) {
        Ok(changes) => refs = without_clashes(changes, &current.refs),
        Err(names) => conflicts.extend(names),
    }
    let mut linked = Changes::new();
    if mode == Mode::Undo {
        match three_way(&target.linked, &after.linked, &current.linked) {
            Ok(changes) => linked = changes,
            Err(names) => conflicts.extend(names),
        }
    }
    let mut single = |name: &str, untouched: bool, now_is_old: bool, now_is_new: bool| {
        // The value differs across the operation and must be put back
        if untouched || now_is_old {
            return false;
        }
        if !now_is_new {
            conflicts.push(name.to_owned());
        }
        now_is_new
    };
    let head = single(
        "HEAD",
        target.head == after.head,
        current.head == target.head,
        current.head == after.head,
    )
    .then(|| target.head.clone());
    let stashes = single(
        "stash",
        target.stashes == after.stashes,
        current.stashes == target.stashes,
        current.stashes == after.stashes,
    )
    .then(|| (current.stashes.clone(), target.stashes.clone()));
    let ongoing = single(
        "unfinished operation",
        target.ongoing == after.ongoing,
        current.ongoing == target.ongoing,
        current.ongoing == after.ongoing,
    )
    .then(|| target.ongoing.clone());
    // Older snapshots do not know, which must not be taken for "everything is checked out"
    let sparse = match (&target.sparse, &after.sparse, &current.sparse) {
        (Some(old), Some(new), Some(now)) => {
            single("sparse checkout", old == new, now == old, now == new).then(|| old.clone())
        }
        _ => None,
    };
    let config = match plan_config(repo, target, after, current, mode)? {
        Ok(config) => config,
        Err(keys) => {
            conflicts.extend(keys);
            None
        }
    };
    if !conflicts.is_empty() {
        return Err(changed_since(conflicts));
    }

    let kept = protect_other_worktrees(repo, current, &linked, &mut refs, head.as_deref(), mode)?;
    check_trash(repo, &linked, &current.linked)?;
    let worktree = plan_worktree(repo, captured, files, mode)?;
    Ok(Plan {
        index,
        flags,
        worktree,
        refs,
        current_refs: current.refs.clone(),
        head,
        stashes,
        ongoing,
        sparse,
        config,
        linked,
        current_linked: current.linked.clone(),
        tags_from: before.commit.clone(),
        kept,
    })
}

const REMOTE: &str = "refs/remotes/";

/// `after`, except that remote-tracking refs which moved on since then count as never touched. They only note what the
/// remote had when it was last asked, so the newer note stays and is no reason to refuse.
fn settled(
    after: &BTreeMap<String, String>,
    before: &BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut settled = after.clone();
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for name in names {
        if name.starts_with(REMOTE) && current.get(name) != after.get(name) {
            match before.get(name) {
                Some(value) => settled.insert(name.clone(), value.clone()),
                None => settled.remove(name),
            };
        }
    }
    settled
}

/// Leaves out remote-tracking refs that cannot come back, because a newer one such as `a/b` is in the way of `a`.
fn without_clashes(
    mut changes: Changes<String, String>,
    current: &BTreeMap<String, String>,
) -> Changes<String, String> {
    let stays = |name: &str| current.contains_key(name) && !matches!(changes.get(name), Some(None));
    let clashing: Vec<String> = changes
        .iter()
        .filter(|(name, value)| value.is_some() && name.starts_with(REMOTE) && !current.contains_key(*name))
        .map(|(name, _)| name)
        .filter(|name| {
            let folder = format!("{name}/");
            let mut below = current
                .range(folder.clone()..)
                .take_while(|(other, _)| other.starts_with(&folder));
            name.match_indices('/').any(|(end, _)| stays(&name[..end]))
                || below.any(|(other, _)| stays(other))
        })
        .cloned()
        .collect();
    changes.retain(|name, _| !clashing.contains(name));
    changes
}

/// Branches checked out in other worktrees stay put: moving them would corrupt the view someone else is working in.
/// Returns the ones a restore leaves alone for that reason.
fn protect_other_worktrees(
    repo: &Repository,
    current: &State,
    linked: &Changes<String, String>,
    refs: &mut Changes<String, String>,
    head: Option<&str>,
    mode: Mode,
) -> Result<Vec<String>> {
    let mut kept = vec![];
    let mut heads: Vec<PathBuf> = current
        .linked
        .keys()
        .filter(|name| !matches!(linked.get(*name), Some(None)))
        .map(|name| repo.common_dir().join("worktrees").join(name))
        .collect();
    heads.push(repo.common_dir().to_owned());
    for dir in heads {
        if dir == repo.git_dir() || (dir == repo.common_dir() && repo.is_bare()) {
            continue;
        }
        let Ok(text) = fs::read_to_string(dir.join("HEAD")) else {
            continue;
        };
        let text = text.trim();
        let Some(name) = text.strip_prefix("ref: ") else {
            continue;
        };
        let busy = || {
            GitError::new(
                ErrorCode::ConfirmationRequired,
                format!("{name} is checked out in another worktree"),
            )
            .with_hint("Switch that worktree to another branch first, then retry.")
        };
        if head == Some(text) {
            return Err(busy());
        }
        if refs.contains_key(name) {
            if mode == Mode::Undo {
                return Err(busy());
            }
            refs.remove(name);
            kept.push(name.to_owned());
        }
    }
    Ok(kept)
}

fn check_trash(
    repo: &Repository,
    linked: &Changes<String, String>,
    current: &BTreeMap<String, String>,
) -> Result<()> {
    for (name, path) in linked {
        let Some(path) = path else {
            continue;
        };
        if current.contains_key(name) && !Path::new(path).exists() {
            // It was moved and only has to go back
            continue;
        }
        if !trash::has(repo, name) {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("the files of the removed worktree {path} are no longer available"),
            )
            .with_hint(
                "Only the most recently removed worktrees are kept. Its commits and branch still exist.",
            ));
        }
        if current.contains_key(name) || Path::new(path).exists() {
            return Err(
                GitError::new(ErrorCode::AlreadyExists, format!("{path} already exists"))
                    .with_hint("Move the folder away, then retry."),
            );
        }
    }
    Ok(())
}

fn plan_worktree(
    repo: &Repository,
    captured: &Captured,
    mut files: Changes<Raw, Entry>,
    mode: Mode,
) -> Result<Option<WorktreePlan>> {
    let current = &captured.state;
    // Submodule checkouts are independent repositories
    files.retain(|_, value| value.as_ref().is_none_or(|(mode, _)| mode != "160000"));
    let Some(from) = current.worktree.clone().filter(|_| !files.is_empty()) else {
        return Ok(None);
    };
    let shadow = Shadow::with(repo, captured.overrides.clone());
    let mut to = target_tree(&shadow, &files)?;
    let kept = ignored_in_target(repo, &shadow, current, &files, &to, mode)?;
    if !kept.is_empty() {
        files.retain(|path, _| !kept.contains(path));
        to = target_tree(&shadow, &files)?;
    }
    let from = clear_way(repo, &shadow, current, &files, from, &to)?;
    Ok(Some(WorktreePlan {
        from,
        to,
        overrides: shadow.overrides,
    }))
}

/// The current worktree tree with the changes applied, built in a scratch index.
fn target_tree(shadow: &Shadow, files: &Changes<Raw, Entry>) -> Result<Oid> {
    let scratch = shadow.dir.join("target-index");
    fs::copy(shadow.index(), &scratch)?;
    let zero = "0".repeat(shadow.hash_len() * 2);
    let mut lines = vec![];
    for path in files
        .iter()
        .filter(|(_, value)| value.is_none())
        .map(|(path, _)| path)
    {
        index_line(&mut lines, "0", &zero, 0, path);
    }
    for (path, value) in files {
        if let Some((mode, oid)) = value {
            index_line(&mut lines, mode, oid, 0, path);
        }
    }
    let git = || shadow.git().env("GIT_INDEX_FILE", &scratch);
    git()
        .args(["update-index", "--add", "--replace", "-z", "--index-info"])
        .stdin(lines)
        .run()?;
    Ok(git().arg("write-tree").run()?.line())
}

fn index_line(lines: &mut Vec<u8>, mode: &str, oid: &str, stage: u8, path: &Raw) {
    lines.extend_from_slice(format!("{mode} {oid} {stage}\t").as_bytes());
    lines.extend_from_slice(&path.0);
    lines.push(0);
}

/// Files about to be deleted that the target's ignore rules cover. The target snapshot says nothing about ignored
/// files, so their absence does not mean they did not exist; deleting them could wipe `node_modules` or `.env`.
fn ignored_in_target(
    repo: &Repository,
    shadow: &Shadow,
    current: &State,
    files: &Changes<Raw, Entry>,
    tree: &str,
    mode: Mode,
) -> Result<HashSet<Raw>> {
    let is_rule = |path: &Raw| path.0 == b".gitignore" || path.0.ends_with(b"/.gitignore");
    let mut doomed: Vec<&Raw> = files
        .iter()
        .filter(|(_, value)| value.is_none())
        .map(|(path, _)| path)
        .collect();
    if doomed.is_empty() || (mode == Mode::Undo && !files.keys().any(is_rule)) {
        return Ok(HashSet::new());
    }
    if let (Mode::Undo, Some(index), Some(worktree)) = (mode, &current.index, &current.worktree) {
        // A file the operation itself brought in as tracked is safe to delete, whatever the rules say
        let delta = tree_delta(repo, &index.tree, worktree)?;
        doomed.retain(|path| matches!(delta.get(path), Some((None, Some(_)))));
    }
    let listing = repo
        .git()
        .args(["ls-tree", "-r", "-z", "--name-only", tree])
        .run()?;
    let rules = tempdir(shadow, "rules")?;
    for path in nul_split(&listing.stdout).filter(is_rule) {
        let mut spec = format!("{tree}:").into_bytes();
        spec.extend_from_slice(&path.0);
        let data = repo
            .git()
            .args(["cat-file", "blob"])
            .arg(Raw(spec).under(Path::new("")))
            .run()?
            .stdout;
        let target = path.under(&rules);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, data)?;
    }
    let output = Git::at(&rules)
        .env("GIT_DIR", &shadow.dir)
        .env("GIT_WORK_TREE", &rules)
        .args(["check-ignore", "--no-index", "-z", "--stdin"])
        .stdin(nul_joined(doomed))
        .output()?;
    fs::remove_dir_all(&rules)?;
    if output.code > 1 {
        return Err(GitError::from_output(
            "git check-ignore",
            &String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(nul_split(&output.stdout).collect())
}

fn tempdir(shadow: &Shadow, name: &str) -> Result<PathBuf> {
    let dir = shadow.dir.join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Makes sure no file outside the snapshot (ignored, too large, or in a nested repository) would be overwritten.
/// Returns the tree to start from.
fn clear_way(
    repo: &Repository,
    shadow: &Shadow,
    current: &State,
    files: &Changes<Raw, Entry>,
    from: Oid,
    to: &str,
) -> Result<Oid> {
    let present = tree_delta(repo, &from, to)?;
    let removed_lower: HashSet<String> = present
        .iter()
        .filter(|(_, (_, new))| new.is_none())
        .map(|(path, _)| path.text().to_lowercase())
        .collect();
    let mut same = vec![];
    let mut blocked: Vec<Raw> = vec![];
    let mut blockers = Blockers::new(repo.root());
    for (path, value) in files {
        let added = matches!(present.get(path), Some((None, Some(_))));
        if value.is_none() || !added {
            continue;
        }
        if removed_lower.contains(&path.text().to_lowercase()) {
            // Only the letter case changes; on case-insensitive disks this is the same file
            continue;
        }
        // A parent that is a file outside the snapshot would be replaced by a folder
        if let Some(parent) = blockers.of(path) {
            if !matches!(present.get(&parent), Some((Some(_), None))) {
                blocked.push(parent);
            }
            // Whatever the disk shows here is behind a link, and not in the way
            continue;
        }
        match fs::symlink_metadata(path.under(repo.root())) {
            Ok(metadata) if metadata.is_dir() => {
                collect_foreign(&path.under(repo.root()), path, &present, &mut blocked)?;
            }
            Ok(_) => same.push(path.clone()),
            Err(_) => {}
        }
    }
    let (large, same): (Vec<_>, Vec<_>) = same.into_iter().partition(|path| {
        current.omitted.contains_key(path) || shadow::unsaveable(&path.under(repo.root())).is_some()
    });
    blocked.extend(large);
    let mut start = from;
    if blocked.is_empty() && !same.is_empty() {
        // An ignored file with exactly the wanted content is not in the way
        shadow.add(&same)?;
        start = shadow.git().arg("write-tree").run()?.line();
        let rest = tree_delta(repo, &start, to)?;
        blocked.extend(same.iter().filter(|path| rest.contains_key(path)).cloned());
        if !blocked.is_empty() {
            shadow
                .git()
                .args(["update-index", "--force-remove", "-z", "--stdin"])
                .stdin(nul_joined(&same))
                .run()?;
        }
    }
    if blocked.is_empty() {
        return Ok(start);
    }
    let names: Vec<String> = blocked.iter().take(5).map(Raw::text).collect();
    Err(GitError::new(
        ErrorCode::ConfirmationRequired,
        format!("files outside the snapshot are in the way: {}", names.join(", ")),
    )
    .with_hint("Ignored or very large files are never overwritten. Move them away, then retry."))
}

/// Collects files below `dir` that the restore does not know about.
fn collect_foreign(dir: &Path, name: &Raw, present: &Delta, blocked: &mut Vec<Raw>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let mut child = name.0.clone();
        child.push(b'/');
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            child.extend_from_slice(entry.file_name().as_bytes());
        }
        #[cfg(not(unix))]
        {
            child.extend_from_slice(entry.file_name().to_string_lossy().as_bytes());
        }
        let child = Raw(child);
        if entry.file_type()?.is_dir() {
            collect_foreign(&entry.path(), &child, present, blocked)?;
        } else if !matches!(present.get(&child), Some((Some(_), None))) {
            blocked.push(child);
            return Ok(());
        }
    }
    Ok(())
}

pub(super) fn apply(repo: &Repository, plan: &Plan) -> Result<()> {
    if let Some(worktree) = &plan.worktree {
        Shadow::with(repo, worktree.overrides.clone())
            .git()
            .args(["read-tree", "-m", "-u", &worktree.from, &worktree.to])
            .run()?;
    }
    for (name, path) in &plan.linked {
        if path.is_none() {
            let path = plan
                .current_linked
                .get(name)
                .map(PathBuf::from)
                .unwrap_or_default();
            trash::put(repo, name, &path)?;
        }
    }
    apply_refs(repo, plan)?;
    if let Some(head) = &plan.head {
        let git = repo.git().writes();
        match head.strip_prefix("ref: ") {
            Some(name) => git.args(["symbolic-ref", "-m", "gitxium: restore", "HEAD", name]),
            None => git.args(["update-ref", "--no-deref", "-m", "gitxium: restore", "HEAD", head]),
        }
        .run()?;
    }
    if let Some((from, to)) = &plan.stashes {
        apply_stashes(repo, from, to)?;
    }
    if let Some(ongoing) = &plan.ongoing {
        state::write_ongoing(repo, ongoing)?;
    }
    if let Some(sparse) = &plan.sparse {
        state::write_sparse(repo, sparse)?;
    }
    if let Some(config) = &plan.config {
        apply_config(repo, config)?;
    }
    for (name, path) in &plan.linked {
        let Some(path) = path else {
            continue;
        };
        if let Some(now) = plan.current_linked.get(name) {
            repo.git()
                .writes()
                .args(["worktree", "move", "--", now, path])
                .run()?;
        } else {
            trash::take(repo, name, Path::new(path))?;
        }
    }
    apply_index(repo, plan)
}

fn apply_index(repo: &Repository, plan: &Plan) -> Result<()> {
    if plan.index.is_empty() && plan.flags.is_empty() {
        return Ok(());
    }
    let git = || repo.git().writes();
    let zero = "0".repeat(plan.tags_from.len());
    let mut lines = vec![];
    let mut intents = vec![];
    // Removals come first so a file can take the place of a folder
    for path in plan.index.keys() {
        index_line(&mut lines, "0", &zero, 0, path);
    }
    for (path, value) in &plan.index {
        match value {
            Some(IndexValue::Normal((mode, oid))) => index_line(&mut lines, mode, oid, 0, path),
            Some(IndexValue::Special(Special::Unmerged(stages))) => {
                for (mode, oid, stage) in stages {
                    index_line(&mut lines, mode, oid, *stage, path);
                }
            }
            Some(IndexValue::Special(Special::IntentToAdd)) => intents.push(path),
            None => {}
        }
    }
    if !lines.is_empty() {
        git()
            .args(["update-index", "--add", "--replace", "-z", "--index-info"])
            .stdin(lines)
            .run()?;
    }
    if !intents.is_empty() {
        // `add -N` needs a file to look at; empty stand-ins avoid depending on the worktree
        let shadow = Shadow::open(repo)?;
        let dir = tempdir(&shadow, "intents")?;
        for path in &intents {
            let file = path.under(&dir);
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(file, "")?;
        }
        Git::at(&dir)
            .writes()
            .env("GIT_DIR", repo.git_dir())
            .env("GIT_WORK_TREE", &dir)
            .args(["--literal-pathspecs", "add", "-N", "-f"])
            .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
            .stdin(nul_joined(intents.iter().copied()))
            .run()?;
        fs::remove_dir_all(dir)?;
    }
    for (option, wanted) in [("--assume-unchanged", 'a'), ("--skip-worktree", 's')] {
        let (on, off): (Vec<_>, Vec<_>) = plan.flags.iter().partition(|(_, flags)| flags.contains(wanted));
        for (option, paths) in [(option.to_owned(), on), (option.replacen("--", "--no-", 1), off)] {
            // Paths leaving the index have no flags to change, and conflicted ones cannot have any
            let has_none = |path: &Raw| {
                matches!(
                    plan.index.get(path),
                    Some(None | Some(IndexValue::Special(Special::Unmerged(_))))
                )
            };
            let paths: Vec<&Raw> = paths
                .into_iter()
                .map(|(path, _)| path)
                .filter(|path| !has_none(path))
                .collect();
            if !paths.is_empty() {
                git()
                    .args(["update-index", &option, "-z", "--stdin"])
                    .stdin(nul_joined(paths))
                    .run()?;
            }
        }
    }
    // Exits with 1 when files differ, which is expected
    git().args(["update-index", "-q", "--refresh"]).output()?;
    Ok(())
}

fn apply_refs(repo: &Repository, plan: &Plan) -> Result<()> {
    if plan.refs.is_empty() {
        return Ok(());
    }
    restore_tags(repo, plan)?;
    let symbolic = |value: Option<&String>| value.is_some_and(|value| value.starts_with("ref: "));
    let zero = "0".repeat(plan.tags_from.len());
    let mut deletes = vec![];
    let mut updates = vec![];
    let mut links = vec![];
    for (name, value) in &plan.refs {
        let now = plan.current_refs.get(name);
        if symbolic(now) || symbolic(value.as_ref()) {
            links.push((name, now, value));
            continue;
        }
        let old = now.unwrap_or(&zero);
        match value {
            Some(new) => updates.extend_from_slice(format!("update {name}\0{new}\0{old}\0").as_bytes()),
            None => deletes.extend_from_slice(format!("delete {name}\0{old}\0").as_bytes()),
        }
    }
    let run = |lines: Vec<u8>| {
        repo.git()
            .writes()
            .args([
                "update-ref",
                "--no-deref",
                "-m",
                "gitxium: restore",
                "-z",
                "--stdin",
            ])
            .stdin(lines)
            .run()
    };
    let removed: Vec<&String> = plan
        .refs
        .iter()
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| name)
        .collect();
    let nested = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'));
    let collides = plan
        .refs
        .iter()
        .filter(|(_, value)| value.is_some())
        .any(|(name, _)| removed.iter().any(|old| nested(name, old) || nested(old, name)));
    if collides {
        // `a` and `a/b` cannot swap places within one transaction
        run(deletes)?;
        run(updates)?;
    } else {
        deletes.extend(updates);
        if !deletes.is_empty() {
            run(deletes)?;
        }
    }
    for (name, now, value) in links {
        let git = || repo.git().writes();
        if symbolic(now) {
            git().args(["symbolic-ref", "--delete", name]).run()?;
        } else if now.is_some() {
            git().args(["update-ref", "--no-deref", "-d", name]).run()?;
        }
        if let Some(value) = value {
            match value.strip_prefix("ref: ") {
                Some(target) => git().args(["symbolic-ref", name, target]).run()?,
                None => git().args(["update-ref", "--no-deref", name, value]).run()?,
            };
        }
    }
    Ok(())
}

/// Writes annotated tag objects again, in case git already collected them.
fn restore_tags(repo: &Repository, plan: &Plan) -> Result<()> {
    if !plan
        .refs
        .iter()
        .any(|(name, value)| name.starts_with("refs/tags/") && value.is_some())
    {
        return Ok(());
    }
    let tags = state::load_tags(repo, &plan.tags_from)?;
    let mut pending: Vec<&Oid> = plan.refs.values().flatten().collect();
    while let Some(oid) = pending.pop() {
        let Some(content) = tags.get(oid) else {
            continue;
        };
        repo.git()
            .writes()
            .args(["hash-object", "-t", "tag", "-w", "--literally", "--stdin"])
            .stdin(content.0.clone())
            .run()?;
        let text = content.text();
        let nested = text.lines().next().and_then(|line| line.strip_prefix("object "));
        if let Some((oid, _)) = nested.and_then(|oid| tags.get_key_value(oid)) {
            pending.push(oid);
        }
    }
    Ok(())
}

/// Git only offers push and drop on the stash list, so common cases stay minimal and the rest is rebuilt.
fn apply_stashes(repo: &Repository, from: &[Stashed], to: &[Stashed]) -> Result<()> {
    let git = || repo.git().writes();
    let common = from
        .iter()
        .rev()
        .zip(to.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        if !from.is_empty() {
            git().args(["stash", "clear"]).run()?;
        }
    } else {
        for _ in common..from.len() {
            git().args(["stash", "drop", "-q", "stash@{0}"]).run()?;
        }
    }
    for stash in to[..to.len() - common].iter().rev() {
        git()
            .args(["stash", "store", "-q", "-m", &stash.message, &stash.id])
            .run()?;
    }
    Ok(())
}

type Keys = BTreeMap<String, Vec<String>>;

fn config_path(repo: &Repository, name: &str) -> PathBuf {
    repo.common_dir().join("gitxium").join("config").join(name)
}

fn read_keys(repo: &Repository, name: &str) -> Result<Keys> {
    let output = repo
        .git()
        .args(["config", "--file"])
        .arg(config_path(repo, name))
        .args(["-z", "--list"])
        .run()?
        .text();
    let mut keys = Keys::new();
    for record in output.split('\0').filter(|record| !record.is_empty()) {
        // A key without `=` means true
        let (key, value) = record.split_once('\n').unwrap_or((record, "true"));
        keys.entry(key.to_owned()).or_default().push(value.to_owned());
    }
    Ok(keys)
}

#[allow(clippy::type_complexity)]
fn plan_config(
    repo: &Repository,
    target: &State,
    after: &State,
    current: &State,
    mode: Mode,
) -> Result<std::result::Result<Option<ConfigPlan>, Vec<String>>> {
    if target.config == after.config || target.config == current.config {
        return Ok(Ok(None));
    }
    if mode == Mode::Undo && current.config == after.config {
        return Ok(Ok(Some(ConfigPlan::Replace(target.config.clone()))));
    }
    let old = read_keys(repo, &target.config)?;
    let new = read_keys(repo, &after.config)?;
    let now = read_keys(repo, &current.config)?;
    Ok(three_way(&old, &new, &now).map(|mut changes| {
        if mode == Mode::Restore {
            // Going back in time must not revert the user's identity or tool settings
            changes.retain(|key, _| key.starts_with("branch.") || key.starts_with("remote."));
        }
        (!changes.is_empty()).then_some(ConfigPlan::Keys(changes))
    }))
}

fn apply_config(repo: &Repository, plan: &ConfigPlan) -> Result<()> {
    let path = repo.common_dir().join("config");
    match plan {
        ConfigPlan::Replace(name) => {
            let content = fs::read(config_path(repo, name))
                .map_err(|_| GitError::new(ErrorCode::NotFound, "the configuration backup is missing"))?;
            // Same protocol as git: whoever creates the lock file may write
            let lock = repo.common_dir().join("config.lock");
            let file = fs::File::options().write(true).create_new(true).open(&lock);
            let mut file = file.map_err(|_| {
                GitError::new(ErrorCode::Locked, "the repository configuration is locked")
                    .with_hint("Another Git process is running. Wait for it to finish and retry.")
            })?;
            std::io::Write::write_all(&mut file, &content)?;
            drop(file);
            fs::set_permissions(&lock, fs::metadata(&path)?.permissions())?;
            fs::rename(lock, path)?;
        }
        ConfigPlan::Keys(changes) => {
            let git = || repo.git().writes().args(["config", "--file"]).arg(&path);
            for (key, values) in changes {
                // Exits with 5 when the key is absent
                git().args(["--unset-all", key]).output()?;
                for value in values.iter().flatten() {
                    git().args(["--add", key, value]).run()?;
                }
            }
        }
    }
    Ok(())
}
