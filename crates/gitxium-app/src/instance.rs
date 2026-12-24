//! One running application per configuration folder. A second start hands the folders it was given to the first one
//! and ends.
//!
//! The first one holds a lock on a file in the configuration folder, which the system lets go of however the process
//! ends. Requests are files in a folder next to it that only the user can enter: written by the second process, taken
//! by the first one. Moving a file is one step, so a request is either taken or withdrawn, never both. There is
//! nothing to connect to, and a request holds nothing but folders to open.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::mpsc::{RecvTimeoutError, Sender, channel},
    thread,
    time::{Duration, Instant, SystemTime},
};

use notify::{Config, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher as _};
use serde::{Deserialize, Serialize};

const LOCK: &str = "instance.lock";
const INBOX: &str = "inbox";
const REQUEST: &str = "request";
/// How long the running application may take to answer before this one starts on its own.
const PATIENCE: Duration = Duration::from_secs(3);
/// Nobody waits for an older request any more: whoever wrote it was ended before withdrawing it.
const EXPIRED: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(25);
/// For a request that could not be taken at once, and where the system does not report changes.
const LOOK_AGAIN: Duration = Duration::from_millis(500);
/// Far more than any command line holds.
const MAX_BYTES: u64 = 1024 * 1024;

pub enum Start {
    /// The running application opens the folders; there is nothing left to do here.
    Handed,
    First(Instance),
    /// The other one does not answer, or this folder does not allow finding out.
    Alone,
}

#[derive(Serialize, Deserialize)]
struct Request {
    // Not every path is Unicode
    folders: Vec<OsString>,
}

/// Decides what this process is. Called before anything of the application exists.
pub fn start(config: &Path, folders: &[PathBuf]) -> Start {
    start_within(config, folders, PATIENCE)
}

fn start_within(config: &Path, folders: &[PathBuf], patience: Duration) -> Start {
    let Ok(lock) = open_lock(config) else {
        return Start::Alone;
    };
    match lock.try_lock() {
        Ok(()) => Start::First(Instance::new(lock, config)),
        // No locks on this file system
        Err(TryLockError::Error(_)) => Start::Alone,
        Err(TryLockError::WouldBlock) => match write_request(config, folders) {
            Ok(request) => wait(lock, config, &request, patience),
            Err(_) => Start::Alone,
        },
    }
}

fn wait(lock: File, config: &Path, request: &Path, patience: Duration) -> Start {
    let deadline = Instant::now() + patience;
    let gone =
        |result: io::Result<()>| matches!(result, Err(error) if error.kind() == io::ErrorKind::NotFound);
    loop {
        if matches!(request.try_exists(), Ok(false)) {
            return Start::Handed;
        }
        // The other one ended in the meantime
        if lock.try_lock().is_ok() {
            let _ = fs::remove_file(request);
            return Start::First(Instance::new(lock, config));
        }
        if Instant::now() >= deadline {
            // Taken at the last moment after all, unless it can still be withdrawn
            return if gone(fs::remove_file(request)) {
                Start::Handed
            } else {
                Start::Alone
            };
        }
        thread::sleep(LOOK);
    }
}

/// A file that only the user can read.
fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options.write(true)
}

fn open_lock(config: &Path) -> io::Result<File> {
    fs::create_dir_all(config)?;
    private(OpenOptions::new().create(true).truncate(false)).open(config.join(LOCK))
}

/// A name nobody else uses, so that the file is certain to be made by this process.
fn unique(ending: &str) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_nanos());
    format!("{now}-{}.{ending}", std::process::id())
}

#[cfg(unix)]
fn create_inbox(inbox: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(inbox)
}

#[cfg(not(unix))]
fn create_inbox(inbox: &Path) -> io::Result<()> {
    fs::create_dir(inbox)
}

/// The folder for requests. An error when somebody else could write there.
fn open_inbox(config: &Path) -> io::Result<PathBuf> {
    let inbox = config.join(INBOX);
    match create_inbox(&inbox) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let found = fs::symlink_metadata(&inbox)?;
    let ours = found.is_dir() && {
        #[cfg(unix)]
        {
            is_private(config, &inbox, &found)?
        }
        // The folders of a user are closed to others there
        #[cfg(not(unix))]
        {
            true
        }
    };
    if ours {
        Ok(inbox)
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

#[cfg(unix)]
fn is_private(config: &Path, inbox: &Path, found: &fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    // A new file belongs to whoever this process runs as
    let probe = config.join(unique("probe"));
    let user = private(OpenOptions::new().create_new(true))
        .open(&probe)
        .and_then(|file| file.metadata());
    let _ = fs::remove_file(&probe);
    if user?.uid() != found.uid() {
        return Ok(false);
    }
    if found.mode() & 0o077 != 0 {
        fs::set_permissions(inbox, fs::Permissions::from_mode(0o700))?;
    }
    Ok(fs::symlink_metadata(inbox)?.mode() & 0o077 == 0)
}

fn write_request(config: &Path, folders: &[PathBuf]) -> io::Result<PathBuf> {
    let inbox = open_inbox(config)?;
    let request = Request {
        folders: folders.iter().map(|folder| folder.clone().into()).collect(),
    };
    let bytes = serde_json::to_vec(&request)?;
    let path = inbox.join(unique(REQUEST));
    // Appears complete or not at all
    let draft = path.with_extension("draft");
    let written = private(OpenOptions::new().create_new(true))
        .open(&draft)
        .and_then(|mut file| io::Write::write_all(&mut file, &bytes))
        .and_then(|()| fs::rename(&draft, &path));
    if let Err(error) = written {
        let _ = fs::remove_file(&draft);
        return Err(error);
    }
    Ok(path)
}

fn is_expired(path: &Path) -> bool {
    let written = fs::symlink_metadata(path).and_then(|found| found.modified());
    // A time in the future only means that the clock was set back
    written.is_ok_and(|written| written.elapsed().is_ok_and(|age| age > EXPIRED))
}

/// The files with requests, oldest first.
fn waiting(inbox: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(inbox).into_iter().flatten().flatten();
    let mut requests: Vec<PathBuf> = entries
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ending| ending == REQUEST) && !is_expired(path))
        .collect();
    requests.sort();
    requests
}

/// The first application of a configuration folder, until it is dropped.
pub struct Instance {
    _lock: File,
    /// `None` when others could write there; then nobody can hand anything over.
    inbox: Option<PathBuf>,
    /// Ends the thread when dropped.
    listening: Option<(Sender<()>, Option<Box<RecommendedWatcher>>)>,
}

impl Instance {
    fn new(lock: File, config: &Path) -> Self {
        let inbox = open_inbox(config).ok();
        // What was left behind by processes that were ended
        let left = inbox.iter().filter_map(|inbox| fs::read_dir(inbox).ok());
        for entry in left.flatten().flatten() {
            if is_expired(&entry.path()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Self {
            _lock: lock,
            inbox,
            listening: None,
        }
    }

    /// Calls back from another thread while there are requests to take. It returns whether to go on.
    pub fn listen(&mut self, arrived: impl Fn() -> bool + Send + 'static) {
        let Some(inbox) = self.inbox.clone() else {
            return;
        };
        let (sender, changes) = channel();
        let reports = sender.clone();
        let config = Config::default()
            .with_event_kinds(EventKindMask::CORE)
            .with_follow_symlinks(false);
        let watcher = RecommendedWatcher::new(
            move |_| {
                let _ = reports.send(());
            },
            config,
        )
        .and_then(|mut watcher| {
            watcher.watch(&inbox, RecursiveMode::NonRecursive)?;
            Ok(Box::new(watcher))
        })
        .ok();
        let watched = watcher.is_some();
        let thread = thread::Builder::new().name("gitxium-instance".into());
        let spawned = thread.spawn(move || {
            loop {
                let pending = !waiting(&inbox).is_empty();
                if pending && !arrived() {
                    return;
                }
                let change = if watched && !pending {
                    changes.recv().map_err(|_| RecvTimeoutError::Disconnected)
                } else {
                    changes.recv_timeout(LOOK_AGAIN)
                };
                if change == Err(RecvTimeoutError::Disconnected) {
                    return;
                }
            }
        });
        if spawned.is_ok() {
            self.listening = Some((sender, watcher));
        }
    }

    pub fn inbox(&self) -> Option<&Path> {
        self.inbox.as_deref()
    }
}

/// Takes all requests, which is the answer the other processes wait for. `None` when there are none, and no folders
/// when somebody just started the application again.
pub fn take(inbox: &Path) -> Option<Vec<PathBuf>> {
    let mut folders = None;
    for request in waiting(inbox) {
        let taken = request.with_extension("taken");
        // Withdrawn, or still in use by a virus scanner, in which case it is tried again
        if fs::rename(&request, &taken).is_err() {
            continue;
        }
        let read = read_request(&taken);
        let _ = fs::remove_file(&taken);
        if let Ok(read) = read {
            folders.get_or_insert_with(Vec::new).extend(read);
        }
    }
    folders
}

fn read_request(path: &Path) -> io::Result<Vec<PathBuf>> {
    let found = fs::symlink_metadata(path)?;
    if !found.is_file() || found.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let request: Request = serde_json::from_slice(&fs::read(path)?)?;
    // Relative ones would mean something else in this process
    let folders = request.folders.into_iter().map(PathBuf::from);
    Ok(folders.filter(|folder| folder.is_absolute()).collect())
}

/// Folders that Finder or the Dock asks to open.
#[cfg(target_os = "macos")]
pub fn folders_of(urls: &[String]) -> Vec<PathBuf> {
    let local = |url: &String| url::Url::parse(url).ok()?.to_file_path().ok();
    urls.iter().filter_map(local).collect()
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command, Stdio};

    use super::*;

    const CONFIG: &str = "GITXIUM_TEST_INSTANCE_CONFIG";
    const ROLE: &str = "GITXIUM_TEST_INSTANCE_ROLE";

    /// Not a test by itself: the other processes of the tests below run it.
    #[test]
    fn helper_process() {
        let (Some(config), Ok(role)) = (std::env::var_os(CONFIG), std::env::var(ROLE)) else {
            return;
        };
        let config = PathBuf::from(config);
        let Start::First(mut instance) = start(&config, &[]) else {
            panic!("somebody else holds the lock");
        };
        let (sender, arrived) = channel();
        if role == "answers" {
            instance.listen(move || sender.send(()).is_ok());
        }
        fs::write(config.join("ready"), "").unwrap();
        loop {
            if role != "answers" {
                thread::sleep(Duration::from_secs(60));
            }
            arrived.recv().unwrap();
            if let Some(folders) = take(instance.inbox().unwrap()) {
                let folders: Vec<_> = folders.iter().map(|folder| folder.to_string_lossy()).collect();
                fs::write(config.join("opened.tmp"), folders.join("\n")).unwrap();
                fs::rename(config.join("opened.tmp"), config.join("opened")).unwrap();
            }
        }
    }

    /// Another process that has the lock of this folder, ended with the test.
    struct Other(Child);

    impl Other {
        fn start(config: &Path, role: &str) -> Self {
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "instance::tests::helper_process", "--nocapture"])
                .env(CONFIG, config)
                .env(ROLE, role)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let other = Self(child);
            until(|| config.join("ready").exists());
            other
        }

        fn kill(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for Other {
        fn drop(&mut self) {
            self.kill();
        }
    }

    fn until(ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready() {
            assert!(Instant::now() < deadline, "nothing happened");
            thread::sleep(LOOK);
        }
    }

    fn requests(config: &Path) -> usize {
        fs::read_dir(config.join(INBOX)).unwrap().count()
    }

    /// Long enough for a machine that is busy with other tests.
    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn a_second_process_hands_its_folders_over() {
        let config = tempfile::tempdir().unwrap();
        let _other = Other::start(config.path(), "answers");
        let folders = [config.path().join("a b; $(rm)"), config.path().join("--help")];
        assert!(matches!(
            start_within(config.path(), &folders, LONG),
            Start::Handed
        ));
        let opened = config.path().join("opened");
        until(|| opened.exists());
        let expected: Vec<_> = folders.iter().map(|folder| folder.to_string_lossy()).collect();
        assert_eq!(fs::read_to_string(&opened).unwrap(), expected.join("\n"));
        assert_eq!(requests(config.path()), 0);
        // Without folders it still has to hear that the application was started again
        fs::remove_file(&opened).unwrap();
        assert!(matches!(start_within(config.path(), &[], LONG), Start::Handed));
        until(|| opened.exists());
        // Another configuration has nothing to do with it
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(matches!(start(elsewhere.path(), &folders), Start::First(_)));
    }

    #[test]
    fn a_crash_does_not_stand_in_the_way() {
        let config = tempfile::tempdir().unwrap();
        let mut other = Other::start(config.path(), "silent");
        other.kill();
        assert!(config.path().join(LOCK).exists());
        assert!(matches!(start(config.path(), &[]), Start::First(_)));
    }

    #[test]
    fn a_process_that_does_not_answer_is_left_alone() {
        let config = tempfile::tempdir().unwrap();
        let _other = Other::start(config.path(), "silent");
        let folders = [config.path().join("repo")];
        let started = start_within(config.path(), &folders, Duration::from_millis(200));
        assert!(matches!(started, Start::Alone));
        // Withdrawn: nobody opens it a second time later
        assert_eq!(requests(config.path()), 0);
    }

    #[test]
    fn a_process_that_ends_while_it_is_asked_is_replaced() {
        let config = tempfile::tempdir().unwrap();
        let mut other = Other::start(config.path(), "silent");
        let dir = config.path().to_owned();
        let asking = thread::spawn(move || matches!(start_within(&dir, &[], LONG), Start::First(_)));
        until(|| requests(config.path()) == 1);
        other.kill();
        assert!(asking.join().unwrap());
        assert_eq!(requests(config.path()), 0);
    }

    #[test]
    fn only_requests_with_absolute_folders_are_followed() {
        let config = tempfile::tempdir().unwrap();
        let inbox = open_inbox(config.path()).unwrap();
        assert_eq!(take(&inbox), None);
        let folder = config.path().join("repo");
        write_request(config.path(), &["relative".into(), folder.clone()]).unwrap();
        fs::write(inbox.join("0-broken.request"), "{").unwrap();
        fs::write(inbox.join("notes.txt"), "not a request").unwrap();
        assert_eq!(take(&inbox), Some(vec![folder]));
        assert_eq!(requests(config.path()), 1);
    }

    #[test]
    fn an_old_request_is_not_opened_at_the_next_start() {
        let config = tempfile::tempdir().unwrap();
        let request = write_request(config.path(), &[config.path().join("repo")]).unwrap();
        let old = SystemTime::now() - EXPIRED * 2;
        let file = OpenOptions::new().write(true).open(&request).unwrap();
        file.set_modified(old).unwrap();
        drop(file);
        assert_eq!(take(&config.path().join(INBOX)), None);
        let Start::First(_instance) = start(config.path(), &[]) else {
            panic!("nobody else is there");
        };
        assert_eq!(requests(config.path()), 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_inbox_is_closed_to_others() {
        use std::os::unix::{ffi::OsStringExt as _, fs::PermissionsExt as _};
        let config = tempfile::tempdir().unwrap();
        let inbox = config.path().join(INBOX);
        fs::create_dir(&inbox).unwrap();
        fs::set_permissions(&inbox, fs::Permissions::from_mode(0o777)).unwrap();
        // Paths need not be Unicode
        let folder = config
            .path()
            .join(PathBuf::from(OsString::from_vec(vec![b'a', 0xff])));
        let request = write_request(config.path(), std::slice::from_ref(&folder)).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&inbox), mode(&request)), (0o700, 0o600));
        assert_eq!(take(&inbox), Some(vec![folder]));
        // A link in its place leads somewhere else
        fs::remove_dir(&inbox).unwrap();
        let target = config.path().join("target");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &inbox).unwrap();
        assert!(open_inbox(config.path()).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn finder_folders_become_paths() {
        let urls = [
            "file:///tmp/a%20b/",
            "https://example.com/x",
            "file://server/share",
            "x",
        ];
        let urls = urls.map(str::to_owned);
        assert_eq!(folders_of(&urls), [PathBuf::from("/tmp/a b/")]);
    }
}
