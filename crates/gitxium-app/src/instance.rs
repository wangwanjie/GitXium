//! One running application per configuration. A second start hands over what it was asked to open and ends, so that
//! two of them never write the same settings.
//!
//! The first one holds a lock, which the system releases however it ends, and listens on this computer only. Its
//! port and a secret are in a file that only the user can read; without the secret nobody is listened to.

use std::{
    fs::{File, OpenOptions},
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use futures::channel::mpsc::UnboundedSender;
use serde::{Deserialize, Serialize};

const LOCK: &str = "instance.lock";
const FILE: &str = "instance.json";
/// The first one may still be starting.
const PATIENCE: Duration = Duration::from_secs(3);
const ANSWER: Duration = Duration::from_secs(2);
const MAX_MESSAGE: u64 = 256 << 10;

/// What was asked for on the command line or by the system.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub paths: Vec<PathBuf>,
    pub links: Vec<String>,
}

impl Request {
    /// Sorts out arguments and addresses. File managers hand over files as addresses, too.
    pub fn add(&mut self, text: &str) {
        if gitxium_core::link::is_link(text) {
            self.links.push(text.to_owned());
        } else if let Some(path) = file_url(text) {
            self.paths.push(path);
        }
    }
}

/// The path of a `file://` address on this computer.
fn file_url(text: &str) -> Option<PathBuf> {
    let rest = text.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    // Anything else before the first slash names another computer
    let rest = rest.strip_prefix('/')?;
    let path = gitxium_core::link::decode(rest)?;
    Some(if cfg!(windows) {
        PathBuf::from(path.replace('/', "\\"))
    } else {
        PathBuf::from(format!("/{path}"))
    })
}

#[derive(Serialize, Deserialize)]
struct Address {
    port: u16,
    secret: String,
}

#[derive(Serialize, Deserialize)]
struct Message {
    secret: String,
    request: Request,
}

pub enum Start {
    /// This is the only one. The lock has to be kept as long as the application runs.
    First(Option<Listener>),
    /// Another one has taken over the request.
    HandedOver,
}

pub struct Listener {
    _lock: File,
    socket: TcpListener,
    secret: String,
}

/// Finds out whether to run. Should the arrangement itself fail, the application starts as if it were alone:
/// a second window is a smaller nuisance than none.
pub fn claim(config: &Path, request: &Request) -> Start {
    let until = Instant::now() + PATIENCE;
    loop {
        match lock(config) {
            Ok(Some(lock)) => return Start::First(listen(config, lock).ok()),
            Ok(None) => {}
            Err(_) => return Start::First(None),
        }
        if hand_over(config, request).is_ok() {
            return Start::HandedOver;
        }
        if Instant::now() > until {
            return Start::First(None);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// `None` while another process holds it.
fn lock(config: &Path) -> std::io::Result<Option<File>> {
    std::fs::create_dir_all(config)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config.join(LOCK))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

fn listen(config: &Path, lock: File) -> std::io::Result<Listener> {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| std::io::Error::other("no random numbers"))?;
    let secret: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let address = Address {
        port: socket.local_addr()?.port(),
        secret: secret.clone(),
    };
    write_private(config, &serde_json::to_vec(&address)?)?;
    Ok(Listener {
        _lock: lock,
        socket,
        secret,
    })
}

/// The file is readable by the user alone from the very beginning.
fn write_private(config: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = config.join(format!("{FILE}.tmp"));
    let _ = std::fs::remove_file(&temporary);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(&temporary)?.write_all(bytes)?;
    std::fs::rename(temporary, config.join(FILE))
}

fn hand_over(config: &Path, request: &Request) -> std::io::Result<()> {
    let address: Address = serde_json::from_slice(&std::fs::read(config.join(FILE))?)?;
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, address.port));
    let mut stream = TcpStream::connect_timeout(&target, ANSWER)?;
    stream.set_read_timeout(Some(ANSWER))?;
    stream.set_write_timeout(Some(ANSWER))?;
    let message = Message {
        secret: address.secret,
        request: request.clone(),
    };
    let mut bytes = serde_json::to_vec(&message)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    let mut answer = String::new();
    BufReader::new(stream).take(16).read_line(&mut answer)?;
    if answer == "ok\n" {
        return Ok(());
    }
    Err(std::io::Error::other("refused"))
}

impl Listener {
    /// Passes on what later starts were asked for.
    pub fn serve(self, requests: UnboundedSender<Request>) {
        // Without the thread later starts would find nobody, wait for a moment and run on their own
        let _ = thread::Builder::new()
            .name("gitxium-instance".into())
            .spawn(move || {
                for stream in self.socket.incoming().flatten() {
                    if let Some(request) = self.read(&stream)
                        && requests.unbounded_send(request).is_ok()
                    {
                        let _ = (&stream).write_all(b"ok\n");
                    }
                }
            });
    }

    fn read(&self, stream: &TcpStream) -> Option<Request> {
        stream.set_read_timeout(Some(ANSWER)).ok()?;
        stream.set_write_timeout(Some(ANSWER)).ok()?;
        let mut line = String::new();
        BufReader::new(stream)
            .take(MAX_MESSAGE)
            .read_line(&mut line)
            .ok()?;
        let message: Message = serde_json::from_str(&line).ok()?;
        (message.secret == self.secret).then_some(message.request)
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt as _;

    use super::*;

    fn first(config: &Path) -> Listener {
        match claim(config, &Request::default()) {
            Start::First(Some(listener)) => listener,
            _ => panic!("not the first"),
        }
    }

    #[test]
    fn a_second_start_hands_over_and_a_later_one_takes_the_place() {
        let config = tempfile::tempdir().unwrap();
        let (sender, mut receiver) = futures::channel::mpsc::unbounded();
        first(config.path()).serve(sender);
        let mut request = Request::default();
        for text in [
            "gitxium://open?path=/a",
            "file:///b%20c",
            "file://server/share",
            "--flag",
        ] {
            request.add(text);
        }
        assert_eq!(request.links, ["gitxium://open?path=/a"]);
        assert_eq!(request.paths.len(), 1);
        assert!(matches!(claim(config.path(), &request), Start::HandedOver));
        let received = futures::executor::block_on(receiver.next()).unwrap();
        assert_eq!(received, request);
    }

    #[test]
    fn nobody_is_listened_to_without_the_secret() {
        let config = tempfile::tempdir().unwrap();
        let listener = first(config.path());
        let port = listener.socket.local_addr().unwrap().port();
        let (sender, mut receiver) = futures::channel::mpsc::unbounded();
        listener.serve(sender);
        for text in [
            "nonsense\n",
            "{\"secret\": \"x\", \"request\": {\"paths\": [\"/a\"], \"links\": []}}\n",
        ] {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream.write_all(text.as_bytes()).unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            assert_eq!(answer, "");
        }
        assert!(receiver.try_recv().is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = config.path().join(FILE).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn what_a_dead_one_left_behind_does_not_keep_the_next_from_starting() {
        let config = tempfile::tempdir().unwrap();
        let listener = first(config.path());
        // Its files stay, but the lock and the socket are gone
        drop(listener);
        assert!(config.path().join(FILE).exists());
        first(config.path());
    }
}
