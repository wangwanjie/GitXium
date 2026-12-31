//! What a commit would contain, worked out on a scratch copy of the index.
//!
//! Previews, checks, drafts and the commit itself all start from the same candidate, so what was looked at is what is
//! committed. Building one changes nothing: the index copy and new objects live in a temporary folder.

use std::{collections::HashSet, fs, path::PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::{
    commit::CommitOptions,
    error::{ErrorCode, GitError, Result},
    index::{FROM_STDIN, LITERAL, clean_paths, covers, with_lines},
    journal::{self, Raw, nul_joined, nul_split},
    model::{ChangeKind, DiffOptions, DiffSource, FileChange, Hunk, LineKind, Oid, Ongoing, Status},
    repo::Repository,
    runner::{Cancel, Git},
    safety::{CheckOptions, Finding},
};

/// What goes into the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitScope {
    /// Whatever is staged.
    Index,
    /// Only these paths, as they are on disk. Other staged content stays staged and is left out.
    Paths(Vec<String>),
    /// Whatever is staged, plus these paths as they are on disk.
    IndexAndPaths(Vec<String>),
    /// Only some staged lines of one file. Everything else stays staged and is left out.
    Lines(StagedLines),
}

/// Changed lines of a staged file, as they were on screen when they were chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedLines {
    pub path: String,
    /// `(hunk, line)` in the hunks of `file_diff(Staged, path)` with default options.
    pub lines: Vec<(usize, usize)>,
    /// These hunks. Positions alone would mean other lines as soon as the file is staged again.
    pub seen: Vec<Hunk>,
}

/// Identifies the content of a candidate. Equal values mean the same commit content on the same parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateId {
    /// `None` before the first commit.
    pub head: Option<Oid>,
    pub tree: Oid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CandidateInfo {
    pub id: CandidateId,
    /// Everything the commit changes compared with its parent.
    pub files: Vec<FileChange>,
    /// Files that were staged in part and are included as a whole.
    pub whole_files: Vec<String>,
    /// Staged content that is not part of the commit.
    pub left_out: Vec<FileChange>,
    /// Paths of the scope without any change, for example because of a typing mistake.
    pub unmatched: Vec<String>,
}

/// A commit that has not been made. The temporary files disappear with the last clone.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub info: CandidateInfo,
    view: Repository,
}

/// The result of a commit made from a candidate.
#[derive(Debug, Clone, Serialize)]
pub struct Committed {
    pub id: Oid,
    /// Files whose committed content differs from the candidate, because a hook or another program changed them.
    pub changed_by_hooks: Vec<String>,
    /// The commit exists, but its files could not be marked as committed in the index, so they still look changed.
    pub index_error: Option<GitError>,
}

/// Points git at a scratch index, and optionally at a scratch object store.
#[derive(Debug)]
pub(crate) struct Overlay {
    dir: TempDir,
    /// New objects stay out of the repository.
    detached: bool,
}

impl Overlay {
    pub fn index(&self) -> PathBuf {
        self.dir.path().join("index")
    }

    fn objects(&self) -> PathBuf {
        self.dir.path().join("objects")
    }

    pub fn apply(&self, git: Git) -> Git {
        // A split index would put its shared part into the repository
        let git = git
            .args(["-c", "core.splitIndex=false"])
            .env("GIT_INDEX_FILE", self.index());
        if !self.detached {
            return git;
        }
        // `post-index-change` would otherwise report changes that never happened
        let no_hooks = format!("core.hooksPath={}", self.dir.path().join("hooks").display());
        git.args(["-c", &no_hooks])
            .env("GIT_OBJECT_DIRECTORY", self.objects())
    }
}

/// The paths a scope names, together with the old names of renamed files.
struct Coverage {
    paths: Vec<Raw>,
}

impl Coverage {
    fn has(&self, path: &Raw) -> bool {
        // An empty list means "nothing" here, unlike for staging
        !self.paths.is_empty() && covers(&self.paths, path)
    }

    fn has_file(&self, file: &FileChange) -> bool {
        file.old_path
            .iter()
            .chain([&file.path])
            .any(|path| self.has(&Raw::from(path.as_str())))
    }
}

struct Assembled {
    candidate: Candidate,
    /// Index entries that belong to the commit, whether or not they change anything.
    covered: Vec<Raw>,
    /// Staged entries that stay behind.
    left_out: Vec<Raw>,
}

fn names(file: &FileChange) -> impl Iterator<Item = Raw> {
    file.old_path
        .iter()
        .chain([&file.path])
        .map(|path| Raw::from(path.as_str()))
        .collect::<Vec<_>>()
        .into_iter()
}

fn refuse_conflicts(status: &Status) -> Result<()> {
    if status.conflicts.is_empty() {
        return Ok(());
    }
    Err(GitError::new(
        ErrorCode::Conflict,
        format!("{} file(s) still have conflicts", status.conflicts.len()),
    )
    .with_hint("Resolve the conflicts first."))
}

/// Takes staged content that stays behind out of a scratch index.
fn unstage_in(view: &Repository, status: &Status, paths: &[Raw], cancel: &Cancel) -> Result<()> {
    if let Some(Ongoing::Merge | Ongoing::CherryPick | Ongoing::Revert) = status.ongoing {
        // Leaving a part out would record the combination as finished without it
        return Err(GitError::new(
            ErrorCode::Conflict,
            "a merge or similar operation is in progress and can only be committed as a whole",
        )
        .with_hint("Include all staged files, or abort the operation."));
    }
    view.git()
        .writes()
        .cancel(cancel)
        .args([LITERAL, "reset", "-q"])
        .args(FROM_STDIN)
        .stdin(nul_joined(paths))
        .run()?;
    Ok(())
}

fn write_tree(view: &Repository, cancel: &Cancel) -> Result<Oid> {
    // Entries that did not change may be missing locally in a partial clone; asking for them would use the network
    let tree = view
        .git()
        .writes()
        .cancel(cancel)
        .args(["write-tree", "--missing-ok"])
        .run()?;
    Ok(tree.line())
}

impl Candidate {
    /// A read-only view in which this candidate is what is staged.
    pub fn repository(&self) -> &Repository {
        &self.view
    }

    /// Looks for secrets, large files and the like in exactly this content. An error means "not checked", which is
    /// something other than "nothing found".
    pub fn check(&self) -> Result<Vec<Finding>> {
        self.view.check_staged()
    }

    pub fn check_with(&self, options: CheckOptions) -> Result<Vec<Finding>> {
        self.view.check_staged_with(options)
    }
}

impl Repository {
    /// Works out what a commit would contain, without changing anything.
    pub fn candidate(&self, scope: &CommitScope, cancel: &Cancel) -> Result<Candidate> {
        self.assemble(scope, true, cancel)
            .map(|assembled| assembled.candidate)
    }

    fn assemble(&self, scope: &CommitScope, detached: bool, cancel: &Cancel) -> Result<Assembled> {
        if self.is_bare() {
            return Err(GitError::invalid("a bare repository has no files to commit"));
        }
        let (named, keeps_index) = match scope {
            CommitScope::Index => (vec![], true),
            CommitScope::Paths(paths) => (clean_paths(paths)?, false),
            CommitScope::IndexAndPaths(paths) => (clean_paths(paths)?, true),
            CommitScope::Lines(part) => return self.assemble_lines(part, detached, cancel),
        };
        // Such a name is not the real one, so the file would silently stay behind
        if let Some(path) = named.iter().find(|path| {
            path.text().contains('\u{fffd}') && fs::symlink_metadata(path.under(self.root())).is_err()
        }) {
            return Err(
                GitError::invalid(format!("the name of {} is not valid text", path.text()))
                    .with_hint("Stage this file with git and commit what is staged, or rename it."),
            );
        }
        let status = self.status()?;
        refuse_conflicts(&status)?;
        let unmatched = named
            .iter()
            .filter(|path| {
                let one = Coverage {
                    paths: vec![(*path).clone()],
                };
                let mut files = status.staged.iter().chain(&status.unstaged);
                !files.any(|file| one.has_file(file))
            })
            .map(Raw::text)
            .collect();
        let view = self.with_overlay(self.scratch_index(detached)?);

        let mut coverage = Coverage { paths: named };
        let changed = || status.staged.iter().chain(&status.unstaged);
        let covered: Vec<Raw> = changed()
            .filter(|file| coverage.has_file(file))
            .flat_map(names)
            .collect();
        coverage.paths.extend(covered.iter().cloned());

        let mut left_out = vec![];
        if !keeps_index {
            left_out.extend(
                self.staged_paths()?
                    .into_iter()
                    .filter(|path| !coverage.has(path)),
            );
            if !left_out.is_empty() {
                unstage_in(&view, &status, &left_out, cancel)?;
            }
        }
        let from_disk: Vec<Raw> = status
            .unstaged
            .iter()
            .filter(|file| coverage.has_file(file))
            .flat_map(names)
            .collect();
        if !from_disk.is_empty() {
            view.add_paths(&view.git().writes().cancel(cancel), &from_disk)?;
        }

        let tree = write_tree(&view, cancel)?;
        let info = CandidateInfo {
            id: CandidateId {
                head: status.head.clone(),
                tree,
            },
            files: view.changed_files(&DiffSource::Staged)?,
            whole_files: status
                .staged
                .iter()
                .filter(|file| coverage.has_file(file))
                .filter(|file| status.unstaged.iter().any(|other| other.path == file.path))
                .map(|file| file.path.clone())
                .collect(),
            left_out: if left_out.is_empty() {
                vec![]
            } else {
                let staged = status.staged.iter();
                staged.filter(|file| !coverage.has_file(file)).cloned().collect()
            },
            unmatched,
        };
        Ok(Assembled {
            candidate: Candidate { info, view },
            covered,
            left_out,
        })
    }

    /// Everything staged is taken back in the scratch index, and the chosen lines are put on top of the last commit.
    fn assemble_lines(&self, part: &StagedLines, detached: bool, cancel: &Cancel) -> Result<Assembled> {
        clean_paths(std::slice::from_ref(&part.path))?;
        let status = self.status()?;
        refuse_conflicts(&status)?;
        let diff = self.file_diff(&DiffSource::Staged, &part.path, DiffOptions::default())?;
        if diff.hunks != part.seen {
            return Err(GitError::stale(&part.path));
        }
        let kind = diff.change.kind;
        let before = match kind {
            ChangeKind::Added => vec![],
            _ => {
                let source = diff.change.old_path.as_ref().unwrap_or(&part.path);
                let blob = format!("{}:{source}", self.head_or_empty_tree()?);
                self.git().args(["cat-file", "blob", &blob]).run()?.stdout
            }
        };
        let content = with_lines(&before, &diff, &part.lines)?;

        let left_out = self.staged_paths()?;
        let view = self.with_overlay(self.scratch_index(detached)?);
        unstage_in(&view, &status, &left_out, cancel)?;
        let writes = || view.git().writes().cancel(cancel);
        let remove = |path: &str| {
            writes()
                .args(["update-index", "--force-remove", "--", path])
                .run()
                .map(drop)
        };
        if let Some(old) = &diff.change.old_path
            && kind == ChangeKind::Renamed
        {
            remove(old)?;
        }
        let changed = diff.hunks.iter().flat_map(|hunk| &hunk.lines);
        let changed = changed.filter(|line| line.kind != LineKind::Context).count();
        let chosen: HashSet<_> = part.lines.iter().collect();
        if kind == ChangeKind::Deleted && chosen.len() == changed {
            remove(&part.path)?;
        } else {
            let oid = writes()
                .args(["hash-object", "-w", "--stdin"])
                .stdin(content)
                .run()?
                .line();
            // What is left of a deleted file keeps the mode it had
            let mode = diff.new_mode.as_deref().filter(|_| kind != ChangeKind::Deleted);
            let mode = mode.or(diff.old_mode.as_deref()).unwrap_or("100644");
            writes()
                .args(["update-index", "--add", "-z", "--index-info"])
                .stdin(format!("{mode} {oid} 0\t{}\0", part.path))
                .run()?;
        }
        let info = CandidateInfo {
            id: CandidateId {
                head: status.head.clone(),
                tree: write_tree(&view, cancel)?,
            },
            files: view.changed_files(&DiffSource::Staged)?,
            whole_files: vec![],
            left_out: status
                .staged
                .iter()
                .filter(|file| file.path != part.path)
                .cloned()
                .collect(),
            unmatched: vec![],
        };
        Ok(Assembled {
            candidate: Candidate { info, view },
            covered: vec![],
            // The file itself as well: its index entry has the other lines, which are what is staged from now on
            left_out,
        })
    }

    /// Every path whose index entry differs from the last commit.
    fn staged_paths(&self) -> Result<Vec<Raw>> {
        let staged = self
            .git()
            .args(["diff-index", "--cached", "--name-only", "-z", "--no-renames"])
            .args(["--ignore-submodules=none", &self.head_or_empty_tree()?, "--"])
            .run()?;
        Ok(nul_split(&staged.stdout).collect())
    }

    /// A view with an index and an object store of its own, for trying things out.
    pub(crate) fn scratch_view(&self) -> Result<Self> {
        Ok(self.with_overlay(self.scratch_index(true)?))
    }

    /// A copy of the index, optionally with a store of its own for new objects.
    pub(crate) fn scratch_index(&self, detached: bool) -> Result<Overlay> {
        let overlay = Overlay {
            dir: tempfile::Builder::new().prefix("gitxium-").tempdir()?,
            detached,
        };
        // Git replaces the index by renaming, so a copy is always complete. Before the first staging there is none
        journal::copy_index(&self.git_dir().join("index"), &overlay.index())?;
        if detached {
            let info = overlay.objects().join("info");
            fs::create_dir_all(&info)?;
            // A file instead of the environment variable, which needs quoting for some paths
            let store = self.common_dir().join("objects");
            let mut line = store.into_os_string().into_encoded_bytes();
            line.push(b'\n');
            fs::write(info.join("alternates"), line)?;
        }
        Ok(overlay)
    }

    /// Commits a scope, provided it still is exactly what `expected` describes; fails with `StalePlan` otherwise.
    ///
    /// One step in the journal. If anything fails, a hook for example, the index is as it was before.
    pub fn commit_candidate(
        &self,
        scope: &CommitScope,
        expected: &CandidateId,
        message: &str,
        options: &CommitOptions,
    ) -> Result<Committed> {
        let (action, subject) = options.journal_entry(message)?;
        self.mutate(action, subject, |git| {
            let assembled = self.assemble(scope, false, &Cancel::new())?;
            let candidate = &assembled.candidate;
            if candidate.info.id != *expected {
                return Err(GitError::stale("the content of the commit"));
            }
            let direct = *scope == CommitScope::Index;
            let commit = if direct {
                git
            } else {
                candidate.view.git().writes()
            };
            let id = self.run_commit(commit, message, options)?;
            let index_error = if direct {
                None
            } else {
                self.settle_index(expected, &id, &assembled).err()
            };
            Ok(Committed {
                changed_by_hooks: self
                    .changed_paths(&expected.tree, &id)?
                    .iter()
                    .map(Raw::text)
                    .collect(),
                id,
                index_error,
            })
        })
    }

    /// Brings the real index up to date with a commit made from a scratch index, without touching what was left out.
    fn settle_index(&self, before: &CandidateId, commit: &str, assembled: &Assembled) -> Result<()> {
        let parent = match &before.head {
            Some(head) => head.clone(),
            None => self.empty_tree()?,
        };
        let mut paths = self.changed_paths(&parent, commit)?;
        paths.extend(assembled.covered.iter().cloned());
        paths.retain(|path| !assembled.left_out.contains(path));
        if paths.is_empty() {
            return Ok(());
        }
        self.git()
            .writes()
            .args([LITERAL, "reset", "-q"])
            .args(FROM_STDIN)
            .stdin(nul_joined(&paths))
            .run()?;
        Ok(())
    }

    fn changed_paths(&self, from: &str, to: &str) -> Result<Vec<Raw>> {
        let output = self
            .git()
            .args(["diff-tree", "-r", "-z", "--name-only", "--no-renames", from, to])
            .run()?;
        Ok(nul_split(&output.stdout).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::DiffOptions, safety::FindingKind, testing::TestRepo};

    fn paths(list: &[&str]) -> CommitScope {
        CommitScope::Paths(list.iter().map(|path| (*path).to_owned()).collect())
    }

    fn preview(repo: &TestRepo, scope: &CommitScope) -> Candidate {
        repo.repo.candidate(scope, &Cancel::new()).unwrap()
    }

    fn commit(repo: &TestRepo, scope: &CommitScope, message: &str) -> Committed {
        let id = preview(repo, scope).info.id;
        repo.repo
            .commit_candidate(scope, &id, message, &CommitOptions::default())
            .unwrap()
    }

    fn names(files: &[FileChange]) -> Vec<&str> {
        files.iter().map(|file| file.path.as_str()).collect()
    }

    /// Everything a read-only step must leave alone. The raw index would also show changed timestamps.
    fn fingerprint(repo: &TestRepo) -> (Vec<u8>, String, String, usize) {
        (
            std::fs::read(repo.path().join(".git/index")).unwrap_or_default(),
            repo.git(&["for-each-ref"]),
            repo.git(&["count-objects", "-v"]),
            repo.repo.journal(100).unwrap().len(),
        )
    }

    /// `a.txt` is staged in part, `b.txt` changed, `c.txt` new.
    fn mixed() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("a.txt", "1\n2\n3\n", "First");
        repo.commit("b.txt", "b\n", "Second");
        repo.write("a.txt", "1 staged\n2\n3\n");
        repo.git(&["add", "a.txt"]);
        repo.write("a.txt", "1 staged\n2\n3 later\n");
        repo.write("b.txt", "b changed\n");
        repo.write("c.txt", "new\n");
        repo
    }

    #[test]
    fn a_preview_changes_nothing_and_shows_only_the_chosen_content() {
        let repo = mixed();
        let before = fingerprint(&repo);
        let candidate = preview(&repo, &paths(&["b.txt", "c.txt"]));
        assert_eq!(names(&candidate.info.files), ["b.txt", "c.txt"]);
        assert_eq!(names(&candidate.info.left_out), ["a.txt"]);
        assert!(candidate.info.whole_files.is_empty());
        let patch = candidate
            .repository()
            .patch_text(&DiffSource::Staged, &[], 10_000)
            .unwrap();
        assert!(patch.contains("+b changed") && patch.contains("+new"), "{patch}");
        assert!(!patch.contains("a.txt"), "{patch}");
        let diff = candidate
            .repository()
            .file_diff(&DiffSource::Staged, "c.txt", DiffOptions::default())
            .unwrap();
        assert_eq!(diff.hunks.len(), 1);
        assert!(candidate.check().unwrap().is_empty());
        assert_eq!(fingerprint(&repo), before);

        let whole = preview(&repo, &paths(&["a.txt"]));
        assert_eq!(whole.info.whole_files, ["a.txt"]);
        let both = preview(&repo, &CommitScope::IndexAndPaths(vec!["c.txt".into()]));
        assert_eq!(names(&both.info.files), ["a.txt", "c.txt"]);
        let staged = preview(&repo, &CommitScope::Index);
        assert_eq!(names(&staged.info.files), ["a.txt"]);
        assert_eq!(staged.info.id.tree, repo.git(&["write-tree"]));
        assert_eq!(fingerprint(&repo).3, before.3);
    }

    #[test]
    fn a_view_of_a_candidate_cannot_change_the_repository() {
        let repo = mixed();
        let candidate = preview(&repo, &paths(&["b.txt"]));
        let error = candidate.repository().stage(&[]).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn other_staged_content_survives_a_commit_and_one_undo_brings_everything_back() {
        let repo = mixed();
        let index = repo.git(&["ls-files", "-s"]);
        let status = repo.git(&["status", "--porcelain"]);
        let head = repo.git(&["rev-parse", "HEAD"]);
        let entries = repo.repo.journal(100).unwrap().len();
        let done = commit(&repo, &paths(&["b.txt"]), "Only b");
        assert!(done.changed_by_hooks.is_empty() && done.index_error.is_none());
        assert_eq!(repo.git(&["show", "--format=", "--name-only", "HEAD"]), "b.txt");
        assert_eq!(repo.git(&["show", ":a.txt"]), "1 staged\n2\n3");
        assert_eq!(repo.read("a.txt"), "1 staged\n2\n3 later\n");
        assert_eq!(repo.git(&["status", "--porcelain"]), "MM a.txt\n?? c.txt");
        assert_eq!(repo.repo.journal(100).unwrap().len(), entries + 1);
        // A later edit elsewhere is not part of what is undone
        repo.write("d.txt", "later\n");
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["ls-files", "-s"]), index);
        assert_eq!(
            repo.git(&["status", "--porcelain"]),
            format!("{status}\n?? d.txt")
        );
    }

    #[test]
    fn anything_that_changed_since_the_preview_stops_the_commit() {
        let repo = mixed();
        let head = repo.git(&["rev-parse", "HEAD"]);
        let refused = |scope: &CommitScope, change: &dyn Fn()| {
            let id = preview(&repo, scope).info.id;
            change();
            let options = CommitOptions::default();
            let error = repo
                .repo
                .commit_candidate(scope, &id, "Old", &options)
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::StalePlan);
        };
        refused(&paths(&["b.txt"]), &|| repo.write("b.txt", "again\n"));
        refused(&CommitScope::Index, &|| {
            repo.git(&["add", "c.txt"]);
        });
        refused(&CommitScope::IndexAndPaths(vec!["b.txt".into()]), &|| {
            repo.git(&["reset", "-q", "--", "c.txt"]);
        });
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        refused(&paths(&["b.txt"]), &|| {
            repo.git(&["commit", "-q", "--allow-empty", "--only", "-m", "Someone else"]);
        });
        // Changes that are not part of the commit do not matter
        let scope = paths(&["b.txt"]);
        let id = preview(&repo, &scope).info.id;
        repo.write("c.txt", "newer\n");
        repo.repo
            .commit_candidate(&scope, &id, "Fine", &CommitOptions::default())
            .unwrap();
    }

    #[test]
    fn renames_deletions_and_ignored_files() {
        let repo = TestRepo::new();
        repo.commit("old.txt", "one\ntwo\nthree\nfour\n", "First");
        repo.commit("gone.txt", "x\n", "Second");
        repo.commit("private.txt", "x\n", "Third");
        repo.git(&["mv", "old.txt", "new.txt"]);
        std::fs::remove_file(repo.path().join("gone.txt")).unwrap();
        // No longer tracked, although the file is still there
        repo.git(&["rm", "-q", "--cached", "private.txt"]);
        repo.write(".gitignore", "private.txt\n");
        let scope = paths(&["new.txt", "gone.txt", "private.txt"]);
        let candidate = preview(&repo, &scope);
        assert!(candidate.info.left_out.is_empty());
        assert_eq!(
            names(&candidate.info.files),
            ["gone.txt", "new.txt", "private.txt"]
        );
        commit(&repo, &scope, "Tidy up");
        assert_eq!(repo.git(&["ls-tree", "-r", "--name-only", "HEAD"]), "new.txt");
        assert_eq!(repo.git(&["status", "--porcelain"]), "?? .gitignore");
        assert_eq!(repo.read("private.txt"), "x\n");
    }

    #[test]
    fn staged_changes_that_were_reverted_on_disk() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "1\n", "First");
        repo.write("a.txt", "2\n");
        repo.git(&["add", "a.txt"]);
        repo.write("a.txt", "1\n");
        repo.write("b.txt", "b\n");
        commit(&repo, &paths(&["a.txt", "b.txt"]), "Add b");
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
        assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "1");
    }

    #[test]
    fn the_first_commit_and_an_empty_choice() {
        let repo = TestRepo::new();
        repo.write("a.txt", "a\n");
        repo.write("b.txt", "b\n");
        repo.git(&["add", "b.txt"]);
        assert_eq!(preview(&repo, &paths(&["typo.txt"])).info.unmatched, ["typo.txt"]);
        let empty = paths(&[]);
        let id = preview(&repo, &empty).info.id;
        let error = repo
            .repo
            .commit_candidate(&empty, &id, "Nothing", &CommitOptions::default())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NothingToCommit);
        commit(&repo, &paths(&["a.txt"]), "First");
        assert_eq!(repo.git(&["ls-tree", "--name-only", "HEAD"]), "a.txt");
        assert_eq!(repo.git(&["status", "--porcelain"]), "A  b.txt");
    }

    #[test]
    fn a_merge_is_committed_as_a_whole() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "1\n", "Base");
        repo.git(&["checkout", "-q", "-b", "side"]);
        repo.commit("b.txt", "b\n", "Side");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("c.txt", "c\n", "Main");
        repo.git(&["merge", "-q", "--no-commit", "side"]);
        repo.write("a.txt", "2\n");
        let error = repo
            .repo
            .candidate(&paths(&["a.txt"]), &Cancel::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        commit(&repo, &paths(&["a.txt", "b.txt"]), "Merged");
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
        assert!(repo.repo.status().unwrap().ongoing.is_none());
    }

    /// The changed lines of a staged file whose text is in the list.
    fn staged_lines(repo: &TestRepo, path: &str, texts: &[&str]) -> CommitScope {
        let diff = repo
            .repo
            .file_diff(&DiffSource::Staged, path, DiffOptions::default())
            .unwrap();
        let mut lines = vec![];
        for (hunk_ix, hunk) in diff.hunks.iter().enumerate() {
            for (line_ix, line) in hunk.lines.iter().enumerate() {
                if line.kind != LineKind::Context && texts.contains(&line.text.as_str()) {
                    lines.push((hunk_ix, line_ix));
                }
            }
        }
        CommitScope::Lines(StagedLines {
            path: path.into(),
            lines,
            seen: diff.hunks,
        })
    }

    #[test]
    fn some_staged_lines_are_committed_and_the_rest_stays_staged() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "1\n2\n3\n", "First");
        repo.commit("b.txt", "b\n", "Second");
        repo.write("a.txt", "one\n2\n3\nfour\n");
        repo.write("b.txt", "b changed\n");
        repo.git(&["add", "-A"]);
        repo.write("a.txt", "one\n2\n3\nfour\nnot staged\n");
        let (index, head) = (repo.git(&["ls-files", "-s"]), repo.git(&["rev-parse", "HEAD"]));
        let scope = staged_lines(&repo, "a.txt", &["1", "one"]);
        let before = fingerprint(&repo);
        assert_eq!(names(&preview(&repo, &scope).info.files), ["a.txt"]);
        assert_eq!(names(&preview(&repo, &scope).info.left_out), ["b.txt"]);
        assert_eq!(fingerprint(&repo), before);

        let done = commit(&repo, &scope, "Only one");
        assert!(done.changed_by_hooks.is_empty() && done.index_error.is_none());
        assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "one\n2\n3");
        assert_eq!(repo.git(&["show", "HEAD:b.txt"]), "b");
        assert_eq!(repo.git(&["ls-files", "-s"]), index);
        assert_eq!(repo.git(&["status", "--porcelain"]), "MM a.txt\nM  b.txt");
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["ls-files", "-s"]), index);
    }

    #[test]
    fn lines_of_new_deleted_and_renamed_files() {
        let repo = TestRepo::new();
        repo.write("new.txt", "a\nb\n");
        repo.git(&["add", "-A"]);
        // Before the first commit
        commit(&repo, &staged_lines(&repo, "new.txt", &["a"]), "First");
        assert_eq!(repo.git(&["show", "HEAD:new.txt"]), "a");
        commit(&repo, &staged_lines(&repo, "new.txt", &["b"]), "Second");
        assert_eq!(repo.git(&["status", "--porcelain"]), "");

        repo.git(&["rm", "-q", "new.txt"]);
        commit(&repo, &staged_lines(&repo, "new.txt", &["a"]), "Half gone");
        assert_eq!(repo.git(&["show", "HEAD:new.txt"]), "b");
        commit(&repo, &staged_lines(&repo, "new.txt", &["b"]), "Gone");
        assert_eq!(repo.git(&["ls-tree", "--name-only", "HEAD"]), "");

        repo.commit("old.txt", "1\n2\n3\n4\n5\n6\n7\n8\n", "Old");
        repo.git(&["mv", "old.txt", "moved.txt"]);
        repo.write("moved.txt", "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n");
        repo.git(&["add", "-A"]);
        commit(&repo, &staged_lines(&repo, "moved.txt", &["9"]), "Moved");
        assert_eq!(repo.git(&["ls-tree", "--name-only", "HEAD"]), "moved.txt");
        assert_eq!(repo.git(&["show", "HEAD:moved.txt"]), "1\n2\n3\n4\n5\n6\n7\n8\n9");
        assert_eq!(repo.git(&["status", "--porcelain"]), "M  moved.txt");
    }

    #[test]
    fn lines_that_are_no_longer_what_was_seen_are_refused() {
        let repo = TestRepo::new();
        repo.commit("a.txt", "1\n", "First");
        repo.write("a.txt", "1\n2\n");
        repo.git(&["add", "-A"]);
        let scope = staged_lines(&repo, "a.txt", &["2"]);
        let none = staged_lines(&repo, "a.txt", &[]);
        assert!(repo.repo.candidate(&none, &Cancel::new()).is_err());
        repo.write("a.txt", "0\n1\n2\n");
        repo.git(&["add", "-A"]);
        let error = repo.repo.candidate(&scope, &Cancel::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
    }

    #[test]
    fn findings_belong_to_the_candidate() {
        let repo = mixed();
        repo.write(".env", "PASSWORD=hunter2hunter2\n");
        assert!(preview(&repo, &paths(&["b.txt"])).check().unwrap().is_empty());
        let found = preview(&repo, &paths(&[".env"])).check().unwrap();
        assert!(found.iter().any(|finding| finding.kind == FindingKind::Unwanted));
        // Not being able to look is an error, never "nothing found"
        repo.git(&["config", "diff.orderFile", "missing-order-file"]);
        let error = repo.repo.candidate(&paths(&["b.txt"]), &Cancel::new());
        assert!(error.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn hooks_can_reject_and_change_a_commit() {
        use std::os::unix::fs::PermissionsExt as _;

        let repo = mixed();
        let hook = repo.path().join(".git/hooks/pre-commit");
        let install = |script: &str| {
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            std::fs::write(&hook, script).unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        install("#!/bin/sh\necho no >&2\nexit 1\n");
        let (index, head) = (repo.git(&["ls-files", "-s"]), repo.git(&["rev-parse", "HEAD"]));
        let scope = paths(&["b.txt"]);
        let id = preview(&repo, &scope).info.id;
        let error = repo
            .repo
            .commit_candidate(&scope, &id, "Rejected", &CommitOptions::default())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::HookFailed);
        assert_eq!(repo.git(&["ls-files", "-s"]), index);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);

        install("#!/bin/sh\necho formatted > b.txt\ngit add b.txt\n");
        let done = commit(&repo, &scope, "Formatted");
        assert_eq!(done.changed_by_hooks, ["b.txt"]);
        assert_eq!(repo.git(&["show", "HEAD:b.txt"]), "formatted");
        assert_eq!(repo.git(&["status", "--porcelain"]), "MM a.txt\n?? c.txt");
    }

    #[test]
    fn a_copy_does_not_bring_its_source_along() {
        let repo = TestRepo::new();
        let text = "a line of text\n".repeat(30);
        repo.commit("a", &text, "one");
        for key in ["diff.renames", "status.renames"] {
            repo.git(&["config", key, "copies"]);
        }
        repo.write("b", &text);
        repo.write("a", format!("{text}private\n"));
        repo.git(&["add", "a", "b"]);
        let scope = paths(&["b"]);
        assert_eq!(names(&preview(&repo, &scope).info.left_out), ["a"]);
        commit(&repo, &scope, "Only b");
        assert_eq!(
            repo.git(&["show", "--format=", "--name-only", "--no-renames", "HEAD"]),
            "b"
        );
    }

    #[test]
    fn an_edit_right_after_staging_is_not_overlooked() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        let file = repo.path().join("a");
        let index = repo.path().join(".git/index");
        // Same size and same time as when it was staged, which file systems with coarse clocks produce by themselves
        let time = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let set = |path: &std::path::Path| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        set(&file);
        repo.git(&["update-index", "--refresh"]);
        repo.write("a", "2\n");
        set(&file);
        set(&index);
        let candidate = preview(&repo, &paths(&["a"]));
        assert_eq!(names(&candidate.info.files), ["a"]);
    }
}
