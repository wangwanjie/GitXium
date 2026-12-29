//! The content of one file at a precise place: the disk, the index or a commit.
//!
//! Everything here only looks. It never follows a link out of the repository, never runs a filter and never contacts a
//! remote, so an object that a partial clone left out is reported as missing instead of being downloaded.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use encoding_rs::{EUC_JP, Encoding, GB18030, SHIFT_JIS, UTF_16BE, UTF_16LE, WINDOWS_1252};
use serde::{Deserialize, Serialize};

use crate::{
    diff::{check_path, is_binary, lossy},
    error::{ErrorCode, GitError, Result},
    model::{DiffSource, Oid},
    repo::Repository,
    runner::Cancel,
};

/// What a preview reads at first; more is only read when asked for.
pub const TEXT_LIMIT: u64 = 1 << 20;
/// Images are useless in part, so they get a larger budget of their own.
pub const IMAGE_LIMIT: u64 = 16 << 20;
/// Nothing larger is loaded into memory for display or for the clipboard.
pub const MAX_LIMIT: u64 = 64 << 20;

/// Git LFS never writes pointers above this size.
pub(crate) const POINTER_SIZE: u64 = 1024;

/// Where a file is read from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ContentSource {
    Worktree,
    Index,
    Commit { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Tiff,
    Ico,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Body {
    Text {
        text: String,
        /// Name of the encoding it was read as. Anything but Unicode is a guess, since Git does not record it.
        encoding: &'static str,
    },
    /// `data` is empty when the image is larger than the limit: a part of an image cannot be shown.
    Image {
        format: ImageKind,
        #[serde(skip)]
        data: Vec<u8>,
    },
    Binary {
        /// Recognized from the first bytes, never from the name.
        media_type: Option<&'static str>,
    },
    /// A symbolic link is shown as what Git stores: the path it points to.
    Symlink { target: String },
    /// A Git LFS pointer; the real content is elsewhere.
    Lfs {
        id: String,
        size: u64,
        /// The real content is in this repository's LFS storage.
        downloaded: bool,
    },
    /// The commit a submodule is at; `None` when it is not checked out.
    Submodule { commit: Option<Oid> },
    /// A partial clone left the object out, and nothing is downloaded for looking.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileContent {
    pub path: String,
    /// Commits are resolved to their full ID.
    pub source: ContentSource,
    /// Git file mode, such as `100644`; `None` for files on disk.
    pub mode: Option<String>,
    /// Blob ID; `None` for files on disk.
    pub oid: Option<Oid>,
    /// Complete size in bytes, also when only a part was read.
    pub size: Option<u64>,
    /// There is more than was read.
    pub truncated: bool,
    pub body: Body,
}

/// What a changed file looks like, taken from the side of the change that still has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangeContent {
    /// The change deletes the file, so this is the version before it.
    pub deleted: bool,
    pub content: FileContent,
}

/// A path as recorded in a tree or the index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub mode: String,
    pub oid: Oid,
}

impl Entry {
    pub fn is_submodule(&self) -> bool {
        self.mode == "160000"
    }

    pub fn is_symlink(&self) -> bool {
        self.mode == "120000"
    }
}

impl Repository {
    /// Reads at most `limit` bytes of a file; images get at least [`IMAGE_LIMIT`].
    pub fn read_content(
        &self,
        source: &ContentSource,
        path: &str,
        limit: u64,
        cancel: &Cancel,
    ) -> Result<FileContent> {
        check_path(path)?;
        let limit = limit.min(MAX_LIMIT);
        let repo = self.offline();
        let source = match source {
            ContentSource::Commit { id } => ContentSource::Commit {
                id: repo.resolve(id).map_err(|error| match repo.empty_tree() {
                    // Stands for a repository without commits
                    Ok(empty) if empty == *id => not_found(path),
                    _ => error,
                })?,
            },
            other => other.clone(),
        };
        let entry = match &source {
            ContentSource::Worktree => return repo.disk_content(path, limit),
            ContentSource::Index => repo.index_entry(path)?,
            ContentSource::Commit { id } => match repo.tree_entry(id, path) {
                // The folder listing itself was left out of the clone
                Err(error) if is_missing_object(&error) => {
                    return Ok(FileContent {
                        path: path.to_owned(),
                        source,
                        mode: None,
                        oid: None,
                        size: None,
                        truncated: false,
                        body: Body::Missing,
                    });
                }
                entry => entry?,
            },
        };
        let entry = entry.ok_or_else(|| not_found(path))?;
        repo.object_content(source, path, entry, limit, cancel)
    }

    /// What a change leaves behind, or the version before it when it deletes the file. `old_path` is the name on the
    /// old side of a rename.
    pub fn change_content(
        &self,
        source: &DiffSource,
        path: &str,
        old_path: Option<&str>,
        limit: u64,
        cancel: &Cancel,
    ) -> Result<ChangeContent> {
        let (old, new) = self.offline().content_sides(source)?;
        match self.read_content(&new, path, limit, cancel) {
            Ok(content) => Ok(ChangeContent {
                deleted: false,
                content,
            }),
            Err(error) if error.code == ErrorCode::NotFound => {
                let old = old.ok_or(error)?;
                Ok(ChangeContent {
                    deleted: true,
                    content: self.read_content(&old, old_path.unwrap_or(path), limit, cancel)?,
                })
            }
            Err(error) => Err(error),
        }
    }

    /// The version before a change; `None` when the change adds the file.
    pub fn base_content(
        &self,
        source: &DiffSource,
        path: &str,
        old_path: Option<&str>,
        limit: u64,
        cancel: &Cancel,
    ) -> Result<Option<FileContent>> {
        let (Some(old), _) = self.offline().content_sides(source)? else {
            return Ok(None);
        };
        match self.read_content(&old, old_path.unwrap_or(path), limit, cancel) {
            Ok(content) => Ok(Some(content)),
            Err(error) if error.code == ErrorCode::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The places the old and the new side of a diff are read from.
    pub fn content_sides(&self, source: &DiffSource) -> Result<(Option<ContentSource>, ContentSource)> {
        let head = || -> Result<Option<ContentSource>> {
            Ok(self.head_commit()?.map(|id| ContentSource::Commit { id }))
        };
        Ok(match source {
            DiffSource::Unstaged => (Some(ContentSource::Index), ContentSource::Worktree),
            DiffSource::Staged => (head()?, ContentSource::Index),
            DiffSource::Worktree => (head()?, ContentSource::Worktree),
            DiffSource::Commit { id } => {
                let id = self.resolve(id)?;
                let parent = self.parents(&id)?.into_iter().next();
                (
                    parent.map(|id| ContentSource::Commit { id }),
                    ContentSource::Commit { id },
                )
            }
            DiffSource::Range { from, to, three_dot } => {
                let (mut from, to) = (self.resolve(from)?, self.resolve(to)?);
                if *three_dot {
                    // The same one `git diff A...B` takes
                    from = self.git().args(["merge-base", &from, &to]).run()?.line();
                }
                (
                    Some(ContentSource::Commit { id: from }),
                    ContentSource::Commit { id: to },
                )
            }
            DiffSource::Restoring { id } => (
                Some(ContentSource::Worktree),
                ContentSource::Commit {
                    id: self.resolve(id)?,
                },
            ),
            DiffSource::Local {
                commit,
                staged,
                reverse,
            } => {
                let old = match commit {
                    // Not resolved: before the first commit it is the empty tree
                    Some(id) => ContentSource::Commit { id: id.clone() },
                    None => ContentSource::Index,
                };
                let new = if *staged {
                    ContentSource::Index
                } else {
                    ContentSource::Worktree
                };
                if *reverse {
                    (Some(new), old)
                } else {
                    (Some(old), new)
                }
            }
        })
    }

    /// Parents of a commit; empty for root commits and where a shallow clone ends.
    pub fn parents(&self, commit: &str) -> Result<Vec<Oid>> {
        let id = self.resolve(commit)?;
        let output = self
            .git()
            .args(["rev-list", "--parents", "--max-count=1", &id, "--"])
            .run()?;
        Ok(output.line().split(' ').skip(1).map(str::to_owned).collect())
    }

    /// The entry of a file, link or submodule in a commit's tree; `None` when there is none, also for folders.
    pub(crate) fn tree_entry(&self, commit: &str, path: &str) -> Result<Option<Entry>> {
        let output = self
            .git()
            .args(["--literal-pathspecs", "ls-tree", "-z", commit, "--"])
            .arg(path.trim_end_matches('/'))
            .run()?;
        let record = output.stdout.split(|byte| *byte == 0).next().unwrap_or_default();
        // <mode> <type> <object>\t<path>
        let info = record.split(|byte| *byte == b'\t').next().unwrap_or_default();
        let info = lossy(info);
        let mut fields = info.split_ascii_whitespace();
        let (Some(mode), Some(kind), Some(oid)) = (fields.next(), fields.next(), fields.next()) else {
            return Ok(None);
        };
        Ok((kind != "tree").then(|| Entry {
            mode: mode.to_owned(),
            oid: oid.to_owned(),
        }))
    }

    /// The staged version; for conflicted files ours, or theirs when we deleted it.
    pub(crate) fn index_entry(&self, path: &str) -> Result<Option<Entry>> {
        let mut entries = self.index_stages(path)?;
        entries.sort_by_key(|(stage, _)| match stage {
            0 => 0,
            2 => 1,
            3 => 2,
            _ => 3,
        });
        Ok(entries.into_iter().next().map(|(_, entry)| entry))
    }

    /// All index entries of exactly this path with their stage; anything but 0 is a conflict.
    pub(crate) fn index_stages(&self, path: &str) -> Result<Vec<(u8, Entry)>> {
        let path = path.trim_end_matches('/');
        let output = self
            .git()
            .args(["--literal-pathspecs", "ls-files", "-s", "-z", "--", path])
            .run()?;
        Ok(output
            .stdout
            .split(|byte| *byte == 0)
            .filter_map(|record| {
                // <mode> <object> <stage>\t<path>
                let tab = memchr::memchr(b'\t', record)?;
                // A folder's name lists everything below it
                if &record[tab + 1..] != path.as_bytes() {
                    return None;
                }
                let info = std::str::from_utf8(&record[..tab]).ok()?;
                let mut fields = info.split(' ');
                let entry = Entry {
                    mode: fields.next()?.to_owned(),
                    oid: fields.next()?.to_owned(),
                };
                Some((fields.next()?.parse().ok()?, entry))
            })
            .collect())
    }

    fn object_content(
        &self,
        source: ContentSource,
        path: &str,
        entry: Entry,
        limit: u64,
        cancel: &Cancel,
    ) -> Result<FileContent> {
        let mut content = FileContent {
            path: path.to_owned(),
            source,
            mode: Some(entry.mode.clone()),
            oid: Some(entry.oid.clone()),
            size: None,
            truncated: false,
            body: Body::Missing,
        };
        if entry.is_submodule() {
            content.body = Body::Submodule {
                commit: Some(entry.oid),
            };
            return Ok(content);
        }
        let Some(size) = self.object_size(&entry.oid)? else {
            return Ok(content);
        };
        content.size = Some(size);
        let read = |limit: u64| {
            self.git()
                .args(["cat-file", "blob", &entry.oid])
                .cancel(cancel)
                .read_prefix(limit)
        };
        let (mut data, mut truncated) = read(limit)?;
        if truncated && image_kind(&data).is_some() && size <= IMAGE_LIMIT {
            (data, truncated) = read(IMAGE_LIMIT)?;
        }
        content.truncated = truncated;
        content.body = if entry.is_symlink() {
            Body::Symlink { target: lossy(&data) }
        } else {
            self.classify(data, size, truncated)
        };
        Ok(content)
    }

    /// Size of an object that is present; `None` when a partial clone left it out.
    pub(crate) fn object_size(&self, oid: &str) -> Result<Option<u64>> {
        let output = self
            .offline()
            .git()
            .args(["cat-file", "--batch-check=%(objectsize)"])
            .stdin(format!("{oid}\n"))
            .run();
        match output {
            // `<oid> missing` for objects that are not there
            Ok(output) => Ok(output.line().parse().ok()),
            Err(error) if is_missing_object(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn disk_content(&self, path: &str, limit: u64) -> Result<FileContent> {
        let mut content = FileContent {
            path: path.to_owned(),
            source: ContentSource::Worktree,
            mode: None,
            oid: None,
            size: None,
            truncated: false,
            body: Body::Missing,
        };
        if self.is_bare() {
            return Err(not_found(path));
        }
        let full = self.root().join(path.trim_end_matches('/'));
        let io = |error: std::io::Error| match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => not_found(path),
            _ => error.into(),
        };
        self.check_inside(&full, path)?;
        let meta = full.symlink_metadata().map_err(io)?;
        if meta.is_symlink() {
            let target = fs::read_link(&full).map_err(io)?;
            content.body = Body::Symlink {
                target: lossy(&target.into_os_string().into_encoded_bytes()),
            };
            return Ok(content);
        }
        if meta.is_dir() {
            content.body = Body::Submodule {
                commit: self.submodule_commit(&full, path)?,
            };
            return Ok(content);
        }
        // Opening a pipe would wait for someone to write into it
        if !meta.is_file() {
            return Err(GitError::invalid(format!("not a regular file: {path:?}")));
        }
        let file = fs::File::open(&full).map_err(io)?;
        let opened = file.metadata()?;
        if !same_file(&meta, &opened) {
            return Err(GitError::stale(path));
        }
        let size = opened.len();
        content.size = Some(size);
        let mut data = vec![];
        let mut file = file.take(limit + 1);
        file.read_to_end(&mut data)?;
        if data.len() as u64 > limit && image_kind(&data).is_some() && size <= IMAGE_LIMIT {
            file.set_limit(IMAGE_LIMIT + 1 - data.len() as u64);
            file.read_to_end(&mut data)?;
            content.truncated = data.len() as u64 > IMAGE_LIMIT;
        } else {
            content.truncated = data.len() as u64 > limit;
            data.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        }
        content.body = self.classify(data, size, content.truncated);
        Ok(content)
    }

    /// A symbolic link among the parent folders could lead outside the repository.
    pub(crate) fn check_inside(&self, full: &Path, path: &str) -> Result<()> {
        let parent = match dunce::canonicalize(full.parent().unwrap_or(self.root())) {
            Ok(parent) => parent,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(not_found(path));
            }
            Err(error) => return Err(error.into()),
        };
        if !parent.starts_with(dunce::canonicalize(self.root())?) {
            return Err(GitError::invalid(format!("path leaves the worktree: {path:?}")));
        }
        // Behind a link to another folder of the worktree is another file; for Git this one is gone
        if crate::journal::blocker(self.root(), &crate::journal::Raw::from(path)).is_some() {
            return Err(not_found(path));
        }
        Ok(())
    }

    /// The commit checked out in a submodule or nested repository. An ordinary folder means that the file is gone.
    fn submodule_commit(&self, full: &Path, path: &str) -> Result<Option<Oid>> {
        if full.join(".git").exists() {
            let output = crate::runner::Git::at(full)
                .args(["rev-parse", "-q", "--verify", "HEAD"])
                .output()?;
            return Ok((output.code == 0).then(|| output.line()));
        }
        match self.index_entry(path)? {
            Some(entry) if entry.is_submodule() => Ok(None),
            _ => Err(not_found(path)),
        }
    }

    fn classify(&self, data: Vec<u8>, size: u64, truncated: bool) -> Body {
        if let Some(format) = image_kind(&data) {
            return Body::Image {
                format,
                data: if truncated { vec![] } else { data },
            };
        }
        if size <= POINTER_SIZE
            && let Some((id, size)) = lfs_pointer(&data)
        {
            return Body::Lfs {
                downloaded: self.lfs_object(&id).is_some(),
                id,
                size,
            };
        }
        match decode(&data, truncated) {
            Some((text, encoding)) => Body::Text { text, encoding },
            None => Body::Binary {
                media_type: media_type(&data),
            },
        }
    }

    /// Path of an LFS object that has been downloaded.
    pub(crate) fn lfs_object(&self, id: &str) -> Option<PathBuf> {
        let path = self
            .common_dir()
            .join("lfs/objects")
            .join(id.get(..2)?)
            .join(id.get(2..4)?)
            .join(id);
        path.is_file().then_some(path)
    }
}

pub(crate) fn not_found(path: &str) -> GitError {
    GitError::new(ErrorCode::NotFound, format!("file not found: {path}"))
        .with_hint("The file may have been deleted or renamed.")
}

/// Git's words for an object that a partial clone left out while downloading is switched off.
pub fn is_missing_object(error: &GitError) -> bool {
    let has = |text: &str| error.message.contains(text);
    has("lazy fetching disabled")
        || has("from promisor remote")
        || has("not a tree object")
        || has("unable to read tree")
        || has("missing blob object")
        || (has("transport '") && has("not allowed"))
}

#[cfg(unix)]
pub(crate) fn same_file(before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (before.dev(), before.ino()) == (opened.dev(), opened.ino())
}

#[cfg(not(unix))]
pub(crate) fn same_file(_: &fs::Metadata, opened: &fs::Metadata) -> bool {
    opened.is_file()
}

fn image_kind(data: &[u8]) -> Option<ImageKind> {
    let starts = |magic: &[u8]| data.starts_with(magic);
    if starts(b"\x89PNG\r\n\x1a\n") {
        Some(ImageKind::Png)
    } else if starts(b"\xff\xd8\xff") {
        Some(ImageKind::Jpeg)
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some(ImageKind::Gif)
    } else if starts(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some(ImageKind::Webp)
    } else if starts(b"BM") && data.get(6..10) == Some(&[0; 4]) {
        // Two letters alone could begin any text
        Some(ImageKind::Bmp)
    } else if starts(b"II*\0") || starts(b"MM\0*") {
        Some(ImageKind::Tiff)
    } else if starts(b"\0\0\x01\0") {
        Some(ImageKind::Ico)
    } else {
        None
    }
}

fn media_type(data: &[u8]) -> Option<&'static str> {
    const MAGIC: &[(&[u8], &str)] = &[
        (b"%PDF-", "application/pdf"),
        (b"PK\x03\x04", "application/zip"),
        (b"\x1f\x8b", "application/gzip"),
        (b"BZh", "application/x-bzip2"),
        (b"\xfd7zXZ\0", "application/x-xz"),
        (b"7z\xbc\xaf\x27\x1c", "application/x-7z-compressed"),
        (b"\x28\xb5\x2f\xfd", "application/zstd"),
        (b"\x7fELF", "application/x-elf"),
        (b"\xcf\xfa\xed\xfe", "application/x-mach-binary"),
        (b"\xca\xfe\xba\xbe", "application/x-mach-binary"),
        (b"MZ", "application/vnd.microsoft.portable-executable"),
        (b"\0asm", "application/wasm"),
        (b"SQLite format 3\0", "application/vnd.sqlite3"),
        (b"wOFF", "font/woff"),
        (b"wOF2", "font/woff2"),
        (b"\0\x01\0\0", "font/ttf"),
        (b"OTTO", "font/otf"),
        (b"ID3", "audio/mpeg"),
        (b"OggS", "audio/ogg"),
    ];
    if data.get(4..8) == Some(b"ftyp") {
        return Some("video/mp4");
    }
    MAGIC
        .iter()
        .find(|(magic, _)| data.starts_with(magic))
        .map(|(_, name)| *name)
}

/// ID and size named by a Git LFS pointer.
pub(crate) fn lfs_pointer(data: &[u8]) -> Option<(String, u64)> {
    let text = std::str::from_utf8(data).ok()?;
    if !text.starts_with("version https://git-lfs.github.com/spec/") {
        return None;
    }
    let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
    let id = value("oid sha256:")?;
    if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some((id.to_owned(), value("size ")?.parse().ok()?))
}

/// Text with the encoding it was read as; `None` for binary data.
pub(crate) fn decode(data: &[u8], truncated: bool) -> Option<(String, &'static str)> {
    if data.starts_with(b"%PDF-") {
        return None;
    }
    if let Some((encoding, length)) = Encoding::for_bom(data) {
        let body = &data[length..];
        let name = if encoding == UTF_16LE || encoding == UTF_16BE {
            encoding.name()
        } else {
            "UTF-8"
        };
        return Some((encoding.decode_without_bom_handling(body).0.into_owned(), name));
    }
    if is_binary(data) {
        return None;
    }
    match std::str::from_utf8(data) {
        Ok(text) => return Some((text.to_owned(), "UTF-8")),
        // The limit may cut a character in half
        Err(error) if truncated && error.error_len().is_none() => {
            return Some((lossy(&data[..error.valid_up_to()]), "UTF-8"));
        }
        Err(_) => {}
    }
    // Whole lines only, since a cut character would make the right encoding look wrong
    let whole = match memchr::memrchr(b'\n', data) {
        Some(end) if truncated => &data[..=end],
        _ => data,
    };
    let encoding = guess(whole);
    Some((
        encoding.decode_without_bom_handling(whole).0.into_owned(),
        encoding.name(),
    ))
}

/// Tells the common East Asian encodings from Western ones by how plausible the result is.
fn guess(data: &[u8]) -> &'static Encoding {
    let is_kana = |c: &char| ('\u{3041}'..='\u{30fe}').contains(c);
    // Share of kana among everything beyond ASCII; Japanese text always has some
    let kana = |encoding: &'static Encoding| {
        let text = encoding.decode_without_bom_handling_and_without_replacement(data)?;
        let (mut found, mut total) = (0usize, 0usize);
        for c in text.chars().filter(|c| !c.is_ascii()) {
            total += 1;
            found += usize::from(is_kana(&c));
        }
        Some(found * 5 >= total.max(1))
    };
    if common_pairs(data) {
        // Both use the same byte range, and Chinese text has no kana
        if kana(EUC_JP) == Some(true) {
            return EUC_JP;
        }
        if GB18030
            .decode_without_bom_handling_and_without_replacement(data)
            .is_some()
        {
            return GB18030;
        }
    }
    if kana(SHIFT_JIS) == Some(true) {
        return SHIFT_JIS;
    }
    WINDOWS_1252
}

/// Whether nearly all bytes beyond ASCII come in pairs, as everyday Chinese characters do. Accented letters stand alone.
fn common_pairs(data: &[u8]) -> bool {
    let (mut paired, mut single) = (0usize, 0usize);
    let mut at = 0;
    while at < data.len() {
        if data[at] < 0x80 {
            at += 1;
        } else if data[at] >= 0xa1 && data.get(at + 1).is_some_and(|next| *next >= 0xa1) {
            paired += 1;
            at += 2;
        } else {
            single += 1;
            at += 1;
        }
    }
    paired > single * 9
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runner::Git, testing::TestRepo};

    fn read(repo: &Repository, source: ContentSource, path: &str) -> Result<FileContent> {
        repo.read_content(&source, path, TEXT_LIMIT, &Cancel::new())
    }

    fn at(id: &str) -> ContentSource {
        ContentSource::Commit { id: id.to_owned() }
    }

    fn text(content: &FileContent) -> &str {
        match &content.body {
            Body::Text { text, .. } => text,
            other => panic!("expected text, found {other:?}"),
        }
    }

    #[test]
    fn each_place_has_its_own_version_and_looking_changes_nothing() {
        let repo = TestRepo::new();
        repo.commit("目录/a [1].txt", "head\n", "Base");
        repo.write("目录/a [1].txt", "index\n");
        repo.git(&["add", "-A"]);
        repo.write("目录/a [1].txt", "disk");
        let state = || {
            let index = fs::read(repo.repo.git_dir().join("index")).unwrap();
            (
                index,
                repo.git(&["for-each-ref"]),
                repo.git(&["rev-parse", "HEAD"]),
            )
        };
        let before = state();
        let path = "目录/a [1].txt";
        for (source, wanted) in [
            (at("HEAD"), "head\n"),
            (ContentSource::Index, "index\n"),
            (ContentSource::Worktree, "disk"),
        ] {
            let content = read(&repo.repo, source, path).unwrap();
            assert_eq!(text(&content), wanted);
            assert_eq!(content.size, Some(wanted.len() as u64));
            assert!(!content.truncated);
        }
        assert_eq!(state(), before);
        assert!(!repo.repo.common_dir().join("gitxium").exists(), "no journal");
    }

    #[test]
    fn deleted_files_show_the_version_of_the_right_base() {
        let repo = TestRepo::new();
        repo.commit("a", "head\n", "Base");
        repo.write("a", "index\n");
        repo.git(&["add", "a"]);
        fs::remove_file(repo.path().join("a")).unwrap();
        let change = |source: &DiffSource, path: &str, old: Option<&str>| {
            repo.repo
                .change_content(source, path, old, TEXT_LIMIT, &Cancel::new())
                .unwrap()
        };
        let unstaged = change(&DiffSource::Unstaged, "a", None);
        assert!(unstaged.deleted);
        assert_eq!(text(&unstaged.content), "index\n");
        assert_eq!(text(&change(&DiffSource::Worktree, "a", None).content), "head\n");
        repo.git(&["rm", "-q", "--cached", "a"]);
        let staged = change(&DiffSource::Staged, "a", None);
        assert!(staged.deleted);
        assert_eq!(text(&staged.content), "head\n");

        repo.git(&["commit", "-q", "-m", "Delete"]);
        let commit = DiffSource::Commit { id: "HEAD".into() };
        let gone = change(&commit, "a", None);
        assert!(gone.deleted);
        assert_eq!(gone.content.source, at(&repo.git(&["rev-parse", "HEAD~"])));

        // A folder in place of the file does not count as the file
        fs::create_dir(repo.path().join("a")).unwrap();
        let error = read(&repo.repo, ContentSource::Worktree, "a").unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn a_rename_keeps_both_names_and_the_base_uses_the_old_one() {
        let repo = TestRepo::new();
        repo.commit("old", "same\ncontent\nhere\n", "Base");
        repo.git(&["mv", "old", "new"]);
        let base = repo
            .repo
            .base_content(
                &DiffSource::Staged,
                "new",
                Some("old"),
                TEXT_LIMIT,
                &Cancel::new(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(base.path, "old");
        let added = repo
            .repo
            .base_content(&DiffSource::Staged, "new", None, TEXT_LIMIT, &Cancel::new())
            .unwrap();
        assert!(added.is_none());
    }

    #[test]
    fn sizes_and_limits_are_reported() {
        let repo = TestRepo::new();
        repo.write("empty", "");
        repo.write("long", "0123456789");
        repo.write("wide", "日本語");
        repo.git(&["add", "-A"]);
        for source in [ContentSource::Worktree, ContentSource::Index] {
            let part = |path: &str, limit| {
                repo.repo
                    .read_content(&source, path, limit, &Cancel::new())
                    .unwrap()
            };
            assert_eq!((text(&part("empty", 4)), part("empty", 4).truncated), ("", false));
            let cut = part("long", 4);
            assert_eq!((text(&cut), cut.truncated, cut.size), ("0123", true, Some(10)));
            assert!(!part("long", 10).truncated);
            // The cut never leaves half a character behind
            assert_eq!(text(&part("wide", 4)), "日");
        }
    }

    #[test]
    fn other_encodings_are_readable_and_named() {
        let gbk = b"\xd6\xd0\xce\xc4\xce\xc4\xbc\xfe\n".to_vec();
        let sjis = b"\x82\xb1\x82\xf1\x82\xc9\x82\xbf\x82\xcd\n".to_vec();
        let euc = b"\xa4\xb3\xa4\xf3\xa4\xcb\xa4\xc1\xa4\xcf\n".to_vec();
        let cases: [(&[u8], &str, &str); 6] = [
            (&gbk, "中文文件\n", "gb18030"),
            (&sjis, "こんにちは\n", "Shift_JIS"),
            (&euc, "こんにちは\n", "EUC-JP"),
            (b"caf\xe9 d'\xe9t\xe9\n", "café d'été\n", "windows-1252"),
            (b"\xff\xfeh\0i\0", "hi", "UTF-16LE"),
            (b"\xef\xbb\xbfhi", "hi", "UTF-8"),
        ];
        for (data, wanted, encoding) in cases {
            let (text, name) = decode(data, false).unwrap();
            assert_eq!((text.as_str(), name), (wanted, encoding));
        }
        assert!(decode(b"a\0b", false).is_none());
    }

    #[test]
    fn special_content_is_recognized() {
        let repo = TestRepo::new();
        let id = "a".repeat(64);
        let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{id}\nsize 12345\n");
        repo.write("model.bin", &pointer);
        repo.write("doc.txt", b"%PDF-1.7\nrest");
        repo.write("data", b"SQLite format 3\0rest");
        repo.write("image.dat", b"\x89PNG\r\n\x1a\nrest");
        let body = |path: &str| read(&repo.repo, ContentSource::Worktree, path).unwrap().body;
        let lfs = |downloaded| Body::Lfs {
            id: id.clone(),
            size: 12345,
            downloaded,
        };
        assert_eq!(body("model.bin"), lfs(false));
        repo.write(&format!(".git/lfs/objects/aa/aa/{id}"), "x");
        assert_eq!(body("model.bin"), lfs(true));
        let media = |name| Body::Binary {
            media_type: Some(name),
        };
        assert_eq!(body("doc.txt"), media("application/pdf"));
        assert_eq!(body("data"), media("application/vnd.sqlite3"));
        assert!(matches!(
            body("image.dat"),
            Body::Image {
                format: ImageKind::Png,
                ..
            }
        ));
    }

    #[test]
    fn an_image_is_whole_or_absent() {
        let repo = TestRepo::new();
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.resize(TEXT_LIMIT as usize * 2, 7);
        repo.write("a.png", &data);
        repo.git(&["add", "-A"]);
        for source in [ContentSource::Worktree, ContentSource::Index] {
            let whole = read(&repo.repo, source, "a.png").unwrap();
            assert!(!whole.truncated);
            assert!(matches!(whole.body, Body::Image { data: read, .. } if read == data));
        }
        data.resize(IMAGE_LIMIT as usize + 1, 7);
        repo.write("a.png", &data);
        repo.git(&["add", "-A"]);
        for source in [ContentSource::Worktree, ContentSource::Index] {
            let large = read(&repo.repo, source, "a.png").unwrap();
            assert!(large.truncated);
            assert!(matches!(large.body, Body::Image { data, .. } if data.is_empty()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        use std::os::unix::fs::symlink;
        let repo = TestRepo::new();
        fs::write(repo.sibling("secret"), "outside").unwrap();
        fs::create_dir(repo.sibling("outside")).unwrap();
        fs::write(repo.sibling("outside/file"), "outside").unwrap();
        symlink("../secret", repo.path().join("link")).unwrap();
        symlink("nowhere", repo.path().join("broken")).unwrap();
        symlink("../outside", repo.path().join("folder")).unwrap();
        repo.git(&["add", "-A"]);
        for source in [ContentSource::Worktree, ContentSource::Index] {
            for (path, wanted) in [("link", "../secret"), ("broken", "nowhere")] {
                let content = read(&repo.repo, source.clone(), path).unwrap();
                assert_eq!(
                    content.body,
                    Body::Symlink {
                        target: wanted.into()
                    }
                );
            }
        }
        for path in ["folder/file", "../secret", ".git/config"] {
            let error = read(&repo.repo, ContentSource::Worktree, path).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument, "{path}");
        }
    }

    #[test]
    fn submodules_show_their_commit() {
        let inner = TestRepo::new();
        inner.commit("a", "a\n", "Inner");
        let repo = TestRepo::new();
        let first = inner.git(&["rev-parse", "HEAD"]);
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
            &inner.path().to_string_lossy(),
            "sub",
        ]);
        repo.git(&["commit", "-q", "-m", "Add submodule"]);
        let sub = repo.path().join("sub");
        for (key, value) in [("user.name", "x"), ("user.email", "x@example.com")] {
            Git::at(&sub).writes().args(["config", key, value]).run().unwrap();
        }
        Git::at(&sub)
            .writes()
            .args(["commit", "-q", "--allow-empty", "--no-gpg-sign", "-m", "Second"])
            .run()
            .unwrap();
        let second = Git::at(&sub).args(["rev-parse", "HEAD"]).run().unwrap().line();
        let commit = |source| match read(&repo.repo, source, "sub").unwrap().body {
            Body::Submodule { commit } => commit,
            other => panic!("{other:?}"),
        };
        assert_eq!(commit(at("HEAD")), Some(first.clone()));
        assert_eq!(commit(ContentSource::Index), Some(first));
        assert_eq!(commit(ContentSource::Worktree), Some(second));
    }

    #[test]
    fn objects_missing_from_a_partial_clone_are_not_downloaded() {
        for filter in ["blob:none", "tree:0"] {
            let origin = TestRepo::new();
            origin.commit("a", "one\n", "One");
            origin.commit("a", "two\n", "Two");
            // Git does not apply the filter when the path in the URL has spaces
            let plain = origin.sibling("origin");
            origin.git(&["clone", "-q", "--bare", ".", &plain.to_string_lossy()]);
            Git::at(&plain)
                .writes()
                .args(["config", "uploadpack.allowFilter", "true"])
                .run()
                .unwrap();
            let path = origin.sibling("clone");
            Git::bare()
                .writes()
                .args(["clone", "-q", "--no-local", &format!("--filter={filter}")])
                .arg(format!("file://{}", plain.display()))
                .arg(&path)
                .run()
                .unwrap();
            let repo = Repository::open(&path).unwrap();
            let count = || repo.git().args(["count-objects", "-v"]).run().unwrap().text();
            let before = count();
            assert_eq!(text(&read(&repo, at("HEAD"), "a").unwrap()), "two\n");
            assert_eq!(read(&repo, at("HEAD~"), "a").unwrap().body, Body::Missing);
            let error = repo
                .offline()
                .file_diff(&DiffSource::Commit { id: "HEAD".into() }, "a", Default::default())
                .unwrap_err();
            assert!(is_missing_object(&error), "{error:?}");
            match repo.offline().commit_detail("HEAD") {
                // Files are listed as long as the folders are there, only without counting lines
                Ok(detail) if filter == "blob:none" => {
                    assert_eq!(detail.subject, "Two");
                    assert_eq!((detail.files.len(), detail.files[0].additions), (1, None));
                }
                Err(error) if filter == "tree:0" => assert!(is_missing_object(&error), "{error:?}"),
                other => panic!("{filter}: {other:?}"),
            }
            assert_eq!(count(), before, "{filter}: something was fetched");
        }
    }

    #[test]
    fn a_cancelled_read_stops() {
        let repo = TestRepo::new();
        repo.commit("a", "a\n", "A");
        let cancel = Cancel::new();
        cancel.cancel();
        let error = repo
            .repo
            .read_content(&at("HEAD"), "a", TEXT_LIMIT, &cancel)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
    }

    #[test]
    fn a_new_repository_has_no_base() {
        let repo = TestRepo::new();
        repo.write("a", "a\n");
        repo.git(&["add", "a"]);
        let content = repo
            .repo
            .change_content(&DiffSource::Staged, "a", None, TEXT_LIMIT, &Cancel::new())
            .unwrap();
        assert_eq!(text(&content.content), "a\n");
        repo.git(&["rm", "-q", "--cached", "a"]);
        let error = repo
            .repo
            .change_content(&DiffSource::Staged, "a", None, TEXT_LIMIT, &Cancel::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }
}
