//! Remembers what became of a request, so that repeating it after a lost connection does not do the work twice.
//!
//! One small file per request below `gitxium/requests` in the git directory shared by all worktrees. The file stays
//! locked while the request runs, so a second caller can tell "still running" from "interrupted". The request itself is
//! never stored, only a hash of it, and results are reduced to what the operation journal also shows.

use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

use gitxium_core::{ErrorCode, GitError, Repository, Result, fingerprint::digest, sync::PendingPush};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Results kept per repository; the oldest go first.
pub const KEPT: usize = 500;
/// Longer lists are left out of a stored result.
const STORED_BYTES: usize = 16 * 1024;
const ID_CHARS: usize = 128;

/// What can be asked of the remote to find out whether something arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RemoteCheck {
    Push(PendingPush),
    /// Core records pushes only, so a deletion is remembered here alone.
    Deletion {
        remote: String,
        name: String,
    },
}

impl RemoteCheck {
    /// Whether an open push includes everything this one was about.
    pub fn is_part_of(&self, open: &PendingPush) -> bool {
        let Self::Push(push) = self else {
            return false;
        };
        push.remote == open.remote
            && push.updates.iter().all(|update| {
                open.updates
                    .iter()
                    .any(|other| other.destination == update.destination && other.object == update.object)
            })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "event")]
enum Line {
    /// Written before the operation starts.
    Begin {
        request: String,
        action: String,
        remote: Option<RemoteCheck>,
    },
    Done {
        data: Value,
    },
    Failed {
        code: String,
        journal_id: Option<String>,
    },
    Unknown {
        journal_id: Option<String>,
    },
}

/// The last thing known about an earlier run of the same request.
#[derive(Debug, Clone)]
pub enum Last {
    Done(Value),
    Failed {
        code: String,
        journal_id: Option<String>,
    },
    /// Either reported as unknown or never finished.
    Open {
        journal_id: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct Earlier {
    pub action: String,
    pub remote: Option<RemoteCheck>,
    pub last: Last,
}

/// Exclusive hold on one request ID. Leaves nothing behind when the operation never started.
#[derive(Debug)]
pub struct Claim {
    file: fs::File,
    path: PathBuf,
    /// Hash of the request ID; also marks the journal entry.
    pub key: String,
    request: String,
    pub earlier: Option<Earlier>,
    used: bool,
}

fn folder(repo: &Repository) -> PathBuf {
    repo.common_dir().join("gitxium").join("requests")
}

fn encode(line: &Line) -> Result<Vec<u8>> {
    let mut data =
        serde_json::to_vec(line).map_err(|error| GitError::new(ErrorCode::Io, error.to_string()))?;
    // Starting on a new line keeps the damage of an interrupted write to that line
    data.insert(0, b'\n');
    data.push(b'\n');
    Ok(data)
}

/// Takes hold of a request ID. `params` is everything that decides what the request does.
pub fn claim(repo: &Repository, id: &str, params: &str) -> Result<Claim> {
    if id.is_empty() || id.chars().count() > ID_CHARS || id.chars().any(char::is_control) {
        return Err(GitError::invalid(format!(
            "request_id must have 1 to {ID_CHARS} printable characters"
        )));
    }
    let key = digest(id)[..32].to_owned();
    let request = digest(format!("{}\0{params}", repo.worktree_id()?));
    let folder = folder(repo);
    fs::create_dir_all(&folder)?;
    // Held only while files are opened or removed, so nobody locks a file that is being removed
    let gate = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join("lock"))?;
    gate.lock()?;
    let path = folder.join(format!("{key}.jsonl"));
    let mut file = fs::File::options()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Err(
                GitError::new(ErrorCode::Locked, "this request is still being carried out")
                    .with_hint("Wait, then repeat it with the same request_id to get its result."),
            );
        }
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let earlier = read(&mut file, &request)?;
    let claim = Claim {
        used: earlier.is_some(),
        file,
        path,
        key,
        request,
        earlier,
    };
    prune(&folder, &claim.path);
    Ok(claim)
}

fn read(file: &mut fs::File, wanted: &str) -> Result<Option<Earlier>> {
    let mut data = vec![];
    file.seek(SeekFrom::Start(0))?;
    file.read_to_end(&mut data)?;
    let mut earlier: Option<Earlier> = None;
    for line in data.split(|byte| *byte == b'\n') {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            continue;
        };
        let last = match line {
            Line::Begin {
                request,
                action,
                remote,
            } => {
                if request != wanted {
                    return Err(GitError::invalid(
                        "this request_id was already used for another call or another worktree",
                    )
                    .with_hint("Use a new request_id for every new request."));
                }
                earlier = Some(Earlier {
                    action,
                    remote,
                    last: Last::Open { journal_id: None },
                });
                continue;
            }
            Line::Done { data } => Last::Done(data),
            Line::Failed { code, journal_id } => Last::Failed { code, journal_id },
            Line::Unknown { journal_id } => Last::Open { journal_id },
        };
        if let Some(earlier) = &mut earlier {
            earlier.last = last;
        }
    }
    Ok(earlier)
}

/// Removes the oldest results. Files in use are locked and stay.
fn prune(folder: &std::path::Path, current: &std::path::Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "jsonl"))
        .filter(|entry| entry.path() != current)
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    if files.len() < KEPT {
        return;
    }
    files.sort();
    for (_, path) in &files[..=files.len() - KEPT] {
        let free = fs::File::open(path).is_ok_and(|file| file.try_lock().is_ok());
        if free {
            let _ = fs::remove_file(path);
        }
    }
}

/// What may be kept of a reply: no excerpts of file content, and no long lists.
fn storable(data: &Value) -> Value {
    let mut data = data.clone();
    for finding in data["warnings"].as_array_mut().into_iter().flatten() {
        if let Some(finding) = finding.as_object_mut() {
            finding.remove("excerpt");
        }
    }
    if data.to_string().len() > STORED_BYTES
        && let Some(fields) = data.as_object_mut()
    {
        let lists: Vec<String> = fields
            .iter()
            .filter(|(_, value)| value.is_array())
            .map(|(name, _)| name.clone())
            .collect();
        for name in &lists {
            fields.remove(name);
        }
        fields.insert("not_stored".into(), json!(lists));
    }
    data
}

impl Claim {
    fn write(&mut self, line: &Line) -> Result<()> {
        self.used = true;
        self.file.write_all(&encode(line)?)?;
        self.file.sync_data()?;
        Ok(())
    }

    /// Must be on disk before the operation starts.
    pub fn begin(&mut self, action: &str, remote: Option<RemoteCheck>) -> Result<()> {
        let request = self.request.clone();
        self.write(&Line::Begin {
            request,
            action: action.to_owned(),
            remote,
        })
    }

    pub fn done(&mut self, data: &Value) -> Result<()> {
        let data = storable(data);
        self.write(&Line::Done { data })
    }

    pub fn failed(&mut self, code: &str, journal_id: Option<&str>) -> Result<()> {
        self.write(&Line::Failed {
            code: code.to_owned(),
            journal_id: journal_id.map(str::to_owned),
        })
    }

    pub fn unknown(&mut self, journal_id: Option<&str>) -> Result<()> {
        self.write(&Line::Unknown {
            journal_id: journal_id.map(str::to_owned),
        })
    }

    /// Nothing happened, so the same request may run again.
    pub fn forget(&mut self) {
        self.used = false;
        let _ = self.file.set_len(0);
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // An empty file would be harmless; it only takes up space until it is pruned
        if !self.used {
            let _ = fs::remove_file(&self.path);
        }
        // Closing is not enough: a git process that another thread is just starting has a copy of the handle until it
        // runs, and the lock would last as long as that copy
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use gitxium_core::testing::TestRepo;

    use super::*;

    #[test]
    fn one_request_runs_once_and_its_id_belongs_to_it() {
        let repo = TestRepo::new();
        let mut first = claim(&repo.repo, "r1", "a").unwrap();
        assert!(first.earlier.is_none());
        first.begin("commit", None).unwrap();
        assert_eq!(claim(&repo.repo, "r1", "a").unwrap_err().code, ErrorCode::Locked);
        first
            .done(&json!({ "commit": "x", "warnings": [{ "excerpt": "AKIA" }] }))
            .unwrap();
        drop(first);
        let again = claim(&repo.repo, "r1", "a").unwrap();
        let Some(Earlier {
            last: Last::Done(data),
            ..
        }) = &again.earlier
        else {
            panic!("{:?}", again.earlier);
        };
        assert_eq!(data["commit"], "x");
        assert!(!data.to_string().contains("AKIA"));
        drop(again);
        let error = claim(&repo.repo, "r1", "b").unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        for bad in ["", "a\nb", &"x".repeat(200)] {
            assert!(claim(&repo.repo, bad, "a").is_err());
        }
    }

    #[test]
    fn a_copy_of_the_handle_does_not_keep_the_request_locked() {
        let repo = TestRepo::new();
        let mut first = claim(&repo.repo, "r1", "a").unwrap();
        first.begin("commit", None).unwrap();
        // What a process started at this moment would hold
        let copy = first.file.try_clone().unwrap();
        drop(first);
        assert!(claim(&repo.repo, "r1", "a").unwrap().earlier.is_some());
        drop(copy);
    }

    #[test]
    fn unfinished_and_unstarted_requests_are_told_apart() {
        let repo = TestRepo::new();
        drop(claim(&repo.repo, "idle", "a").unwrap());
        let files = || {
            fs::read_dir(folder(&repo.repo))
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name() != "lock")
                .count()
        };
        assert_eq!(files(), 0);
        let mut open = claim(&repo.repo, "open", "a").unwrap();
        open.begin("push", None).unwrap();
        // The process died while writing the outcome
        open.file.write_all(b"{\"event\":\"do").unwrap();
        drop(open);
        let mut open = claim(&repo.repo, "open", "a").unwrap();
        assert!(matches!(
            open.earlier.as_ref().unwrap().last,
            Last::Open { journal_id: None }
        ));
        open.failed("conflict", Some("7")).unwrap();
        drop(open);
        let open = claim(&repo.repo, "open", "a").unwrap();
        assert!(
            matches!(&open.earlier.as_ref().unwrap().last, Last::Failed { code, .. } if code == "conflict")
        );
    }

    #[test]
    fn the_store_is_bounded() {
        let repo = TestRepo::new();
        let mut held = claim(&repo.repo, "held", "a").unwrap();
        held.begin("commit", None).unwrap();
        for index in 0..KEPT + 5 {
            let mut one = claim(&repo.repo, &format!("r{index}"), "a").unwrap();
            one.begin("stage", None).unwrap();
        }
        let count = fs::read_dir(folder(&repo.repo)).unwrap().count();
        assert!(count <= KEPT + 3, "{count}");
        assert!(held.path.exists());
        let big = json!({ "commit": "x", "files": vec!["name"; 5000] });
        let small = storable(&big);
        assert_eq!(small["not_stored"][0], "files");
        assert_eq!(small["commit"], "x");
    }
}
