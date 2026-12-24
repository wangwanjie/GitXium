//! 仓库句柄与变更入口。

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use crate::{
    error::{GitError, Result},
    model::{Actor, Oid},
    runner::Git,
};

#[derive(Debug)]
struct Inner {
    /// 工作区根目录；裸仓库为 git 目录。
    root: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    bare: bool,
    /// 同一进程内的写操作串行执行，避免互相抢锁与快照错乱。
    write_lock: Mutex<()>,
}

/// 克隆成本低，可跨线程共享。
#[derive(Debug, Clone)]
pub struct Repository {
    inner: Arc<Inner>,
    actor: Actor,
}

impl Repository {
    /// 从任意子目录向上查找并打开仓库。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let dir = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let output = Git::at(dir)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--is-bare-repository",
                "--git-dir",
                "--git-common-dir",
            ])
            .run()?
            .text();
        let mut lines = output.lines();
        let bare = lines.next() == Some("true");
        let (Some(git_dir), Some(common_dir)) = (lines.next(), lines.next()) else {
            return Err(GitError::invalid("unexpected rev-parse output"));
        };
        let git_dir = PathBuf::from(git_dir);
        let root = if bare {
            git_dir.clone()
        } else {
            PathBuf::from(
                Git::at(dir)
                    .args(["rev-parse", "--path-format=absolute", "--show-toplevel"])
                    .run()?
                    .line(),
            )
        };
        Ok(Self {
            inner: Arc::new(Inner {
                root,
                git_dir,
                common_dir: PathBuf::from(common_dir),
                bare,
                write_lock: Mutex::new(()),
            }),
            actor: Actor::User,
        })
    }

    pub fn init(path: impl AsRef<Path>) -> Result<Self> {
        std::fs::create_dir_all(path.as_ref())?;
        Git::at(path.as_ref())
            .writes()
            .args(["init", "-b", "main"])
            .run()?;
        Self::open(path)
    }

    /// 标记操作来源，写入操作日志。
    pub fn with_actor(mut self, actor: Actor) -> Self {
        self.actor = actor;
        self
    }

    pub fn actor(&self) -> Actor {
        self.actor
    }

    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    pub fn git_dir(&self) -> &Path {
        &self.inner.git_dir
    }

    /// 多个工作树共享的 git 目录。
    pub fn common_dir(&self) -> &Path {
        &self.inner.common_dir
    }

    pub fn is_bare(&self) -> bool {
        self.inner.bare
    }

    pub fn name(&self) -> String {
        self.root()
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    }

    /// 只读命令。
    pub fn git(&self) -> Git {
        Git::at(self.root())
    }

    /// 解析为提交 ID。拒绝以 `-` 开头的输入，防止被当成选项。
    pub fn resolve(&self, revision: &str) -> Result<Oid> {
        check_revision(revision)?;
        let spec = format!("{revision}^{{commit}}");
        Ok(self
            .git()
            .args(["rev-parse", "--verify", "--end-of-options", &spec])
            .run()?
            .line())
    }

    /// 所有修改仓库的操作都从这里进入：串行化、记录快照、写操作日志。
    /// `action` 使用稳定标识，`target` 是操作对象。
    pub fn mutate<T>(&self, action: &str, target: &str, run: impl FnOnce(Git) -> Result<T>) -> Result<T> {
        let _guard = self
            .inner
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = crate::journal::begin(self, action, target)?;
        let result = run(self.git().writes());
        crate::journal::finish(self, entry, result.is_ok())?;
        result
    }
}

/// 校验用户输入的版本表达式。
pub fn check_revision(revision: &str) -> Result<()> {
    if revision.is_empty() || revision.starts_with('-') || revision.contains(['\0', '\n']) {
        return Err(GitError::invalid(format!("invalid revision: {revision:?}")));
    }
    Ok(())
}
