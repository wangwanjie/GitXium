//! Making new versions of commits without touching the worktree, the index or any branch.
//!
//! Everything is prepared in a scratch folder: trees on a scratch index, objects in a scratch store. Only when the
//! result is complete and checked does `Repository::adopt` bring it into the repository and move the branch. Git runs
//! no commit hooks on this way, and nothing is signed.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use crate::{
    commit::Author,
    error::{ErrorCode, GitError, Result},
    index::LITERAL,
    journal::{Raw, nul_joined, nul_split},
    model::Oid,
    repo::Repository,
    rewrite::CommitTitle,
    runner::Git,
};

/// Why commits cannot be rewritten in the wanted way. Found before anything changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Obstacle {
    /// This commit does not fit on the changed one before it.
    Conflict { commit: CommitTitle, files: Vec<String> },
    /// These files of the merge were combined by hand, or would have to be now.
    MergeAgain { commit: CommitTitle, files: Vec<String> },
    /// One side of the merge would have nothing of its own left.
    NothingToMerge(CommitTitle),
    /// The commit would be left without any change.
    Emptied(CommitTitle),
    /// The latest version would not come out as intended in these files.
    OtherResult(Vec<String>),
    /// This one of the new commits would contain nothing.
    EmptyPart(usize),
    /// This one of the new commits has no message.
    NoMessage(usize),
    /// In this one of the new commits, these files only work together with others.
    Together { part: usize, files: Vec<String> },
}

impl From<Obstacle> for GitError {
    fn from(obstacle: Obstacle) -> Self {
        let named = |commit: &CommitTitle| format!("{} ({})", commit.subject, &commit.id[..10]);
        let (code, message) = match &obstacle {
            Obstacle::Conflict { commit, files } => (
                ErrorCode::Conflict,
                format!("{} would conflict in {}", named(commit), files.join(", ")),
            ),
            Obstacle::MergeAgain { commit, files } => (
                ErrorCode::Conflict,
                format!(
                    "the merge {} would have to be resolved again in {}",
                    named(commit),
                    files.join(", ")
                ),
            ),
            Obstacle::NothingToMerge(commit) => (
                ErrorCode::InvalidArgument,
                format!("nothing would be left to merge in {}", named(commit)),
            ),
            Obstacle::Emptied(commit) => (
                ErrorCode::InvalidArgument,
                format!("nothing would be left of {}", named(commit)),
            ),
            Obstacle::OtherResult(files) => (
                ErrorCode::Conflict,
                format!("the latest version would differ in {}", files.join(", ")),
            ),
            Obstacle::EmptyPart(part) => (
                ErrorCode::InvalidArgument,
                format!("new commit {} would be empty", part + 1),
            ),
            Obstacle::NoMessage(part) => (
                ErrorCode::InvalidArgument,
                format!("new commit {} has no message", part + 1),
            ),
            Obstacle::Together { part, files } => (
                ErrorCode::InvalidArgument,
                format!(
                    "in new commit {}, these files only work together with others: {}",
                    part + 1,
                    files.join(", ")
                ),
            ),
        };
        Self::new(code, message).with_hint("Nothing was changed.")
    }
}

/// An obstacle is an answer to show, anything else an error to report.
#[derive(Debug)]
pub(crate) enum Halt {
    Failed(GitError),
    Blocked(Obstacle),
}

impl From<GitError> for Halt {
    fn from(error: GitError) -> Self {
        Self::Failed(error)
    }
}

impl From<Obstacle> for Halt {
    fn from(obstacle: Obstacle) -> Self {
        Self::Blocked(obstacle)
    }
}

impl From<Halt> for GitError {
    fn from(halt: Halt) -> Self {
        match halt {
            Halt::Failed(error) => error,
            Halt::Blocked(obstacle) => obstacle.into(),
        }
    }
}

pub(crate) type Built<T> = std::result::Result<T, Halt>;

/// Turns an obstacle into a normal result.
pub(crate) fn answer<T>(built: Built<T>) -> Result<std::result::Result<T, Obstacle>> {
    match built {
        Ok(value) => Ok(Ok(value)),
        Err(Halt::Blocked(obstacle)) => Ok(Err(obstacle)),
        Err(Halt::Failed(error)) => Err(error),
    }
}

/// Mode and content of a file in a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub mode: String,
    pub oid: Oid,
}

/// A path that differs between two trees.
pub(crate) struct TreeChange {
    pub path: Raw,
    pub old: Option<Entry>,
    pub new: Option<Entry>,
}

/// A commit as stored, so that whatever is not changed on purpose stays byte for byte.
#[derive(Debug, Clone)]
pub(crate) struct RawCommit {
    pub id: Oid,
    pub tree: Oid,
    pub parents: Vec<Oid>,
    author: Vec<u8>,
    committer: Vec<u8>,
    /// Name and complete text of the headers besides tree, parents, author and committer.
    extra: Vec<(Vec<u8>, Vec<u8>)>,
    message: Vec<u8>,
}

impl RawCommit {
    fn parse(id: &str, data: &[u8]) -> Result<Self> {
        let end = data.windows(2).position(|pair| pair == b"\n\n");
        let (head, message) = match end {
            Some(end) => (&data[..=end], &data[end + 2..]),
            None => (data, &[][..]),
        };
        let mut headers: Vec<(Vec<u8>, Vec<u8>)> = vec![];
        for line in head.split_inclusive(|byte| *byte == b'\n') {
            // Continuation lines start with a space
            match headers.last_mut() {
                Some((_, text)) if line.starts_with(b" ") => text.extend_from_slice(line),
                _ => {
                    let name = line.split(|byte| *byte == b' ').next().unwrap_or_default();
                    headers.push((name.to_vec(), line.to_vec()));
                }
            }
        }
        let mut commit = Self {
            id: id.to_owned(),
            tree: String::new(),
            parents: vec![],
            author: vec![],
            committer: vec![],
            extra: vec![],
            message: message.to_vec(),
        };
        let value = |text: &[u8]| {
            let text = String::from_utf8_lossy(text);
            text.split_once(' ')
                .map(|(_, value)| value.trim_end().to_owned())
                .unwrap_or_default()
        };
        for (name, text) in headers {
            match name.as_slice() {
                b"tree" => commit.tree = value(&text),
                b"parent" => commit.parents.push(value(&text)),
                b"author" => commit.author = text,
                b"committer" => commit.committer = text,
                _ => commit.extra.push((name, text)),
            }
        }
        if commit.tree.is_empty() || commit.author.is_empty() {
            return Err(GitError::invalid(format!("the commit {id} is damaged")));
        }
        Ok(commit)
    }

    pub fn is_signed(&self) -> bool {
        self.extra.iter().any(|(name, _)| name.starts_with(b"gpgsig"))
    }

    fn encoding(&self) -> bool {
        self.extra.iter().any(|(name, _)| name == b"encoding")
    }
}

impl Repository {
    /// Reads commits in the given order. Takes full IDs.
    pub(crate) fn raw_commits(&self, ids: &[Oid]) -> Result<Vec<RawCommit>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let output = self
            .git()
            .args(["cat-file", "--batch"])
            .stdin(format!("{}\n", ids.join("\n")))
            .run()?
            .stdout;
        let mut found = vec![];
        for (id, data) in ids.iter().zip(batch(&output, ids.len())?) {
            found.push(RawCommit::parse(id, data)?);
        }
        Ok(found)
    }

    /// Paths that differ between two trees or commits. Renames appear as a removal and an addition.
    pub(crate) fn tree_changes(&self, from: &str, to: &str) -> Result<Vec<TreeChange>> {
        let output = self
            .git()
            .args(["diff-tree", "-r", "-z", "--raw", "--no-renames", "--no-abbrev"])
            .args([from, to])
            .run()?;
        let mut records = nul_split(&output.stdout);
        let mut changes = vec![];
        // `:mode mode object object status`, then the path
        while let (Some(info), Some(path)) = (records.next(), records.next()) {
            let info = info.text();
            let fields: Vec<&str> = info.trim_start_matches(':').split(' ').collect();
            let [old_mode, new_mode, old, new, ..] = fields[..] else {
                return Err(GitError::invalid("unexpected diff-tree output"));
            };
            let entry = |mode: &str, oid: &str| {
                (mode != "000000").then(|| Entry {
                    mode: mode.to_owned(),
                    oid: oid.to_owned(),
                })
            };
            changes.push(TreeChange {
                path,
                old: entry(old_mode, old),
                new: entry(new_mode, new),
            });
        }
        Ok(changes)
    }

    pub(crate) fn tree_id(&self, revision: &str) -> Result<Oid> {
        Ok(self
            .git()
            .args(["rev-parse", "--verify", &format!("{revision}^{{tree}}")])
            .run()?
            .line())
    }

    /// Another worktree that has the branch checked out as well. Its files would not follow the branch.
    pub(crate) fn branch_elsewhere(&self, branch: Option<&str>) -> Result<Option<PathBuf>> {
        let Some(branch) = branch else {
            return Ok(None);
        };
        let here = crate::worktree::canonical(self.root());
        Ok(self
            .worktrees()?
            .into_iter()
            .filter(|worktree| worktree.branch.as_deref() == Some(branch))
            .map(|worktree| worktree.path)
            .find(|path| crate::worktree::canonical(path) != here))
    }

    /// Moves the branch from `old` to commits prepared in `view`, as one step in the journal. `recheck` runs under the
    /// lock, before anything is recorded.
    ///
    /// When both have the same files, neither the index nor a single file is written.
    pub(crate) fn adopt(
        &self,
        name: (&str, &str),
        view: &Repository,
        (old, new): (&str, &str),
        recheck: impl Fn(&Repository) -> Result<()> + Send + Sync + 'static,
    ) -> Result<()> {
        let same_files = view.tree_id(old)? == view.tree_id(new)?;
        self.adopt_with(name, view, (old, new), same_files, recheck)
    }

    /// What `view` has made for the commit `new`, to be unpacked in the repository; `None` when nothing is missing there.
    pub(crate) fn pack_from(&self, view: &Repository, new: &str, known: &[&str]) -> Result<Option<Vec<u8>>> {
        if self.git().args(["cat-file", "-e", new]).output()?.code == 0 {
            return Ok(None);
        }
        let without: String = known.iter().map(|commit| format!("^{commit}\n")).collect();
        let pack = view
            .git()
            .args(["pack-objects", "--revs", "--stdout", "-q"])
            .stdin(format!("{new}\n{without}"))
            .run()?;
        Ok(Some(pack.stdout))
    }

    /// With `branch_only`, the index already is what the new version contains.
    pub(crate) fn adopt_with(
        &self,
        (action, target): (&str, &str),
        view: &Repository,
        (old, new): (&str, &str),
        branch_only: bool,
        recheck: impl Fn(&Repository) -> Result<()> + Send + Sync + 'static,
    ) -> Result<()> {
        let pack = self.pack_from(view, new, &[old])?;
        self.only_if(None, recheck).mutate(action, target, |git| {
            unpack(&git, pack)?;
            if branch_only {
                // Refused by git if the branch is not at `old` any more
                git.args([
                    "update-ref",
                    "-m",
                    &format!("gitxium: {action}"),
                    "HEAD",
                    new,
                    old,
                ])
                .run()?;
                return Ok(());
            }
            self.guard_ignored_since(Some(old), new)?;
            git.args(["reset", "-q", "--keep", "--no-recurse-submodules", new])
                .run()?;
            Ok(())
        })
    }
}

/// Brings in what `pack_from` collected. Called inside `mutate`.
pub(crate) fn unpack(git: &Git, pack: Option<Vec<u8>>) -> Result<()> {
    if let Some(pack) = pack {
        git.clone().args(["unpack-objects", "-q"]).stdin(pack).run()?;
    }
    Ok(())
}

/// A line such as `author Name <email> 1700000000 +0100` for another person at the same time.
fn signed_by(line: &[u8], person: &Author) -> Result<Vec<u8>> {
    let role = line.split(|byte| *byte == b' ').next().unwrap_or_default();
    let time = line
        .iter()
        .rposition(|byte| *byte == b'>')
        .map(|end| &line[end + 1..])
        .ok_or_else(|| GitError::invalid("a commit has no usable author"))?;
    let mut new = role.to_vec();
    new.extend(format!(" {} <{}>", person.name, person.email).bytes());
    new.extend(time);
    Ok(new)
}

/// The address in such a line.
fn email_in(line: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(line);
    let (_, rest) = text.split_once('<')?;
    Some(rest.split_once('>')?.0.trim().to_lowercase())
}

/// The contents in the output of `cat-file --batch`.
fn batch(output: &[u8], count: usize) -> Result<Vec<&[u8]>> {
    let mut rest = output;
    let mut found = vec![];
    for _ in 0..count {
        let end = rest.iter().position(|byte| *byte == b'\n').unwrap_or(rest.len());
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        let size: Option<usize> = header.split(' ').nth(2).and_then(|size| size.parse().ok());
        let data = size.and_then(|size| Some((rest.get(end + 1..end + 1 + size)?, size)));
        let Some((data, size)) = data else {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("an object could not be read: {header}"),
            ));
        };
        found.push(data);
        rest = rest.get(end + size + 2..).unwrap_or_default();
    }
    Ok(found)
}

/// The result of combining two trees. Files in conflict are missing in the tree.
struct Merged {
    tree: Oid,
    conflicts: Vec<Raw>,
}

/// One round of rewriting. Keeps track of what became of each old commit.
pub(crate) struct Rebuild {
    /// The repository with a scratch index and a scratch object store.
    pub view: Repository,
    index: PathBuf,
    /// Who rewrites, and when; the same for all commits.
    committer: String,
    old: HashMap<Oid, RawCommit>,
    /// Commits whose parents are cut off here, as in a shallow clone.
    cut: HashSet<Oid>,
    /// New version of each old commit; `None` when nothing is left, not even a parent.
    map: HashMap<Oid, Option<Oid>>,
    trees: HashMap<Oid, Oid>,
    empty: Oid,
}

impl Rebuild {
    /// `commits` are all that may get a new version.
    pub fn new(repo: &Repository, commits: &[Oid]) -> Result<Self> {
        let committer = repo.git().args(["var", "GIT_COMMITTER_IDENT"]).run()?.line();
        let overlay = repo.scratch_index(true)?;
        let index = overlay.index();
        let view = repo.with_overlay(overlay);
        let mut this = Self {
            index,
            committer,
            old: HashMap::new(),
            cut: HashSet::new(),
            map: HashMap::new(),
            trees: HashMap::new(),
            empty: view.empty_tree()?,
            view,
        };
        for commit in this.view.raw_commits(commits)? {
            this.trees.insert(commit.id.clone(), commit.tree.clone());
            this.old.insert(commit.id.clone(), commit);
        }
        if repo.common_dir().join("shallow").exists() {
            let shallow = std::fs::read_to_string(repo.common_dir().join("shallow"))?;
            this.cut = shallow.lines().map(str::to_owned).collect();
        }
        Ok(this)
    }

    /// What is staged, as a tree. Only before anything else was built on the scratch index, which starts as a copy.
    pub fn staged(&self) -> Result<Oid> {
        self.write_tree()
    }

    pub fn commit(&self, id: &str) -> Result<&RawCommit> {
        self.old
            .get(id)
            .ok_or_else(|| GitError::invalid(format!("{id} is not part of the plan")))
    }

    /// Records what became of an old commit.
    pub fn becomes(&mut self, old: &str, new: Option<Oid>) {
        self.map.insert(old.to_owned(), new);
    }

    /// The present version of a commit; one that was not rewritten stands for itself.
    pub fn now(&self, old: &str) -> Option<Oid> {
        match self.map.get(old) {
            Some(new) => new.clone(),
            None => Some(old.to_owned()),
        }
    }

    /// The old commits that have another version now, or none.
    pub fn rewritten(&self) -> impl Iterator<Item = &RawCommit> {
        self.old
            .values()
            .filter(|commit| self.now(&commit.id).as_ref() != Some(&commit.id))
    }

    /// The tree of a commit, or of nothing.
    pub fn tree(&mut self, commit: Option<&Oid>) -> Result<Oid> {
        let Some(commit) = commit else {
            return Ok(self.empty.clone());
        };
        if let Some(tree) = self.trees.get(commit) {
            return Ok(tree.clone());
        }
        let tree = self.view.tree_id(commit)?;
        self.trees.insert(commit.clone(), tree.clone());
        Ok(tree)
    }

    fn title(&self, commit: &str) -> Result<CommitTitle> {
        self.view.title(commit)
    }

    /// Writes a version of `old` with other content. Without changes it stays the very same commit.
    ///
    /// Author and author date are kept. Signatures would not be valid any more. `complete` keeps unknown headers, which
    /// only one successor may have.
    pub fn write(
        &mut self,
        old: &str,
        tree: &str,
        parents: &[Oid],
        message: Option<&str>,
        complete: bool,
    ) -> Result<Oid> {
        let commit = self.commit(old)?.clone();
        if complete && message.is_none() && commit.tree == tree && commit.parents == parents {
            return Ok(commit.id);
        }
        self.refuse_cut(old)?;
        let mut data = format!("tree {tree}\n").into_bytes();
        for parent in parents {
            data.extend(format!("parent {parent}\n").bytes());
        }
        // A new message is UTF-8, and one commit has only one encoding
        let recoded = message.is_some() && commit.encoding();
        if recoded {
            let author = self
                .view
                .git()
                .args(["log", "-1", "--no-show-signature", "--encoding=UTF-8"])
                .args(["--date=raw", "--format=%an <%ae> %ad", old])
                .run()?;
            data.extend(format!("author {}\n", author.line()).bytes());
        } else {
            data.extend(&commit.author);
        }
        data.extend(format!("committer {}\n", self.committer).bytes());
        for (name, text) in &commit.extra {
            let keep = match name.as_slice() {
                b"encoding" => !recoded,
                // The signed tag that was merged belongs to a certain parent
                b"mergetag" => commit.parents == parents,
                name => complete && !name.starts_with(b"gpgsig"),
            };
            if keep {
                data.extend(text);
            }
        }
        data.push(b'\n');
        match message {
            Some(message) => {
                data.extend(message.trim_end().bytes());
                data.push(b'\n');
            }
            None => data.extend(&commit.message),
        }
        self.store(data, tree)
    }

    fn refuse_cut(&self, old: &str) -> Result<()> {
        if !self.cut.contains(old) {
            return Ok(());
        }
        Err(GitError::invalid(format!(
            "the history before {} is missing in this shallow clone",
            &old[..10]
        ))
        .with_hint("Fetch the complete history first."))
    }

    fn store(&mut self, data: Vec<u8>, tree: &str) -> Result<Oid> {
        let id = self
            .view
            .git()
            .writes()
            .args(["hash-object", "-t", "commit", "-w", "--stdin"])
            .stdin(data)
            .run()?
            .line();
        self.trees.insert(id.clone(), tree.to_owned());
        Ok(id)
    }

    /// Puts an old commit on the new version of its parents and leaves everything else as it is, both dates included.
    /// `author` replaces who wrote it, and who committed it where that was the same person.
    pub fn relabel(&mut self, id: &str, author: Option<&Author>) -> Result<()> {
        let commit = self.commit(id)?.clone();
        let parents: Vec<Oid> = commit
            .parents
            .iter()
            .filter_map(|parent| self.now(parent))
            .collect();
        if author.is_none() && parents == commit.parents {
            return Ok(());
        }
        self.refuse_cut(id)?;
        let (mut wrote, mut committed, mut message) = (
            commit.author.clone(),
            commit.committer.clone(),
            commit.message.clone(),
        );
        // One commit has only one encoding, and a name is UTF-8
        let recoded = commit.encoding() && author.is_some_and(|author| !author.name.is_ascii());
        if recoded {
            let read = |format: &str| -> Result<Vec<u8>> {
                Ok(self
                    .view
                    .git()
                    .args(["log", "-1", "--no-show-signature", "--encoding=UTF-8"])
                    .args(["--date=raw", &format!("--format={format}"), id])
                    .run()?
                    .stdout)
            };
            committed = read("committer %cn <%ce> %cd")?;
            message = read("%B")?;
            // Git ends its output with a line break of its own
            message.pop();
        }
        if let Some(author) = author {
            let before = email_in(&wrote);
            wrote = signed_by(&wrote, author)?;
            if before.is_some() && email_in(&committed) == before {
                committed = signed_by(&committed, author)?;
            }
        }
        let mut data = format!("tree {}\n", commit.tree).into_bytes();
        for parent in &parents {
            data.extend(format!("parent {parent}\n").bytes());
        }
        data.extend(wrote);
        data.extend(committed);
        for (name, text) in &commit.extra {
            let keep = match name.as_slice() {
                b"encoding" => !recoded,
                b"mergetag" => commit.parents == parents,
                name => !name.starts_with(b"gpgsig"),
            };
            if keep {
                data.extend(text);
            }
        }
        data.push(b'\n');
        data.extend(message);
        let new = self.store(data, &commit.tree)?;
        self.becomes(id, Some(new));
        Ok(())
    }

    /// Repeats the change of a commit on another tree and returns the new tree.
    pub fn repeat(&mut self, id: &str, onto: &str) -> Built<Oid> {
        let commit = self.commit(id)?.clone();
        let before = self.tree(commit.parents.first())?;
        let merged = self.apply(&before, &commit.tree, onto)?;
        if !merged.conflicts.is_empty() {
            return Err(Obstacle::Conflict {
                commit: self.title(id)?,
                files: texts(&merged.conflicts),
            }
            .into());
        }
        Ok(merged.tree)
    }

    /// Brings the change from one tree to another into a third.
    pub fn transfer(&mut self, blame: &str, from: &str, to: &str, onto: &str) -> Built<Oid> {
        let merged = self.apply(from, to, onto)?;
        if !merged.conflicts.is_empty() {
            return Err(Obstacle::Conflict {
                commit: self.title(blame)?,
                files: texts(&merged.conflicts),
            }
            .into());
        }
        Ok(merged.tree)
    }

    /// Puts an old commit on the new version of its parents, with the same change and message.
    pub fn carry(&mut self, id: &str) -> Built<()> {
        let commit = self.commit(id)?.clone();
        let parents: Vec<Option<Oid>> = commit.parents.iter().map(|parent| self.now(parent)).collect();
        if parents.len() > 1 {
            return self.carry_merge(&commit, parents);
        }
        let parents: Vec<Oid> = parents.into_iter().flatten().collect();
        let onto = self.tree(parents.first())?;
        let tree = self.repeat(id, &onto)?;
        let before = self.tree(commit.parents.first())?;
        if tree == onto && commit.tree != before {
            return Err(Obstacle::Emptied(self.title(id)?).into());
        }
        let new = self.write(id, &tree, &parents, None, true)?;
        self.becomes(id, Some(new));
        Ok(())
    }

    /// Repeats a merge with the new versions of its parents.
    ///
    /// Files that are the same on all sides keep the result somebody once settled on. For the others the automatic
    /// result is taken, but only where the old result was automatic too. Everything else would be a guess.
    fn carry_merge(&mut self, commit: &RawCommit, parents: Vec<Option<Oid>>) -> Built<()> {
        let id = commit.id.clone();
        let nothing = |this: &Self| -> Built<()> { Err(Obstacle::NothingToMerge(this.title(&id)?).into()) };
        let Some(parents) = parents.into_iter().collect::<Option<Vec<Oid>>>() else {
            return nothing(self);
        };
        if parents == commit.parents {
            return Ok(());
        }
        for (ix, own) in parents.iter().enumerate() {
            for (other_ix, other) in parents.iter().enumerate() {
                if ix != other_ix
                    && self.view.is_ancestor(own, other)?
                    && !self
                        .view
                        .is_ancestor(&commit.parents[ix], &commit.parents[other_ix])?
                {
                    return nothing(self);
                }
            }
        }
        let mut touched: HashSet<Raw> = HashSet::new();
        for (old, new) in commit.parents.iter().zip(&parents) {
            let (old, new) = (self.tree(Some(old))?, self.tree(Some(new))?);
            if old != new {
                let changes = self.view.tree_changes(&old, &new)?;
                touched.extend(changes.into_iter().map(|change| change.path));
            }
        }
        let tree = if touched.is_empty() {
            commit.tree.clone()
        } else {
            self.merge_again(commit, &parents, &touched)?
        };
        let new = self.write(&id, &tree, &parents, None, true)?;
        self.becomes(&id, Some(new));
        Ok(())
    }

    fn merge_again(&mut self, commit: &RawCommit, parents: &[Oid], touched: &HashSet<Raw>) -> Built<Oid> {
        let refuse = |this: &Self, files: Vec<Raw>| -> Built<Oid> {
            Err(Obstacle::MergeAgain {
                commit: this.title(&commit.id)?,
                files: texts(&files),
            }
            .into())
        };
        let all = || {
            let mut files: Vec<Raw> = touched.iter().cloned().collect();
            files.sort();
            files
        };
        let (Some(before), Some(after)) = (self.merge_sides(&commit.parents)?, self.merge_sides(parents)?)
        else {
            return refuse(self, all());
        };
        // Where the result is not what git finds by itself, somebody decided
        let mut settled: HashSet<Raw> = before.conflicts.into_iter().collect();
        let decided = self.view.tree_changes(&before.tree, &commit.tree)?;
        settled.extend(decided.into_iter().map(|change| change.path));
        settled.extend(after.conflicts);
        let mut unclear: Vec<Raw> = touched
            .iter()
            .filter(|path| {
                settled
                    .iter()
                    .any(|other| is_within(path, other) || is_within(other, path))
            })
            .cloned()
            .collect();
        if !unclear.is_empty() {
            unclear.sort();
            return refuse(self, unclear);
        }
        let entries: Vec<(Raw, Option<Entry>)> = self
            .view
            .tree_changes(&commit.tree, &after.tree)?
            .into_iter()
            .filter(|change| touched.contains(&change.path))
            .map(|change| (change.path, change.new))
            .collect();
        match self.with_entries(&commit.tree, &entries)? {
            Ok(tree) => Ok(tree),
            Err(others) => refuse(self, others),
        }
    }

    /// Merges two commits the way git would, without following renames. `None` when that is not well defined.
    fn merge_sides(&mut self, parents: &[Oid]) -> Result<Option<Merged>> {
        let [ours, theirs] = parents else {
            return Ok(None);
        };
        let output = self
            .view
            .git()
            .args(["merge-base", "--all", ours, theirs])
            .output()?;
        let bases = output.text();
        let mut bases = bases.lines();
        let base = bases.next().map(str::to_owned);
        if bases.next().is_some() {
            return Ok(None);
        }
        let base = self.tree(base.as_ref())?;
        let (ours, theirs) = (self.tree(Some(ours))?, self.tree(Some(theirs))?);
        self.merge(&base, &ours, &theirs).map(Some)
    }

    fn apply(&mut self, from: &str, to: &str, onto: &str) -> Result<Merged> {
        let simple = |tree: &str| Merged {
            tree: tree.to_owned(),
            conflicts: vec![],
        };
        if from == onto {
            return Ok(simple(to));
        }
        if from == to || to == onto {
            return Ok(simple(onto));
        }
        self.merge(from, onto, to)
    }

    /// A merge of three trees. Used instead of `git merge-tree`, which older versions of git do not have in this form,
    /// and which depends on settings of the user.
    fn merge(&mut self, base: &str, ours: &str, theirs: &str) -> Result<Merged> {
        self.clear_index()?;
        self.index_git()
            .args(["read-tree", "-i", "-m", "--aggressive", base, ours, theirs])
            .run()?;
        let mut open: Vec<(Raw, [Option<Entry>; 3])> = vec![];
        let output = self.index_git().args(["ls-files", "-u", "-z"]).run()?;
        for record in nul_split(&output.stdout) {
            // `mode object stage<TAB>path`
            let Some(tab) = record.0.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let info = String::from_utf8_lossy(&record.0[..tab]).into_owned();
            let path = Raw::from(&record.0[tab + 1..]);
            let fields: Vec<&str> = info.split(' ').collect();
            let [mode, oid, stage] = fields[..] else {
                continue;
            };
            if open.last().is_none_or(|(last, _)| *last != path) {
                open.push((path, [None, None, None]));
            }
            if let (Some((_, sides)), Ok(stage @ 1..=3)) = (open.last_mut(), stage.parse::<usize>()) {
                sides[stage - 1] = Some(Entry {
                    mode: mode.to_owned(),
                    oid: oid.to_owned(),
                });
            }
        }
        let special = self.special_merges(open.iter().map(|(path, _)| path))?;
        let mut conflicts = vec![];
        let mut entries = vec![];
        for (path, sides) in open {
            let merged = match &sides {
                [Some(base), Some(ours), Some(theirs)] if !special.contains(&path) => {
                    self.merge_content(base, ours, theirs)?
                }
                _ => None,
            };
            if merged.is_none() {
                conflicts.push(path.clone());
            }
            entries.push((path, merged));
        }
        self.put(&entries)?;
        Ok(Merged {
            tree: self.write_tree()?,
            conflicts,
        })
    }

    /// Files that are not merged as text, or by a program of the user.
    fn special_merges<'a>(&self, paths: impl Iterator<Item = &'a Raw>) -> Result<HashSet<Raw>> {
        let input = nul_joined(paths);
        if input.is_empty() {
            return Ok(HashSet::new());
        }
        let output = self
            .view
            .git()
            .args(["check-attr", "-z", "--stdin", "merge"])
            .stdin(input)
            .run()?;
        let fields: Vec<Raw> = nul_split(&output.stdout).collect();
        Ok(fields
            .chunks(3)
            .filter(|field| {
                field
                    .get(2)
                    .is_some_and(|value| !matches!(value.0.as_slice(), b"unspecified" | b"set" | b"text"))
            })
            .map(|field| field[0].clone())
            .collect())
    }

    fn merge_content(&self, base: &Entry, ours: &Entry, theirs: &Entry) -> Result<Option<Entry>> {
        let regular = |entry: &Entry| entry.mode.starts_with("100");
        if ![base, ours, theirs].into_iter().all(regular) {
            return Ok(None);
        }
        let pick = |base: &str, ours: &str, theirs: &str| -> Option<String> {
            if ours == theirs || theirs == base {
                Some(ours.to_owned())
            } else if ours == base {
                Some(theirs.to_owned())
            } else {
                None
            }
        };
        let Some(mode) = pick(&base.mode, &ours.mode, &theirs.mode) else {
            return Ok(None);
        };
        if let Some(oid) = pick(&base.oid, &ours.oid, &theirs.oid) {
            return Ok(Some(Entry { mode, oid }));
        }
        let output = self
            .view
            .git()
            .args(["cat-file", "--batch"])
            .stdin(format!("{}\n{}\n{}\n", ours.oid, base.oid, theirs.oid))
            .run()?
            .stdout;
        let dir = tempfile::Builder::new().prefix("gitxium-").tempdir()?;
        let mut git = self.view.git().args(["merge-file", "-p", "-q"]);
        for (name, data) in ["ours", "base", "theirs"].into_iter().zip(batch(&output, 3)?) {
            let path = dir.path().join(name);
            std::fs::write(&path, data)?;
            git = git.arg(path);
        }
        let output = git.output()?;
        // The number of conflicts, or an error, for example for binary files
        if output.code != 0 {
            return Ok(None);
        }
        let oid = self.write_blob(output.stdout)?;
        Ok(Some(Entry { mode, oid }))
    }

    pub fn write_blob(&self, data: Vec<u8>) -> Result<Oid> {
        Ok(self
            .view
            .git()
            .writes()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(data)
            .run()?
            .line())
    }

    pub fn read_blob(&self, oid: &str) -> Result<Vec<u8>> {
        Ok(self.view.git().args(["cat-file", "blob", oid]).run()?.stdout)
    }

    /// A tree with some entries replaced, or removed for `None`. Fails with the other paths that would be affected: git
    /// replaces a folder by a file of the same name without a word.
    pub fn with_entries(
        &self,
        tree: &str,
        entries: &[(Raw, Option<Entry>)],
    ) -> Result<std::result::Result<Oid, Vec<Raw>>> {
        self.clear_index()?;
        self.index_git().args(["read-tree", tree]).run()?;
        self.put(entries)?;
        let new = self.write_tree()?;
        let wanted: HashMap<&Raw, &Option<Entry>> =
            entries.iter().map(|(path, entry)| (path, entry)).collect();
        let mut others: Vec<Raw> = vec![];
        let changes = self.view.tree_changes(tree, &new)?;
        others.extend(
            changes
                .into_iter()
                .filter(|change| wanted.get(&change.path) != Some(&&change.new))
                .map(|change| change.path),
        );
        Ok(if others.is_empty() { Ok(new) } else { Err(others) })
    }

    fn put(&self, entries: &[(Raw, Option<Entry>)]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut input = vec![];
        let mut line = |info: String, path: &Raw| {
            input.extend(info.bytes());
            input.push(b'\t');
            input.extend(&path.0);
            input.push(0);
        };
        // Removed first, because a new file may stand where a folder was
        let none = "0".repeat(self.empty.len());
        for (path, _) in entries {
            line(format!("0 {none}"), path);
        }
        for (path, entry) in entries {
            if let Some(entry) = entry {
                line(format!("{} {} 0", entry.mode, entry.oid), path);
            }
        }
        self.index_git()
            .args(["update-index", "--add", "-z", "--index-info"])
            .stdin(input)
            .run()?;
        Ok(())
    }

    fn write_tree(&self) -> Result<Oid> {
        Ok(self
            .index_git()
            .args(["write-tree", "--missing-ok"])
            .run()?
            .line())
    }

    /// For the scratch index, which always holds complete trees.
    fn index_git(&self) -> Git {
        self.view.git().writes().args([
            "-c",
            "core.sparseCheckout=false",
            "-c",
            "index.sparse=false",
            LITERAL,
        ])
    }

    fn clear_index(&self) -> Result<()> {
        match std::fs::remove_file(&self.index) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

/// Whether `path` is `folder` or something below it.
fn is_within(path: &Raw, folder: &Raw) -> bool {
    path.0
        .strip_prefix(folder.0.as_slice())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
}

/// Names for a message. A long list helps nobody.
pub(crate) fn texts(paths: &[Raw]) -> Vec<String> {
    const SHOWN: usize = 8;
    let mut names: Vec<String> = paths.iter().take(SHOWN).map(Raw::text).collect();
    if paths.len() > SHOWN {
        names.push(format!("+{}", paths.len() - SHOWN));
    }
    names
}
