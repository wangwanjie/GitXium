//! Saving all files of a version as one archive.

use std::{fs, path::Path};

use serde::Serialize;

use crate::{
    diff::check_path,
    error::{GitError, Result},
    repo::Repository,
    runner::Cancel,
    tree::part_file,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
}

impl ArchiveFormat {
    /// The format a file name asks for.
    pub fn of(target: &Path) -> Option<Self> {
        let name = target.file_name()?.to_string_lossy().to_ascii_lowercase();
        [
            (".zip", Self::Zip),
            (".tar.gz", Self::TarGz),
            (".tgz", Self::TarGz),
            (".tar", Self::Tar),
        ]
        .into_iter()
        .find(|(ending, _)| name.len() > ending.len() && name.ends_with(ending))
        .map(|(_, format)| format)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
        }
    }
}

/// A file name for the archive of a version, without characters that some system refuses.
pub fn archive_name(repository: &str, version: &str) -> String {
    let safe = |c: char| {
        if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
            '-'
        } else {
            c
        }
    };
    let name: String = format!("{repository}-{version}").chars().map(safe).collect();
    // Hidden files and trailing dots would be surprising, or are not possible on Windows
    name.trim_matches(['.', ' ']).to_owned()
}

impl Repository {
    /// Saves the files of a version outside the repository. The name of `target` decides on the format; `folder` is
    /// what everything in the archive is put into. A file already at `target` is only replaced once the new one is
    /// complete. As always with Git, `export-ignore` attributes apply and submodules stay empty.
    pub fn export_archive(
        &self,
        revision: &str,
        folder: Option<&str>,
        target: &Path,
        cancel: &Cancel,
    ) -> Result<ArchiveFormat> {
        let format = ArchiveFormat::of(target).ok_or_else(|| {
            GitError::invalid(format!("unknown kind of archive: {}", target.display()))
                .with_hint("Use a name that ends in .zip, .tar.gz or .tar.")
        })?;
        let commit = self.resolve(revision)?;
        let mut git = self
            .git()
            .args(["archive", &format!("--format={}", format.name())]);
        if let Some(folder) = folder
            .map(|folder| folder.trim_matches('/'))
            .filter(|folder| !folder.is_empty())
        {
            // Whoever unpacks it must not end up outside the folder they chose
            check_path(folder)?;
            git = git.arg(format!("--prefix={folder}/"));
        }
        let place = self.export_folder(target)?;
        let (part, mut file) = part_file(&place)?;
        let written = (|| {
            git.arg(commit).cancel(cancel).copy_to(&mut file)?;
            file.sync_all()?;
            drop(file);
            Ok(fs::rename(&part, target)?)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&part);
        }
        written.map(|()| format)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorCode, runner::Git, testing::TestRepo};

    fn listing(archive: &Path) -> Vec<String> {
        let output = std::process::Command::new("tar")
            .arg("-tf")
            .arg(archive)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let mut names: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_old_version_is_saved_in_every_format() {
        let repo = TestRepo::new();
        repo.write(".gitattributes", "secret export-ignore\n");
        repo.write("secret", "s\n");
        repo.git(&["add", "-A"]);
        let old = repo.commit("src/a", "old\n", "one");
        repo.commit("later", "later\n", "two");
        repo.write("untracked", "u\n");
        let status = repo.git(&["status", "--porcelain"]);
        for (name, format) in [
            ("v1.zip", ArchiveFormat::Zip),
            ("v1.TAR.GZ", ArchiveFormat::TarGz),
            ("v1.tgz", ArchiveFormat::TarGz),
            ("v1.tar", ArchiveFormat::Tar),
        ] {
            let target = repo.sibling(name);
            let made = repo
                .repo
                .export_archive(&old, None, &target, &Cancel::new())
                .unwrap();
            assert_eq!(made, format);
            if format != ArchiveFormat::Zip {
                assert_eq!(listing(&target), [".gitattributes", "src/", "src/a"]);
            } else {
                assert!(fs::read(&target).unwrap().starts_with(b"PK"));
            }
        }
        let target = repo.sibling("v1.tar");
        repo.repo
            .export_archive("main", Some("demo 1/"), &target, &Cancel::new())
            .unwrap();
        assert!(listing(&target).contains(&"demo 1/later".to_owned()));
        assert_eq!(repo.git(&["status", "--porcelain"]), status);
    }

    #[test]
    fn refusals_leave_nothing_behind() {
        let repo = TestRepo::new();
        repo.commit("a", "a\n", "one");
        let target = repo.sibling("out.tar");
        fs::write(&target, "mine").unwrap();
        let run = |revision: &str, folder: Option<&str>, target: &Path, cancel: &Cancel| {
            let result = repo.repo.export_archive(revision, folder, target, cancel);
            result.map_err(|error| error.code)
        };
        let go = Cancel::new();
        assert_eq!(
            run("HEAD", None, &repo.sibling("out.rar"), &go),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            run("HEAD", None, &repo.sibling(".zip"), &go),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(run("gone", None, &target, &go), Err(ErrorCode::NotFound));
        assert_eq!(
            run("--output=x", None, &target, &go),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            run("HEAD", Some("../up"), &target, &go),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            run("HEAD", None, &repo.path().join("in.zip"), &go),
            Err(ErrorCode::InvalidArgument)
        );
        let stopped = Cancel::new();
        stopped.cancel();
        assert_eq!(run("HEAD", None, &target, &stopped), Err(ErrorCode::Cancelled));
        assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
        let parent = target.parent().unwrap();
        let left = fs::read_dir(parent).unwrap().flatten();
        assert_eq!(
            left.filter(|entry| entry.file_name().to_string_lossy().contains("part"))
                .count(),
            0
        );
        // A bare repository has no folder of its own to protect, but its files are off limits as well
        let bare = repo.add_origin();
        let bare = Repository::open(&bare).unwrap();
        assert!(bare.export_archive("main", None, &target, &go).is_ok());
        assert!(Git::at(bare.root()).args(["fsck"]).run().is_ok());
    }

    #[test]
    fn names_are_safe_on_every_system() {
        assert_eq!(archive_name("demo", "feature/a:b"), "demo-feature-a-b");
        assert_eq!(archive_name(".dot", "v1."), "dot-v1");
    }
}
