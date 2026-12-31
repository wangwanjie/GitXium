//! Files a package manager writes. Merged line by line they may look fine and still describe nothing that exists, so
//! the way out of a conflict is to take one side whole and to let the program write the file again.

/// A lock file and how it is written again. The command is only for showing, nothing here ever runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockFile {
    pub name: &'static str,
    /// To be run in the folder of the file.
    pub command: &'static str,
    /// Where the packages are listed by hand. Its conflicts have to be resolved first.
    pub manifest: &'static str,
    /// The command only keeps what is in the file: packages the other side added have to be required once more.
    pub adds_nothing: bool,
}

const fn known(name: &'static str, manifest: &'static str, command: &'static str) -> LockFile {
    LockFile {
        name,
        command,
        manifest,
        adds_nothing: false,
    }
}

/// The commands keep the versions that are locked as far as they can, instead of updating everything.
const KNOWN: [LockFile; 10] = [
    known(
        "package-lock.json",
        "package.json",
        "npm install --package-lock-only",
    ),
    known("pnpm-lock.yaml", "package.json", "pnpm install --lockfile-only"),
    known("yarn.lock", "package.json", "yarn install"),
    known("Cargo.lock", "Cargo.toml", "cargo update --workspace"),
    LockFile {
        adds_nothing: true,
        ..known("composer.lock", "composer.json", "composer update --lock")
    },
    known("Gemfile.lock", "Gemfile", "bundle lock"),
    known("poetry.lock", "pyproject.toml", "poetry lock"),
    known("go.sum", "go.mod", "go mod tidy"),
    known("Podfile.lock", "Podfile", "pod install"),
    known("pubspec.lock", "pubspec.yaml", "dart pub get"),
];

/// Recognized by the name alone, in any folder.
pub fn lock_file(path: &str) -> Option<LockFile> {
    let name = path.rsplit('/').next()?;
    KNOWN.into_iter().find(|known| known.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_very_name_counts() {
        assert_eq!(
            lock_file("Cargo.lock").unwrap().command,
            "cargo update --workspace"
        );
        assert_eq!(lock_file("web/app/yarn.lock").unwrap().manifest, "package.json");
        assert!(lock_file("composer.lock").unwrap().adds_nothing);
        for other in ["cargo.lock", "my-yarn.lock", "yarn.lock/readme", "lock", ""] {
            assert_eq!(lock_file(other), None, "{other}");
        }
    }
}
