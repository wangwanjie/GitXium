//! One running application per configuration folder. A second start hands the folders and links it was given to the first one
//! and ends.
//!
//! The first one holds a lock on a file in the configuration folder, which the system lets go of however the process
//! ends. Requests are files in a folder next to it that only the user can enter: written by the second process, taken
//! by the first one. Moving a file is one step, so a request is either taken or withdrawn, never both. There is
//! nothing to connect to, and a request holds nothing but folders and `gitxium://` links to open, or changes to the
//! list of repositories.
//!
//! Whoever holds the lock also owns the settings. The command line changes the list of repositories itself while nobody
//! else does, and otherwise asks the running application, which would overwrite the file with what it knows.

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

use crate::{
    ErrorCode, GitError, Result,
    library::{Edit, Shelf},
};

const LOCK: &str = "instance.lock";
const INBOX: &str = "inbox";
const REQUEST: &str = "request";
/// Changes to the list of repositories. Named differently, so that an application that does not know them leaves them
/// alone instead of taking them for an empty request.
const ARRANGE: &str = "arrange";
const REPLY: &str = "reply";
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

/// What was asked for on the command line or by the system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub folders: Vec<PathBuf>,
    pub links: Vec<String>,
    /// Somebody wants the application to show itself, even without anything to open.
    pub shows: bool,
    pub arrangements: Vec<Arrangement>,
}

/// Changes to the list of repositories that another process asks for and waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrangement {
    pub edits: Vec<Edit>,
    reply: PathBuf,
}

/// What became of them.
#[derive(Serialize, Deserialize)]
enum Reply {
    Done(Shelf),
    Failed {
        code: ErrorCode,
        message: String,
        hint: Option<String>,
    },
}

impl Arrangement {
    /// Tells the other process, once the settings are saved.
    pub fn answer(self, result: Result<Shelf>) {
        let reply = match result {
            Ok(shelf) => Reply::Done(shelf),
            Err(error) => Reply::Failed {
                code: error.code,
                message: error.message,
                hint: error.hint,
            },
        };
        // Nobody can be told that telling failed; the other process then says that it does not know
        if let Ok(bytes) = serde_json::to_vec(&reply) {
            let _ = write_private(&self.reply, &bytes);
        }
    }
}

fn unanswered(message: &str, hint: &str) -> GitError {
    GitError::new(ErrorCode::Locked, message).with_hint(hint)
}

/// Changes the list of repositories, in the running application or in its settings, and returns the new one.
pub fn arrange(config: &Path, edits: &[Edit]) -> Result<Shelf> {
    arrange_within(config, edits, PATIENCE)
}

fn arrange_within(config: &Path, edits: &[Edit], patience: Duration) -> Result<Shelf> {
    let lock = open_lock(config)?;
    let try_here = || match lock.try_lock() {
        Ok(()) => {
            let changed = Shelf::change_file(config, edits);
            let _ = lock.unlock();
            Some(changed)
        }
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(error)) => Some(Err(error.into())),
    };
    if let Some(changed) = try_here() {
        return changed;
    }
    let bytes = serde_json::to_vec(edits).map_err(io::Error::from)?;
    let request = open_inbox(config)?.join(unique(ARRANGE));
    write_private(&request, &bytes)?;
    let reply = request.with_extension(REPLY);
    let withdraw = || fs::remove_file(&request).is_ok();
    let mut deadline = Instant::now() + patience;
    let mut is_taken = false;
    loop {
        if let Some(answer) = read_reply(&reply) {
            return answer;
        }
        if !is_taken && matches!(request.try_exists(), Ok(false)) {
            is_taken = true;
            deadline = Instant::now() + patience;
        }
        // The other one ended without looking at it. Another command only holds the lock for a moment
        if !is_taken && lock.try_lock().is_ok() {
            let _ = lock.unlock();
            if withdraw()
                && let Some(changed) = try_here()
            {
                return changed;
            }
        }
        if Instant::now() >= deadline {
            if !is_taken && withdraw() {
                return Err(unanswered(
                    "the running GitXium does not take changes to its list of repositories",
                    "Nothing was changed. Restart GitXium, which may be an older version, or quit it, then try again.",
                ));
            }
            return Err(GitError::new(
                ErrorCode::OutcomeUnknown,
                "the running GitXium took the change but did not answer",
            )
            .with_hint("List the repositories to see whether it was made."));
        }
        thread::sleep(LOOK);
    }
}

fn read_reply(path: &Path) -> Option<Result<Shelf>> {
    let bytes = fs::read(path).ok()?;
    let _ = fs::remove_file(path);
    Some(match serde_json::from_slice(&bytes) {
        Ok(Reply::Done(shelf)) => Ok(shelf),
        Ok(Reply::Failed { code, message, hint }) => Err(GitError {
            hint,
            ..GitError::new(code, message)
        }),
        Err(error) => Err(io::Error::from(error).into()),
    })
}

impl Request {
    /// Sorts out addresses. File managers hand over folders as addresses, too; anything else is ignored.
    pub fn add(&mut self, text: &str) {
        if crate::link::is_link(text) {
            self.links.push(text.to_owned());
        } else if let Some(folder) = url::Url::parse(text).ok().and_then(|url| url.to_file_path().ok()) {
            self.folders.push(folder);
        }
    }
}

/// A request as it is written down.
#[derive(Serialize, Deserialize)]
struct Message {
    // Not every path is Unicode
    folders: Vec<OsString>,
    #[serde(default)]
    links: Vec<String>,
}

/// Decides what this process is. Called before anything of the application exists.
pub fn start(config: &Path, request: &Request) -> Start {
    start_within(config, request, PATIENCE)
}

fn start_within(config: &Path, request: &Request, patience: Duration) -> Start {
    let Ok(lock) = open_lock(config) else {
        return Start::Alone;
    };
    match lock.try_lock() {
        Ok(()) => Start::First(Instance::new(lock, config)),
        // No locks on this file system
        Err(TryLockError::Error(_)) => Start::Alone,
        Err(TryLockError::WouldBlock) => match write_request(config, request) {
            Ok(file) => wait(lock, config, &file, patience),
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

fn write_request(config: &Path, request: &Request) -> io::Result<PathBuf> {
    let inbox = open_inbox(config)?;
    let message = Message {
        folders: request
            .folders
            .iter()
            .map(|folder| folder.clone().into())
            .collect(),
        links: request.links.clone(),
    };
    let bytes = serde_json::to_vec(&message)?;
    let path = inbox.join(unique(REQUEST));
    write_private(&path, &bytes)?;
    Ok(path)
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // Appears complete or not at all
    let draft = path.with_extension("draft");
    let written = private(OpenOptions::new().create_new(true))
        .open(&draft)
        .and_then(|mut file| io::Write::write_all(&mut file, bytes))
        .and_then(|()| fs::rename(&draft, path));
    if let Err(error) = written {
        let _ = fs::remove_file(&draft);
        return Err(error);
    }
    Ok(())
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
        .filter(|path| {
            path.extension()
                .is_some_and(|ending| ending == REQUEST || ending == ARRANGE)
                && !is_expired(path)
        })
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

/// Takes all requests, which is the answer the other processes wait for. `None` when there are none, and an empty one
/// when somebody just started the application again.
pub fn take(inbox: &Path) -> Option<Request> {
    let mut all = None;
    for request in waiting(inbox) {
        let taken = request.with_extension("taken");
        // Withdrawn, or still in use by a virus scanner, in which case it is tried again
        if fs::rename(&request, &taken).is_err() {
            continue;
        }
        let is_arrangement = request.extension().is_some_and(|ending| ending == ARRANGE);
        if is_arrangement {
            let edits = read_bounded(&taken).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?));
            let _ = fs::remove_file(&taken);
            let arrangement = |edits| Arrangement {
                edits,
                reply: request.with_extension(REPLY),
            };
            match edits {
                Ok(edits) => {
                    let all = all.get_or_insert_with(Request::default);
                    all.arrangements.push(arrangement(edits));
                }
                Err(error) => arrangement(vec![]).answer(Err(error.into())),
            }
            continue;
        }
        let read = read_request(&taken);
        let _ = fs::remove_file(&taken);
        if let Ok(read) = read {
            let all = all.get_or_insert_with(Request::default);
            all.shows = true;
            all.folders.extend(read.folders);
            all.links.extend(read.links);
        }
    }
    all
}

fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let found = fs::symlink_metadata(path)?;
    if !found.is_file() || found.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    fs::read(path)
}

fn read_request(path: &Path) -> io::Result<Request> {
    let message: Message = serde_json::from_slice(&read_bounded(path)?)?;
    let mut request = Request {
        // Relative ones would mean something else in this process
        folders: message
            .folders
            .into_iter()
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .collect(),
        links: message.links,
        ..Request::default()
    };
    request.links.retain(|link| crate::link::is_link(link));
    Ok(request)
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
        let Start::First(mut instance) = start(&config, &Request::default()) else {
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
            if let Some(request) = take(instance.inbox().unwrap()) {
                let folders: Vec<_> = request
                    .folders
                    .iter()
                    .map(|folder| folder.to_string_lossy())
                    .collect();
                let links = request.links.iter().map(|link| link.as_str().into());
                let opened: Vec<_> = folders.into_iter().chain(links).collect();
                fs::write(config.join("opened.tmp"), opened.join("\n")).unwrap();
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

    fn folders(folders: &[PathBuf]) -> Request {
        Request {
            folders: folders.to_vec(),
            shows: true,
            ..Request::default()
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
        let given = [config.path().join("a b; $(rm)"), config.path().join("--help")];
        let mut request = folders(&given);
        request.links.push("gitxium://open?path=/a".into());
        assert!(matches!(
            start_within(config.path(), &request, LONG),
            Start::Handed
        ));
        let opened = config.path().join("opened");
        until(|| opened.exists());
        let mut expected: Vec<_> = given.iter().map(|folder| folder.to_string_lossy()).collect();
        expected.push(request.links[0].as_str().into());
        assert_eq!(fs::read_to_string(&opened).unwrap(), expected.join("\n"));
        assert_eq!(requests(config.path()), 0);
        // Without folders it still has to hear that the application was started again
        fs::remove_file(&opened).unwrap();
        assert!(matches!(
            start_within(config.path(), &Request::default(), LONG),
            Start::Handed
        ));
        until(|| opened.exists());
        // Another configuration has nothing to do with it
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(matches!(start(elsewhere.path(), &request), Start::First(_)));
    }

    #[test]
    fn a_crash_does_not_stand_in_the_way() {
        let config = tempfile::tempdir().unwrap();
        let mut other = Other::start(config.path(), "silent");
        other.kill();
        assert!(config.path().join(LOCK).exists());
        assert!(matches!(
            start(config.path(), &Request::default()),
            Start::First(_)
        ));
    }

    #[test]
    fn a_process_that_does_not_answer_is_left_alone() {
        let config = tempfile::tempdir().unwrap();
        let _other = Other::start(config.path(), "silent");
        let request = folders(&[config.path().join("repo")]);
        let started = start_within(config.path(), &request, Duration::from_millis(200));
        assert!(matches!(started, Start::Alone));
        // Withdrawn: nobody opens it a second time later
        assert_eq!(requests(config.path()), 0);
    }

    #[test]
    fn a_process_that_ends_while_it_is_asked_is_replaced() {
        let config = tempfile::tempdir().unwrap();
        let mut other = Other::start(config.path(), "silent");
        let dir = config.path().to_owned();
        let asking =
            thread::spawn(move || matches!(start_within(&dir, &Request::default(), LONG), Start::First(_)));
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
        write_request(config.path(), &folders(&["relative".into(), folder.clone()])).unwrap();
        fs::write(inbox.join("0-broken.request"), "{").unwrap();
        fs::write(inbox.join("notes.txt"), "not a request").unwrap();
        assert_eq!(take(&inbox), Some(folders(&[folder])));
        assert_eq!(requests(config.path()), 1);
    }

    fn group(name: &str) -> Edit {
        Edit::CreateGroup {
            name: name.into(),
            before: None,
        }
    }

    #[test]
    fn the_list_is_changed_here_or_by_the_running_application() {
        let config = tempfile::tempdir().unwrap();
        let dir = config.path().to_owned();
        assert_eq!(arrange(&dir, &[group("a")]).unwrap().library.groups.len(), 1);
        let Start::First(mut instance) = start(&dir, &Request::default()) else {
            panic!("nobody else is there");
        };
        let (sender, arrived) = channel();
        instance.listen(move || sender.send(()).is_ok());
        let inbox = instance.inbox().unwrap().to_owned();
        let ask = |edits: Vec<Edit>| {
            let dir = dir.clone();
            thread::spawn(move || arrange(&dir, &edits))
        };
        let next = || loop {
            arrived.recv_timeout(Duration::from_secs(60)).unwrap();
            if let Some(request) = take(&inbox) {
                return request;
            }
        };
        let asking = ask(vec![group("b")]);
        let mut request = next();
        // Nothing to show for this
        assert!(!request.shows);
        let arrangement = request.arrangements.pop().unwrap();
        assert_eq!(arrangement.edits, [group("b")]);
        let mut known = Shelf::read(&dir).unwrap();
        known.apply(&arrangement.edits).unwrap();
        arrangement.answer(Ok(known.clone()));
        assert_eq!(asking.join().unwrap().unwrap(), known);
        // The file belongs to the application, which has not written it here
        assert_eq!(Shelf::read(&dir).unwrap().library.groups.len(), 1);

        let asking = ask(vec![group("a")]);
        let arrangement = next().arrangements.pop().unwrap();
        arrangement.answer(known.apply(&[group("a")]).map(|()| known));
        assert_eq!(asking.join().unwrap().unwrap_err().code, ErrorCode::AlreadyExists);
        assert_eq!(fs::read_dir(&inbox).unwrap().count(), 0);
    }

    #[test]
    fn a_change_nobody_takes_is_withdrawn() {
        let config = tempfile::tempdir().unwrap();
        // An older version leaves it alone
        let mut other = Other::start(config.path(), "silent");
        let short = Duration::from_millis(100);
        let error = arrange_within(config.path(), &[group("a")], short).unwrap_err();
        assert_eq!(error.code, ErrorCode::Locked);
        assert_eq!(fs::read_dir(config.path().join(INBOX)).unwrap().count(), 0);
        // One that ends in the meantime leaves the file to this process
        let dir = config.path().to_owned();
        let asking = thread::spawn(move || arrange_within(&dir, &[group("a")], Duration::from_secs(60)));
        until(|| fs::read_dir(config.path().join(INBOX)).unwrap().count() == 1);
        other.kill();
        assert_eq!(asking.join().unwrap().unwrap().library.groups.len(), 1);
    }

    #[test]
    fn an_old_request_is_not_opened_at_the_next_start() {
        let config = tempfile::tempdir().unwrap();
        let request = write_request(config.path(), &folders(&[config.path().join("repo")])).unwrap();
        let old = SystemTime::now() - EXPIRED * 2;
        let file = OpenOptions::new().write(true).open(&request).unwrap();
        file.set_modified(old).unwrap();
        drop(file);
        assert_eq!(take(&config.path().join(INBOX)), None);
        let Start::First(_instance) = start(config.path(), &Request::default()) else {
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
        let request = write_request(config.path(), &folders(std::slice::from_ref(&folder))).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&inbox), mode(&request)), (0o700, 0o600));
        assert_eq!(take(&inbox), Some(folders(&[folder])));
        // A link in its place leads somewhere else
        fs::remove_dir(&inbox).unwrap();
        let target = config.path().join("target");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &inbox).unwrap();
        assert!(open_inbox(config.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn folders_and_links_are_told_apart() {
        let mut request = Request::default();
        for text in [
            "file:///tmp/a%20b/",
            "gitxium://open?path=/a",
            "https://example.com/x",
            "file://server/share",
            "--flag",
        ] {
            request.add(text);
        }
        assert_eq!(request.folders, [PathBuf::from("/tmp/a b/")]);
        assert_eq!(request.links, ["gitxium://open?path=/a"]);
    }
}
