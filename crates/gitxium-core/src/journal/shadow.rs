//! A private git directory whose index tracks the exact bytes of the worktree.
//!
//! The user's index cannot serve this purpose: line ending conversion and filters make its blobs differ from the
//! files on disk. The shadow shares the object store, disables every conversion and keeps its own index, so the stat
//! cache makes later snapshots cost only what changed.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use super::{
    files::{IndexKey, index_key, parse_index},
    known::Known,
    raw::{Blockers, Raw, blocker, nul_joined, nul_split},
    state::{IndexEntry, Omitted, Stamp},
};
use crate::{error::Result, model::Oid, repo::Repository, runner::Git};

/// Larger files are not copied into snapshots: it would take too long and double their disk usage.
pub(crate) const MAX_FILE: u64 = if cfg!(test) { 1 << 20 } else { 512 << 20 };

/// Highest precedence attributes. LFS stays active, so its large files are not duplicated in the object store.
const ATTRIBUTES: &str = "* -text !eol !crlf -ident !working-tree-encoding\n";

pub(super) struct Shadow<'a> {
    repo: &'a Repository,
    pub dir: PathBuf,
    /// Options that switch off lossy content filters.
    pub overrides: Vec<String>,
}

/// Copies an index together with its time; `false` when there is none yet. Git compares that time with the times of
/// files to notice edits made right after the index was written. A copy with a newer time would hide them.
pub(crate) fn copy_index(source: &Path, target: &Path) -> Result<bool> {
    let modified = match fs::metadata(source) {
        Ok(metadata) => metadata.modified()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    fs::copy(source, target)?;
    fs::File::options()
        .write(true)
        .open(target)?
        .set_modified(modified)?;
    Ok(true)
}

impl<'a> Shadow<'a> {
    pub fn open(repo: &'a Repository) -> Result<Self> {
        let dir = repo.git_dir().join("gitxium").join("shadow");
        if !dir.join("config").is_file() {
            create(repo, &dir)?;
        }
        // The journal lock is held, so a leftover lock comes from a crash
        let _ = fs::remove_file(dir.join("index.lock"));
        let exclude = fs::read(repo.common_dir().join("info").join("exclude")).unwrap_or_default();
        let copy = dir.join("info").join("exclude");
        if fs::read(&copy).unwrap_or_default() != exclude {
            fs::write(&copy, exclude)?;
        }
        let mut overrides = vec![format!("core.hooksPath={}", dir.join("hooks").display())];
        let output = repo
            .git()
            .args([
                "config",
                "-z",
                "--name-only",
                "--get-regexp",
                r"^(filter\.|lfs\.storage$)",
            ])
            .output()?;
        let mut seen = HashSet::new();
        let mut storage = false;
        for key in nul_split(&output.stdout) {
            let key = key.text();
            storage |= key == "lfs.storage";
            let Some(driver) = key
                .strip_prefix("filter.")
                .and_then(|rest| rest.rsplit_once('.'))
                .map(|(driver, _)| driver.to_owned())
            else {
                continue;
            };
            // Filters such as nbstripout drop content on purpose; undo must bring the original bytes back
            if driver != "lfs" && !driver.contains('=') && seen.insert(driver.clone()) {
                for option in ["clean=", "smudge=", "process=", "required=false"] {
                    overrides.push(format!("filter.{driver}.{option}"));
                }
            }
        }
        if !storage {
            // LFS would otherwise keep its objects next to the shadow index
            overrides.push(format!("lfs.storage={}", repo.common_dir().join("lfs").display()));
        }
        Ok(Self { repo, dir, overrides })
    }

    /// Continues with the options of a shadow opened before, under the same lock.
    pub fn with(repo: &'a Repository, overrides: Vec<String>) -> Self {
        let dir = repo.git_dir().join("gitxium").join("shadow");
        Self { repo, dir, overrides }
    }

    /// The length of a binary object ID. `create` wrote the format down.
    pub fn hash_len(&self) -> usize {
        let config = fs::read_to_string(self.dir.join("config")).unwrap_or_default();
        if config.contains("objectFormat = sha256") {
            32
        } else {
            20
        }
    }

    pub fn index_key(&self) -> Option<IndexKey> {
        index_key(&fs::read(self.index()).ok()?, self.hash_len())
    }

    pub fn git(&self) -> Git {
        let mut git = self
            .repo
            .git()
            .writes()
            .env("GIT_DIR", &self.dir)
            .env("GIT_WORK_TREE", self.repo.root())
            .env("GIT_OBJECT_DIRECTORY", self.repo.common_dir().join("objects"));
        // The checksum tells whether the index is still the one a tree was made from
        git = git.args(["-c", "index.skipHash=false"]);
        for option in &self.overrides {
            git = git.args(["-c", option]);
        }
        git
    }

    pub fn index(&self) -> PathBuf {
        self.dir.join("index")
    }

    /// Records the worktree and returns its tree. `tracked_ignored` lists files that match an ignore rule but are
    /// tracked by the user's index, so they still belong to the snapshot. `entries` are those of that index.
    pub fn sync(
        &self,
        tracked_ignored: &dyn Fn() -> Result<Vec<Raw>>,
        entries: &[IndexEntry],
        seed_index: &Path,
        known: Option<&Known>,
    ) -> Result<(Oid, Omitted)> {
        if !self.index().is_file() {
            // Split indexes cannot be read from here; the scan then builds one from scratch
            if self.seed(seed_index, entries).is_err() {
                let _ = fs::remove_file(self.index());
            }
        }
        match self.scan(tracked_ignored, entries, known) {
            Ok(result) => Ok(result),
            Err(_) => {
                // Pruned objects or a damaged index: start over without the cache
                let _ = fs::remove_file(self.index());
                self.scan(tracked_ignored, entries, None)
            }
        }
    }

    fn scan(
        &self,
        tracked_ignored: &dyn Fn() -> Result<Vec<Raw>>,
        entries: &[IndexEntry],
        known: Option<&Known>,
    ) -> Result<(Oid, Omitted)> {
        let list = |args: &[&str]| -> Result<Vec<Raw>> {
            let output = self
                .git()
                .args(["ls-files", "-z", "--exclude-standard"])
                .args(args)
                .run()?;
            Ok(nul_split(&output.stdout).collect())
        };
        let (changed, ignored) = std::thread::scope(|scope| {
            let ignored = scope.spawn(|| list(&["-c", "-i"]));
            (list(&["-m", "-d", "-o"]), super::joined(ignored))
        });
        let (changed, ignored) = (changed?, ignored?);
        let data = fs::read(self.index()).unwrap_or_default();
        let own = parse_index(&data, self.hash_len()).map(|index| index.entries);
        let tracked = |path: &&Raw| {
            entries
                .binary_search_by(|entry| entry.path.cmp(path))
                .is_ok_and(|ix| entries[ix].mode != "160000")
        };
        let tracked_ignored = match own {
            // Both lists are at hand already
            Some(own) if !self.lacks(&own, entries, &changed) => {
                ignored.iter().filter(tracked).cloned().collect()
            }
            _ => tracked_ignored()?,
        };
        let present: HashSet<&Raw> = ignored.iter().collect();
        let wanted: HashSet<&Raw> = tracked_ignored.iter().collect();
        // Files that became ignored leave the snapshot: undo must never touch ignored files
        let mut drop: Vec<Raw> = ignored
            .iter()
            .filter(|path| !wanted.contains(path))
            .cloned()
            .collect();
        let dropped: HashSet<Raw> = drop.iter().cloned().collect();
        let mut add = vec![];
        let mut omitted = Omitted::new();
        let mut seen = HashSet::new();
        let mut blockers = Blockers::new(self.repo.root());
        let listed = changed.iter().map(|path| (path, true));
        let others = tracked_ignored.iter().filter(|path| !present.contains(path));
        for (path, own) in listed.chain(others.map(|path| (path, false))) {
            // A trailing slash marks a nested repository, which has its own history
            if path.0.ends_with(b"/") || dropped.contains(path) || !seen.insert(path) {
                continue;
            }
            // Gone for Git, although the disk may show a file behind a link. Adding it would fail
            if blockers.of(path).is_some() {
                if own {
                    drop.push(path.clone());
                }
                continue;
            }
            match unsaveable(&path.under(self.repo.root())) {
                Some(stamp) => {
                    omitted.insert(path.clone(), stamp);
                    drop.push(path.clone());
                }
                None => add.push(path),
            }
        }
        if !drop.is_empty() {
            self.git()
                .args(["update-index", "--force-remove", "-z", "--stdin"])
                .stdin(nul_joined(&drop))
                .run()?;
        }
        if !add.is_empty() {
            self.add(add)?;
        } else if drop.is_empty()
            && let Some(tree) =
                known.and_then(|known| known.shadow_tree(index_key(&data, self.hash_len()).as_ref()))
        {
            // Nothing was written to the index since that tree was made from it
            return Ok((tree, omitted));
        }
        Ok((self.git().arg("write-tree").run()?.line(), omitted))
    }

    /// Whether a file of the user's index exists although this index does not have it and the scan did not list it.
    /// Such a file is ignored, or something unusual that git should judge.
    fn lacks(&self, own: &[IndexEntry], entries: &[IndexEntry], changed: &[Raw]) -> bool {
        let listed: HashSet<&Raw> = changed.iter().collect();
        // Both are sorted by path, so one pass is enough
        let mut own = own.iter().map(|entry| &entry.path).peekable();
        // With a sparse checkout most files are missing, and whole folders at a time
        let mut gone: Option<Vec<u8>> = None;
        for path in entries.iter().map(|entry| &entry.path) {
            while own.next_if(|mine| *mine < path).is_some() {}
            if own.peek() == Some(&path) || listed.contains(path) {
                continue;
            }
            if gone.as_ref().is_some_and(|dir| path.0.starts_with(dir)) {
                continue;
            }
            if let Some(above) = blocker(self.repo.root(), path) {
                gone = Some([&above.0[..], b"/"].concat());
            } else if fs::symlink_metadata(path.under(self.repo.root())).is_ok() {
                // A trailing slash marks a repository, such as a submodule, that no rule covers
                let mut folder = path.clone();
                folder.0.push(b'/');
                if !listed.contains(&folder) {
                    return true;
                }
            } else if let Some(slash) = path.0.iter().rposition(|byte| *byte == b'/') {
                let dir = Raw::from(&path.0[..slash]);
                if fs::symlink_metadata(dir.under(self.repo.root())).is_err() {
                    gone = Some(path.0[..=slash].to_vec());
                }
            }
        }
        false
    }

    pub fn add<'p>(&self, paths: impl IntoIterator<Item = &'p Raw>) -> Result<()> {
        self.git()
            .args(["update-index", "--add", "--remove", "--replace", "-z", "--stdin"])
            .stdin(nul_joined(paths))
            .run()?;
        Ok(())
    }

    /// Copies the user's index so the first snapshot does not read every file, then drops the entries whose blob is
    /// not what is on disk.
    fn seed(&self, source: &Path, entries: &[IndexEntry]) -> Result<()> {
        if !copy_index(source, &self.index())? {
            return Ok(());
        }
        let mut drop: Vec<Raw> = vec![];
        let mut kept: Vec<&IndexEntry> = vec![];
        for entry in entries {
            let plain = entry.stage == 0 && entry.flag == b'H' && entry.mode != "160000";
            if plain && !entry.is_empty_blob() {
                kept.push(entry);
            } else {
                drop.push(entry.path.clone());
            }
        }
        let ids: String = kept.iter().map(|entry| format!("{}\n", entry.oid)).collect();
        let sizes = self
            .git()
            .args(["cat-file", "--batch-check=%(objectsize)"])
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdin(ids)
            .run()?
            .text();
        let mut suspects = vec![];
        for (entry, size) in kept.iter().zip(sizes.lines()) {
            let actual = fs::symlink_metadata(entry.path.under(self.repo.root())).map(|meta| meta.len());
            if actual.ok() != size.parse().ok() {
                suspects.push(entry.path.clone());
            }
        }
        if !suspects.is_empty() {
            let output = self
                .git()
                .args(["check-attr", "-z", "--stdin", "filter"])
                .stdin(nul_joined(&suspects))
                .run()?;
            let fields: Vec<Raw> = nul_split(&output.stdout).collect();
            for [path, _, value] in fields.as_chunks::<3>().0 {
                if value.0 != b"lfs" {
                    drop.push(path.clone());
                }
            }
        }
        // Runs even without anything to drop, which proves that the copy is readable
        self.git()
            .args(["update-index", "--force-remove", "-z", "--stdin"])
            .stdin(nul_joined(&drop))
            .run()?;
        Ok(())
    }
}

/// Size and time of a file that cannot be put into a snapshot.
pub(crate) fn unsaveable(path: &Path) -> Option<Stamp> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.is_dir() || metadata.is_symlink() {
        return None;
    }
    // Git cannot store a pipe or a socket, and opening one could wait forever
    if !metadata.is_file() {
        return stamp(path);
    }
    let readable = fs::File::open(path)
        .err()
        .is_none_or(|error| error.kind() != std::io::ErrorKind::PermissionDenied);
    if readable && metadata.len() <= MAX_FILE {
        return None;
    }
    stamp(path)
}

pub(super) fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::symlink_metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| u64::try_from(time.as_nanos()).unwrap_or(u64::MAX));
    Some(Stamp {
        size: metadata.len(),
        modified,
    })
}

fn create(repo: &Repository, dir: &Path) -> Result<()> {
    for name in ["refs", "objects", "info", "hooks"] {
        fs::create_dir_all(dir.join(name))?;
    }
    fs::write(dir.join("HEAD"), "ref: refs/heads/none\n")?;
    fs::write(dir.join("info").join("attributes"), ATTRIBUTES)?;
    let format = repo
        .git()
        .args(["rev-parse", "--show-object-format"])
        .run()?
        .line();
    // A relative include keeps working when the repository is moved
    let depth = dir
        .strip_prefix(repo.common_dir())
        .map_or(0, |rest| rest.components().count());
    let include = if depth == 0 {
        repo.common_dir()
            .join("config")
            .to_string_lossy()
            .replace('\\', "/")
    } else {
        format!("{}config", "../".repeat(depth))
    };
    let config = format!(
        r#"[core]
	repositoryformatversion = {version}
{extension}[include]
	path = "{include}"
[core]
	bare = false
	autocrlf = false
	safecrlf = false
	fsmonitor = false
	untrackedCache = false
	splitIndex = false
	sparseCheckout = false
	ignoreStat = false
[index]
	sparse = false
[submodule]
	recurse = false
"#,
        version = u8::from(format != "sha1"),
        extension = if format == "sha1" {
            String::new()
        } else {
            format!("[extensions]\n\tobjectFormat = {format}\n")
        },
        include = include.replace('"', "\\\""),
    );
    let draft = dir.join("config.new");
    fs::write(&draft, config)?;
    fs::rename(draft, dir.join("config"))?;
    Ok(())
}
