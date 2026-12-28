//! One version of a file as a temporary copy that other programs can open, and what a file was called in a commit.

use std::{
    fs,
    io::Read as _,
    path::{Path, PathBuf},
};

use tempfile::TempDir;

use crate::{
    error::{ErrorCode, GitError, Result},
    repo::Repository,
    runner::Cancel,
};

/// As much as Git looks at to tell text from other content.
const LOOKED_AT: u64 = 8_000;
/// Files the system would run or install when asked to open them. What is text goes to an editor and is not listed.
const RUNNABLE: [&str; 17] = [
    "app", "appimage", "class", "com", "deb", "dll", "dmg", "exe", "jar", "lnk", "msi", "msix", "pif", "pkg",
    "pyc", "rpm", "scr",
];

/// Text the system may hand to an interpreter instead of an editor.
const SCRIPTS: [&str; 24] = [
    "bash", "bat", "cmd", "command", "desktop", "fish", "hta", "js", "jse", "pl", "ps1", "py", "pyw", "rb",
    "reg", "scpt", "sh", "terminal", "tool", "vbe", "vbs", "wsf", "wsh", "zsh",
];

/// How a file can be opened without running it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opener {
    Editor,
    /// Whatever the system has for its type.
    System,
    /// It is a program, so it is only shown in its folder.
    Folder,
}

/// Goes away when dropped.
#[derive(Debug)]
pub struct VersionCopy {
    pub path: PathBuf,
    pub opener: Opener,
    _folder: TempDir,
}

/// `notes.md` of commit `1234567…` becomes `notes (1234567).md`, so that it cannot be taken for the file itself.
fn copy_name(path: &str, commit: &str) -> String {
    // Windows also separates folders with `\`, and names drives and hidden streams with `:`
    let name = path.rsplit('/').next().unwrap_or(path).replace(['\\', ':'], "_");
    let id = commit.get(..7).unwrap_or(commit);
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem} ({id}).{extension}"),
        _ => format!("{name} ({id})"),
    }
}

fn opener(copy: &Path) -> Result<Opener> {
    let mut start = Vec::new();
    fs::File::open(copy)?.take(LOOKED_AT).read_to_end(&mut start)?;
    let mut magic = [&b"\x7fELF"[..], b"MZ", b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe"].into_iter();
    let extension = copy
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    Ok(
        if RUNNABLE.contains(&&*extension) || magic.any(|magic| start.starts_with(magic)) {
            Opener::Folder
        } else if start.contains(&0)
            || std::str::from_utf8(&start).is_err_and(|error| error.error_len().is_some())
        {
            Opener::System
        } else {
            Opener::Editor
        },
    )
}

/// How a file of the working folder can be left to the system. Repositories come from anywhere, so a double click must
/// not run what is in them: scripts go to an editor, programs are only shown in their folder. Reads the file.
pub fn opener_on_disk(path: &Path) -> Result<Opener> {
    let metadata = fs::metadata(path)?;
    if metadata.is_dir() && path.extension().is_none() {
        return Ok(Opener::System);
    }
    if !metadata.is_file() {
        // A folder with a type may be an application, and anything else cannot be read
        return Ok(Opener::Folder);
    }
    let extension = path.extension().map(|text| text.to_string_lossy().to_lowercase());
    let is_script = extension.as_deref().is_some_and(|text| SCRIPTS.contains(&text));
    // Without a type the permission decides whether the system runs it
    #[cfg(unix)]
    let is_script = {
        use std::os::unix::fs::PermissionsExt as _;
        is_script || extension.is_none() && metadata.permissions().mode() & 0o111 != 0
    };
    Ok(match opener(path)? {
        Opener::Editor if !is_script => Opener::System,
        // Compiled scripts and the like
        Opener::System if is_script => Opener::Folder,
        other => other,
    })
}

impl Repository {
    /// Copies one file of a commit into a temporary folder of its own.
    pub fn version_copy(&self, revision: &str, path: &str, cancel: &Cancel) -> Result<VersionCopy> {
        let commit = self.resolve(revision)?;
        let folder = tempfile::Builder::new().prefix("gitxium-version-").tempdir()?;
        let target = folder.path().join(copy_name(path, &commit));
        self.export_file(&commit, path, &target, cancel)?;
        let opener = opener(&target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Changes would be lost, and an editor says so before they are made. Nothing in here is to be run either
            fs::set_permissions(&target, fs::Permissions::from_mode(0o444))?;
        }
        Ok(VersionCopy {
            path: target,
            opener,
            _folder: folder,
        })
    }

    /// What a file with this name today was called in a commit of its history.
    pub fn path_in_commit(&self, commit: &str, path: &str, cancel: &Cancel) -> Result<String> {
        let commit = self.resolve(commit)?;
        let missing = || {
            GitError::new(ErrorCode::NotFound, format!("{path} is not in {commit}"))
                .with_hint("Choose a version in which the file exists.")
        };
        let mut name = None;
        let mut is_here = false;
        // Each commit is followed by the letter of its change and one name, or two for a renamed file
        let mut fields: Vec<String> = Vec::new();
        self.git()
            .args([
                "log",
                "-z",
                "--follow",
                "--name-status",
                "--format=%x01%H",
                "HEAD",
                "--",
                path,
            ])
            .cancel(cancel)
            .stream(0, |record| {
                let text = String::from_utf8_lossy(record);
                let text = text.trim_start_matches('\n');
                if let Some(id) = text.strip_prefix('\u{1}') {
                    if is_here {
                        return false;
                    }
                    is_here = id.trim_end() == commit;
                } else if is_here && !text.is_empty() {
                    fields.push(text.to_owned());
                }
                true
            })?;
        if let Some((change, names)) = fields.split_first()
            && !change.starts_with('D')
        {
            name = names.last().cloned();
        }
        name.ok_or_else(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn copies_have_the_content_and_the_type_of_the_version() {
        let repo = TestRepo::new();
        let first = repo.commit("docs/说明.md", "one\n", "one");
        repo.commit("docs/说明.md", "two\n", "two");
        let cancel = Cancel::new();
        let copy = repo.repo.version_copy(&first, "docs/说明.md", &cancel).unwrap();
        assert_eq!(fs::read_to_string(&copy.path).unwrap(), "one\n");
        assert_eq!(copy.opener, Opener::Editor);
        let name = copy.path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name, format!("说明 ({}).md", &first[..7]));
        assert_eq!(repo.read("docs/说明.md"), "two\n");
        #[cfg(unix)]
        assert!(fs::metadata(&copy.path).unwrap().permissions().readonly());
        let path = copy.path.clone();
        drop(copy);
        assert!(!path.exists());
        let error = repo.repo.version_copy(&first, "gone", &cancel).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn programs_are_never_left_to_the_system() {
        let folder = tempfile::tempdir().unwrap();
        for (name, content, expected) in [
            ("a.txt", &b"text"[..], Opener::Editor),
            ("run.command", b"#!/bin/sh\n", Opener::Editor),
            ("empty", b"", Opener::Editor),
            ("a.png", b"\x89PNG\r\n\x1a\n\0", Opener::System),
            ("setup.EXE", b"text", Opener::Folder),
            ("tool", b"\x7fELF\0", Opener::Folder),
            ("tool.dat", b"\xcf\xfa\xed\xfe\0", Opener::Folder),
        ] {
            let path = folder.path().join(name);
            fs::write(&path, content).unwrap();
            assert_eq!(opener(&path).unwrap(), expected, "{name}");
        }
    }

    #[test]
    fn files_on_disk_go_to_the_system_unless_it_would_run_them() {
        let folder = tempfile::tempdir().unwrap();
        for (name, content, expected) in [
            ("a.txt", &b"text"[..], Opener::System),
            ("README", b"text", Opener::System),
            ("empty.md", b"", Opener::System),
            ("a.png", b"\x89PNG\r\n\x1a\n\0", Opener::System),
            ("run.command", b"#!/bin/sh\n", Opener::Editor),
            ("Setup.BAT", b"echo", Opener::Editor),
            ("compiled.scpt", b"Fas\0", Opener::Folder),
            ("setup.exe", b"text", Opener::Folder),
            ("tool", b"\x7fELF\0", Opener::Folder),
        ] {
            let path = folder.path().join(name);
            fs::write(&path, content).unwrap();
            assert_eq!(opener_on_disk(&path).unwrap(), expected, "{name}");
        }
        let app = folder.path().join("Some.app");
        fs::create_dir(&app).unwrap();
        assert_eq!(opener_on_disk(&app).unwrap(), Opener::Folder);
        let plain = folder.path().join("module");
        fs::create_dir(&plain).unwrap();
        assert_eq!(opener_on_disk(&plain).unwrap(), Opener::System);
        assert!(opener_on_disk(&folder.path().join("gone")).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let path = folder.path().join("configure");
            fs::write(&path, "#!/bin/sh\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(opener_on_disk(&path).unwrap(), Opener::Editor);
        }
    }

    #[test]
    fn earlier_names_are_found() {
        let repo = TestRepo::new();
        let text = "first\nsecond\nthird\nfourth\n";
        let written = repo.commit("old name.txt", text, "Write");
        repo.git(&["mv", "old name.txt", "new.txt"]);
        repo.git(&["commit", "-qm", "Rename"]);
        let renamed = repo.git(&["rev-parse", "HEAD"]);
        let changed = repo.commit("new.txt", &format!("{text}fifth\n"), "Change");
        let other = repo.commit("other", "x", "Other");
        let find = |commit: &str| repo.repo.path_in_commit(commit, "new.txt", &Cancel::new());
        assert_eq!(find(&changed).unwrap(), "new.txt");
        assert_eq!(find(&renamed).unwrap(), "new.txt");
        assert_eq!(find(&written).unwrap(), "old name.txt");
        assert_eq!(find(&other).unwrap_err().code, ErrorCode::NotFound);
        repo.git(&["rm", "-q", "new.txt"]);
        repo.git(&["commit", "-qm", "Delete"]);
        assert_eq!(find("HEAD").unwrap_err().code, ErrorCode::NotFound);
    }
}
