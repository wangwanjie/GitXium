//! The bytes of a file on both sides of a change, for images and for a look at binary files.

use std::{fs, io::Read};

use crate::{
    content::{ContentSource, POINTER_SIZE, is_missing_object, lfs_pointer, not_found, same_file},
    diff::check_path,
    error::{ErrorCode, GitError, Result},
    model::DiffSource,
    repo::Repository,
    runner::Cancel,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawContent {
    pub data: Vec<u8>,
    /// Complete size, also when only a part was read.
    pub size: u64,
    /// For files in Git LFS: whether `data` is the real content. Otherwise it is the pointer to it.
    pub lfs: Option<bool>,
}

impl RawContent {
    pub fn is_truncated(&self) -> bool {
        self.size > self.data.len() as u64
    }
}

/// `None` where the file does not exist, as on the old side of an added file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSides {
    pub old: Option<RawContent>,
    pub new: Option<RawContent>,
}

/// Reads the beginning of a file on disk. The caller has made sure that it may be read.
pub(crate) fn read_file(path: &std::path::Path, limit: u64) -> Result<RawContent> {
    let meta = path.symlink_metadata()?;
    if meta.is_symlink() {
        // Like Git, which stores the target
        let data = fs::read_link(path)?.into_os_string().into_encoded_bytes();
        return Ok(RawContent {
            size: data.len() as u64,
            data,
            lfs: None,
        });
    }
    // Opening a pipe would wait for someone to write into it
    if !meta.is_file() {
        return Err(GitError::invalid(format!(
            "not a regular file: {}",
            path.display()
        )));
    }
    let file = fs::File::open(path)?;
    let opened = file.metadata()?;
    if !same_file(&meta, &opened) {
        return Err(GitError::stale(path.display()));
    }
    let mut data = vec![];
    file.take(limit).read_to_end(&mut data)?;
    Ok(RawContent {
        size: opened.len().max(data.len() as u64),
        data,
        lfs: None,
    })
}

impl Repository {
    /// The first `limit` bytes on both sides of a change. Never downloads anything.
    pub fn raw_sides(
        &self,
        source: &DiffSource,
        path: &str,
        old_path: Option<&str>,
        limit: u64,
        cancel: &Cancel,
    ) -> Result<RawSides> {
        let repo = self.offline();
        let (old, new) = repo.content_sides(source)?;
        let old = match old {
            Some(old) => repo.raw_content(&old, old_path.unwrap_or(path), limit, cancel)?,
            None => None,
        };
        Ok(RawSides {
            old,
            new: repo.raw_content(&new, path, limit, cancel)?,
        })
    }

    /// `None` when there is no such file there. Submodules have no content of their own either.
    pub fn raw_content(
        &self,
        source: &ContentSource,
        path: &str,
        limit: u64,
        cancel: &Cancel,
    ) -> Result<Option<RawContent>> {
        check_path(path)?;
        let repo = self.offline();
        let entry = match source {
            ContentSource::Worktree => return repo.raw_disk(path, limit),
            ContentSource::Index => repo.index_entry(path)?,
            ContentSource::Commit { id } => {
                // Stands for a repository without commits
                if *id == repo.empty_tree()? {
                    return Ok(None);
                }
                repo.tree_entry(&repo.resolve(id)?, path)?
            }
        };
        let Some(entry) = entry.filter(|entry| !entry.is_submodule()) else {
            return Ok(None);
        };
        let Some(size) = repo.object_size(&entry.oid)? else {
            return Err(missing(path));
        };
        let read = repo
            .git()
            .args(["cat-file", "blob", &entry.oid])
            .cancel(cancel)
            .read_prefix(limit);
        let (data, _) = read.map_err(|error| {
            if is_missing_object(&error) {
                missing(path)
            } else {
                error
            }
        })?;
        repo.follow_pointer(
            RawContent {
                data,
                size,
                lfs: None,
            },
            limit,
        )
        .map(Some)
    }

    fn raw_disk(&self, path: &str, limit: u64) -> Result<Option<RawContent>> {
        if self.is_bare() {
            return Ok(None);
        }
        let full = self.root().join(path.trim_end_matches('/'));
        // Deleted for Git, even where the link that replaced its folder leads out of the worktree
        if crate::journal::blocker(self.root(), &crate::journal::Raw::from(path)).is_some()
            && self.index_entry(path)?.is_some()
        {
            return Ok(None);
        }
        match self.check_inside(&full, path) {
            Err(error) if error.code == ErrorCode::NotFound => return Ok(None),
            checked => checked?,
        }
        match full.symlink_metadata() {
            Ok(meta) if meta.is_dir() => return Ok(None),
            Ok(_) => {}
            Err(error) if is_gone(&error) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        self.follow_pointer(read_file(&full, limit)?, limit).map(Some)
    }

    /// Replaces a Git LFS pointer by the content it stands for, where that has been downloaded.
    fn follow_pointer(&self, content: RawContent, limit: u64) -> Result<RawContent> {
        if content.size > POINTER_SIZE {
            return Ok(content);
        }
        let Some((id, _)) = lfs_pointer(&content.data) else {
            return Ok(content);
        };
        Ok(match self.lfs_object(&id) {
            Some(object) => RawContent {
                lfs: Some(true),
                ..read_file(&object, limit)?
            },
            None => RawContent {
                lfs: Some(false),
                ..content
            },
        })
    }
}

fn is_gone(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

fn missing(path: &str) -> GitError {
    // Worded like Git, so that every view recognizes it with `is_missing_object`
    GitError::new(
        ErrorCode::NotFound,
        format!("missing blob object: {path} was left out of this partial clone"),
    )
    .with_hint(not_found(path).hint.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn sides(repo: &TestRepo, source: DiffSource, path: &str, old: Option<&str>) -> (Vec<u8>, Vec<u8>) {
        let sides = repo
            .repo
            .raw_sides(&source, path, old, 1 << 20, &Cancel::new())
            .unwrap();
        let data = |side: Option<RawContent>| side.map(|side| side.data).unwrap_or_default();
        (data(sides.old), data(sides.new))
    }

    #[test]
    fn both_sides_of_binary_changes_in_every_place() {
        let repo = TestRepo::new();
        repo.commit("base", "x", "base");
        repo.write("bin", b"a\0one");
        assert_eq!(
            sides(&repo, DiffSource::Unstaged, "bin", None),
            (vec![], b"a\0one".to_vec())
        );
        repo.git(&["add", "bin"]);
        repo.git(&["commit", "-qm", "bin"]);
        repo.write("bin", b"a\0two");
        let changed = (b"a\0one".to_vec(), b"a\0two".to_vec());
        assert_eq!(sides(&repo, DiffSource::Unstaged, "bin", None), changed);
        repo.git(&["add", "bin"]);
        assert_eq!(sides(&repo, DiffSource::Staged, "bin", None), changed);
        repo.git(&["mv", "bin", "moved"]);
        assert_eq!(sides(&repo, DiffSource::Staged, "moved", Some("bin")), changed);
        repo.git(&["commit", "-qm", "moved"]);
        let head = DiffSource::Commit { id: "HEAD".into() };
        assert_eq!(sides(&repo, head, "moved", Some("bin")), changed);
        std::fs::remove_file(repo.path().join("moved")).unwrap();
        assert_eq!(
            sides(&repo, DiffSource::Unstaged, "moved", None),
            (b"a\0two".to_vec(), vec![])
        );
    }

    #[test]
    fn works_before_the_first_commit_and_reads_only_a_part() {
        let repo = TestRepo::new();
        repo.write("bin", b"a\0one");
        repo.git(&["add", "bin"]);
        let part = repo
            .repo
            .raw_sides(&DiffSource::Staged, "bin", None, 2, &Cancel::new())
            .unwrap();
        assert_eq!(part.old, None);
        let new = part.new.unwrap();
        assert_eq!((new.data.as_slice(), new.size), (&b"a\0"[..], 5));
        assert!(new.is_truncated());
    }

    #[test]
    fn lfs_pointers_lead_to_the_content_once_it_is_there() {
        let repo = TestRepo::new();
        let id = "ab".repeat(32);
        let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{id}\nsize 4\n");
        repo.commit("big", &pointer, "pointer");
        let read = || {
            repo.repo
                .raw_content(&ContentSource::Index, "big", 1 << 20, &Cancel::new())
                .unwrap()
                .unwrap()
        };
        assert_eq!(
            (read().lfs, read().data),
            (Some(false), pointer.clone().into_bytes())
        );
        let dir = repo.repo.common_dir().join("lfs/objects/ab/ab");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(&id), b"real").unwrap();
        assert_eq!((read().lfs, read().data), (Some(true), b"real".to_vec()));
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let repo = TestRepo::new();
        fs::write(repo.sibling("secret"), "secret").unwrap();
        std::os::unix::fs::symlink(repo.sibling("secret"), repo.path().join("link")).unwrap();
        let (_, new) = sides(&repo, DiffSource::Unstaged, "link", None);
        assert!(new.ends_with(b"/secret"));
        std::os::unix::fs::symlink(repo.sibling(""), repo.path().join("folder")).unwrap();
        let outside = repo
            .repo
            .raw_content(&ContentSource::Worktree, "folder/secret", 10, &Cancel::new());
        assert!(outside.is_err());
    }
}
