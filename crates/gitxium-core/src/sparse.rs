//! Checking out only some folders of a large repository.

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    remote::{Progress, run_network},
    repo::Repository,
    runner::Cancel,
};

/// Which part of the repository is on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SparseCheckout {
    pub enabled: bool,
    /// The range is given as folders. Otherwise it uses patterns that were written by hand, which are only shown.
    pub by_folder: bool,
    /// Folders that are checked out, or the patterns.
    pub folders: Vec<String>,
}

/// Normalizes folder names typed by the user and refuses what cannot be one.
pub(crate) fn clean_folders(folders: &[String]) -> Result<Vec<String>> {
    let mut clean: Vec<String> = vec![];
    for folder in folders {
        let name = folder.trim().trim_matches('/').to_owned();
        let odd = name.contains(['\0', '\n', '\r', '\\', '*', '?', '[', ']'])
            || name.starts_with(['-', '!', '#', '"'])
            || name.split('/').any(|part| matches!(part, "" | "." | ".."));
        if odd {
            return Err(
                GitError::invalid(format!("not a folder of this repository: {folder:?}"))
                    .with_hint("Use names such as apps/web, one per line."),
            );
        }
        if !clean.contains(&name) {
            clean.push(name);
        }
    }
    Ok(clean)
}

impl Repository {
    pub fn sparse_checkout(&self) -> Result<SparseCheckout> {
        let is_on = |key: &str| -> Result<bool> {
            let output = self
                .git()
                .args(["config", "--type=bool", "--get", key])
                .output()?;
            Ok(output.line() == "true")
        };
        if self.is_bare() || !is_on("core.sparseCheckout")? {
            return Ok(SparseCheckout::default());
        }
        let list = self.git().args(["sparse-checkout", "list"]).run()?.text();
        Ok(SparseCheckout {
            enabled: true,
            by_folder: is_on("core.sparseCheckoutCone")?,
            folders: list.lines().map(unquote).collect(),
        })
    }

    /// Folders directly below `parent` in the current commit; an empty `parent` is the root.
    pub fn folders_in(&self, parent: &str) -> Result<Vec<String>> {
        let Some(head): Option<Oid> = self.head_commit()? else {
            return Ok(vec![]);
        };
        let tree = if parent.is_empty() {
            head
        } else {
            let parent = clean_folders(&[parent.to_owned()])?.remove(0);
            format!("{head}:{parent}")
        };
        let output = self
            .git()
            .args(["ls-tree", "-d", "-z", "--name-only", &tree])
            .run()?
            .text();
        let prefix = parent.trim_matches('/');
        Ok(output
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(|name| {
                if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix}/{name}")
                }
            })
            .collect())
    }

    /// Keeps only these folders on disk, and the files directly above them. Nothing is lost: the rest stays in the
    /// repository, and files with changes stay where they are.
    pub fn set_sparse_folders(
        &self,
        folders: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let folders = clean_folders(folders)?;
        if folders.is_empty() {
            return Err(GitError::invalid("choose at least one folder")
                .with_hint("To get everything back, switch the partial checkout off."));
        }
        self.require_settled()?;
        self.mutate("sparse.set", &folders.join(", "), |_| {
            self.write_sparse_folders(&folders, cancel, on_progress)
        })
    }

    /// Brings back all files.
    pub fn disable_sparse(
        &self,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        if !self.sparse_checkout()?.enabled {
            return Err(GitError::invalid("everything is checked out already"));
        }
        self.require_settled()?;
        self.guard_unlisted()?;
        self.mutate("sparse.disable", "", |git| {
            run_network(git.args(["sparse-checkout", "disable"]), cancel, on_progress)
        })
    }

    /// Changing which files exist while a merge or rebase is unfinished would mix up both.
    fn require_settled(&self) -> Result<()> {
        if self.ongoing_blocks() {
            return Err(
                GitError::new(ErrorCode::Conflict, "another operation is still in progress")
                    .with_hint("Continue or abort it first."),
            );
        }
        Ok(())
    }

    /// Files somebody put where a missing one belongs would be overwritten or keep the folder from coming back.
    fn guard_unlisted(&self) -> Result<()> {
        match self.head_commit()? {
            Some(head) => self.guard_ignored(&head),
            None => Ok(()),
        }
    }

    /// Without a journal entry, for a repository that has just been cloned.
    pub(crate) fn write_sparse_folders(
        &self,
        folders: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        // `set --cone` only exists since Git 2.35; this way works with all supported versions
        let current = self.sparse_checkout()?;
        if !current.enabled || !current.by_folder {
            let git = self.git().writes();
            run_network(
                git.args(["sparse-checkout", "init", "--cone"]),
                cancel,
                on_progress,
            )?;
        }
        let input: String = folders.iter().map(|folder| format!("{folder}\n")).collect();
        let git = self
            .git()
            .writes()
            .args(["sparse-checkout", "set", "--stdin"])
            .stdin(input);
        run_network(git, cancel, on_progress)
    }
}

/// Git quotes names with special characters like C does.
fn unquote(line: &str) -> String {
    let Some(inner) = line.strip_prefix('"').and_then(|line| line.strip_suffix('"')) else {
        return line.to_owned();
    };
    let mut bytes = vec![];
    let mut rest = inner.as_bytes();
    while let Some((first, tail)) = rest.split_first() {
        rest = tail;
        if *first != b'\\' {
            bytes.push(*first);
            continue;
        }
        let octal = rest
            .get(..3)
            .filter(|digits| digits.iter().all(|digit| (b'0'..=b'7').contains(digit)));
        if let Some(digits) = octal {
            let value = digits
                .iter()
                .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
            bytes.push(u8::try_from(value).unwrap_or(b'?'));
            rest = &rest[3..];
        } else if let Some((escaped, tail)) = rest.split_first() {
            bytes.push(match escaped {
                b't' => b'\t',
                b'n' => b'\n',
                other => *other,
            });
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn quiet(_: Progress) {}

    fn repo() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("top.txt", "1", "one");
        repo.commit("应用/web/a.txt", "2", "two");
        repo.commit("应用/api/b.txt", "3", "three");
        repo.commit("docs/c.txt", "4", "four");
        repo
    }

    #[test]
    fn narrows_widens_and_undoes() {
        let repo = repo();
        let set = |folders: &[&str]| {
            let folders: Vec<String> = folders.iter().map(|folder| (*folder).to_owned()).collect();
            repo.repo.set_sparse_folders(&folders, &Cancel::new(), &mut quiet)
        };
        let there = |path: &str| repo.path().join(path).exists();
        assert_eq!(repo.repo.sparse_checkout().unwrap(), SparseCheckout::default());
        assert_eq!(repo.repo.folders_in("").unwrap(), ["docs", "应用"]);
        assert_eq!(repo.repo.folders_in("应用").unwrap(), ["应用/api", "应用/web"]);

        repo.write("top.txt", "changed");
        set(&["应用/web/"]).unwrap();
        let state = repo.repo.sparse_checkout().unwrap();
        assert!(state.enabled && state.by_folder);
        assert_eq!(state.folders, ["应用/web"]);
        assert!(there("应用/web/a.txt") && !there("应用/api") && !there("docs"));
        assert_eq!(repo.read("top.txt"), "changed");
        assert_eq!(
            repo.git(&["status", "--porcelain"]),
            " M top.txt",
            "nothing counts as deleted"
        );

        set(&["docs"]).unwrap();
        assert!(there("docs/c.txt") && !there("应用"));
        repo.repo.undo().unwrap();
        assert_eq!(repo.repo.sparse_checkout().unwrap().folders, ["应用/web"]);
        assert!(there("应用/web/a.txt") && !there("docs"));
        repo.repo.undo().unwrap();
        assert!(!repo.repo.sparse_checkout().unwrap().enabled);
        assert!(there("应用/api/b.txt") && there("docs/c.txt"));
        assert_eq!(repo.git(&["status", "--porcelain"]), " M top.txt");

        set(&["docs"]).unwrap();
        repo.repo.disable_sparse(&Cancel::new(), &mut quiet).unwrap();
        assert!(there("应用/api/b.txt"));
        repo.repo.undo().unwrap();
        assert!(!there("应用") && repo.repo.sparse_checkout().unwrap().enabled);
        assert_eq!(repo.git(&["status", "--porcelain"]), " M top.txt");
    }

    #[test]
    fn refuses_names_that_are_not_folders() {
        let repo = repo();
        for name in ["", "/", "../x", "a//b", "-x", "*.rs", "!docs", "a\nb"] {
            let error = repo
                .repo
                .set_sparse_folders(&[name.to_owned()], &Cancel::new(), &mut quiet)
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument, "{name:?}");
        }
        assert!(
            repo.repo
                .set_sparse_folders(&[], &Cancel::new(), &mut quiet)
                .is_err()
        );
        assert!(repo.repo.disable_sparse(&Cancel::new(), &mut quiet).is_err());
    }

    #[test]
    fn reads_quoted_names() {
        assert_eq!(unquote("docs"), "docs");
        assert_eq!(unquote("\"\\345\\272\\224 a\\\"b\""), "应 a\"b");
    }
}
