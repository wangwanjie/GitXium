//! Git LFS: which files it takes care of, what is missing on this computer, and locks. Everything that only looks works
//! without the `git-lfs` program; the rest says how to get it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    content::lfs_pointer,
    error::{ErrorCode, GitError, Result},
    index::{clean_paths, summary},
    journal::{Raw, nul_joined, nul_split, read_objects},
    remote::{Progress, run_network},
    repo::Repository,
    runner::Cancel,
};

/// Pointers are smaller than this; anything larger is the content itself.
const MAX_POINTER: u64 = 1024;

/// A line of a `.gitattributes` file that hands files to LFS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LfsRule {
    pub pattern: String,
    /// The file it is written in.
    pub source: String,
    /// Files must be locked before they can be edited.
    pub lockable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LfsFile {
    pub path: String,
    pub id: String,
    pub size: u64,
    /// The content is on this computer.
    pub downloaded: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LfsOverview {
    /// Version of the `git-lfs` program; `None` when it is not installed.
    pub program: Option<String>,
    pub rules: Vec<LfsRule>,
    pub files: Vec<LfsFile>,
    /// Files a rule covers, but that were committed without LFS.
    pub unconverted: Vec<String>,
}

impl LfsOverview {
    pub fn missing(&self) -> impl Iterator<Item = &LfsFile> {
        self.files.iter().filter(|file| !file.downloaded)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsLock {
    pub id: String,
    pub path: String,
    #[serde(default, deserialize_with = "owner_name")]
    pub owner: String,
    #[serde(default)]
    pub locked_at: String,
    /// The server says it is the user's own; `None` when it did not say.
    #[serde(skip_deserializing)]
    pub ours: Option<bool>,
}

fn owner_name<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<String, D::Error> {
    #[derive(Deserialize)]
    struct Owner {
        name: String,
    }
    Ok(Option::<Owner>::deserialize(deserializer)?.map_or_else(String::new, |owner| owner.name))
}

/// `git lfs locks --verify --json`
#[derive(Deserialize)]
struct Locks {
    #[serde(default)]
    ours: Option<Vec<LfsLock>>,
    #[serde(default)]
    theirs: Option<Vec<LfsLock>>,
}

impl Repository {
    /// Reads rules, files and what is missing. In a large repository this takes a moment.
    pub fn lfs_overview(&self, cancel: &Cancel) -> Result<LfsOverview> {
        let program = self.lfs_version()?;
        let mut overview = LfsOverview {
            program,
            rules: self.lfs_rules()?,
            ..LfsOverview::default()
        };
        if overview.rules.is_empty() {
            return Ok(overview);
        }
        let entries = self.git().args(["ls-files", "-s", "-z"]).cancel(cancel).run()?;
        let mut ids: BTreeMap<Raw, String> = BTreeMap::new();
        for record in nul_split(&entries.stdout) {
            let Some(tab) = record.0.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let head = String::from_utf8_lossy(&record.0[..tab]).into_owned();
            let mut fields = head.split(' ');
            if let (Some("100644" | "100755"), Some(id)) = (fields.next(), fields.next()) {
                ids.insert(record.0[tab + 1..].into(), id.to_owned());
            }
        }
        let attributes = self
            .git()
            .args(["check-attr", "-z", "--stdin", "filter"])
            .stdin(nul_joined(ids.keys()))
            .cancel(cancel)
            .run()?;
        let fields: Vec<Raw> = nul_split(&attributes.stdout).collect();
        let covered: Vec<&Raw> = fields
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|[_, _, value]| value.0 == b"lfs")
            .map(|[path, _, _]| path)
            .collect();
        for chunk in covered.chunks(500) {
            let names = |path: &Raw| ids.get(path).cloned().unwrap_or_default();
            let input: String = chunk.iter().map(|path| format!("{}\n", names(path))).collect();
            let sizes = self
                .git()
                .args(["cat-file", "--batch-check=%(objectsize)"])
                .stdin(input)
                .cancel(cancel)
                .run()?
                .text();
            let (small, large): (Vec<_>, Vec<_>) = chunk
                .iter()
                .zip(sizes.lines())
                .partition(|(_, size)| size.parse::<u64>().is_ok_and(|size| size < MAX_POINTER));
            overview
                .unconverted
                .extend(large.iter().map(|(path, _)| path.text()));
            let small: Vec<(&Raw, String)> =
                small.into_iter().map(|(path, _)| (*path, names(path))).collect();
            let wanted: Vec<String> = small.iter().map(|(_, id)| id.clone()).collect();
            let blobs = read_objects(self, &wanted)?;
            for (path, id) in small {
                let Some(blob) = blobs.get(&id) else {
                    continue;
                };
                match lfs_pointer(&blob.0) {
                    Some((id, size)) => overview.files.push(LfsFile {
                        path: path.text(),
                        downloaded: size == 0 || self.lfs_object(&id).is_some(),
                        id,
                        size,
                    }),
                    // An empty file has no pointer
                    None if blob.0.is_empty() => {}
                    None => overview.unconverted.push(path.text()),
                }
            }
        }
        overview.files.sort_by(|a, b| a.path.cmp(&b.path));
        overview.unconverted.sort();
        Ok(overview)
    }

    fn lfs_version(&self) -> Result<Option<String>> {
        let output = self.git().args(["lfs", "version"]).output()?;
        // `git-lfs/3.4.0 (GitHub; darwin arm64; go 1.21)`
        let text = output.line();
        Ok(text
            .strip_prefix("git-lfs/")
            .filter(|_| output.code == 0)
            .and_then(|rest| rest.split_whitespace().next())
            .map(str::to_owned))
    }

    fn require_lfs(&self) -> Result<()> {
        if self.lfs_version()?.is_some() {
            return Ok(());
        }
        Err(GitError::new(ErrorCode::NotFound, "git-lfs is not installed")
            .with_hint("Install it from https://git-lfs.com, then try again."))
    }

    fn lfs_rules(&self) -> Result<Vec<LfsRule>> {
        let output = self
            .git()
            .args([
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
            ])
            .args([".gitattributes", "**/.gitattributes"])
            .run()?;
        let mut sources: Vec<String> = nul_split(&output.stdout).map(|path| path.text()).collect();
        sources.sort();
        sources.dedup();
        let mut rules = vec![];
        for source in sources {
            // Listed but deleted, or not text
            let Ok(text) = std::fs::read_to_string(self.root().join(&source)) else {
                continue;
            };
            rules.extend(text.lines().filter_map(|line| parse_rule(line, &source)));
        }
        Ok(rules)
    }

    /// Hands files matching these patterns to LFS from now on; versions that exist already are not rewritten.
    pub fn lfs_track(&self, patterns: &[String], lockable: bool) -> Result<()> {
        check_patterns(patterns)?;
        self.require_lfs()?;
        self.mutate("lfs.track", &patterns.join(", "), |git| {
            self.switch_lfs_on()?;
            let mut git = git.args(["lfs", "track"]);
            if lockable {
                git = git.arg("--lockable");
            }
            git.arg("--").args(patterns).run()?;
            Ok(())
        })
    }

    /// Stops handing files matching these patterns to LFS. Only rules in the topmost `.gitattributes` can go this way.
    pub fn lfs_untrack(&self, patterns: &[String]) -> Result<()> {
        check_patterns(patterns)?;
        self.require_lfs()?;
        self.mutate("lfs.untrack", &patterns.join(", "), |git| {
            git.args(["lfs", "untrack", "--"]).args(patterns).run()?;
            Ok(())
        })
    }

    /// The filters are usually set for the whole computer by the installer; without them a file would be committed as
    /// it is. This changes only this repository.
    fn switch_lfs_on(&self) -> Result<()> {
        let known = self
            .git()
            .args(["config", "--get", "filter.lfs.process"])
            .output()?;
        if known.code != 0 {
            self.git().writes().args(["lfs", "install", "--local"]).run()?;
        }
        Ok(())
    }

    /// Downloads missing content and puts it in place. No paths means everything the current version needs.
    pub fn lfs_pull(
        &self,
        paths: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let chosen = clean_paths(paths)?;
        // The list is separated by commas and takes patterns, so such names cannot be passed on
        if let Some(path) = paths
            .iter()
            .find(|path| path.contains([',', '*', '?', '[', '\\']))
        {
            return Err(
                GitError::invalid(format!("{path} cannot be downloaded by itself"))
                    .with_hint("Download everything instead."),
            );
        }
        self.require_lfs()?;
        self.mutate("lfs.pull", &summary(&chosen), |git| {
            self.switch_lfs_on()?;
            let mut git = git.env("GIT_LFS_FORCE_PROGRESS", "1").args(["lfs", "pull"]);
            if !paths.is_empty() {
                git = git.arg(format!("--include={}", paths.join(",")));
            }
            run_network(git, cancel, on_progress)
        })
    }

    /// Asks the server who has locked what.
    pub fn lfs_locks(&self, cancel: &Cancel) -> Result<Vec<LfsLock>> {
        self.require_lfs()?;
        let ask = |options: &[&str]| {
            let git = self.git().args(["lfs", "locks", "--verify"]).args(options);
            git.cancel(cancel).run().map_err(explain_locks)
        };
        let locks = parse_locks(&ask(&["--json"])?.stdout)?;
        if locks.is_empty() {
            // As JSON, the program answers "no locks" when it could not even reach the server
            ask(&[])?;
        }
        Ok(locks)
    }

    /// Tells others that this file is being worked on. Takes effect on the server at once, for everyone.
    pub fn lfs_lock(&self, path: &str, cancel: &Cancel) -> Result<()> {
        clean_paths(&[path.to_owned()])?;
        self.require_lfs()?;
        // Changes nothing here but the write permission of the file, which snapshots do not record
        self.mutate("lfs.lock", path, |git| {
            git.args(["lfs", "lock", "--", path])
                .cancel(cancel)
                .run()
                .map_err(explain_locks)?;
            Ok(())
        })
    }

    /// Gives a file back. With `force`, a lock of somebody else is broken; they are not told.
    pub fn lfs_unlock(&self, id: &str, force: bool, cancel: &Cancel) -> Result<()> {
        if id.is_empty() || id.starts_with('-') {
            return Err(GitError::invalid(format!("invalid lock: {id:?}")));
        }
        self.require_lfs()?;
        self.mutate("lfs.unlock", id, |git| {
            let mut git = git.args(["lfs", "unlock", &format!("--id={id}")]);
            if force {
                git = git.arg("--force");
            }
            git.cancel(cancel).run().map_err(explain_locks)?;
            Ok(())
        })
    }
}

fn explain_locks(error: GitError) -> GitError {
    let text = error.message.to_ascii_lowercase();
    let unsupported = [
        "not implemented",
        "404",
        "does not support",
        "missing protocol",
        "unsupported protocol",
    ];
    if error.code == ErrorCode::CommandFailed && unsupported.iter().any(|part| text.contains(part)) {
        return error.with_hint("This server may not support locks. Files can still be edited without them.");
    }
    error
}

fn check_patterns(patterns: &[String]) -> Result<()> {
    let is_bad = |pattern: &String| {
        pattern.trim().is_empty()
            || pattern.starts_with(['-', '#', '!'])
            || pattern.contains(['\0', '\n', '\r'])
    };
    if patterns.is_empty() || patterns.iter().any(is_bad) {
        return Err(
            GitError::invalid("invalid pattern").with_hint("Use a pattern such as *.psd or assets/**.")
        );
    }
    Ok(())
}

fn parse_rule(line: &str, source: &str) -> Option<LfsRule> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (pattern, rest) = if let Some(quoted) = line.strip_prefix('"') {
        let end = quoted.rfind('"')?;
        (quoted[..end].replace("\\\"", "\""), &quoted[end + 1..])
    } else {
        let end = line.find(char::is_whitespace)?;
        (line[..end].to_owned(), &line[end..])
    };
    let has = |wanted: &str| rest.split_whitespace().any(|attribute| attribute == wanted);
    has("filter=lfs").then(|| LfsRule {
        // This is how `git lfs track` writes a space
        pattern: pattern.replace("[[:space:]]", " "),
        source: source.to_owned(),
        lockable: has("lockable"),
    })
}

fn parse_locks(data: &[u8]) -> Result<Vec<LfsLock>> {
    let locks: Locks = serde_json::from_slice(data).map_err(|error| {
        GitError::new(
            ErrorCode::CommandFailed,
            format!("unexpected list of locks: {error}"),
        )
    })?;
    let mark = |list: Option<Vec<LfsLock>>, ours: bool| {
        list.unwrap_or_default().into_iter().map(move |lock| LfsLock {
            ours: Some(ours),
            ..lock
        })
    };
    let mut all: Vec<LfsLock> = mark(locks.ours, true).chain(mark(locks.theirs, false)).collect();
    all.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(all)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
    };

    use super::*;
    use crate::{
        remote::{PushOptions, clone},
        testing::TestRepo,
    };

    fn quiet(_: Progress) {}

    fn is_installed(repo: &TestRepo) -> bool {
        repo.repo.lfs_version().unwrap().is_some()
    }

    #[test]
    fn reads_rules_and_locks() {
        let rule = |line: &str| parse_rule(line, ".gitattributes").map(|rule| (rule.pattern, rule.lockable));
        let lfs = "filter=lfs diff=lfs merge=lfs -text";
        assert_eq!(rule(&format!("*.psd {lfs}")), Some(("*.psd".into(), false)));
        assert_eq!(
            rule(&format!("大[[:space:]]文件/** {lfs} lockable")),
            Some(("大 文件/**".into(), true))
        );
        assert_eq!(
            rule(&format!("\"a b.bin\" {lfs}")),
            Some(("a b.bin".into(), false))
        );
        for line in ["", "*.txt text", "# *.psd filter=lfs", "*.psd"] {
            assert_eq!(rule(line), None, "{line}");
        }
        let locks = parse_locks(
            br#"{"ours":[{"id":"2","path":"b","owner":{"name":"me"},"locked_at":"2026-01-01T00:00:00Z"}],
                "theirs":[{"id":"1","path":"a","owner":{"name":"you"},"locked_at":""}],"next_cursor":""}"#,
        )
        .unwrap();
        let locks: Vec<_> = locks
            .iter()
            .map(|lock| (lock.path.as_str(), lock.owner.as_str(), lock.ours))
            .collect();
        assert_eq!(locks, [("a", "you", Some(false)), ("b", "me", Some(true))]);
        assert!(parse_locks(b"nope").is_err());
    }

    #[test]
    fn finds_files_and_missing_content_without_the_program() {
        let repo = TestRepo::new();
        assert!(repo.repo.lfs_overview(&Cancel::new()).unwrap().rules.is_empty());
        // The filters stay off, so that pointers and content are committed exactly as written
        for key in ["clean", "smudge", "process"] {
            repo.git(&["config", &format!("filter.lfs.{key}"), ""]);
        }
        repo.git(&["config", "filter.lfs.required", "false"]);
        let id = "ab".repeat(32);
        let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{id}\nsize 5\n");
        repo.commit(
            ".gitattributes",
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
            "rules",
        );
        repo.commit("素材/a.bin", &pointer, "pointer");
        repo.commit("plain.bin", "not a pointer", "converted never");
        repo.commit("empty.bin", "", "empty");
        repo.commit("other.txt", &pointer, "no rule");
        let look = || repo.repo.lfs_overview(&Cancel::new()).unwrap();
        let overview = look();
        assert_eq!(overview.files.len(), 1);
        assert_eq!(
            (overview.files[0].path.as_str(), overview.files[0].size),
            ("素材/a.bin", 5)
        );
        assert_eq!(overview.missing().count(), 1);
        assert_eq!(overview.unconverted, ["plain.bin"]);
        repo.write(&format!(".git/lfs/objects/ab/ab/{id}"), "12345");
        assert_eq!(look().missing().count(), 0);
    }

    #[test]
    fn tracks_and_downloads() {
        let repo = TestRepo::new();
        if !is_installed(&repo) {
            return;
        }
        repo.repo.lfs_track(&["*.bin".into()], false).unwrap();
        repo.repo.lfs_track(&["*.psd".into()], true).unwrap();
        let rules = || repo.repo.lfs_rules().unwrap();
        assert_eq!(rules().len(), 2);
        assert!(rules()[1].lockable);
        repo.repo.lfs_untrack(&["*.psd".into()]).unwrap();
        assert_eq!(rules().len(), 1);
        repo.repo.undo().unwrap();
        assert_eq!(rules().len(), 2);
        for bad in ["", "-x", "a\nb"] {
            assert!(repo.repo.lfs_track(&[bad.into()], false).is_err());
        }

        repo.git(&["lfs", "install", "--local"]);
        repo.write("big.bin", "the content");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "big"]);
        let origin = repo.sibling("origin.git");
        repo.git(&["init", "-q", "--bare", "-b", "main", &origin.to_string_lossy()]);
        let place = origin.to_string_lossy().replace('\\', "/");
        // A drive letter needs a slash before it
        let url = format!("file://{}{place}", if cfg!(windows) { "/" } else { "" });
        repo.git(&["remote", "add", "origin", &url]);
        repo.repo
            .push(&PushOptions::default(), &Cancel::new(), &mut quiet)
            .unwrap();

        // Whoever clones without the filters gets pointers, and downloads the content later
        let copy = clone(&url, &repo.sibling("copy"), &Cancel::new(), &mut quiet).unwrap();
        for key in ["smudge", "process"] {
            copy.git()
                .writes()
                .args(["config", &format!("filter.lfs.{key}"), ""])
                .run()
                .unwrap();
        }
        let objects = copy.common_dir().join("lfs");
        if objects.exists() {
            std::fs::remove_dir_all(&objects).unwrap();
        }
        assert_eq!(copy.lfs_overview(&Cancel::new()).unwrap().missing().count(), 1);
        for key in ["smudge", "process"] {
            copy.git()
                .writes()
                .args(["config", "--unset", &format!("filter.lfs.{key}")])
                .run()
                .unwrap();
        }
        copy.lfs_pull(&[], &Cancel::new(), &mut quiet).unwrap();
        assert_eq!(copy.lfs_overview(&Cancel::new()).unwrap().missing().count(), 0);
        assert_eq!(
            std::fs::read_to_string(copy.root().join("big.bin")).unwrap(),
            "the content"
        );
        assert!(
            copy.lfs_pull(&["a,b".into()], &Cancel::new(), &mut quiet)
                .is_err()
        );
    }

    /// Answers like a server with one lock of somebody else.
    fn lock_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let lock = |id: &str, owner: &str| {
                    format!(
                        r#"{{"id":"{id}","path":"a.bin","locked_at":"2026-01-01T00:00:00Z","owner":{{"name":"{owner}"}}}}"#
                    )
                };
                let (status, answer) = if request.contains("/locks/verify") {
                    (
                        "200 OK",
                        format!(r#"{{"ours":[],"theirs":[{}]}}"#, lock("7", "you")),
                    )
                } else if request.contains("/unlock") {
                    ("200 OK", format!(r#"{{"lock":{}}}"#, lock("7", "you")))
                } else if request.starts_with("POST") {
                    ("201 Created", format!(r#"{{"lock":{}}}"#, lock("8", "me")))
                } else {
                    ("200 OK", format!(r#"{{"locks":[{}]}}"#, lock("7", "you")))
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        address
    }

    #[test]
    fn locks_and_unlocks() {
        let repo = TestRepo::new();
        if !is_installed(&repo) {
            return;
        }
        repo.commit("a.bin", "x", "one");
        repo.add_origin();
        let server = lock_server();
        repo.git(&["config", "lfs.url", &server]);
        repo.git(&["config", &format!("lfs.{server}.access"), "none"]);
        let cancel = Cancel::new();
        let locks = repo.repo.lfs_locks(&cancel).unwrap();
        assert_eq!((locks[0].owner.as_str(), locks[0].ours), ("you", Some(false)));
        repo.repo.lfs_lock("a.bin", &cancel).unwrap();
        repo.repo.lfs_unlock("7", true, &cancel).unwrap();
        assert!(repo.repo.lfs_unlock("--force", true, &cancel).is_err());
        repo.git(&["config", "lfs.url", "http://127.0.0.1:1"]);
        assert!(repo.repo.lfs_locks(&cancel).is_err());
    }
}
