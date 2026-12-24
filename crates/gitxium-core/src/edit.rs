//! Editing a file of the worktree as text, without ever writing over what somebody else saved meanwhile.

use std::fs;

use sha2::{Digest as _, Sha256};

use crate::{
    diff::check_path,
    encoding::{self, Decoded},
    error::{ErrorCode, GitError, Result},
    journal::{Raw, nul_joined},
    model::DiffSource,
    repo::Repository,
    runner::Cancel,
};

/// Larger files are for a real editor.
pub const EDIT_LIMIT: u64 = 4 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Unix,
    Windows,
    /// Kept line by line; the text still holds every carriage return.
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableFile {
    pub path: String,
    /// With `\n` alone where the whole file uses the same line ending.
    pub text: String,
    pub ending: LineEnding,
    /// Name of the encoding, which saving keeps.
    pub encoding: &'static str,
    pub bom: bool,
    /// Identifies the bytes on disk that saving may replace.
    pub version: String,
}

fn version(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn line_ending(text: &str) -> LineEnding {
    let windows = text.matches("\r\n").count();
    let all = text.matches('\n').count();
    if windows == 0 {
        LineEnding::Unix
    } else if windows == all {
        LineEnding::Windows
    } else {
        LineEnding::Mixed
    }
}

impl EditableFile {
    fn new(path: &str, data: &[u8], encoding: Option<&str>) -> Result<Self> {
        let chosen = encoding.map(encoding::find).transpose()?;
        let Decoded { text, encoding, bom } = encoding::decode(data, chosen).ok_or_else(|| {
            GitError::invalid(format!("{path} is not a text file"))
                .with_hint("Open it in another application.")
        })?;
        // Saving would otherwise change bytes the user has never seen
        if encoding::encode(&text, encoding, bom).ok().as_deref() != Some(data) {
            return Err(GitError::invalid(format!(
                "{path} cannot be read as {} without losses",
                encoding.name()
            ))
            .with_hint("Choose the right encoding first, or use another editor."));
        }
        let ending = line_ending(&text);
        Ok(Self {
            path: path.to_owned(),
            text: if ending == LineEnding::Windows {
                text.replace("\r\n", "\n")
            } else {
                text
            },
            ending,
            encoding: encoding.name(),
            bom,
            version: version(data),
        })
    }

    /// The bytes to write for an edited text.
    fn bytes(&self, text: &str) -> Result<Vec<u8>> {
        let encoding = encoding::find(self.encoding)?;
        match self.ending {
            LineEnding::Unix | LineEnding::Mixed => encoding::encode(text, encoding, self.bom),
            LineEnding::Windows => {
                // Pasted text may have brought its own
                let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
                encoding::encode(&text, encoding, self.bom)
            }
        }
    }
}

impl EditableFile {
    /// Goes on with the text here although the file was deleted meanwhile: saving creates it again.
    pub fn without_original(self) -> Self {
        Self {
            version: String::new(),
            ..self
        }
    }
}

impl Repository {
    /// The version an edit is compared with: the old side of the change, written like the text in the editor.
    pub fn edit_base(&self, source: &DiffSource, file: &EditableFile) -> Result<Option<String>> {
        let encoding = Some(encoding::find(file.encoding)?);
        let sides = self.raw_sides(source, &file.path, None, EDIT_LIMIT, &Cancel::new())?;
        let old = sides.old.filter(|old| !old.is_truncated());
        let text = old.and_then(|old| encoding::decode(&old.data, encoding));
        Ok(text.map(|old| match file.ending {
            LineEnding::Mixed => old.text,
            _ => old.text.replace("\r\n", "\n"),
        }))
    }

    /// Reads a file for editing. Refuses what could not be brought back afterwards or is no plain text file.
    pub fn open_for_edit(&self, path: &str, encoding: Option<&str>) -> Result<EditableFile> {
        self.check_may_edit(path)?;
        EditableFile::new(path, &self.read_for_edit(path)?, encoding)
    }

    /// The version of a file on disk now, to compare with `EditableFile::version`. `None` when it is gone.
    pub fn edit_version(&self, path: &str) -> Result<Option<String>> {
        check_path(path)?;
        match self.read_for_edit(path) {
            Ok(data) => Ok(Some(version(&data))),
            Err(error) if error.code == ErrorCode::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Saves an edited text and returns the file as it is now. Fails with a stale error, and writes nothing, when the
    /// file is no longer the one that was opened.
    pub fn save_edit(&self, file: &EditableFile, text: &str) -> Result<EditableFile> {
        let data = file.bytes(text)?;
        if version(&data) == file.version && self.edit_version(&file.path)?.as_ref() == Some(&file.version) {
            return EditableFile::new(&file.path, &data, Some(file.encoding));
        }
        // Looking first keeps a refusal out of the journal
        self.check_unchanged(file)?;
        self.mutate("file.edit", &file.path, |_| {
            self.check_may_edit(&file.path)?;
            let before = self.check_unchanged(file)?;
            let full = self.root().join(&file.path);
            let Some(before) = before else {
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&full, &data)?;
                return Ok(());
            };
            // Written in place, which keeps permissions, owner and hard links
            if let Err(error) = fs::write(&full, &data) {
                // For example a full disk: a half-written file would be worse than none of the changes
                let _ = fs::write(&full, &before);
                return Err(error.into());
            }
            Ok(())
        })?;
        EditableFile::new(&file.path, &data, Some(file.encoding))
    }

    /// The bytes that are about to be replaced; `None` when the file is known to be gone.
    fn check_unchanged(&self, file: &EditableFile) -> Result<Option<Vec<u8>>> {
        let data = match self.read_for_edit(&file.path) {
            Err(error) if error.code == ErrorCode::NotFound => None,
            data => Some(data?),
        };
        let now = data.as_deref().map(version).unwrap_or_default();
        if now == file.version {
            Ok(data)
        } else {
            Err(GitError::stale(&file.path))
        }
    }

    fn read_for_edit(&self, path: &str) -> Result<Vec<u8>> {
        let full = self.root().join(path);
        self.check_inside(&full, path)?;
        let gone = |error: std::io::Error| match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                crate::content::not_found(path)
            }
            _ => error.into(),
        };
        let meta = full.symlink_metadata().map_err(gone)?;
        if !meta.is_file() {
            return Err(GitError::invalid(format!("not a regular file: {path:?}"))
                .with_hint("Links and folders cannot be edited here."));
        }
        if meta.len() > EDIT_LIMIT {
            return Err(
                GitError::invalid(format!("{path} is too large to be edited here"))
                    .with_hint("Open it in another application."),
            );
        }
        fs::read(&full).map_err(gone)
    }

    fn check_may_edit(&self, path: &str) -> Result<()> {
        check_path(path)?;
        if self.is_bare() {
            return Err(GitError::invalid("a bare repository has no files to edit"));
        }
        if self.index_stages(path)?.iter().any(|(stage, _)| *stage != 0) {
            return Err(
                GitError::new(ErrorCode::Conflict, format!("{path} has conflicts"))
                    .with_hint("Resolve the conflicts first."),
            );
        }
        self.refuse_unsaveable([&Raw::from(path)])?;
        // Snapshots leave ignored files out, so nothing could take the edit back
        let ignored = self
            .git()
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(nul_joined([&Raw::from(path)]))
            .output()?;
        if !ignored.stdout.is_empty() {
            return Err(
                GitError::invalid(format!("{path} is ignored, so edits could not be undone"))
                    .with_hint("Open it in another application."),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn on_disk(repo: &TestRepo, path: &str) -> Vec<u8> {
        fs::read(repo.path().join(path)).unwrap()
    }

    #[test]
    fn saving_keeps_encoding_mark_and_line_endings() {
        let wide = |text: &str| encoding::encode(text, encoding::find("utf-16le").unwrap(), true).unwrap();
        let gbk = |text: &str| encoding::encode(text, encoding::find("gbk").unwrap(), false).unwrap();
        let cases: [(Vec<u8>, &str, &str, Vec<u8>); 6] = [
            (b"a\nb\n".to_vec(), "a\nb\n", "a\nc", b"a\nc".to_vec()),
            (
                b"a\r\nb\r\n".to_vec(),
                "a\nb\n",
                "a\nx\r\ny\n",
                b"a\r\nx\r\ny\r\n".to_vec(),
            ),
            (b"a\r\nb\n".to_vec(), "a\r\nb\n", "a\r\nc\n", b"a\r\nc\n".to_vec()),
            (
                b"\xef\xbb\xbfa\n".to_vec(),
                "a\n",
                "b\n",
                b"\xef\xbb\xbfb\n".to_vec(),
            ),
            (wide("一\r\n"), "一\n", "二\n三\n", wide("二\r\n三\r\n")),
            (gbk("第一行文字\n"), "第一行文字\n", "第二行\n", gbk("第二行\n")),
        ];
        for (before, shown, edited, after) in cases {
            let repo = TestRepo::new();
            repo.write("dir/f", &before);
            let file = repo.repo.open_for_edit("dir/f", None).unwrap();
            assert_eq!(file.text, shown);
            let saved = repo.repo.save_edit(&file, edited).unwrap();
            assert_eq!(on_disk(&repo, "dir/f"), after);
            assert_eq!(
                repo.repo.edit_version("dir/f").unwrap(),
                Some(saved.version.clone())
            );
            // The next save starts from the new version
            repo.repo.save_edit(&saved, shown).unwrap();
            assert_eq!(on_disk(&repo, "dir/f"), before);
        }
    }

    #[test]
    fn a_change_from_outside_is_never_written_over() {
        let repo = TestRepo::new();
        repo.commit("f", "one\n", "one");
        let file = repo.repo.open_for_edit("f", None).unwrap();
        repo.write("f", "theirs\n");
        let entries = repo.repo.journal(10).unwrap().len();
        let error = repo.repo.save_edit(&file, "mine\n").unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        assert_eq!(repo.read("f"), "theirs\n");
        fs::remove_file(repo.path().join("f")).unwrap();
        assert_eq!(
            repo.repo.save_edit(&file, "mine\n").unwrap_err().code,
            ErrorCode::StalePlan
        );
        assert_eq!(repo.repo.edit_version("f").unwrap(), None);
        assert_eq!(repo.repo.journal(10).unwrap().len(), entries);
        assert!(!repo.path().join("f").exists());
        // Only after a decision is the file created again
        repo.repo.save_edit(&file.without_original(), "mine\n").unwrap();
        assert_eq!(repo.read("f"), "mine\n");
        repo.repo.undo().unwrap();
        assert!(!repo.path().join("f").exists());
    }

    #[test]
    fn the_old_side_is_written_like_the_edited_text() {
        let repo = TestRepo::new();
        repo.commit("f", "one\ntwo\n", "one");
        repo.write("f", "one\r\n2\r\n");
        let file = repo.repo.open_for_edit("f", None).unwrap();
        let base = |source| repo.repo.edit_base(&source, &file).unwrap();
        assert_eq!(base(DiffSource::Unstaged).as_deref(), Some("one\ntwo\n"));
        repo.write("new", "x\n");
        let file = repo.repo.open_for_edit("new", None).unwrap();
        assert_eq!(repo.repo.edit_base(&DiffSource::Worktree, &file).unwrap(), None);
    }

    #[test]
    fn an_edit_is_one_step_that_undo_takes_back() {
        let repo = TestRepo::new();
        repo.commit("f", "one\n", "one");
        repo.write("f", "not committed\n");
        let file = repo.repo.open_for_edit("f", None).unwrap();
        repo.repo.save_edit(&file, "edited\n").unwrap();
        let entry = repo.repo.journal(1).unwrap().remove(0);
        assert_eq!((entry.action.as_str(), entry.target.as_str()), ("file.edit", "f"));
        assert!(entry.undoable);
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("f"), "not committed\n");
        // Saving the same text again is no step at all
        let file = repo.repo.open_for_edit("f", None).unwrap();
        let count = repo.repo.journal(50).unwrap().len();
        repo.repo.save_edit(&file, &file.text).unwrap();
        assert_eq!(repo.repo.journal(50).unwrap().len(), count);
    }

    #[cfg(unix)]
    #[test]
    fn permissions_stay_and_links_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let repo = TestRepo::new();
        repo.write("run.sh", "echo 1\n");
        let full = repo.path().join("run.sh");
        fs::set_permissions(&full, fs::Permissions::from_mode(0o755)).unwrap();
        let file = repo.repo.open_for_edit("run.sh", None).unwrap();
        repo.repo.save_edit(&file, "echo 2\n").unwrap();
        assert_eq!(full.metadata().unwrap().permissions().mode() & 0o777, 0o755);
        std::os::unix::fs::symlink("run.sh", repo.path().join("link")).unwrap();
        assert!(repo.repo.open_for_edit("link", None).is_err());
    }

    #[test]
    fn what_cannot_be_edited_safely_is_refused() {
        let repo = TestRepo::new();
        repo.commit(".gitignore", "ignored\n", "ignore");
        repo.write("ignored", "x\n");
        repo.write("bin", b"a\0b");
        repo.write("large", vec![b'a'; EDIT_LIMIT as usize + 1]);
        // Not a valid character, so reading and writing it again would change it
        repo.write("broken", b"ok\n\xff\n");
        for path in ["ignored", "bin", "large", "gone", "../outside", ".git/config"] {
            assert!(repo.repo.open_for_edit(path, None).is_err(), "{path}");
        }
        assert!(repo.repo.open_for_edit("broken", Some("UTF-8")).is_err());
        let gbk = encoding::encode("第一行文字\n", encoding::find("gbk").unwrap(), false).unwrap();
        repo.write("gbk", gbk);
        let file = repo.repo.open_for_edit("gbk", None).unwrap();
        // Every character exists in GB 18030, so another encoding shows the refusal
        assert!(repo.repo.save_edit(&file, "🙂\n").is_ok());
        repo.write("latin", b"d\xe9j\xe0\n");
        let file = repo.repo.open_for_edit("latin", Some("latin1")).unwrap();
        assert!(repo.repo.save_edit(&file, "中\n").is_err());
        assert_eq!(on_disk(&repo, "latin"), b"d\xe9j\xe0\n");
    }
}
