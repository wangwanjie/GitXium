//! Everything a commit contains, and saving a single file of it somewhere else.

use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    content::{POINTER_SIZE, lfs_pointer, not_found},
    diff::{check_path, lossy},
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
    runner::Cancel,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeKind {
    File,
    Symlink,
    Submodule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TreeFile {
    pub path: String,
    pub kind: TreeKind,
    pub oid: Oid,
}

/// The complete list of files of one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tree {
    pub commit: Oid,
    /// In the order of Git, which keeps the content of a folder together.
    pub files: Vec<TreeFile>,
}

impl Repository {
    /// Lists every file, link and submodule of a commit, not only the changed ones. Downloads nothing.
    pub fn list_tree(&self, revision: &str, cancel: &Cancel) -> Result<Tree> {
        let repo = self.offline();
        let commit = repo.resolve(revision)?;
        let mut files = vec![];
        repo.git()
            .args(["ls-tree", "-r", "-z", "--full-tree", &commit, "--"])
            .cancel(cancel)
            .stream(0, |record| {
                // <mode> <type> <object>\t<path>
                if let Some(tab) = memchr::memchr(b'\t', record) {
                    let info = lossy(&record[..tab]);
                    let mut fields = info.split(' ');
                    if let (Some(mode), Some(_), Some(oid)) = (fields.next(), fields.next(), fields.next()) {
                        files.push(TreeFile {
                            path: lossy(&record[tab + 1..]),
                            kind: match mode {
                                "120000" => TreeKind::Symlink,
                                "160000" => TreeKind::Submodule,
                                _ => TreeKind::File,
                            },
                            oid: oid.to_owned(),
                        });
                    }
                }
                true
            })?;
        Ok(Tree { commit, files })
    }

    /// Every file of the worktree that is recorded or could be, as paths with "/". Ignored files are left out.
    pub fn worktree_files(&self, cancel: &Cancel) -> Result<Vec<String>> {
        let mut files: Vec<String> = vec![];
        self.git()
            .args([
                "ls-files",
                "-z",
                "--full-name",
                "--cached",
                "--others",
                "--exclude-standard",
            ])
            .cancel(cancel)
            .stream(0, |record| {
                files.push(lossy(record));
                true
            })?;
        // A file with a conflict is listed once per version
        files.sort_unstable();
        files.dedup();
        Ok(files)
    }

    /// Saves one file of a commit outside the repository, exactly as it was recorded. A file already at `target` is
    /// only replaced once the new one is complete.
    pub fn export_file(&self, revision: &str, path: &str, target: &Path, cancel: &Cancel) -> Result<()> {
        check_path(path)?;
        let repo = self.offline();
        let commit = repo.resolve(revision)?;
        let entry = repo.tree_entry(&commit, path)?.ok_or_else(|| not_found(path))?;
        if entry.is_submodule() || entry.is_symlink() {
            return Err(GitError::invalid(format!("not a regular file: {path:?}"))
                .with_hint("Links and submodules have no content of their own to save."));
        }
        let size = repo.object_size(&entry.oid)?.ok_or_else(|| {
            GitError::new(
                ErrorCode::NotFound,
                format!("the content of {path} was left out of this partial clone"),
            )
            .with_hint("Fetch the file with git first.")
        })?;
        let folder = self.export_folder(target)?;
        let blob = || repo.git().args(["cat-file", "blob", &entry.oid]).cancel(cancel);
        let mut stored = None;
        if size <= POINTER_SIZE
            && let (data, false) = blob().read_prefix(size)?
            && let Some((id, _)) = lfs_pointer(&data)
        {
            // The pointer itself would look like a damaged file
            stored = Some(repo.lfs_object(&id).ok_or_else(|| {
                GitError::new(
                    ErrorCode::NotFound,
                    format!("Git LFS has not downloaded the content of {path}"),
                )
                .with_hint("Run git lfs fetch for this version first.")
            })?);
        }
        let (part, mut file) = part_file(&folder)?;
        let written = (|| {
            match &stored {
                Some(stored) => {
                    std::io::copy(&mut File::open(stored)?, &mut file)?;
                }
                None => blob().copy_to(&mut file)?,
            }
            #[cfg(unix)]
            if entry.mode == "100755" {
                use std::os::unix::fs::PermissionsExt as _;
                let mut permissions = file.metadata()?.permissions();
                permissions.set_mode(permissions.mode() | (0o111 & (permissions.mode() >> 2)));
                file.set_permissions(permissions)?;
            }
            file.sync_all()?;
            drop(file);
            Ok(fs::rename(&part, target)?)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&part);
        }
        written
    }

    /// Saves several files of a commit below a folder outside the repository, under the paths they have in it. Nothing
    /// that is there already is replaced, and if one file fails, those already written are taken away again.
    pub fn export_files(
        &self,
        revision: &str,
        paths: &[String],
        folder: &Path,
        cancel: &Cancel,
    ) -> Result<()> {
        let commit = self.offline().resolve(revision)?;
        let mut targets = vec![];
        for path in paths {
            check_path(path)?;
            let target = path
                .split('/')
                .fold(folder.to_owned(), |all, part| all.join(part));
            refuse_existing(&target)?;
            targets.push((path, target));
        }
        // Checked before any folder is made
        self.export_folder(&folder.join("file"))?;
        let mut made: Vec<PathBuf> = vec![];
        let mut written: Vec<&PathBuf> = vec![];
        let result = targets.iter().try_for_each(|(path, target)| {
            let parent = target.parent().unwrap_or(folder);
            let mut missing: Vec<&Path> = parent.ancestors().take_while(|above| !above.exists()).collect();
            missing.reverse();
            for above in missing {
                fs::create_dir(above)?;
                made.push(above.to_owned());
            }
            // Two names that differ only in case are the same file on most disks of macOS and Windows
            refuse_existing(target)?;
            self.export_file(&commit, path, target, cancel)?;
            written.push(target);
            Ok(())
        });
        if result.is_err() {
            for file in written {
                let _ = fs::remove_file(file);
            }
            // Fails for a folder somebody has put something into, which is right
            for folder in made.iter().rev() {
                let _ = fs::remove_dir(folder);
            }
        }
        result
    }

    /// The folder to export into. Writing into the repository would go around snapshots and undo.
    pub(crate) fn export_folder(&self, target: &Path) -> Result<PathBuf> {
        let folder = target
            .parent()
            .filter(|_| target.is_absolute() && target.file_name().is_some())
            .ok_or_else(|| GitError::invalid(format!("invalid file to save to: {}", target.display())))?;
        let folder = dunce::canonicalize(folder)?;
        for own in [self.root(), self.git_dir(), self.common_dir()] {
            if folder.starts_with(dunce::canonicalize(own)?) {
                return Err(GitError::invalid(format!(
                    "the file to save to is inside the repository: {}",
                    target.display()
                ))
                .with_hint("Restore the file instead, which can be undone, or choose another folder."));
            }
        }
        if target.is_dir() {
            return Err(GitError::new(
                ErrorCode::AlreadyExists,
                format!("{} is a folder", target.display()),
            )
            .with_hint("Choose another name."));
        }
        Ok(folder)
    }
}

/// An unfinished file next to its destination, so that finishing it is a mere rename.
pub(crate) fn part_file(folder: &Path) -> Result<(PathBuf, File)> {
    let id = std::process::id();
    let mut number = 0;
    loop {
        let path = folder.join(format!(".gitxium-export-{id}-{number}.part"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && number < 100 => number += 1,
            file => return Ok((path, file?)),
        }
    }
}

fn refuse_existing(target: &Path) -> Result<()> {
    if fs::symlink_metadata(target).is_err() {
        return Ok(());
    }
    Err(GitError::new(
        ErrorCode::AlreadyExists,
        format!("{} exists already", target.display()),
    )
    .with_hint("Choose an empty folder."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn a_tree_lists_everything_and_ignores_the_folder() {
        let repo = TestRepo::new();
        repo.write("docs/说明 [1].md", "one\n");
        repo.write("z", "z\n");
        repo.git(&["add", "-A"]);
        let first = repo.commit("docs/deep/a", "a\n", "one");
        repo.git(&["rm", "-rq", "docs"]);
        repo.commit("z", "zz\n", "two");
        let paths = |revision: &str| {
            let tree = repo.repo.list_tree(revision, &Cancel::new()).unwrap();
            tree.files.into_iter().map(|file| file.path).collect::<Vec<_>>()
        };
        assert_eq!(paths(&first), ["docs/deep/a", "docs/说明 [1].md", "z"]);
        assert_eq!(paths("HEAD"), ["z"]);
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(
            repo.repo.list_tree("HEAD", &cancel).unwrap_err().code,
            ErrorCode::Cancelled
        );
        assert!(repo.repo.list_tree("--all", &Cancel::new()).is_err());
    }

    #[test]
    fn several_files_are_exported_below_a_folder_or_not_at_all() {
        let repo = TestRepo::new();
        repo.write("docs/a", "a\n");
        repo.write("docs/deep/b", "b\n");
        repo.git(&["add", "-A"]);
        let version = repo.commit("c", "c\n", "one");
        let outside = tempfile::tempdir().unwrap();
        let export = |paths: &[&str], folder: &Path| {
            let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
            repo.repo.export_files(&version, &paths, folder, &Cancel::new())
        };
        assert!(export(&["docs/a", "missing"], outside.path()).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        assert!(export(&["c"], &repo.path().join("docs")).is_err());
        export(&["docs/a", "docs/deep/b"], outside.path()).unwrap();
        assert_eq!(
            fs::read_to_string(outside.path().join("docs/deep/b")).unwrap(),
            "b\n"
        );
        // What is there already stays, and nothing else is written either
        fs::write(outside.path().join("docs/a"), "mine").unwrap();
        assert_eq!(
            export(&["c", "docs/a"], outside.path()).unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        assert_eq!(fs::read_to_string(outside.path().join("docs/a")).unwrap(), "mine");
        assert!(!outside.path().join("c").exists());
    }

    #[test]
    fn names_that_differ_only_in_case_do_not_replace_each_other() {
        let repo = TestRepo::new();
        repo.commit("one", "1\n", "one");
        let mut entries = String::new();
        // Both names in one version, whatever this disk can hold
        for (name, text) in [("Read", "upper\n"), ("read", "lower\n")] {
            repo.write("source", text);
            let id = repo.git(&["hash-object", "-w", "source"]);
            entries += &format!("100644 blob {id}\t{name}\n");
        }
        let tree = crate::runner::Git::at(repo.path())
            .args(["mktree"])
            .stdin(entries)
            .run()
            .unwrap()
            .line()
            .to_owned();
        let version = repo.git(&["commit-tree", "-m", "both", &tree]);
        let outside = tempfile::tempdir().unwrap();
        let paths = ["Read".to_owned(), "read".to_owned()];
        let result = repo
            .repo
            .export_files(&version, &paths, outside.path(), &Cancel::new());
        let written = fs::read_dir(outside.path()).unwrap().count();
        match result {
            Ok(()) => assert_eq!(written, 2, "this disk tells them apart"),
            Err(error) => assert_eq!((error.code, written), (ErrorCode::AlreadyExists, 0)),
        }
    }

    #[test]
    fn exporting_writes_the_recorded_bytes_outside_only() {
        let repo = TestRepo::new();
        let old = repo.commit("data", "old\r\n", "one");
        repo.commit("data", "new\n", "two");
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("copy.txt");
        let export = |path: &str, target: &Path| repo.repo.export_file(&old, path, target, &Cancel::new());
        fs::write(&target, "previous").unwrap();
        export("data", &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"old\r\n");

        // Neither into the repository nor over a folder, and a failure leaves what was there
        let inside = repo.path().join("copy.txt");
        assert_eq!(
            export("data", &inside).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert!(!inside.exists());
        assert!(export("data", &repo.path().join(".git/hooks/post-commit")).is_err());
        assert!(export("data", outside.path()).is_err());
        assert_eq!(export("gone", &target).unwrap_err().code, ErrorCode::NotFound);
        let cancel = Cancel::new();
        cancel.cancel();
        assert!(repo.repo.export_file(&old, "data", &target, &cancel).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old\r\n");
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    }

    #[test]
    fn files_of_the_worktree_are_listed_once_without_ignored_ones() {
        let repo = TestRepo::new();
        repo.commit("dir/中文 a.txt", "a\n", "one");
        repo.write(".gitignore", "*.log\n");
        repo.write("new.txt", "new");
        repo.write("noise.log", "noise");
        let list = || repo.repo.worktree_files(&Cancel::new()).unwrap();
        assert_eq!(list(), [".gitignore", "dir/中文 a.txt", "new.txt"]);
        repo.git(&["checkout", "-q", "-b", "other"]);
        repo.commit("dir/中文 a.txt", "theirs\n", "theirs");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("dir/中文 a.txt", "ours\n", "ours");
        assert!(repo.repo.merge("other", Default::default()).is_err());
        assert_eq!(list(), [".gitignore", "dir/中文 a.txt", "new.txt"]);
    }

    #[test]
    fn exporting_takes_the_real_content_of_lfs_files() {
        let repo = TestRepo::new();
        let id = "b".repeat(64);
        let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{id}\nsize 4\n");
        let commit = repo.commit("model.bin", &pointer, "one");
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("model.bin");
        let export = || {
            repo.repo
                .export_file(&commit, "model.bin", &target, &Cancel::new())
        };
        assert_eq!(export().unwrap_err().code, ErrorCode::NotFound);
        assert!(!target.exists());
        repo.write(&format!(".git/lfs/objects/bb/bb/{id}"), "real");
        export().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"real");
    }
}
