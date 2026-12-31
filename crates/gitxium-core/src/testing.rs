//! Temporary repositories for tests, isolated from the user's global git configuration.

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use crate::{ai::KeyStore, error::Result, repo::Repository, runner::Git};

/// Writes an executable shell script. A child does the writing: were the file open for writing in this process, another
/// test starting a program at that moment would pass the handle on, and running the script fails with "text file busy".
#[cfg(unix)]
pub fn write_script(path: &Path, body: &str) {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).expect("create dir");
    }
    let status = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\n%s\\n' \"$2\" > \"$1\" && chmod 755 \"$1\"",
            "sh",
        ])
        .arg(path)
        .arg(body)
        .status()
        .expect("run sh");
    assert!(status.success(), "write {}", path.display());
}

/// Stands in for the system keychain.
#[derive(Default)]
pub struct MemoryKeys(Mutex<HashMap<String, String>>);

impl KeyStore for MemoryKeys {
    fn get(&self, account: &str) -> Result<Option<String>> {
        let keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(keys.get(account).cloned())
    }

    fn set(&self, account: &str, key: &str) -> Result<()> {
        let mut keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        keys.insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<()> {
        let mut keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        keys.remove(account);
        Ok(())
    }
}

/// What a test server was asked.
#[derive(Debug, Clone, Default)]
pub struct Asked {
    pub method: String,
    /// With the query.
    pub path: String,
    /// Names in lower case.
    pub headers: HashMap<String, String>,
    pub body: String,
}

/// What it answers.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Closes the connection without an answer.
    pub hang_up: bool,
}

impl Answer {
    pub fn new(status: u16, body: impl ToString) -> Self {
        Self {
            status,
            headers: vec![],
            body: body.to_string(),
            hang_up: false,
        }
    }

    pub fn header(mut self, name: &str, value: impl ToString) -> Self {
        self.headers.push((name.into(), value.to_string()));
        self
    }
}

/// An HTTP server on this computer that plays a hosting platform.
pub struct TestServer {
    pub url: String,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl TestServer {
    pub fn start(answer: impl Fn(&Asked) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
        let (log, answer) = (asked.clone(), Arc::new(answer));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, answer) = (log.clone(), answer.clone());
                thread::spawn(move || {
                    if let Some(request) = read_request(&stream) {
                        log.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(request.clone());
                        write_answer(stream, &answer(&request));
                    }
                });
            }
        });
        Self { url, asked }
    }

    /// Everything it was asked so far, oldest first.
    pub fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

fn read_request(stream: &TcpStream) -> Option<Asked> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split(' ');
    let mut request = Asked {
        method: words.next()?.to_owned(),
        path: words.next()?.to_owned(),
        ..Asked::default()
    };
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        request
            .headers
            .insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length = request.headers.get("content-length");
    let mut body = vec![0; length.and_then(|length| length.parse().ok()).unwrap_or(0)];
    reader.read_exact(&mut body).ok()?;
    request.body = String::from_utf8_lossy(&body).into_owned();
    Some(request)
}

fn write_answer(mut stream: TcpStream, answer: &Answer) {
    if answer.hang_up {
        return;
    }
    let mut head = format!(
        "HTTP/1.1 {} X\r\ncontent-length: {}\r\nconnection: close\r\n",
        answer.status,
        answer.body.len()
    );
    for (name, value) in &answer.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let _ = write!(stream, "{head}\r\n{}", answer.body);
}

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

/// Version 9.0.0 of GitXium with a package for every kind of installation, signed with a key that only tests accept.
pub mod updates {
    use super::{Answer, Asked, TestServer};
    use crate::update::Source;

    /// What every package contains.
    pub const PACKAGE: &str = include_str!("../fixtures/update/package");
    pub const LIST: &str = include_str!("../fixtures/update/update.json");
    const SIGNATURE: &str = include_str!("../fixtures/update/update.json.minisig");
    const KEY: &str = include_str!("../fixtures/update/test-key.pub");

    pub fn answer(asked: &Asked) -> Answer {
        match asked.path.as_str() {
            "/latest/download/update.json" => Answer::new(200, LIST),
            "/latest/download/update.json.minisig" => Answer::new(200, SIGNATURE),
            path if path.starts_with("/download/v9.0.0/GitXium_9.0.0_") => Answer::new(200, PACKAGE),
            _ => Answer::new(404, ""),
        }
    }

    pub fn source(server: &TestServer) -> Source {
        Source::new(&server.url, KEY)
    }
}
