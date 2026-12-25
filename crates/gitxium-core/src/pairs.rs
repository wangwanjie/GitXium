//! Comparing any two files, texts or folders, whether or not they belong to a repository.

use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use encoding_rs::Encoding;
use serde::Serialize;

use crate::{
    bytes::{RawContent, RawSides, read_file},
    diff::{FORMAT_ARGS, Reading, diff_base, join, parse_patch, whitespace_flag},
    disk,
    encoding::{self, is_wide},
    error::{ErrorCode, GitError, Result},
    merge::files::{version_on_disk, with_undo},
    model::{ChangeKind, DiffOptions, FileChange, FileDiff},
    runner::{Cancel, Git},
    view::{FileView, Reach, WHOLE_BYTES, whole_options},
};

/// Folders with more files than this are only compared in part.
pub const MAX_FILES: usize = 200_000;

/// One side of a comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairSide {
    File(PathBuf),
    /// For example what is on the clipboard.
    Text(String),
    /// The other side is new or deleted.
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub old: PairSide,
    pub new: PairSide,
    /// Shown for the comparison; its extension decides about the syntax colors.
    pub name: String,
}

impl Pair {
    pub fn files(old: impl Into<PathBuf>, new: impl Into<PathBuf>) -> Self {
        let new = new.into();
        Self {
            old: PairSide::File(old.into()),
            name: file_name(&new),
            new: PairSide::File(new),
        }
    }

    /// The first `limit` bytes of both sides.
    pub fn raw_sides(&self, limit: u64) -> Result<RawSides> {
        let read = |side: &PairSide| -> Result<Option<RawContent>> {
            Ok(match side {
                PairSide::File(path) => Some(read_file(&resolved(path)?, limit)?),
                PairSide::Text(text) => Some(RawContent {
                    data: text.as_bytes()[..text.len().min(limit as usize)].to_vec(),
                    size: text.len() as u64,
                    lfs: None,
                }),
                PairSide::Nothing => None,
            })
        };
        Ok(RawSides {
            old: read(&self.old)?,
            new: read(&self.new)?,
        })
    }

    fn change(&self) -> FileChange {
        FileChange {
            path: self.name.clone(),
            old_path: None,
            kind: match (&self.old, &self.new) {
                (PairSide::Nothing, _) => ChangeKind::Added,
                (_, PairSide::Nothing) => ChangeKind::Deleted,
                _ => ChangeKind::Modified,
            },
            additions: None,
            deletions: None,
            is_submodule: false,
        }
    }

    /// The diff for reading, like `Repository::file_view`. Sides that are equal have no hunks.
    pub fn view(&self, options: DiffOptions, encoding: Option<&str>, reach: Reach) -> Result<FileView> {
        let chosen = encoding.map(encoding::find).transpose()?;
        let scratch = Scratch::new()?;
        let old = scratch.place(&self.old, "old")?;
        let new = scratch.place(&self.new, "new")?;
        let bytewise = chosen.filter(|encoding| *encoding != encoding_rs::UTF_8 && !is_wide(encoding));
        let read = |encoding| {
            let reading = Reading { options, encoding };
            view_files(scratch.dir.path(), old.as_deref(), new.as_deref(), reading, reach)
        };
        let mut view = read(bytewise)?;
        let mut shown = chosen;
        if view.diff.binary || view.diff.lossy && chosen.is_none() || chosen.is_some_and(is_wide) {
            let sides = self.raw_sides(WHOLE_BYTES)?;
            if view.diff.binary || chosen.is_some_and(is_wide) {
                if let Some(converted) =
                    converted(sides.old.as_ref(), sides.new.as_ref(), options, chosen, reach)?
                {
                    view = converted;
                    shown = None;
                }
            } else {
                let guess = [&sides.new, &sides.old]
                    .into_iter()
                    .flatten()
                    .filter_map(|side| encoding::decode(&side.data, None))
                    .map(|decoded| decoded.encoding)
                    .find(|encoding| *encoding != encoding_rs::UTF_8 && !is_wide(encoding));
                if let Some(guess) = guess {
                    view = FileView {
                        encoding: Some(guess.name()),
                        guessed: true,
                        ..read(Some(guess))?
                    };
                }
            }
        }
        if let Some(chosen) = shown {
            view.encoding = Some(chosen.name());
        }
        view.diff.change = FileChange {
            additions: view.diff.change.additions,
            deletions: view.diff.change.deletions,
            ..self.change()
        };
        Ok(view)
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Links lead to what they point to: whoever names a file means its content.
fn resolved(path: &Path) -> Result<PathBuf> {
    let missing = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            GitError::new(ErrorCode::NotFound, format!("not found: {}", path.display()))
                .with_hint("Check the path; the file may have been moved or deleted.")
        }
        _ => error.into(),
    };
    let full = dunce::canonicalize(path).map_err(missing)?;
    Ok(full)
}

/// A folder outside every repository, so that no attributes or settings of one take effect.
struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Result<Self> {
        Ok(Self {
            dir: tempfile::tempdir()?,
        })
    }

    fn place(&self, side: &PairSide, name: &str) -> Result<Option<PathBuf>> {
        Ok(match side {
            PairSide::File(path) => {
                let path = resolved(path)?;
                if !path.is_file() {
                    return Err(GitError::invalid(format!(
                        "not a regular file: {}",
                        path.display()
                    )));
                }
                Some(path)
            }
            PairSide::Text(text) => Some(self.write(name, text.as_bytes())?),
            PairSide::Nothing => None,
        })
    }

    fn write(&self, name: &str, data: &[u8]) -> Result<PathBuf> {
        let path = self.dir.path().join(name);
        fs::write(&path, data)?;
        Ok(path)
    }
}

fn empty_diff() -> FileDiff {
    FileDiff {
        change: FileChange {
            path: String::new(),
            old_path: None,
            kind: ChangeKind::Modified,
            additions: Some(0),
            deletions: Some(0),
            is_submodule: false,
        },
        old_mode: None,
        new_mode: None,
        binary: false,
        truncated: false,
        lossy: false,
        hunks: vec![],
    }
}

fn view_files(
    dir: &Path,
    old: Option<&Path>,
    new: Option<&Path>,
    reading: Reading,
    reach: Reach,
) -> Result<FileView> {
    let size = |path: Option<&Path>| {
        let meta = path.and_then(|path| path.metadata().ok());
        meta.map_or(0, |meta| meta.len())
    };
    let whole = Reading {
        options: whole_options(reading.options, reach),
        ..reading
    };
    let small = size(old).max(size(new)) <= reach.bytes();
    let (diff, rest) = join(
        || diff_files(dir, old, new, reading),
        || small.then(|| diff_files(dir, old, new, whole)).transpose(),
    );
    let diff = diff?;
    if old.is_none() || new.is_none() {
        return Ok(FileView::plain(diff));
    }
    Ok(FileView::plain(diff).with_whole(rest?, reach))
}

fn diff_files(dir: &Path, old: Option<&Path>, new: Option<&Path>, reading: Reading) -> Result<FileDiff> {
    let nothing = Path::new("/dev/null");
    let output = diff_base(Git::at(dir))
        // Compared as they are on disk, whatever the user wants for repositories
        .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
        .args(["diff", "--no-index"])
        .args(FORMAT_ARGS)
        .args(["--raw", "-p", "-z"])
        .arg(format!("-U{}", reading.options.context))
        .args(whitespace_flag(reading.options.whitespace()))
        .arg("--")
        .arg(old.unwrap_or(nothing))
        .arg(new.unwrap_or(nothing))
        .output()?;
    // Exits with 1 when the files differ
    if !(0..=1).contains(&output.code) {
        return Err(GitError::from_output(
            "git diff --no-index",
            &String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(parse_patch(&output.stdout, reading).unwrap_or_else(empty_diff))
}

/// Compares two texts after converting them to UTF-8. `None` when one of them is no text, or too large to convert.
pub(crate) fn converted(
    old: Option<&RawContent>,
    new: Option<&RawContent>,
    options: DiffOptions,
    chosen: Option<&'static Encoding>,
    reach: Reach,
) -> Result<Option<FileView>> {
    let scratch = Scratch::new()?;
    let mut found = None;
    let mut place = |side: Option<&RawContent>, name: &str| -> Result<Option<Option<PathBuf>>> {
        let Some(side) = side else {
            return Ok(Some(None));
        };
        if side.is_truncated() {
            return Ok(None);
        }
        let Some(decoded) = encoding::decode(&side.data, chosen) else {
            return Ok(None);
        };
        // An empty file says nothing about the encoding
        if !side.data.is_empty() {
            found = Some(decoded.encoding);
        }
        scratch
            .write(name, decoded.text.as_bytes())
            .map(|path| Some(Some(path)))
    };
    let (Some(old), Some(new)) = (place(old, "old")?, place(new, "new")?) else {
        return Ok(None);
    };
    let mut view = view_files(
        scratch.dir.path(),
        old.as_deref(),
        new.as_deref(),
        options.into(),
        reach,
    )?;
    if view.diff.binary {
        return Ok(None);
    }
    // What is shown is not what is stored
    view.diff.lossy = true;
    view.encoding = found.map(Encoding::name);
    view.guessed = chosen.is_none();
    Ok(Some(view))
}

// ---- Folders ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderComparison {
    /// Files that differ, by path. Files are never matched under another name.
    pub files: Vec<FileChange>,
    /// Files that are the same on both sides.
    pub same: usize,
    /// There are more files than are compared.
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File(u64),
    Link,
}

/// Which files differ between two folders. Leaves out `.git` and does not follow links.
pub fn compare_folders(old: &Path, new: &Path, cancel: &Cancel) -> Result<FolderComparison> {
    let list = |folder: &Path| -> Result<(PathBuf, BTreeMap<String, Kind>, bool)> {
        let folder = resolved(folder)?;
        if !folder.is_dir() {
            return Err(GitError::invalid(format!("not a folder: {}", folder.display())));
        }
        let (files, truncated) = walk(&folder, cancel)?;
        Ok((folder, files, truncated))
    };
    let (old, new) = join(|| list(old), || list(new));
    let ((old_root, old, old_cut), (new_root, mut new, new_cut)) = (old?, new?);
    let mut comparison = FolderComparison {
        files: vec![],
        same: 0,
        truncated: old_cut || new_cut,
    };
    let change = |path: String, kind: ChangeKind| FileChange {
        path,
        old_path: None,
        kind,
        additions: None,
        deletions: None,
        is_submodule: false,
    };
    for (path, before) in old {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let Some(after) = new.remove(&path) else {
            // Beyond the limit nothing is known about the other side
            if !comparison.truncated {
                comparison.files.push(change(path, ChangeKind::Deleted));
            }
            continue;
        };
        let (one, other) = (old_root.join(&path), new_root.join(&path));
        let kind = match (before, after) {
            (Kind::File(one), Kind::File(other)) if one != other => Some(ChangeKind::Modified),
            (Kind::File(_), Kind::File(_)) => (!same_content(&one, &other)?).then_some(ChangeKind::Modified),
            (Kind::Link, Kind::Link) => {
                (fs::read_link(&one)? != fs::read_link(&other)?).then_some(ChangeKind::Modified)
            }
            _ => Some(ChangeKind::TypeChanged),
        };
        match kind {
            Some(kind) => comparison.files.push(change(path, kind)),
            None => comparison.same += 1,
        }
    }
    if !comparison.truncated {
        let added = new.into_keys().map(|path| change(path, ChangeKind::Added));
        comparison.files.extend(added);
    }
    comparison.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(comparison)
}

fn cancelled() -> GitError {
    GitError::new(ErrorCode::Cancelled, "cancelled")
}

/// Files by their path with `/` between folders.
fn walk(root: &Path, cancel: &Cancel) -> Result<(BTreeMap<String, Kind>, bool)> {
    let mut files = BTreeMap::new();
    let mut open = vec![(root.to_owned(), String::new())];
    while let Some((folder, prefix)) = open.pop() {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let path = format!("{prefix}{}", name.to_string_lossy());
            let meta = entry.metadata()?;
            if meta.is_dir() {
                open.push((entry.path(), format!("{path}/")));
                continue;
            }
            let kind = if meta.is_symlink() {
                Kind::Link
            } else if meta.is_file() {
                Kind::File(meta.len())
            } else {
                // Pipes and devices have no content to compare
                continue;
            };
            if files.len() == MAX_FILES {
                return Ok((files, true));
            }
            files.insert(path, kind);
        }
    }
    Ok((files, false))
}

fn same_content(one: &Path, other: &Path) -> Result<bool> {
    let (mut one, mut other) = (fs::File::open(one)?, fs::File::open(other)?);
    let (mut left, mut right) = (vec![0; 64 << 10], vec![0; 64 << 10]);
    loop {
        let count = one.read(&mut left)?;
        if count == 0 {
            return Ok(other.read(&mut right)? == 0);
        }
        match other.read_exact(&mut right[..count]) {
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            result => result?,
        }
        if left[..count] != right[..count] {
            return Ok(false);
        }
    }
}

/// The pair for one file of a folder comparison.
pub fn in_folders(old: &Path, new: &Path, change: &FileChange) -> Pair {
    let side = |root: &Path, there: bool| {
        if there {
            PairSide::File(root.join(&change.path))
        } else {
            PairSide::Nothing
        }
    };
    Pair {
        old: side(old, change.kind != ChangeKind::Added),
        new: side(new, change.kind != ChangeKind::Deleted),
        name: change.path.clone(),
    }
}

/// Making one side of a folder comparison like the other for one file. Worked out first, so that it can be confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    from: PathBuf,
    to: PathBuf,
    versions: [Option<String>; 2],
}

impl Transfer {
    /// `to_new` makes the new folder like the old one, otherwise it is the other way around.
    pub fn new(old: &Path, new: &Path, path: &str, to_new: bool) -> Result<Self> {
        let (source, target) = if to_new { (old, new) } else { (new, old) };
        let (from, to) = (resolved(source)?.join(path), resolved(target)?.join(path));
        let transfer = Self {
            versions: [state_of(&from)?, state_of(&to)?],
            from,
            to,
        };
        if transfer.versions == [None, None] {
            return Err(GitError::new(ErrorCode::NotFound, format!("not found: {path}")));
        }
        transfer.check_inside(&resolved(target)?)?;
        Ok(transfer)
    }

    pub fn target(&self) -> &Path {
        &self.to
    }

    /// There is a file that would be replaced or deleted.
    pub fn is_destructive(&self) -> bool {
        self.versions[1].is_some()
    }

    /// The side it is made like has no such file.
    pub fn deletes(&self) -> bool {
        self.versions[0].is_none()
    }

    /// A link among the folders could lead anywhere.
    fn check_inside(&self, root: &Path) -> Result<()> {
        let mut folder = self.to.parent();
        while let Some(known) = folder.filter(|folder| folder.symlink_metadata().is_err()) {
            folder = known.parent();
        }
        let known = folder.map(dunce::canonicalize).transpose()?;
        if known.is_some_and(|known| known.starts_with(root)) {
            Ok(())
        } else {
            Err(GitError::invalid(format!(
                "path leaves the folder: {}",
                self.to.display()
            )))
        }
    }

    /// Fails and changes nothing when either file is no longer as it was. Returns whether a repository can undo it.
    pub fn run(&self) -> Result<bool> {
        let check = || {
            if [state_of(&self.from)?, state_of(&self.to)?] == self.versions {
                Ok(())
            } else {
                Err(GitError::stale(self.to.display()))
            }
        };
        with_undo(&self.to, check, || {
            if self.deletes() {
                fs::remove_file(&self.to)?;
            } else {
                disk::copy(&self.from, &self.to)?;
            }
            Ok(())
        })
    }
}

/// Tells a file or link from any other. `None` where there is nothing.
fn state_of(path: &Path) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Ok(known) if known.is_symlink() => Ok(Some(format!("link {:?}", fs::read_link(path)?))),
        Ok(known) if known.is_file() => Ok(Some(format!(
            "file {:?} {}",
            known.permissions(),
            version_on_disk(path)?
        ))),
        Ok(_) => Err(GitError::invalid(format!(
            "not a regular file: {}",
            path.display()
        ))),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LineKind;

    fn folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        dir
    }

    fn changes(view: &FileView) -> Vec<(LineKind, &str)> {
        let lines = view.diff.hunks.iter().flat_map(|hunk| &hunk.lines);
        lines
            .filter(|line| line.kind != LineKind::Context)
            .map(|line| (line.kind, line.text.as_str()))
            .collect()
    }

    /// Windows does not allow quotes in names.
    const UNUSUAL: &str = if cfg!(windows) {
        "-a '中文'.txt"
    } else {
        "-a \"中文\".txt"
    };

    #[test]
    fn two_files_with_unusual_names_outside_of_any_repository() {
        let long: String = (0..50).map(|n| format!("{n}\n")).collect();
        let changed = long.replace("25\n", "changed");
        let dir = folder(&[(UNUSUAL, long.as_bytes()), ("b c.txt", changed.as_bytes())]);
        let pair = Pair::files(dir.path().join(UNUSUAL), dir.path().join("b c.txt"));
        let view = pair.view(DiffOptions::default(), None, Reach::Short).unwrap();
        assert_eq!(view.diff.change.path, "b c.txt");
        assert_eq!(
            changes(&view),
            [
                (LineKind::Removed, "25"),
                (LineKind::Removed, "26"),
                (LineKind::Added, "changed26")
            ]
        );
        assert_eq!(view.whole.unwrap()[0].lines.len(), 51);
    }

    #[test]
    fn line_endings_and_missing_newlines_count() {
        let dir = folder(&[("a", b"one\ntwo"), ("b", b"one\r\ntwo\n")]);
        let pair = Pair::files(dir.path().join("a"), dir.path().join("b"));
        let view = pair.view(DiffOptions::default(), None, Reach::Short).unwrap();
        assert_eq!(changes(&view).len(), 4);
        assert_eq!(changes(&view)[2], (LineKind::Added, "one\r"));
        let same = Pair::files(dir.path().join("a"), dir.path().join("a"));
        let view = same.view(DiffOptions::default(), None, Reach::Short).unwrap();
        assert!(view.diff.hunks.is_empty() && !view.diff.binary);
    }

    #[test]
    fn text_from_the_clipboard_and_other_encodings() {
        let gbk =
            encoding::encode("第一行文字\n第二行文字\n", encoding::find("gbk").unwrap(), false).unwrap();
        let dir = folder(&[("a.txt", &gbk), ("bin", b"\0\x01")]);
        let mut pair = Pair {
            old: PairSide::File(dir.path().join("a.txt")),
            new: PairSide::Text("x\n".into()),
            name: "a.txt".into(),
        };
        let view = pair.view(DiffOptions::default(), None, Reach::Short).unwrap();
        assert_eq!((view.encoding, view.guessed), (Some("gb18030"), true));
        assert_eq!(changes(&view)[0], (LineKind::Removed, "第一行文字"));
        pair.old = PairSide::File(dir.path().join("bin"));
        assert!(
            pair.view(DiffOptions::default(), None, Reach::Short)
                .unwrap()
                .diff
                .binary
        );
        assert_eq!(pair.raw_sides(1).unwrap().old.unwrap().size, 2);
        pair.old = PairSide::Nothing;
        let view = pair.view(DiffOptions::default(), None, Reach::Short).unwrap();
        assert_eq!(view.diff.change.kind, ChangeKind::Added);
        pair.old = PairSide::File(dir.path().join("gone"));
        let error = pair.view(DiffOptions::default(), None, Reach::Short).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        pair.old = PairSide::File(dir.path().to_owned());
        assert!(pair.view(DiffOptions::default(), None, Reach::Short).is_err());
    }

    #[test]
    fn folders_list_what_differs() {
        let old = folder(&[
            ("same", b"1"),
            ("sub/changed", b"1"),
            ("sub/size", b"1"),
            ("gone", b"1"),
            (".git/config", b"1"),
        ]);
        let new = folder(&[
            ("same", b"1"),
            ("sub/changed", b"2"),
            ("sub/size", b"12"),
            ("new", b"1"),
        ]);
        let comparison = compare_folders(old.path(), new.path(), &Cancel::new()).unwrap();
        let found: Vec<_> = comparison
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.kind))
            .collect();
        assert_eq!(
            found,
            [
                ("gone", ChangeKind::Deleted),
                ("new", ChangeKind::Added),
                ("sub/changed", ChangeKind::Modified),
                ("sub/size", ChangeKind::Modified),
            ]
        );
        assert_eq!((comparison.same, comparison.truncated), (1, false));
        for file in &comparison.files {
            let pair = in_folders(old.path(), new.path(), file);
            let view = pair.view(DiffOptions::default(), None, Reach::Short).unwrap();
            assert_eq!(view.diff.change.kind, file.kind);
            assert!(!view.diff.hunks.is_empty());
        }
        let stop = Cancel::new();
        stop.cancel();
        let error = compare_folders(old.path(), new.path(), &stop).unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(compare_folders(&old.path().join("same"), new.path(), &Cancel::new()).is_err());
    }

    #[test]
    fn a_file_is_taken_over_only_as_it_was_shown() {
        let old = folder(&[("both", b"old"), ("sub/only", b"1")]);
        let new = folder(&[("both", b"new")]);
        let to_new = |path: &str| Transfer::new(old.path(), new.path(), path, true).unwrap();
        let read = |name: &str| fs::read(new.path().join(name)).ok();
        let transfer = to_new("both");
        assert!(transfer.is_destructive() && !transfer.deletes());
        fs::write(new.path().join("both"), "edited").unwrap();
        assert_eq!(transfer.run().unwrap_err().code, ErrorCode::StalePlan);
        assert_eq!(read("both").as_deref(), Some(&b"edited"[..]));
        assert!(!to_new("both").run().unwrap());
        assert_eq!(read("both").as_deref(), Some(&b"old"[..]));
        let added = to_new("sub/only");
        assert!(!added.is_destructive());
        added.run().unwrap();
        assert_eq!(read("sub/only").as_deref(), Some(&b"1"[..]));
        // The other side does not have it, so becoming like it means deleting
        fs::remove_file(old.path().join("sub/only")).unwrap();
        let removed = to_new("sub/only");
        assert!(removed.deletes() && removed.is_destructive());
        removed.run().unwrap();
        assert_eq!(read("sub/only"), None);
        assert!(Transfer::new(old.path(), new.path(), "sub/only", true).is_err());
        let comparison = compare_folders(old.path(), new.path(), &Cancel::new()).unwrap();
        assert!(comparison.files.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_taken_over_as_links_and_never_followed_out_of_the_folder() {
        use std::os::unix::fs::symlink;
        let old = folder(&[("sub/f", b"1")]);
        let (new, outside) = (folder(&[]), folder(&[]));
        symlink("sub/f", old.path().join("link")).unwrap();
        Transfer::new(old.path(), new.path(), "link", true)
            .unwrap()
            .run()
            .unwrap();
        assert_eq!(
            fs::read_link(new.path().join("link")).unwrap(),
            Path::new("sub/f")
        );
        symlink(outside.path(), new.path().join("sub")).unwrap();
        assert!(Transfer::new(old.path(), new.path(), "sub/f", true).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_file_taken_over_into_a_repository_can_be_brought_back() {
        let repo = crate::testing::TestRepo::new();
        repo.commit("f", "one\n", "one");
        let other = folder(&[("f", b"two\n")]);
        let transfer = Transfer::new(other.path(), repo.path(), "f", true).unwrap();
        assert!(transfer.run().unwrap());
        assert_eq!(repo.read("f"), "two\n");
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("f"), "one\n");
    }
}
