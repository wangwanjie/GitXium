//! 测试用临时仓库，隔离用户的全局 git 配置。

use std::path::{Path, PathBuf};

use crate::{repo::Repository, runner::Git};

pub struct TestRepo {
    dir: tempfile::TempDir,
    pub repo: Repository,
}

impl TestRepo {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let path = dir.path().join("仓库 repo");
        let repo = Repository::init(&path).expect("初始化仓库");
        // 写入仓库级配置，覆盖用户全局的签名、换行与钩子设置
        for (key, value) in [
            ("user.name", "测试者"),
            ("user.email", "test@example.com"),
            ("commit.gpgSign", "false"),
            ("tag.gpgSign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", ".git/hooks"),
            ("gc.auto", "0"),
        ] {
            Git::at(&path)
                .writes()
                .args(["config", key, value])
                .run()
                .expect("写入配置");
        }
        Self { dir, repo }
    }

    pub fn path(&self) -> &Path {
        self.repo.root()
    }

    /// 同一临时目录下的兄弟路径，用于远端、克隆与额外工作树。
    pub fn sibling(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let full = self.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("创建目录");
        }
        std::fs::write(full, text).expect("写文件");
    }

    pub fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.path().join(path)).expect("读文件")
    }

    /// 直接调用 git 布置场景，返回去掉末尾换行的输出。
    pub fn git(&self, args: &[&str]) -> String {
        Git::at(self.path())
            .writes()
            .args(args)
            .run()
            .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
            .line()
    }

    /// 写入一个文件并提交，返回提交 ID。
    pub fn commit(&self, path: &str, text: &str, message: &str) -> String {
        self.write(path, text);
        self.git(&["add", "--", path]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// 创建裸仓库并设为 `origin`，推送当前分支。
    pub fn add_origin(&self) -> PathBuf {
        let path = self.sibling("origin.git");
        Git::bare()
            .writes()
            .args(["init", "-q", "--bare", "-b", "main"])
            .arg(&path)
            .run()
            .expect("初始化远端");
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
