//! Taking over single files, blocks or lines of a task. They arrive as uncommitted changes, all of them or none.

use std::{collections::BTreeSet, path::PathBuf};

use super::uncommitted;
use crate::{
    diff::lossy,
    error::{ErrorCode, GitError, Result},
    index::clean_paths,
    model::{DiffOptions, DiffSource, Hunk, LineKind, LineSelection, Oid},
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

/// One file, or some blocks or lines of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub path: String,
    /// The old name of a renamed file.
    pub old_path: Option<String>,
    /// Indices into `file_diff` with default options; `None` takes the whole file.
    pub part: Option<LineSelection>,
    /// The blocks that were on screen when the part was chosen; anything else is refused.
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
            if piece.part.is_some() && piece.old_path.is_some() {
                // Some lines would take the new name along, and the old file away
                return Err(GitError::invalid(format!("{} was renamed or copied", piece.path))
                    .with_hint("Take the whole file, or the commit that did it."));
            }
            if let Some(part) = &piece.part
                && chosen_hunks(part)
                    .iter()
                    .any(|ix| file.hunks.get(*ix) != piece.seen.get(*ix))
            {
                return Err(GitError::stale("the blocks of this file").with_hint(
                    "Nothing was changed. Refresh the task; for a renamed file, take the whole file.",
                ));
            }
            let whole = repo
                .diff_command(&source, &["-p", "--binary", "--full-index", "-U3"], &paths)?
                .run()?
                .stdout;
            match &piece.part {
                None => patch.extend(whole),
                Some(part) => patch.extend(keep_part(&whole, part, &file.hunks)?),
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

/// The blocks a selection touches.
fn chosen_hunks(part: &LineSelection) -> BTreeSet<usize> {
    match part {
        LineSelection::Hunks(hunks) => hunks.iter().copied().collect(),
        LineSelection::Lines(lines) => lines.iter().map(|(hunk, _)| *hunk).collect(),
    }
}

/// A line of a patch with the note that it has no line break, which Git writes on a line of its own.
struct PatchLine<'a> {
    kind: LineKind,
    /// Without the sign, with the line break.
    text: &'a [u8],
    no_newline: bool,
}

impl PatchLine<'_> {
    fn write(&self, kind: LineKind, no_newline: bool, out: &mut Vec<u8>) {
        out.push(match kind {
            LineKind::Context => b' ',
            LineKind::Added => b'+',
            LineKind::Removed => b'-',
        });
        out.extend_from_slice(self.text);
        if no_newline {
            out.extend_from_slice(b"\\ No newline at end of file\n");
        }
    }
}

/// Cuts a patch of one file down to a part of it; what is kept stays byte for byte. `shown` is what was on screen.
fn keep_part(patch: &[u8], part: &LineSelection, shown: &[Hunk]) -> Result<Vec<u8>> {
    let stale = || GitError::stale("the blocks of this file");
    // Everything before the first block, then the blocks with their heading
    let mut header: Vec<&[u8]> = vec![];
    let mut hunks: Vec<(&[u8], Vec<PatchLine>)> = vec![];
    // Lines still to come in the current block, on both sides; a removed line may look like a heading
    let (mut old, mut new) = (0, 0);
    for line in patch.split_inclusive(|byte| *byte == b'\n') {
        if old == 0
            && new == 0
            && let Some(counts) = hunk_counts(line)
        {
            (old, new) = counts;
            hunks.push((line, vec![]));
            continue;
        }
        let Some((_, lines)) = hunks.last_mut() else {
            header.push(line);
            continue;
        };
        let kind = match line.first() {
            Some(b' ') => LineKind::Context,
            Some(b'-') => LineKind::Removed,
            Some(b'+') => LineKind::Added,
            _ => {
                if let Some(last) = lines.last_mut() {
                    last.no_newline = true;
                }
                continue;
            }
        };
        old -= i64::from(kind != LineKind::Added);
        new -= i64::from(kind != LineKind::Removed);
        lines.push(PatchLine {
            kind,
            text: &line[1..],
            no_newline: false,
        });
    }
    let same = hunks.len() == shown.len()
        && hunks.iter().zip(shown).all(|((_, lines), shown)| {
            lines.len() == shown.lines.len()
                && lines.iter().zip(&shown.lines).all(|(line, shown)| {
                    let text = line.text.strip_suffix(b"\n").unwrap_or(line.text);
                    line.kind == shown.kind && lossy(text) == shown.text
                })
        });
    if !same {
        return Err(stale());
    }
    let chosen: BTreeSet<(usize, usize)> = match part {
        LineSelection::Hunks(wanted) => {
            let lines = |ix: usize| {
                hunks
                    .get(ix)
                    .map(|(_, lines)| (0..lines.len()).map(move |line| (ix, line)))
            };
            let lines: Option<Vec<_>> = wanted.iter().map(|ix| lines(*ix)).collect();
            lines.ok_or_else(stale)?.into_iter().flatten().collect()
        }
        LineSelection::Lines(wanted) => wanted.iter().copied().collect(),
    };
    // Unchanged lines may be part of a dragged selection and mean nothing
    let mut left_out = false;
    let mut takes = vec![0; hunks.len()];
    for (ix, (_, lines)) in hunks.iter().enumerate() {
        for (line, _) in lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.kind != LineKind::Context)
        {
            if chosen.contains(&(ix, line)) {
                takes[ix] += 1;
            } else {
                left_out = true;
            }
        }
    }
    if chosen
        .iter()
        .any(|(hunk, line)| hunks.get(*hunk).is_none_or(|(_, lines)| *line >= lines.len()))
    {
        return Err(stale());
    }
    if takes.iter().all(|count| *count == 0) {
        return Err(GitError::invalid("no changed lines are selected"));
    }
    let mut kept = part_header(&header, left_out);
    for (ix, (heading, lines)) in hunks.iter().enumerate() {
        let changes = lines.iter().filter(|line| line.kind != LineKind::Context).count();
        if takes[ix] == changes {
            kept.extend_from_slice(heading);
            for line in lines {
                line.write(line.kind, line.no_newline, &mut kept);
            }
        } else if takes[ix] > 0 {
            let selected: Vec<bool> = (0..lines.len())
                .map(|line| chosen.contains(&(ix, line)))
                .collect();
            write_partial(heading, lines, &selected, &mut kept).ok_or_else(stale)?;
        }
    }
    Ok(kept)
}

/// Lines never bring a change of the mode along, and a file of which some are `left_out` is not deleted.
fn part_header(lines: &[&[u8]], left_out: bool) -> Vec<u8> {
    let deletion = b"deleted file mode ";
    let stays = left_out && lines.iter().any(|line| line.starts_with(deletion));
    let mut out = vec![];
    let mut name: &[u8] = b"";
    for line in lines {
        if let Some(old) = line.strip_prefix(b"--- ") {
            name = old;
        }
        if line.starts_with(b"old mode ") || line.starts_with(b"new mode ") {
            continue;
        }
        if stays && line.starts_with(deletion) {
            continue;
        }
        if stays && line.starts_with(b"+++ ") {
            // `a/name` or `"a/name"`
            let at = usize::from(name.first() == Some(&b'"'));
            out.extend_from_slice(b"+++ ");
            out.extend_from_slice(&name[..at]);
            out.push(b'b');
            out.extend_from_slice(&name[(at + 1).min(name.len())..]);
        } else {
            out.extend_from_slice(line);
        }
    }
    out
}

/// Writes a block of which only some lines are taken: the other added lines vanish, the other removed ones stay.
fn write_partial(heading: &[u8], lines: &[PatchLine], selected: &[bool], out: &mut Vec<u8>) -> Option<()> {
    // Lines with what becomes of them. Replacements are paired up as for staging, so that a selected one stands
    // where the old line was even when its neighbours are left out
    let mut kept: Vec<(LineKind, &PatchLine)> = vec![];
    let mut at = 0;
    while at < lines.len() {
        if lines[at].kind == LineKind::Context {
            kept.push((LineKind::Context, &lines[at]));
            at += 1;
            continue;
        }
        let run = |from: usize, kind: LineKind| {
            from + lines[from..].iter().take_while(|line| line.kind == kind).count()
        };
        let removed = at..run(at, LineKind::Removed);
        let added = removed.end..run(removed.end, LineKind::Added);
        at = added.end;
        for pair in 0..removed.len().max(added.len()) {
            if let Some(ix) = removed.clone().nth(pair) {
                let kind = if selected[ix] {
                    LineKind::Removed
                } else {
                    LineKind::Context
                };
                kept.push((kind, &lines[ix]));
            }
            if let Some(ix) = added.clone().nth(pair).filter(|ix| selected[*ix]) {
                kept.push((LineKind::Added, &lines[ix]));
            }
        }
    }
    let last_new = kept.iter().rposition(|(kind, _)| *kind != LineKind::Removed);
    let (mut old, mut new) = (0, 0);
    let mut body = vec![];
    for (ix, (kind, line)) in kept.iter().enumerate() {
        old += usize::from(*kind != LineKind::Added);
        new += usize::from(*kind != LineKind::Removed);
        // Only the last line of a file can lack its line break
        let ends_here = !line.no_newline || *kind == LineKind::Removed || last_new == Some(ix);
        match kind {
            LineKind::Context if !ends_here => {
                line.write(LineKind::Removed, true, &mut body);
                line.write(LineKind::Added, false, &mut body);
            }
            _ => line.write(*kind, line.no_newline && ends_here, &mut body),
        }
    }
    let text = heading.strip_prefix(b"@@ -")?;
    let end = text.windows(3).position(|part| part == b" @@")?;
    let ranges = std::str::from_utf8(&text[..end]).ok()?;
    let (before, after) = ranges.split_once(" +")?;
    let start = |range: &str| {
        range
            .split(',')
            .next()
            .and_then(|start| start.parse::<usize>().ok())
    };
    // A side without lines is numbered one lower
    let old_first = start(before)? + usize::from(before.ends_with(",0"));
    let new_first = start(after)? + usize::from(after.ends_with(",0"));
    let number = |first: usize, count: usize| first - usize::from(count == 0);
    out.extend_from_slice(
        format!(
            "@@ -{},{old} +{},{new}",
            number(old_first, old),
            number(new_first, new)
        )
        .as_bytes(),
    );
    out.extend_from_slice(&text[end..]);
    out.extend(body);
    Some(())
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

    fn line(kind: LineKind, text: &str) -> crate::model::DiffLine {
        crate::model::DiffLine {
            kind,
            old_line: None,
            new_line: None,
            text: text.into(),
            no_newline: false,
        }
    }

    fn shown(lines: Vec<crate::model::DiffLine>) -> Hunk {
        Hunk {
            old_start: 0,
            old_count: 0,
            new_start: 0,
            new_count: 0,
            section: String::new(),
            lines,
        }
    }

    #[test]
    fn blocks_are_cut_out_byte_for_byte() {
        use LineKind::{Added, Context, Removed};
        let patch = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-@@ -1 +1 @@\r\n+x\xff\n b\n\
@@ -9 +9 @@ fn\n-old\n\\ No newline at end of file\n+new\n";
        let both = [
            shown(vec![
                line(Removed, "@@ -1 +1 @@\r"),
                line(Added, "x\u{fffd}"),
                line(Context, "b"),
            ]),
            shown(vec![line(Removed, "old"), line(Added, "new")]),
        ];
        let blocks = |wanted: &[usize]| keep_part(patch, &LineSelection::Hunks(wanted.to_vec()), &both);
        let first = blocks(&[0]).unwrap();
        assert!(first.ends_with(b"@@ -1,2 +1,2 @@\n-@@ -1 +1 @@\r\n+x\xff\n b\n"));
        let second = blocks(&[1]).unwrap();
        assert!(second.ends_with(b"+++ b/f\n@@ -9 +9 @@ fn\n-old\n\\ No newline at end of file\n+new\n"));
        assert_eq!(blocks(&[0, 1]).unwrap(), patch);
        assert_eq!(blocks(&[2]).unwrap_err().code, ErrorCode::StalePlan);
        assert_eq!(blocks(&[]).unwrap_err().code, ErrorCode::InvalidArgument);
        let lines = |chosen: &[(usize, usize)], shown: &[Hunk]| {
            keep_part(patch, &LineSelection::Lines(chosen.to_vec()), shown)
        };
        let added = lines(&[(0, 1), (0, 2)], &both).unwrap();
        assert!(added.ends_with(b"@@ -1,2 +1,3 @@\n @@ -1 +1 @@\r\n+x\xff\n b\n"));
        assert_eq!(
            lines(&[(0, 2)], &both).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(lines(&[(0, 9)], &both).unwrap_err().code, ErrorCode::StalePlan);
        // Something else was on screen
        let mut other = both.clone();
        other[0].lines[1].text = "y".into();
        for shown in [&other[..], &both[..1]] {
            assert_eq!(lines(&[(0, 0)], shown).unwrap_err().code, ErrorCode::StalePlan);
        }
    }

    /// Neither shows in the lines that were chosen.
    #[cfg(unix)]
    #[test]
    fn lines_bring_neither_a_mode_nor_a_new_name() {
        use crate::testing::TestRepo;
        use std::os::unix::fs::PermissionsExt;
        let repo = TestRepo::new();
        let text = "a\n".repeat(20);
        repo.commit("run", &text, "one");
        repo.commit("old", &text.replace('a', "b"), "two");
        let from = repo.git(&["rev-parse", "HEAD"]);
        repo.write("run", format!("{text}new\n"));
        let mode = |bits| {
            let bits = std::fs::Permissions::from_mode(bits);
            std::fs::set_permissions(repo.path().join("run"), bits).unwrap();
        };
        mode(0o755);
        repo.git(&["mv", "old", "new"]);
        repo.write("new", format!("{}more\n", text.replace('a', "b")));
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "three"]);
        let to = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["reset", "-q", "--hard", &from]);
        let shown = DiffSource::Range {
            from: from.clone(),
            to: to.clone(),
            three_dot: false,
        };
        let source = TaskSource::Committed { from, to };
        let piece = |path: &str, old_path: Option<&str>| Piece {
            path: path.into(),
            old_path: old_path.map(str::to_owned),
            part: Some(LineSelection::Hunks(vec![0])),
            seen: repo
                .repo
                .file_diff(&shown, path, DiffOptions::default())
                .unwrap()
                .hunks,
        };
        let plan = repo
            .repo
            .inspect_acceptance(&source, &[piece("run", None)])
            .unwrap();
        repo.repo.accept_pieces(&plan).unwrap();
        assert_eq!(repo.read("run"), format!("{text}new\n"));
        assert_eq!(repo.git(&["diff", "--summary"]), "", "the mode is not taken");
        let renamed = [piece("new", Some("old"))];
        let error = repo.repo.inspect_acceptance(&source, &renamed).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    /// Every selection gives what staging the same lines gives, which works on the content instead of a patch.
    #[test]
    fn any_selection_of_lines_gives_what_staging_them_gives() {
        use crate::testing::TestRepo;
        let long = |first: &str, last: &str| format!("{first}{}{last}", "=\n".repeat(9));
        let cases = [
            (Some("a\nb\n".to_owned()), Some("A\nB\nC\n".to_owned())),
            (Some("a\nb".into()), Some("a\nB\nc".into())),
            (Some("a\nb\nc\n".into()), Some("A\r\nb".into())),
            (Some("a\nb".into()), Some("a\nb\nc\n".into())),
            (None, Some("one\ntwo\nthree".into())),
            (Some("one\ntwo\n".into()), None),
            (Some(long("a\nb\n", "y\nz")), Some(long("b\nB\n", "Z\n"))),
        ];
        for (before, after) in cases {
            let repo = TestRepo::new();
            repo.commit("base", "1\n", "base");
            if let Some(before) = &before {
                repo.commit("name [1] 图", before, "before");
            }
            let path = "name [1] 图";
            let old = repo.git(&["rev-parse", "HEAD"]);
            let full = repo.path().join(path);
            match &after {
                Some(after) => {
                    repo.write(path, after);
                }
                None => std::fs::remove_file(&full).unwrap(),
            }
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-q", "-m", "after"]);
            let source = TaskSource::Committed {
                from: old.clone(),
                to: repo.git(&["rev-parse", "HEAD"]),
            };
            repo.git(&["reset", "-q", "--mixed", &old]);
            let whole = repo
                .repo
                .file_diff(&DiffSource::Unstaged, path, DiffOptions::default())
                .unwrap()
                .hunks;
            let changed: Vec<(usize, usize)> = whole
                .iter()
                .enumerate()
                .flat_map(|(hunk, lines)| {
                    let lines = lines.lines.iter().enumerate();
                    lines
                        .filter(|(_, line)| line.kind != LineKind::Context)
                        .map(move |(line, _)| (hunk, line))
                })
                .collect();
            // A spread of them; every kind of line is in and out at least once
            let step = if changed.len() > 3 { 5 } else { 2 };
            for mask in (1..1_usize << changed.len()).step_by(step) {
                let chosen: Vec<_> = (0..changed.len())
                    .filter(|bit| mask & (1 << bit) != 0)
                    .map(|bit| changed[bit])
                    .collect();
                let part = LineSelection::Lines(chosen);
                repo.repo.stage_lines(path, &part).unwrap();
                let there = !repo.git(&["ls-files", "--", ":(literal)name [1] 图"]).is_empty();
                let wanted = there.then(|| {
                    let shown = crate::runner::Git::at(repo.path()).args(["show", ":name [1] 图"]);
                    shown.run().unwrap().stdout
                });
                repo.git(&["reset", "-q"]);
                // Back to where the task started
                match &before {
                    Some(before) => {
                        repo.write(path, before);
                    }
                    None => std::fs::remove_file(&full).unwrap(),
                }
                let piece = Piece {
                    path: path.into(),
                    old_path: None,
                    part: Some(part.clone()),
                    seen: whole.clone(),
                };
                let plan = repo.repo.inspect_acceptance(&source, &[piece]).unwrap();
                assert!(plan.check.fits(), "{part:?} {:?}", plan.check);
                // The same command as `accept_pieces`, without two snapshots each time
                let git = repo.repo.git().writes().args(["apply", "--whitespace=nowarn"]);
                git.stdin(plan.patch.clone()).run().unwrap();
                assert_eq!(std::fs::read(&full).ok(), wanted, "{before:?} {after:?} {part:?}");
                match &after {
                    Some(after) => {
                        repo.write(path, after);
                    }
                    None => {
                        let _ = std::fs::remove_file(&full);
                    }
                }
            }
        }
    }
}
