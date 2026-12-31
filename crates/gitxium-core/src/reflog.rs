//! Git's own record of where HEAD and the branches have been, entry by entry.
//!
//! The files are read directly where they exist: `git reflog` leaves out entries whose commit is gone, which would
//! shift the numbers in `HEAD@{3}` and hide that something is missing.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
};

/// The newest entries read; older ones are only counted as existing.
pub const REFLOG_LIMIT: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReflogEntry {
    /// The number in `HEAD@{3}`.
    pub index: usize,
    /// Where the ref pointed before; `None` when it was created.
    pub before: Option<Oid>,
    /// Where it pointed afterwards.
    pub id: Oid,
    /// Who did it, in Unix seconds and with the name Git was configured with.
    pub time: i64,
    pub who: String,
    /// Such as `commit: Fix the parser` or `reset: moving to HEAD~`.
    pub message: String,
    /// Of the commit; empty when it is gone.
    pub subject: String,
    /// The commit is still stored.
    pub exists: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Reflog {
    /// Full name, or `HEAD`.
    pub name: String,
    /// Newest first.
    pub entries: Vec<ReflogEntry>,
    /// Older entries exist.
    pub truncated: bool,
}

fn is_reflog_name(name: &str) -> bool {
    let inside = Path::new(name)
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let plain = !name.contains(['\0', '\n', '\\', ':']) && inside;
    plain && (name == "HEAD" || name.starts_with("refs/")) && !name.starts_with("refs/gitxium/")
}

impl Repository {
    /// Everything with a reflog: HEAD first, then branches, remote branches and the rest by name.
    pub fn reflog_names(&self) -> Result<Vec<String>> {
        let mut names = if self.has_reftable() {
            let output = self
                .git()
                .args([
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/heads",
                    "refs/remotes",
                    "refs/stash",
                ])
                .run()?;
            output.text().lines().map(str::to_owned).collect()
        } else {
            let mut names = vec![];
            collect(&self.common_dir().join("logs").join("refs"), "refs", &mut names);
            names
        };
        names.retain(|name| is_reflog_name(name));
        let rank = |name: &str| {
            let spaces = ["refs/heads/", "refs/remotes/"];
            spaces
                .iter()
                .position(|space| name.starts_with(space))
                .unwrap_or(spaces.len())
        };
        names.sort_by(|one, other| (rank(one), one).cmp(&(rank(other), other)));
        names.insert(0, "HEAD".into());
        Ok(names)
    }

    /// The history of one ref in this worktree, given by its full name or as `HEAD`.
    pub fn reflog(&self, name: &str) -> Result<Reflog> {
        if !is_reflog_name(name) {
            return Err(GitError::invalid(format!("not the full name of a ref: {name:?}")));
        }
        let mut log = if self.has_reftable() {
            self.reflog_by_git(name)?
        } else {
            self.reflog_file(name)?
        };
        let mut ids: Vec<Oid> = log.entries.iter().map(|entry| entry.id.clone()).collect();
        ids.sort_unstable();
        ids.dedup();
        let known = self.summaries(&self.existing(ids)?)?;
        for entry in &mut log.entries {
            if let Some(commit) = known.get(&entry.id) {
                entry.exists = true;
                entry.subject.clone_from(&commit.subject);
            }
        }
        Ok(log)
    }

    /// Every commit a ref is known to have pointed to, newest first; empty when there is no record. Unlike `reflog`,
    /// this starts no process where the record is a file.
    pub(crate) fn past_ids(&self, name: &str) -> Vec<Oid> {
        let log = if self.has_reftable() {
            self.reflog_by_git(name)
        } else {
            self.reflog_file(name)
        };
        let entries = log.map(|log| log.entries).unwrap_or_default();
        // The value before the oldest entry has no entry of its own any more
        let oldest = entries.last().and_then(|entry| entry.before.clone());
        entries.into_iter().map(|entry| entry.id).chain(oldest).collect()
    }

    fn has_reftable(&self) -> bool {
        self.common_dir().join("reftable").is_dir()
    }

    fn reflog_file(&self, name: &str) -> Result<Reflog> {
        // Each worktree has its own HEAD; branches are shared
        let folder = if name == "HEAD" {
            self.git_dir()
        } else {
            self.common_dir()
        };
        let path = name
            .split('/')
            .fold(folder.join("logs"), |path, part| path.join(part));
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if name != "HEAD" {
                    return Err(missing(name));
                }
                // Before the first commit, or with the record switched off
                Vec::new()
            }
            Err(error) => return Err(error.into()),
        };
        let text = String::from_utf8_lossy(&data);
        let mut lines = text.lines().rev().enumerate();
        let entries = lines
            .by_ref()
            .take(REFLOG_LIMIT)
            // A damaged line still counts, or all older numbers would be wrong
            .filter_map(|(index, line)| parse(index, line))
            .collect();
        Ok(Reflog {
            name: name.to_owned(),
            entries,
            truncated: lines.next().is_some(),
        })
    }

    fn reflog_by_git(&self, name: &str) -> Result<Reflog> {
        let output = self
            .git()
            .args(["log", "-g", "-z", "--no-show-signature", "--date=unix"])
            .arg(format!("--max-count={}", REFLOG_LIMIT + 1))
            .args(["--format=%H%x1f%gD%x1f%gn%x1f%gs", name, "--"])
            .output()?;
        if output.code != 0 {
            let text = String::from_utf8_lossy(&output.stderr);
            if name == "HEAD" && self.head_commit()?.is_none() {
                return Ok(Reflog {
                    name: name.to_owned(),
                    ..Reflog::default()
                });
            }
            return Err(GitError::from_output("git log -g", &text));
        }
        let mut entries: Vec<ReflogEntry> = output
            .text()
            .split('\0')
            .enumerate()
            .filter_map(|(index, record)| {
                let fields: Vec<&str> = record.trim_start().split('\x1f').collect();
                let [id, selector, who, message] = fields[..] else {
                    return None;
                };
                let (_, time) = selector.strip_suffix('}')?.rsplit_once("@{")?;
                Some(ReflogEntry {
                    index,
                    before: None,
                    id: id.to_owned(),
                    time: time.parse().ok()?,
                    who: who.to_owned(),
                    message: message.to_owned(),
                    subject: String::new(),
                    exists: false,
                })
            })
            .collect();
        let older: Vec<Oid> = entries.iter().skip(1).map(|entry| entry.id.clone()).collect();
        for (entry, before) in entries.iter_mut().zip(older) {
            entry.before = Some(before);
        }
        let truncated = entries.len() > REFLOG_LIMIT;
        entries.truncate(REFLOG_LIMIT);
        Ok(Reflog {
            name: name.to_owned(),
            entries,
            truncated,
        })
    }
}

fn missing(name: &str) -> GitError {
    GitError::new(ErrorCode::NotFound, format!("Git keeps no record for {name}"))
        .with_hint("The branch may have been deleted, or core.logAllRefUpdates is off.")
}

fn collect(folder: &PathBuf, prefix: &str, names: &mut Vec<String>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect(&entry.path(), &name, names),
            Ok(_) => names.push(name),
            Err(_) => {}
        }
    }
}

/// `<old> <new> <name> <<mail>> <time> <zone>\t<message>`
fn parse(index: usize, line: &str) -> Option<ReflogEntry> {
    let (head, message) = line.split_once('\t').unwrap_or((line, ""));
    let (before, rest) = head.split_once(' ')?;
    let (id, rest) = rest.split_once(' ')?;
    let (person, when) = rest.rsplit_once('>')?;
    let is_id = |id: &str| matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    let is_real = |id: &str| id.bytes().any(|byte| byte != b'0');
    if !is_id(before) || !is_id(id) || !is_real(id) {
        return None;
    }
    Some(ReflogEntry {
        index,
        before: Some(before.to_owned()).filter(|id| is_real(id)),
        id: id.to_owned(),
        time: when.split_whitespace().next()?.parse().ok()?,
        who: person
            .split_once('<')
            .map_or(person, |(name, _)| name)
            .trim()
            .to_owned(),
        message: message.to_owned(),
        subject: String::new(),
        exists: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::testing::TestRepo;

    #[test]
    fn entries_have_the_numbers_git_gives_them() {
        let repo = TestRepo::new();
        let one = repo.commit("a", "1\n", "One");
        let two = repo.commit("a", "2\n", "Two");
        repo.git(&["reset", "-q", "--hard", "HEAD~"]);
        repo.git(&["checkout", "-q", "-b", "topic/深"]);
        let log = repo.repo.reflog("HEAD").unwrap();
        let shown: Vec<_> = log
            .entries
            .iter()
            .map(|entry| (entry.index, entry.id.as_str()))
            .collect();
        assert_eq!(shown, [(0, &*one), (1, &*one), (2, &*two), (3, &*one)]);
        for entry in &log.entries {
            assert_eq!(
                repo.git(&["rev-parse", &format!("HEAD@{{{}}}", entry.index)]),
                entry.id
            );
            assert!(entry.exists && entry.who == "测试者" && entry.time > 1_600_000_000);
        }
        assert_eq!(log.entries[2].subject, "Two");
        assert_eq!(log.entries[2].message, "commit: Two");
        assert_eq!(log.entries[1].before.as_ref(), Some(&two));
        assert_eq!(log.entries[3].before, None);
        assert!(!log.truncated);
        assert_eq!(
            repo.repo.reflog_names().unwrap(),
            ["HEAD", "refs/heads/main", "refs/heads/topic/深"]
        );
        let branch = repo.repo.reflog("refs/heads/topic/深").unwrap();
        assert_eq!(branch.entries.len(), 1);
    }

    #[test]
    fn missing_commits_and_damaged_lines_keep_the_numbers() {
        let repo = TestRepo::new();
        let one = repo.commit("a", "1\n", "One");
        let path = repo.repo.git_dir().join("logs/HEAD");
        let old = fs::read_to_string(&path).unwrap();
        let gone = "1".repeat(40);
        let more = format!("garbage\n{one} {gone} A B <a@x> 1700000000 +0800\treset: moving\n");
        fs::write(&path, format!("{old}{more}")).unwrap();
        let entries = repo.repo.reflog("HEAD").unwrap().entries;
        assert_eq!(
            entries.iter().map(|entry| entry.index).collect::<Vec<_>>(),
            [0, 2]
        );
        assert_eq!((entries[0].exists, entries[0].who.as_str()), (false, "A B"));
        assert!(entries[1].exists);
    }

    #[test]
    fn only_refs_have_a_reflog() {
        let repo = TestRepo::new();
        // Nothing has happened yet, which is no error
        assert!(repo.repo.reflog("HEAD").unwrap().entries.is_empty());
        for wrong in [
            "",
            "main",
            "../config",
            "refs/../../x",
            "refs/gitxium/x",
            "--all",
            "refs/heads/a:b",
        ] {
            let error = repo.repo.reflog(wrong).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument, "{wrong}");
        }
        assert_eq!(
            repo.repo.reflog("refs/heads/gone").unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn a_linked_worktree_has_its_own_head() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "One");
        let other = repo.sibling("other");
        repo.git(&["worktree", "add", "-q", "-b", "side", &other.to_string_lossy()]);
        let linked = Repository::open(&other).unwrap();
        let before = linked.reflog("HEAD").unwrap();
        assert!(!before.entries.is_empty());
        repo.commit("a", "2\n", "Two");
        assert_eq!(repo.repo.reflog("HEAD").unwrap().entries.len(), 2);
        assert_eq!(linked.reflog("HEAD").unwrap(), before);
        assert_eq!(linked.reflog("refs/heads/main").unwrap().entries.len(), 2);
    }

    #[test]
    fn the_other_storage_format_is_read_through_git() {
        let folder = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let git = crate::runner::Git::at(folder.path()).writes();
            git.args([
                "-c",
                "user.name=A",
                "-c",
                "user.email=a@x",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .run()
        };
        if git(&["init", "-q", "-b", "main", "--ref-format=reftable"]).is_err() {
            // Git before 2.45 does not know it
            return;
        }
        let repo = Repository::open(folder.path()).unwrap();
        assert!(repo.reflog("HEAD").unwrap().entries.is_empty());
        for message in ["One", "Two"] {
            git(&["commit", "-q", "--allow-empty", "-m", message]).unwrap();
        }
        let log = repo.reflog("HEAD").unwrap();
        let subjects: Vec<_> = log.entries.iter().map(|entry| entry.subject.as_str()).collect();
        assert_eq!(subjects, ["Two", "One"]);
        assert_eq!(log.entries[0].before.as_ref(), Some(&log.entries[1].id));
        assert_eq!(repo.reflog_names().unwrap(), ["HEAD", "refs/heads/main"]);
    }
}
