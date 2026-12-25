//! The files behind a merge: reading them, finding out what cannot be merged as text, and saving without ever writing
//! over something nobody has seen.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use memchr::memchr_iter;

use super::Plan;
use crate::{
    disk,
    edit::{EditableFile, version},
    error::{ErrorCode, GitError, Result},
    journal::{Raw, nul_joined},
    repo::Repository,
};

/// Larger files are only offered as a whole.
pub const MAX_BYTES: u64 = 32 << 20;
/// No editor stays usable with more.
pub const MAX_LINES: usize = 500_000;
/// Data in one endless line. Laying it out would stop the window.
pub const MAX_LINE_BYTES: usize = 20_000;

/// One version to merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    File(PathBuf),
    /// A file named by Git, which may be a copy that is gone afterwards, or stand for no file at all.
    Handed(PathBuf),
    /// For example the file in another revision.
    Data(Arc<[u8]>),
    /// The file does not exist in this version.
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inputs {
    pub left: Source,
    pub right: Source,
    /// The common ancestor. `None` only compares two versions with each other.
    pub base: Option<Source>,
    /// The names of both sides.
    pub labels: [String; 2],
}

/// Why a merge line by line is not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unfit {
    /// Binary, or in an encoding that would not survive being written again.
    NoText,
    TooLarge,
    LongLines,
}

/// One version as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The file itself, behind any links.
    pub path: Option<PathBuf>,
    /// `None` where the file does not exist.
    pub size: Option<u64>,
    /// How the text is written; without the text itself. `None` for files that are no text.
    pub format: Option<EditableFile>,
    /// Identifies the bytes that were read; empty where there is no file.
    pub version: String,
}

#[derive(Debug, Clone)]
pub struct Opened {
    pub plan: std::result::Result<Arc<Plan>, Unfit>,
    pub left: Version,
    pub right: Version,
    /// The bytes of both sides are the same.
    pub is_same: bool,
}

/// Where a result goes, and what it may replace there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Encoding, line endings and byte order mark of the result.
    pub format: EditableFile,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The target as it is now, for saving again.
    pub target: Target,
    /// The repository the file is in can undo this.
    pub undoable: bool,
}

fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The file behind links. One that does not exist yet is known by its folder.
fn behind_links(path: &Path) -> Result<PathBuf> {
    match dunce::canonicalize(path) {
        Err(error) if missing(&error) => {
            if path.symlink_metadata().is_ok() {
                return Err(
                    GitError::invalid(format!("the link leads nowhere: {}", path.display()))
                        .with_hint("Repair or remove the link first."),
                );
            }
            let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(GitError::invalid(format!("not a file: {}", path.display())));
            };
            Ok(dunce::canonicalize(folder)
                .unwrap_or_else(|_| folder.to_owned())
                .join(name))
        }
        found => Ok(found?),
    }
}

struct Read {
    version: Version,
    data: std::result::Result<Vec<u8>, Unfit>,
}

/// The name by which Git says that there is no file.
pub fn is_nothing(path: &Path) -> bool {
    let is = |name: &str| path.as_os_str().eq_ignore_ascii_case(name);
    is("/dev/null") || cfg!(windows) && (is("nul") || is(r"\\.\nul"))
}

/// Whether Git made this copy only to hand it over. Such a file goes with the command, and a result saved there with it.
fn is_copy(path: &Path) -> bool {
    let folder = path.parent();
    let name = folder.and_then(Path::file_name).unwrap_or_default();
    if name.to_string_lossy().starts_with("git-blob-") {
        return true;
    }
    // Older versions of Git put them right into the folder for temporary files, where a repository may be as well
    let temporary = dunce::canonicalize(std::env::temp_dir());
    temporary.is_ok_and(|temporary| path.starts_with(temporary))
        && folder.and_then(|folder| Repository::open(folder).ok()).is_none()
}

fn read(source: &Source) -> Result<Read> {
    let of = |path: Option<PathBuf>, data: Vec<u8>| Read {
        version: Version {
            path,
            size: Some(data.len() as u64),
            format: None,
            version: version(&data),
        },
        data: Ok(data),
    };
    match source {
        Source::Handed(path) if is_nothing(path) => read(&Source::Nothing),
        Source::Handed(path) => {
            let mut read = read(&Source::File(path.clone()))?;
            read.version.path = read.version.path.filter(|path| !is_copy(path));
            Ok(read)
        }
        Source::Nothing => Ok(Read {
            version: Version {
                path: None,
                size: None,
                format: None,
                version: String::new(),
            },
            data: Ok(vec![]),
        }),
        Source::Data(data) => Ok(of(None, data.to_vec())),
        Source::File(path) => {
            let path = dunce::canonicalize(path).map_err(|error| {
                if missing(&error) {
                    GitError::new(ErrorCode::NotFound, format!("not found: {}", path.display()))
                        .with_hint("Check the path; the file may have been moved or deleted.")
                } else {
                    error.into()
                }
            })?;
            let known = path.metadata()?;
            // Opening a pipe would wait for someone to write into it
            if !known.is_file() {
                return Err(GitError::invalid(format!(
                    "not a regular file: {}",
                    path.display()
                )));
            }
            if known.len() > MAX_BYTES {
                return Ok(Read {
                    version: Version {
                        size: Some(known.len()),
                        format: None,
                        version: version_on_disk(&path)?,
                        path: Some(path),
                    },
                    data: Err(Unfit::TooLarge),
                });
            }
            let data = fs::read(&path)?;
            Ok(of(Some(path), data))
        }
    }
}

/// Identifies what is at a path now. Empty when there is nothing.
pub fn version_on_disk(path: &Path) -> Result<String> {
    use sha2::{Digest as _, Sha256};
    let mut file = match fs::File::open(path) {
        Err(error) if missing(&error) => return Ok(String::new()),
        file => file?,
    };
    let mut hash = Sha256::new();
    // In pieces, as it may be larger than memory
    let mut piece = vec![0; 1 << 20];
    loop {
        let count = io::Read::read(&mut file, &mut piece)?;
        if count == 0 {
            break;
        }
        hash.update(&piece[..count]);
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Takes the text out of what was read, or says why there is none to merge.
fn text_of(read: &mut Read, encoding: Option<&str>) -> std::result::Result<String, Unfit> {
    let data = std::mem::replace(&mut read.data, Ok(vec![]))?;
    let mut lines = memchr_iter(b'\n', &data).chain(std::iter::once(data.len()));
    let (mut count, mut start) = (0, 0);
    let is_long = lines.any(|end| {
        let length = end - start;
        start = end + 1;
        count += 1;
        length > MAX_LINE_BYTES
    });
    // The encoding decides first, as a picture may well have long lines, too
    let file = EditableFile::new("", &data, encoding).map_err(|_| Unfit::NoText)?;
    if is_long {
        return Err(Unfit::LongLines);
    }
    if count > MAX_LINES {
        return Err(Unfit::TooLarge);
    }
    let (text, format) = file.into_parts();
    read.version.format = Some(format);
    Ok(text)
}

/// Reads the versions and works out what differs. `encoding` is for files that are not recognized as what they are.
pub fn open(inputs: &Inputs, encoding: Option<&str>) -> Result<Opened> {
    let (mut left, mut right) = (read(&inputs.left)?, read(&inputs.right)?);
    let mut base = inputs.base.as_ref().map(read).transpose()?;
    let is_same = left.version.version == right.version.version;
    let plan = (|| {
        let texts = (text_of(&mut left, encoding), text_of(&mut right, encoding));
        let (ours, theirs) = (texts.0?, texts.1?);
        let Some(base) = &mut base else {
            return Ok(Plan::two_way(ours, theirs));
        };
        let labels = inputs.labels.clone();
        // Git hands over an empty file when both sides added theirs
        if base.version.size.unwrap_or(0) == 0 {
            return Ok(Plan::unrelated(ours, theirs, labels));
        }
        Ok(Plan::three_way(text_of(base, encoding)?, ours, theirs, labels))
    })();
    Ok(Opened {
        plan: plan.map(Arc::new),
        left: left.version,
        right: right.version,
        is_same,
    })
}

impl Version {
    /// Saving over this version. `None` when it is no file on disk or no text.
    pub fn target(&self) -> Option<Target> {
        let format = self.format.as_ref()?;
        Some(Target {
            format: EditableFile {
                version: self.version.clone(),
                ..format.clone()
            },
            path: self.path.clone()?,
        })
    }
}

/// A place for a file, and what was there when somebody looked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub path: PathBuf,
    /// Empty where there was nothing.
    pub version: String,
}

impl Slot {
    /// Looks at a place now. Whoever does this right before writing agrees to replace whatever is there.
    pub fn at(path: &Path) -> Result<Self> {
        let path = behind_links(path)?;
        Ok(Self {
            version: version_on_disk(&path)?,
            path,
        })
    }

    /// The same place for a result that is written like `format`.
    pub fn target(self, format: &EditableFile) -> Target {
        Target {
            format: EditableFile {
                version: self.version,
                ..format.clone()
            },
            path: self.path,
        }
    }
}

impl Repository {
    /// A file of the worktree for a merge. A link is what Git has of it, the place it leads to: the file behind it may
    /// belong to somebody else, and nothing here could take back a change of it.
    pub fn merge_source(&self, path: &str) -> Result<Source> {
        crate::diff::check_path(path)?;
        let full = self.root().join(path);
        self.check_inside(&full, path)?;
        match full.symlink_metadata() {
            Ok(known) if known.is_symlink() => {
                let target = fs::read_link(&full)?.into_os_string().into_encoded_bytes();
                Ok(Source::Data(target.into()))
            }
            Err(error) if missing(&error) => Ok(Source::Nothing),
            Err(error) => Err(error.into()),
            Ok(_) => Ok(Source::File(full)),
        }
    }
}

impl Target {
    pub fn is_current(&self) -> Result<bool> {
        Ok(version_on_disk(&self.path)? == self.format.version)
    }
}

/// Writes a result, unless the target is no longer what it was when it was read.
pub fn save(target: &Target, text: &str) -> Result<Saved> {
    let data = target.format.bytes(text)?;
    let undoable = if version(&data) == target.format.version && target.is_current()? {
        // Nothing to write, and nothing that could be undone
        false
    } else {
        replace(&target.path, &target.format.version, &data)?
    };
    Ok(Saved {
        target: Target {
            format: EditableFile {
                version: version(&data),
                ..target.format.clone()
            },
            path: target.path.clone(),
        },
        undoable,
    })
}

/// Puts one whole version into a place that still is as it was. For files that are not merged line by line.
pub fn save_whole(source: &Source, slot: &Slot) -> Result<bool> {
    let Slot { path, version } = slot;
    match source {
        Source::Handed(from) if is_nothing(from) => save_whole(&Source::Nothing, slot),
        Source::Data(data) => replace(path, version, data),
        Source::File(from) | Source::Handed(from) => {
            replace(path, version, &fs::read(dunce::canonicalize(from)?)?)
        }
        Source::Nothing => {
            let check = || check(path, version);
            with_undo(path, check, || Ok(fs::remove_file(path)?))
        }
    }
}

fn check(path: &Path, expected: &str) -> Result<()> {
    if version_on_disk(path)? == expected {
        Ok(())
    } else {
        Err(GitError::stale(path.display()))
    }
}

fn replace(path: &Path, expected: &str, data: &[u8]) -> Result<bool> {
    with_undo(path, || check(path, expected), || Ok(disk::replace(path, data)?))
}

/// Changes one file on disk. Within a repository that is a step like any other, which can be undone. Files that
/// snapshots leave out are changed all the same, as they would be outside of a repository; the answer tells which of
/// both it was.
pub(crate) fn with_undo(
    path: &Path,
    check: impl Fn() -> Result<()>,
    change: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    // Looking first keeps a refusal out of the journal
    check()?;
    let Some((repo, name)) = owner(path) else {
        change()?;
        return Ok(false);
    };
    repo.mutate("merge.save", &name, |_| {
        check()?;
        change()
    })?;
    Ok(true)
}

/// The repository that can take back a change of this file, and the name of the file in it.
fn owner(path: &Path) -> Option<(Repository, String)> {
    let mut folder = path.parent()?;
    while !folder.is_dir() {
        folder = folder.parent()?;
    }
    let repo = Repository::open(folder).ok().filter(|repo| !repo.is_bare())?;
    let root = dunce::canonicalize(repo.root()).ok()?;
    let name = path.strip_prefix(root).ok()?.to_str()?;
    let name = if cfg!(windows) {
        name.replace('\\', "/")
    } else {
        name.to_owned()
    };
    crate::diff::check_path(&name).ok()?;
    let raw = Raw::from(name.as_str());
    repo.refuse_unsaveable([&raw]).ok()?;
    // Snapshots leave ignored files out
    let ignored = repo
        .git()
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(nul_joined([&raw]))
        .output()
        .ok()?;
    ignored.stdout.is_empty().then_some((repo, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        encoding,
        merge::{Choice, Draft, Kind},
        testing::TestRepo,
    };

    fn inputs(left: &Path, right: &Path) -> Inputs {
        Inputs {
            left: Source::File(left.to_owned()),
            right: Source::File(right.to_owned()),
            base: None,
            labels: Default::default(),
        }
    }

    fn data(text: &[u8]) -> Source {
        Source::Data(text.into())
    }

    /// Everything of one side, written like that side.
    fn everything(opened: &Opened, choice: Choice) -> String {
        let (draft, mut text) = Draft::new(opened.plan.clone().unwrap());
        let edit = draft.choose_all(choice, |range| text[range].to_owned());
        if let Some((_, edit)) = edit {
            text.replace_range(edit.range, &edit.text);
        }
        text
    }

    #[test]
    fn taking_all_of_a_side_writes_its_very_bytes() {
        let wide = |text: &str| encoding::encode(text, encoding::find("utf-16le").unwrap(), true).unwrap();
        let gbk = |text: &str| encoding::encode(text, encoding::find("gbk").unwrap(), false).unwrap();
        let versions: Vec<Vec<u8>> = vec![
            b"a\nb\nc\n".to_vec(),
            b"a\r\nB\r\nc".to_vec(),
            b"a\r\nb\nc\r\n".to_vec(),
            b"\xef\xbb\xbfa\nx\n".to_vec(),
            wide("a\r\n二\r\n"),
            gbk("第一行文字\n第二行文字\n"),
            b"".to_vec(),
            b"\n".to_vec(),
        ];
        let folder = tempfile::tempdir().unwrap();
        for (ix, left) in versions.iter().enumerate() {
            for right in &versions {
                let (a, b) = (folder.path().join("a"), folder.path().join("b"));
                fs::write(&a, left).unwrap();
                fs::write(&b, right).unwrap();
                let opened = open(&inputs(&a, &b), None).unwrap();
                assert_eq!(opened.is_same, left == right);
                for (choice, side, bytes) in [
                    (Choice::Left, &opened.left, left),
                    (Choice::Right, &opened.right, right),
                ] {
                    let format = side.format.as_ref().unwrap();
                    let target = Slot::at(&folder.path().join("out")).unwrap().target(format);
                    let saved = save(&target, &everything(&opened, choice)).unwrap();
                    assert!(!saved.undoable);
                    assert_eq!(&fs::read(&saved.target.path).unwrap(), bytes, "{ix} {choice:?}");
                    assert!(saved.target.is_current().unwrap());
                }
            }
        }
    }

    #[test]
    fn a_target_changed_meanwhile_is_not_written_over() {
        let folder = tempfile::tempdir().unwrap();
        let (a, b) = (folder.path().join("a"), folder.path().join("b"));
        fs::write(&a, "one\n").unwrap();
        fs::write(&b, "two\n").unwrap();
        let opened = open(&inputs(&a, &b), None).unwrap();
        fs::write(&a, "somebody else\n").unwrap();
        let target = opened.left.target().unwrap();
        assert_eq!(save(&target, "mine\n").unwrap_err().code, ErrorCode::StalePlan);
        fs::remove_file(&a).unwrap();
        assert_eq!(save(&target, "mine\n").unwrap_err().code, ErrorCode::StalePlan);
        assert!(!a.exists());
        // Named again, whatever is there may go
        let target = Slot::at(&a).unwrap().target(&target.format);
        save(&target, "mine\n").unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"mine\n");
        // A new file that appeared in the meantime counts as well
        let target = Slot::at(&folder.path().join("new"))
            .unwrap()
            .target(&target.format);
        fs::write(&target.path, "x").unwrap();
        assert!(save(&target, "mine\n").is_err());
    }

    #[test]
    fn a_file_of_a_repository_can_be_brought_back() {
        let repo = TestRepo::new();
        repo.commit(".gitignore", "ignored\n", "ignore");
        repo.commit("dir/f", "one\n", "one");
        repo.write("dir/f", "not committed\n");
        repo.write("ignored", "x\n");
        let path = |name: &str| repo.path().join(name);
        let opened = open(&inputs(&path("dir/f"), &path("ignored")), None).unwrap();
        let saved = save(&opened.left.target().unwrap(), "merged\n").unwrap();
        assert!(saved.undoable);
        let entry = repo.repo.journal(1).unwrap().remove(0);
        assert_eq!(
            (entry.action.as_str(), entry.target.as_str()),
            ("merge.save", "dir/f")
        );
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("dir/f"), "not committed\n");
        // Nothing keeps ignored files, and that is told
        assert!(!save(&opened.right.target().unwrap(), "y\n").unwrap().undoable);
        assert_eq!(repo.read("ignored"), "y\n");
    }

    #[test]
    fn what_is_no_text_is_only_offered_as_a_whole() {
        let long = vec![b'a'; MAX_LINE_BYTES + 1];
        let many = "\n".repeat(MAX_LINES + 1);
        for (bytes, reason) in [
            (&b"a\0b"[..], Unfit::NoText),
            (&long, Unfit::LongLines),
            (many.as_bytes(), Unfit::TooLarge),
        ] {
            let inputs = Inputs {
                left: data(bytes),
                right: data(b"text\n"),
                base: None,
                labels: Default::default(),
            };
            assert_eq!(open(&inputs, None).unwrap().plan.unwrap_err(), reason);
        }
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("f");
        let empty = Slot::at(&path).unwrap();
        save_whole(&data(b"a\0b"), &empty).unwrap();
        assert!(save_whole(&data(b"c"), &empty).is_err());
        save_whole(&Source::Nothing, &Slot::at(&path).unwrap()).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn files_added_on_both_sides_are_open_where_they_differ() {
        let inputs = Inputs {
            left: data(b"same\nleft\n"),
            right: data(b"same\nright\n"),
            base: Some(data(b"")),
            labels: ["l".into(), "r".into()],
        };
        let plan = open(&inputs, None).unwrap().plan.unwrap();
        let kinds: Vec<Kind> = plan.sections().iter().map(|section| section.kind).collect();
        assert_eq!(kinds, [Kind::Same, Kind::Conflict]);
        assert_eq!(Draft::new(plan).0.undecided(), Some(1));
        let gone = Inputs {
            left: Source::File("/nowhere/f".into()),
            ..inputs
        };
        assert_eq!(open(&gone, None).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn copies_made_by_git_are_no_place_for_a_result() {
        let repo = TestRepo::new();
        repo.write("f", "real\n");
        let folder = tempfile::tempdir().unwrap();
        let blob = folder.path().join("git-blob-x1/f");
        fs::create_dir_all(blob.parent().unwrap()).unwrap();
        fs::write(&blob, "copy\n").unwrap();
        let older = folder.path().join("a1b2c3_f");
        fs::write(&older, "copy\n").unwrap();
        let handed = |left: &Path| Inputs {
            left: Source::Handed(left.to_owned()),
            right: Source::Handed(repo.path().join("f")),
            base: None,
            labels: Default::default(),
        };
        for copy in [&blob, &older] {
            let opened = open(&handed(copy), None).unwrap();
            assert_eq!(opened.left.size, Some(5));
            assert!(opened.left.target().is_none());
            assert!(opened.right.target().is_some());
        }
        let opened = open(&handed(Path::new("/dev/null")), None).unwrap();
        assert_eq!((opened.left.size, opened.left.path), (None, None));
        // Unlike a file that the user has named
        assert!(
            open(&inputs(&blob, &older), None)
                .unwrap()
                .left
                .target()
                .is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_of_a_repository_never_leads_out_of_it() {
        use std::os::unix::fs::symlink;
        let repo = TestRepo::new();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("f"), "outside\n").unwrap();
        symlink(outside.path().join("f"), repo.path().join("link")).unwrap();
        symlink(outside.path(), repo.path().join("folder")).unwrap();
        repo.write("real", "1\n");
        let source = |path: &str| repo.repo.merge_source(path);
        let target = outside.path().join("f").into_os_string().into_encoded_bytes();
        assert_eq!(source("link").unwrap(), data(&target));
        assert!(source("folder/f").is_err());
        assert!(source("../f").is_err());
        assert_eq!(
            source("real").unwrap(),
            Source::File(repo.repo.root().join("real"))
        );
        assert_eq!(source("gone").unwrap(), Source::Nothing);
    }

    #[cfg(unix)]
    #[test]
    fn links_and_permissions_stay() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let folder = tempfile::tempdir().unwrap();
        let (real, link) = (folder.path().join("real"), folder.path().join("link"));
        fs::write(&real, "one\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
        symlink("real", &link).unwrap();
        let opened = open(&inputs(&link, &real), None).unwrap();
        save(&opened.left.target().unwrap(), "two\n").unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"two\n");
        assert_eq!(real.metadata().unwrap().permissions().mode() & 0o777, 0o755);
        symlink("nowhere", folder.path().join("broken")).unwrap();
        assert!(Slot::at(&folder.path().join("broken")).is_err());
    }
}
