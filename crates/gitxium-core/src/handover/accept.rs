//! Taking over single files or blocks of a task. They arrive as uncommitted changes, all of them or none.

use std::path::PathBuf;

use super::uncommitted;
use crate::{
    error::{ErrorCode, GitError, Result},
    index::clean_paths,
    model::{DiffOptions, DiffSource, Hunk, Oid},
    patch::PatchCheck,
    repo::Repository,
};

/// The two sides that were on screen when the parts were chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskSource {
    Committed {
        from: Oid,
        to: Oid,
    },
    /// Changes in the folder of the task, which had this content.
    Uncommitted {
        folder: PathBuf,
        content: Oid,
    },
}

/// One file, or some blocks of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub path: String,
    /// The old name of a renamed file.
    pub old_path: Option<String>,
    /// Indices into `file_diff` with default options; `None` takes the whole file.
    pub hunks: Option<Vec<usize>>,
    /// The blocks that were on screen when some were chosen; anything else is refused.
    pub seen: Vec<Hunk>,
}

/// Parts of a task and whether they fit here. Nothing has been changed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acceptance {
    pub source: TaskSource,
    pub pieces: Vec<Piece>,
    /// The branch checked out here; `None` when HEAD is detached.
    pub branch: Option<String>,
    pub check: PatchCheck,
    patch: Vec<u8>,
}

impl Repository {
    /// Works out what taking these parts would do. Reads only.
    pub fn inspect_acceptance(&self, source: &TaskSource, pieces: &[Piece]) -> Result<Acceptance> {
        let patch = self.pieces_patch(source, pieces)?;
        Ok(Acceptance {
            source: source.clone(),
            pieces: pieces.to_vec(),
            branch: self.current_branch()?,
            check: self.check_patch(&patch, false)?,
            patch,
        })
    }

    /// Writes exactly what was inspected into the files here. Neither the index nor any branch moves, and the task
    /// stays as it is.
    pub fn accept_pieces(&self, plan: &Acceptance) -> Result<()> {
        let expected = plan.clone();
        let check = move |repo: &Repository| {
            if repo.current_branch()? != expected.branch {
                return Err(GitError::stale("the current branch"));
            }
            let now = repo.inspect_acceptance(&expected.source, &expected.pieces)?;
            if now.patch != expected.patch {
                return Err(GitError::stale("the files of the task"));
            }
            if !now.check.fits() {
                return Err(misfit(&now.check));
            }
            Ok(())
        };
        let paths: Vec<String> = plan.pieces.iter().map(|piece| piece.path.clone()).collect();
        let target = crate::index::summary(&clean_paths(&paths)?);
        self.only_if(None, check)
            .mutate("handover.accept", &target, |git| {
                // Git checks everything before it writes the first file
                git.args(["apply", "--whitespace=nowarn"])
                    .stdin(plan.patch.clone())
                    .run()?;
                Ok(())
            })
    }

    fn pieces_patch(&self, source: &TaskSource, pieces: &[Piece]) -> Result<Vec<u8>> {
        if pieces.is_empty() {
            return Err(GitError::invalid("nothing is selected"));
        }
        let (repo, source) = match source {
            TaskSource::Committed { from, to } => {
                let source = DiffSource::Range {
                    from: self.resolve(from)?,
                    to: self.resolve(to)?,
                    three_dot: false,
                };
                (self.clone(), source)
            }
            TaskSource::Uncommitted { folder, content } => {
                let found = uncommitted(&self.open_worktree(folder)?)?;
                if found.info.id.tree != *content {
                    return Err(GitError::stale("the files of the task"));
                }
                // The view keeps the scratch folder alive that holds the new objects
                (found.repository().clone(), DiffSource::Staged)
            }
        };
        let mut patch = vec![];
        for piece in pieces {
            let paths: Vec<&str> = piece
                .old_path
                .iter()
                .chain([&piece.path])
                .map(String::as_str)
                .collect();
            clean_paths(&paths.iter().map(|path| (*path).to_owned()).collect::<Vec<_>>())?;
            let file = repo.file_diff(&source, &piece.path, DiffOptions::default())?;
            if file.change.is_submodule {
                return Err(
                    GitError::invalid(format!("{} is a submodule", piece.path)).with_hint(
                        "Take the commit that changes it instead; a submodule has no content of its own here.",
                    ),
                );
            }
            if let Some(hunks) = &piece.hunks
                && hunks.iter().any(|ix| file.hunks.get(*ix) != piece.seen.get(*ix))
            {
                return Err(GitError::stale("the blocks of this file").with_hint(
                    "Nothing was changed. Refresh the task; for a renamed file, take the whole file.",
                ));
            }
            let whole = repo
                .diff_command(&source, &["-p", "--binary", "--full-index", "-U3"], &paths)?
                .run()?
                .stdout;
            match &piece.hunks {
                None => patch.extend(whole),
                Some(hunks) => patch.extend(keep_hunks(&whole, hunks, file.hunks.len())?),
            }
        }
        Ok(patch)
    }
}

fn misfit(check: &PatchCheck) -> GitError {
    let failing = check.files.iter().filter_map(|file| file.problem.as_deref());
    let reasons: Vec<&str> = failing.chain(check.problems.iter().map(String::as_str)).collect();
    GitError::new(
        ErrorCode::Conflict,
        format!("the selected parts do not fit: {}", reasons.join("; ")),
    )
    .with_hint("Nothing was changed. Take the commits instead; conflicts can then be resolved one by one.")
}

/// Cuts a patch of one file down to some of its blocks, byte for byte. `count` is how many blocks were on screen.
fn keep_hunks(patch: &[u8], wanted: &[usize], count: usize) -> Result<Vec<u8>> {
    let mut kept = vec![];
    // Lines still to come in the current block, on both sides; a removed line may look like a header
    let (mut old, mut new) = (0, 0);
    let mut found = 0;
    for line in patch.split_inclusive(|byte| *byte == b'\n') {
        if old == 0
            && new == 0
            && let Some(counts) = hunk_counts(line)
        {
            (old, new) = counts;
            found += 1;
        } else if found > 0 {
            match line.first() {
                Some(b' ') => {
                    old -= 1;
                    new -= 1;
                }
                Some(b'-') => old -= 1,
                Some(b'+') => new -= 1,
                // "\ No newline at end of file"
                _ => {}
            }
        }
        if found == 0 || wanted.contains(&(found - 1)) {
            kept.extend_from_slice(line);
        }
    }
    if found != count || wanted.is_empty() || wanted.iter().any(|ix| *ix >= found) {
        return Err(GitError::stale("the blocks of this file"));
    }
    Ok(kept)
}

/// `@@ -<start>,<count> +<start>,<count> @@`; a count of 1 is left out.
fn hunk_counts(line: &[u8]) -> Option<(i64, i64)> {
    let text = String::from_utf8_lossy(line.strip_prefix(b"@@ -")?).into_owned();
    let (old, rest) = text.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let count = |range: &str| match range.split_once(',') {
        Some((_, count)) => count.parse().ok(),
        None => Some(1),
    };
    Some((count(old)?, count(new)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_cut_out_byte_for_byte() {
        let patch = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-@@ -1 +1 @@\r\n+x\xff\n b\n\
@@ -9 +9 @@ fn\n-old\n\\ No newline at end of file\n+new\n";
        let first = keep_hunks(patch, &[0], 2).unwrap();
        assert!(first.ends_with(b"@@ -1,2 +1,2 @@\n-@@ -1 +1 @@\r\n+x\xff\n b\n"));
        let second = keep_hunks(patch, &[1], 2).unwrap();
        assert!(second.ends_with(b"+++ b/f\n@@ -9 +9 @@ fn\n-old\n\\ No newline at end of file\n+new\n"));
        assert_eq!(keep_hunks(patch, &[0, 1], 2).unwrap(), patch);
        for (wanted, count) in [(&[2][..], 2), (&[0], 3), (&[], 2)] {
            let error = keep_hunks(patch, wanted, count).unwrap_err();
            assert_eq!(error.code, ErrorCode::StalePlan);
        }
    }
}
