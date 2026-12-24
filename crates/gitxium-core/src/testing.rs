//! Temporary repositories for tests, isolated from the user's global git configuration.

use std::path::{Path, PathBuf};

use crate::{repo::Repository, runner::Git};

pub struct TestRepo {
    dir: tempfile::TempDir,
    pub repo: Repository,
}

impl TestRepo {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("仓库 repo");
        let repo = Repository::init(&path).expect("init repository");
        // Repository-level settings override the user's global signing, line ending and hook settings
        for (key, value) in [
            ("user.name", "测试者"),
            ("user.email", "test@example.com"),
            ("commit.gpgSign", "false"),
            ("tag.gpgSign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", ".git/hooks"),
            ("gc.auto", "0"),
            // Newer versions of Git repack in the background regardless of the setting above
            ("maintenance.auto", "false"),
        ] {
            Git::at(&path)
                .writes()
                .args(["config", key, value])
                .run()
                .expect("write config");
        }
        Self { dir, repo }
    }

    pub fn path(&self) -> &Path {
        self.repo.root()
    }

    /// A sibling path in the same temporary directory, for remotes, clones and extra worktrees.
    pub fn sibling(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let full = self.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("create dir");
        }
        std::fs::write(full, text).expect("write file");
    }

    pub fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.path().join(path)).expect("read file")
    }

    /// Calls git directly to set up a scenario; returns output without the trailing newline.
    pub fn git(&self, args: &[&str]) -> String {
        Git::at(self.path())
            .writes()
            .args(args)
            .run()
            .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
            .line()
    }

    /// The remotes and what branches track, for checks that a transfer leaves them alone.
    pub fn tracking_config(&self) -> String {
        self.git(&["config", "--local", "-z", "--get-regexp", r"^(branch|remote)\."])
    }

    /// Writes and commits one file, returning the commit ID.
    pub fn commit(&self, path: &str, text: &str, message: &str) -> String {
        self.write(path, text);
        self.git(&["add", "--", path]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Creates a bare repository as `origin` and pushes the current branch.
    pub fn add_origin(&self) -> PathBuf {
        let path = self.sibling("origin.git");
        Git::bare()
            .writes()
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&path)
            .run()
            .expect("init remote");
        self.git(&["remote", "add", "origin", &path.to_string_lossy()]);
        self.git(&["push", "-q", "-u", "origin", "main"]);
        path
    }
}

impl Default for TestRepo {
    fn default() -> Self {
        Self::new()
    }
}
