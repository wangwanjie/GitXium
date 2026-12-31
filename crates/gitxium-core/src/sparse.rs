//! Checking out only some folders of a large repository.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    journal::nul_split,
    model::Oid,
    remote::{Progress, run_network},
    repo::Repository,
    runner::{Cancel, git_version},
};

/// Files named in an error; the rest is only counted.
const SHOWN: usize = 10;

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
    /// repository, files with changes stay where they are, and ignored files in the way are reported instead.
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
        self.guard_leaving(&folders)?;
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
            Some(head) => self.guard_ignored(&head).map(|_| ()),
            None => Ok(()),
        }
    }

    /// Git deletes a folder that leaves the range together with the ignored files in it, such as `.env`, which neither
    /// the repository nor a snapshot has.
    fn guard_leaving(&self, folders: &[String]) -> Result<()> {
        let output = self
            .git()
            .args(["ls-files", "-z", "--others", "--ignored", "--exclude-standard"])
            .arg("--directory")
            .run()?;
        let mut leaving: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in nul_split(&output.stdout) {
            let path = path.text();
            if let Some(folder) = leaves(&path, folders) {
                leaving.entry(folder.to_owned()).or_default().push(path);
            }
        }
        if leaving.is_empty() {
            return Ok(());
        }
        // Git only removes folders it knows; ignored ones such as `target` at the top stay as they are
        let mut known = BTreeSet::new();
        self.git().args(["ls-files", "-z"]).stream(b'\0', |path| {
            let path = String::from_utf8_lossy(path);
            known.extend(
                leaves(&path, folders)
                    .filter(|folder| leaving.contains_key(*folder))
                    .map(str::to_owned),
            );
            known.len() < leaving.len()
        })?;
        let lost: Vec<&String> = known
            .iter()
            .filter_map(|folder| leaving.get(folder))
            .flatten()
            .collect();
        if lost.is_empty() {
            return Ok(());
        }
        let shown = lost
            .iter()
            .take(SHOWN)
            .map(|path| path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let more = match lost.len().saturating_sub(SHOWN) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        Err(GitError::new(
            ErrorCode::DirtyWorktree,
            format!("ignored files would be deleted together with their folders: {shown}{more}"),
        )
        .with_hint(
            "No version and no snapshot has these files. Move or delete them, or keep their folders checked out.",
        ))
    }

    /// Without a journal entry, for a repository that has just been cloned.
    pub(crate) fn write_sparse_folders(
        &self,
        folders: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        // Never `init` first: until `set` runs, it leaves only the topmost files, and Git deletes the ignored files
        // of every folder on the way, even of those that were chosen
        let in_one_step = git_version().is_none_or(|version| version >= (2, 35));
        let mut set = self.git().writes().args(["sparse-checkout", "set"]);
        if in_one_step {
            set = set.arg("--cone");
        } else {
            self.expect_folders()?;
        }
        let input: String = folders.iter().map(|folder| format!("{folder}\n")).collect();
        run_network(set.arg("--stdin").stdin(input), cancel, on_progress)
    }

    /// Before Git 2.35 `set` cannot switch to folders by itself, so the settings that `init --cone` would write are
    /// written without touching any file.
    fn expect_folders(&self) -> Result<()> {
        let current = self.sparse_checkout()?;
        if current.enabled && current.by_folder {
            return Ok(());
        }
        let set = |arguments: &[&str]| self.git().writes().arg("config").args(arguments).run().map(drop);
        set(&["extensions.worktreeConfig", "true"])?;
        set(&["--worktree", "core.sparseCheckoutCone", "true"])?;
        set(&["--worktree", "core.sparseCheckout", "true"])
    }
}

/// The topmost folder above `path` that is not on disk when only `folders` are: neither one of them, nor inside one,
/// nor on the way to one.
fn leaves<'a>(path: &'a str, folders: &[String]) -> Option<&'a str> {
    let below = |inner: &str, outer: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    path.match_indices('/')
        .map(|(end, _)| &path[..end])
        // A trailing slash marks the entry itself as a folder; it is no folder above
        .filter(|above| above.len() + 1 < path.len())
        .take_while(|above| !folders.iter().any(|folder| below(above, folder)))
        .find(|above| !folders.iter().any(|folder| below(folder, above)))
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

    /// Every folder has ignored files, and so does a folder that Git does not know.
    fn with_ignored() -> TestRepo {
        let repo = repo();
        repo.commit(".gitignore", ".env\nnode_modules\ntarget\n", "rules");
        repo.write("应用/web/.env", "web");
        repo.write("应用/.env", "above");
        repo.write("target/out", "built");
        repo
    }

    #[test]
    fn chosen_folders_keep_their_ignored_files() {
        let repo = with_ignored();
        repo.repo
            .set_sparse_folders(&["应用/web".into()], &Cancel::new(), &mut quiet)
            .unwrap();
        assert!(!repo.path().join("docs").exists());
        assert_eq!(repo.read("应用/web/.env"), "web");
        assert_eq!(repo.read("应用/.env"), "above");
        assert_eq!(repo.read("target/out"), "built");
    }

    #[test]
    fn older_versions_of_git_keep_them_as_well() {
        let repo = with_ignored();
        repo.repo.expect_folders().unwrap();
        assert_eq!(repo.read("应用/web/.env"), "web", "only settings changed");
        repo.repo
            .git()
            .writes()
            .args(["sparse-checkout", "set", "--stdin"])
            .stdin("应用/web\n")
            .run()
            .unwrap();
        let state = repo.repo.sparse_checkout().unwrap();
        assert!(state.by_folder && state.folders == ["应用/web"]);
        assert!(!repo.path().join("docs").exists());
        assert_eq!(repo.read("应用/web/.env"), "web");
    }

    #[test]
    fn narrowing_refuses_to_delete_ignored_files() {
        let repo = with_ignored();
        let set = |folders: &[&str]| {
            let folders: Vec<String> = folders.iter().map(|folder| (*folder).to_owned()).collect();
            repo.repo.set_sparse_folders(&folders, &Cancel::new(), &mut quiet)
        };
        repo.write("docs/node_modules/x", "x");
        repo.write("应用/api/.env", "api");
        let error = set(&["应用/web"]).unwrap_err();
        assert_eq!(error.code, ErrorCode::DirtyWorktree);
        assert!(error.hint.is_some());
        for name in ["docs/node_modules", "应用/api/.env"] {
            assert!(error.message.contains(name), "{error}");
        }
        for name in ["应用/web/.env", "应用/.env", "target"] {
            assert!(!error.message.contains(name), "{error}");
        }
        assert!(!repo.repo.sparse_checkout().unwrap().enabled);
        assert_eq!(repo.repo.journal(1).unwrap(), vec![], "nothing was started");

        // The same when the range already is limited
        set(&["应用", "docs"]).unwrap();
        assert_eq!(set(&["应用"]).unwrap_err().code, ErrorCode::DirtyWorktree);
        assert_eq!(repo.read("docs/node_modules/x"), "x");
        std::fs::remove_dir_all(repo.path().join("docs/node_modules")).unwrap();
        set(&["应用"]).unwrap();
        assert!(!repo.path().join("docs").exists());
        assert_eq!(repo.read("应用/api/.env"), "api");
    }

    #[test]
    fn finds_the_folder_that_leaves() {
        let folders = ["a/b".to_owned(), "c".to_owned()];
        for (path, folder) in [
            ("top", None),
            ("target/", None),
            ("a/.env", None),
            ("a/b/.env", None),
            ("a/b/x/y", None),
            ("a/node_modules/", None),
            ("a/bc/.env", Some("a/bc")),
            ("d/e/f", Some("d")),
            ("a/x/y/z", Some("a/x")),
        ] {
            assert_eq!(leaves(path, &folders), folder, "{path}");
        }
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
