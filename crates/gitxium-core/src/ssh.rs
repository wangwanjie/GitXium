//! SSH keys of the user: listing, making and testing them. Private keys are never read here, and no file that is
//! already there is ever replaced.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;

use crate::{
    ai::run_process,
    config::home_dir,
    diagnose::{Cause, from_text},
    error::{ErrorCode, GitError, Result, redact},
    runner::Cancel,
};

const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
/// Reading a fingerprint touches one small file and no network.
const DESCRIBE_TIMEOUT: Duration = Duration::from_secs(10);
const TEST_TIMEOUT: Duration = Duration::from_secs(25);
/// A public key is one line; anything longer is something else.
const MAX_PUBLIC: u64 = 64 << 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SshKey {
    /// File name of the private key.
    pub name: String,
    pub public_file: PathBuf,
    /// Such as `ED25519` or `RSA 4096`.
    pub kind: String,
    /// `SHA256:…`, as platforms show it.
    pub fingerprint: String,
    pub comment: String,
    /// The line to paste into the platform's settings.
    pub public: String,
    /// The private key is not there, so it is on another computer or in a hardware token.
    pub private_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SshTest {
    pub host: String,
    /// Login, host and port that were tested, to connect to the very same server again.
    pub address: String,
    /// The server accepted one of the keys.
    pub accepted: bool,
    pub cause: Option<Cause>,
    /// What the server or SSH said.
    pub message: String,
    /// Fingerprint of the server's key, to compare with the one the platform publishes.
    pub host_key: Option<String>,
}

/// The programs and the folder in use. Tests replace all of them.
#[derive(Debug, Clone)]
pub struct Ssh {
    pub dir: PathBuf,
    pub ssh: PathBuf,
    pub keygen: PathBuf,
}

impl Ssh {
    /// The user's own folder and the programs on the path.
    pub fn of_user() -> Result<Self> {
        let home =
            home_dir().ok_or_else(|| GitError::new(ErrorCode::NotFound, "the home folder is not known"))?;
        Ok(Self {
            dir: home.join(".ssh"),
            ssh: "ssh".into(),
            keygen: "ssh-keygen".into(),
        })
    }

    fn run(&self, command: Command, timeout: Duration, cancel: &Cancel) -> Result<(bool, String, String)> {
        run_process(command, "", timeout, cancel).map_err(|error| match error.code {
            ErrorCode::Io => GitError::new(
                ErrorCode::NotFound,
                format!("SSH is not installed: {}", error.message),
            )
            .with_hint("Install OpenSSH. On Windows it is an optional feature of the system."),
            ErrorCode::Cancelled => GitError::new(ErrorCode::Cancelled, "cancelled"),
            _ => GitError::new(ErrorCode::Network, "the connection timed out")
                .with_hint("Check your network and the address of the server."),
        })
    }

    /// Every key pair in the folder, by name.
    pub fn keys(&self) -> Result<Vec<SshKey>> {
        self.keys_within(DESCRIBE_TIMEOUT)
    }

    /// `timeout` is for each file, so that one the program gets stuck on does not hide the others.
    fn keys_within(&self, timeout: Duration) -> Result<Vec<SshKey>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error.into()),
        };
        let mut keys = vec![];
        for entry in entries.flatten() {
            let path = entry.path();
            let small = path
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_PUBLIC);
            if !small || path.extension().is_none_or(|extension| extension != "pub") {
                continue;
            }
            match self.describe(&path, timeout) {
                Ok(Some(key)) => keys.push(key),
                Ok(None) => {}
                // `run` reports a timeout this way
                Err(error) if error.code == ErrorCode::Network => {}
                Err(error) => return Err(error),
            }
        }
        keys.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(keys)
    }

    /// `None` when the file is no public key.
    fn describe(&self, path: &Path, timeout: Duration) -> Result<Option<SshKey>> {
        let Ok(text) = fs::read_to_string(path) else {
            return Ok(None);
        };
        // The OpenSSH that comes with Windows never exits when the file is no public key, so it is not even asked
        let Some(public) = public_line(&text) else {
            return Ok(None);
        };
        let mut command = Command::new(&self.keygen);
        command.arg("-l").arg("-f").arg(path);
        let (known, out, _) = self.run(command, timeout, &Cancel::new())?;
        // `256 SHA256:… comment with spaces (ED25519)`
        let Some((bits, rest)) = out.trim().split_once(' ').filter(|_| known) else {
            return Ok(None);
        };
        let (fingerprint, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        let (comment, kind) = rest.rsplit_once('(').unwrap_or((rest, ""));
        let kind = kind.trim_end_matches(')');
        let comment = Some(comment.trim()).filter(|comment| *comment != "no comment");
        let private = path.with_extension("");
        Ok(Some(SshKey {
            name: private
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            public_file: path.to_owned(),
            kind: if kind == "RSA" {
                format!("RSA {bits}")
            } else {
                kind.to_owned()
            },
            fingerprint: fingerprint.to_owned(),
            comment: comment.unwrap_or_default().to_owned(),
            public: public.to_owned(),
            private_missing: !private.exists(),
        }))
    }

    /// Makes an Ed25519 key. The passphrase may be empty. An existing file of that name is an error.
    pub fn generate(&self, name: &str, comment: &str, passphrase: &str) -> Result<SshKey> {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
        if name.is_empty()
            || !name.chars().all(plain)
            || name.starts_with(['-', '.'])
            || name.ends_with(".pub")
        {
            return Err(GitError::invalid(format!("invalid name for a key: {name:?}"))
                .with_hint("Use letters, digits, dashes and underscores, such as id_ed25519_work."));
        }
        if ["config", "known_hosts", "authorized_keys", "environment", "rc"].contains(&name) {
            return Err(GitError::invalid(format!("SSH uses {name:?} for something else"))
                .with_hint("Choose another name."));
        }
        if comment.contains(|c: char| c.is_control()) || passphrase.contains(['\n', '\r', '\0']) {
            return Err(GitError::invalid("line breaks are not possible here"));
        }
        if !passphrase.is_empty() && passphrase.chars().count() < 5 {
            return Err(GitError::invalid("the passphrase needs at least five characters"));
        }
        if !passphrase.is_empty() && cfg!(windows) {
            return Err(
                GitError::invalid("a passphrase cannot be set from here on Windows")
                    .with_hint("Make the key without one, then run `ssh-keygen -p` in a terminal."),
            );
        }
        let (target, public) = (self.dir.join(name), self.dir.join(format!("{name}.pub")));
        for path in [&target, &public] {
            if path.symlink_metadata().is_ok() {
                return Err(taken(path));
            }
        }
        self.create_dir()?;
        // Made aside and moved into place in a way that cannot replace anything
        let workshop = tempfile::Builder::new()
            .prefix(".gitxium-")
            .tempdir_in(&self.dir)?;
        let draft = workshop.path().join("key");
        let mut command = Command::new(&self.keygen);
        command
            .args(["-q", "-t", "ed25519", "-C", comment])
            .arg("-f")
            .arg(&draft);
        if passphrase.is_empty() {
            command.args(["-N", ""]);
        } else {
            // Arguments are visible to every program, so it is handed over through the prompt
            let helper = workshop.path().join("askpass");
            fs::write(&helper, "#!/bin/sh\nprintf '%s\\n' \"${GITXIUM_PASSPHRASE}\"\n")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
            }
            command
                .env("SSH_ASKPASS", &helper)
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env(
                    "DISPLAY",
                    std::env::var_os("DISPLAY").unwrap_or_else(|| ":0".into()),
                )
                .env("GITXIUM_PASSPHRASE", passphrase);
        }
        let (made, _, error) = self.run(command, GENERATE_TIMEOUT, &Cancel::new())?;
        let draft_public = workshop.path().join("key.pub");
        if !made || !draft.is_file() || !draft_public.is_file() {
            return Err(GitError::new(
                ErrorCode::CommandFailed,
                format!("the key could not be made: {}", error.trim()),
            )
            .with_hint("OpenSSH 8.4 or later is needed for a key with a passphrase."));
        }
        place(&draft, &target)?;
        if let Err(error) = place(&draft_public, &public) {
            // Half a pair is of no use, and this one was made a moment ago
            let _ = fs::remove_file(&target);
            return Err(error);
        }
        self.describe(&public, DESCRIBE_TIMEOUT)?
            .ok_or_else(|| GitError::new(ErrorCode::CommandFailed, "the new key cannot be read"))
    }

    fn create_dir(&self) -> Result<()> {
        if self.dir.is_dir() {
            return Ok(());
        }
        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        Ok(builder.create(&self.dir)?)
    }

    /// Connects to a server the way Git does, without running anything there. An unknown server is
    /// refused; see `trust`.
    pub fn test(&self, address: &str, cancel: &Cancel) -> Result<SshTest> {
        self.connect(address, &["StrictHostKeyChecking=yes".to_owned()], cancel)
    }

    /// Stores the key of a server that was tested, then tests it again. The server has to show the very key the user
    /// compared; with any other key nothing is stored.
    pub fn trust(&self, seen: &SshTest, cancel: &Cancel) -> Result<SshTest> {
        let agreed = seen.host_key.as_deref().and_then(fingerprint).ok_or_else(|| {
            GitError::invalid("the key of the server is not known").with_hint("Test it again.")
        })?;
        // SSH writes the key aside, in the form its own settings ask for. Nobody signs in before it was compared
        let aside = tempfile::tempdir()?;
        let fresh = aside.path().join("known_hosts");
        let options = [
            "StrictHostKeyChecking=accept-new".to_owned(),
            format!("UserKnownHostsFile=\"{}\"", fresh.display()),
            format!("GlobalKnownHostsFile=\"{}\"", aside.path().join("none").display()),
            "UpdateHostKeys=no".to_owned(),
            // A connection that is open already would show no key
            "ControlPath=none".to_owned(),
            "PreferredAuthentications=none".to_owned(),
        ];
        let found = self.connect(&seen.address, &options, cancel)?;
        if found.host_key.is_none() {
            // It was not reached at all; the message says why
            return Ok(found);
        }
        let entry = fs::read_to_string(&fresh).unwrap_or_default();
        let mut command = Command::new(&self.keygen);
        command.arg("-l").arg("-f").arg(&fresh);
        let (_, listed, _) = self.run(command, GENERATE_TIMEOUT, cancel)?;
        let mut keys = listed.lines().map(fingerprint).peekable();
        if entry.trim().is_empty() || keys.peek().is_none() || !keys.all(|key| key == Some(agreed)) {
            return Err(GitError::new(
                ErrorCode::StalePlan,
                format!("{} shows another key than the one you compared", seen.host),
            )
            .with_hint(
                "Nothing was stored. Test the connection again and compare the key; this can be an attack.",
            ));
        }
        self.remember(&seen.address, &entry, cancel)?;
        self.test(&seen.address, cancel)
    }

    /// Adds lines to the file SSH itself would add them to.
    fn remember(&self, address: &str, entry: &str, cancel: &Cancel) -> Result<()> {
        let (mut command, target) = self.command(address)?;
        command.arg("-G").arg("--").arg(target);
        let (_, settings, _) = self.run(command, TEST_TIMEOUT, cancel)?;
        let file = self.known_hosts(&settings);
        if file.starts_with(&self.dir) {
            self.create_dir()?;
        }
        let ends_open = match fs::read(&file) {
            Ok(data) => data.last().is_some_and(|byte| *byte != b'\n'),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        let mut options = fs::OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let gap = if ends_open { "\n" } else { "" };
        // In one piece, because other programs may add to it as well
        std::io::Write::write_all(
            &mut options.open(file)?,
            format!("{gap}{}\n", entry.trim_end()).as_bytes(),
        )?;
        Ok(())
    }

    /// The first file for known servers in the output of `ssh -G`.
    fn known_hosts(&self, settings: &str) -> PathBuf {
        let usual = self.dir.join("known_hosts");
        let files = settings
            .lines()
            .find_map(|line| line.strip_prefix("userknownhostsfile "))
            .unwrap_or_default();
        // Names are not quoted there, so a home folder with a space in it has to be recognized as a whole
        if files.starts_with(&*usual.to_string_lossy()) {
            return usual;
        }
        match files.split_whitespace().next() {
            None => usual,
            Some(first) => match (first.strip_prefix("~/"), self.dir.parent()) {
                (Some(rest), Some(home)) => home.join(rest),
                _ => first.into(),
            },
        }
    }

    /// The program with the port, and the destination that has to follow last.
    fn command(&self, address: &str) -> Result<(Command, String)> {
        let (user, host, port) = destination(address)?;
        let mut command = Command::new(&self.ssh);
        if let Some(port) = &port {
            command.args(["-p", port]);
        }
        command.env("LC_ALL", "C");
        Ok((command, format!("{user}@{host}")))
    }

    fn connect(&self, address: &str, options: &[String], cancel: &Cancel) -> Result<SshTest> {
        let (user, host, port) = destination(address)?;
        let (mut command, target) = self.command(address)?;
        // The log of this very connection. A jump host in between is a process of its own that writes to the error
        // output, so neither its key nor its login can be taken for those of the server
        let aside = tempfile::tempdir()?;
        let log = aside.path().join("log");
        command
            .args(["-T", "-v", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15"])
            .args(["-o", "FingerprintHash=sha256"])
            .arg("-E")
            .arg(&log);
        for option in options {
            command.args(["-o", option]);
        }
        command.arg("--").arg(target);
        let (_, out, errors) = self.run(command, TEST_TIMEOUT, cancel)?;
        let log = String::from_utf8_lossy(&fs::read(&log).unwrap_or_default()).into_owned();
        let accepted = log.contains("Authenticated to ") || log.contains("Authentication succeeded");
        let host_key = log
            .lines()
            .find_map(|line| line.split_once("Server host key: "))
            .map(|(_, key)| key.trim().to_owned());
        let said: Vec<&str> = log
            .lines()
            .chain(errors.lines())
            .chain(out.lines())
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("debug1:") && !is_noise(line))
            .collect();
        let message = redact(&crate::handover::plain(&said.join("\n")));
        Ok(SshTest {
            address: match port {
                Some(port) => format!("ssh://{user}@{host}:{port}"),
                None => format!("{user}@{host}"),
            },
            host,
            accepted,
            cause: if accepted { None } else { from_text(&message) },
            message,
            host_key,
        })
    }
}

/// The line `type base64 comment` of a public key file. `None` when the first line that counts is anything else, or
/// when the type does not match the one inside the data.
fn public_line(text: &str) -> Option<&str> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))?;
    let mut words = line.split_whitespace();
    let (kind, data) = (words.next()?, words.next()?);
    let data = STANDARD.decode(data).ok()?;
    // The data starts with the type once more, after its length in four bytes; the key itself follows
    let (length, rest) = data.split_first_chunk::<4>()?;
    let length = usize::try_from(u32::from_be_bytes(*length)).ok()?;
    let (inner, key) = rest.split_at_checked(length)?;
    (inner == kind.as_bytes() && !key.is_empty()).then_some(line)
}

/// The `SHA256:…` in `ssh-ed25519 SHA256:…` or `256 SHA256:… host (ED25519)`.
fn fingerprint(key: &str) -> Option<&str> {
    key.split_whitespace().find(|word| word.starts_with("SHA256:"))
}

fn is_noise(line: &str) -> bool {
    [
        "OpenSSH_",
        "Transferred: ",
        "Bytes per second: ",
        "Authenticated to ",
    ]
    .iter()
    .any(|start| line.starts_with(start))
}

fn taken(path: &Path) -> GitError {
    GitError::new(
        ErrorCode::AlreadyExists,
        format!("{} already exists", path.display()),
    )
    .with_hint("Choose another name. Existing keys are never replaced.")
}

/// Unlike a rename, a new link fails when the name is taken.
fn place(from: &Path, to: &Path) -> Result<()> {
    fs::hard_link(from, to).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => taken(to),
        _ => error.into(),
    })
}

/// User, host and port of `git@host`, `host`, `ssh://git@host:22/…` or `git@host:path`.
fn destination(address: &str) -> Result<(String, String, Option<String>)> {
    let invalid = || {
        GitError::invalid(format!("not an SSH address: {:?}", redact(address)))
            .with_hint("Use an address such as git@github.com.")
    };
    let text = address.trim();
    let (text, port) = match text.strip_prefix("ssh://") {
        Some(rest) => {
            let rest = rest.split('/').next().unwrap_or_default();
            match rest.rsplit_once(':') {
                Some((host, port)) => (host, Some(port.to_owned())),
                None => (rest, None),
            }
        }
        None if text.contains("://") => return Err(invalid()),
        None => (text.split(':').next().unwrap_or_default(), None),
    };
    let (user, host) = text.split_once('@').unwrap_or(("git", text));
    let plain = |text: &str| {
        !text.is_empty()
            && !text.starts_with('-')
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    };
    if !plain(user) || !plain(host) || port.as_ref().is_some_and(|port| port.parse::<u16>().is_err()) {
        return Err(invalid());
    }
    Ok((user.to_owned(), host.to_owned(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(dir: &Path) -> Ssh {
        Ssh {
            dir: dir.join("ssh"),
            ssh: "ssh".into(),
            keygen: "ssh-keygen".into(),
        }
    }

    #[test]
    fn keys_are_made_listed_and_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = at(dir.path());
        assert!(ssh.keys().unwrap().is_empty());
        let made = ssh.generate("id_work", "me at work", "").unwrap();
        assert_eq!((made.name.as_str(), made.kind.as_str()), ("id_work", "ED25519"));
        assert_eq!(made.comment, "me at work");
        assert!(made.fingerprint.starts_with("SHA256:") && made.public.starts_with("ssh-ed25519 "));
        assert!(!made.private_missing);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&ssh.dir), mode(&ssh.dir.join("id_work"))), (0o700, 0o600));
        }
        let before = fs::read(ssh.dir.join("id_work")).unwrap();
        assert_eq!(
            ssh.generate("id_work", "", "").unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        // Even half a pair counts
        fs::write(ssh.dir.join("lonely.pub"), "x").unwrap();
        assert_eq!(
            ssh.generate("lonely", "", "").unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        assert_eq!(fs::read(ssh.dir.join("id_work")).unwrap(), before);
        // What is no key is left out, and nothing is left behind
        assert_eq!(ssh.keys().unwrap(), [made]);
        assert_eq!(fs::read_dir(&ssh.dir).unwrap().count(), 3);
        for bad in ["", "../x", "a b", "-f", ".x", "config", "x.pub"] {
            assert_eq!(
                ssh.generate(bad, "", "").unwrap_err().code,
                ErrorCode::InvalidArgument,
                "{bad}"
            );
        }
    }

    #[test]
    fn damaged_files_are_skipped_without_asking_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = at(dir.path());
        let good = ssh.generate("good", "me at work", "").unwrap();
        let data = good.public.split(' ').nth(1).unwrap();
        let only_type = STANDARD.encode(b"\0\0\0\x0bssh-ed25519");
        let too_long = STANDARD.encode(b"\xff\xff\xff\xffssh-ed25519");
        let damaged = [
            String::new(),
            "\n \n".to_owned(),
            "# only a remark\n".to_owned(),
            "x".to_owned(),
            "ssh-ed25519".to_owned(),
            "ssh-ed25519 not*base64 me".to_owned(),
            "ssh-ed25519 AAAA me".to_owned(),
            format!("ssh-ed25519 {only_type} me"),
            format!("ssh-ed25519 {too_long} me"),
            format!("ssh-rsa {data} me"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n".to_owned(),
        ];
        for text in &damaged {
            assert_eq!(public_line(text), None, "{text:?}");
        }
        // Remarks, blank lines, Windows line ends and a missing comment are all fine
        assert_eq!(
            public_line(&format!("# work\r\n\r\n{}\r\n", good.public)),
            Some(good.public.as_str())
        );
        let bare = format!("ssh-ed25519 {data}");
        assert_eq!(public_line(&bare), Some(bare.as_str()));

        fs::remove_file(&good.public_file).unwrap();
        for (index, text) in damaged.iter().enumerate() {
            fs::write(ssh.dir.join(format!("damaged{index}.pub")), text).unwrap();
        }
        fs::write(ssh.dir.join("binary.pub"), [0xff, 0xfe, 0x00]).unwrap();
        // Starting this program would be an error
        let without_program = Ssh {
            keygen: dir.path().join("nope"),
            ..ssh.clone()
        };
        assert!(without_program.keys().unwrap().is_empty());
        fs::write(&good.public_file, &good.public).unwrap();
        assert_eq!(ssh.keys().unwrap(), [good]);
        assert_eq!(without_program.keys().unwrap_err().code, ErrorCode::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_program_gets_stuck_on_hides_no_other_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ssh = at(dir.path());
        let first = ssh.generate("a_first", "", "").unwrap();
        let last = ssh.generate("z_last", "", "").unwrap();
        fs::write(ssh.dir.join("stuck.pub"), &first.public).unwrap();
        let keygen = dir.path().join("fake-keygen");
        fs::write(
            &keygen,
            "#!/bin/sh\ncase \"$3\" in */stuck.pub) exec sleep 60;; esac\nexec ssh-keygen \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&keygen, fs::Permissions::from_mode(0o755)).unwrap();
        let ssh = Ssh { keygen, ..ssh };
        let started = std::time::Instant::now();
        assert_eq!(ssh.keys_within(Duration::from_secs(3)).unwrap(), [first, last]);
        assert!(
            started.elapsed() >= Duration::from_secs(3),
            "the program was not stuck"
        );
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[cfg(unix)]
    #[test]
    fn a_passphrase_protects_the_key_and_is_no_argument() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = at(dir.path());
        ssh.generate("locked", "", "it's \"$HOME\" x").unwrap();
        let opens = |passphrase: &str| {
            Command::new("ssh-keygen")
                .args(["-y", "-P", passphrase, "-f"])
                .arg(ssh.dir.join("locked"))
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(opens("it's \"$HOME\" x"));
        assert!(!opens(""));
        assert!(ssh.generate("short", "", "abc").is_err());
    }

    #[cfg(unix)]
    fn answering(dir: &Path, script: &str) -> Ssh {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-ssh");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '%s ' \"$@\" > {0}/args\nprintf '%s ' \"$@\" >> {0}/all\n\
for arg; do case \"${{previous}}\" in -E) log=\"${{arg}}\";; esac; case \"${{arg}}\" in \
UserKnownHostsFile=*) known=$(printf %s \"${{arg#*=}}\" | tr -d '\"');; esac; previous=\"${{arg}}\"; done\n\
exec 3>&2; [ -z \"${{log}}\" ] || exec 2>>\"${{log}}\"\n{script}\n",
                dir.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        Ssh { ssh: path, ..at(dir) }
    }

    #[cfg(unix)]
    #[test]
    fn connections_are_tested_without_trusting_strangers() {
        let dir = tempfile::tempdir().unwrap();
        let run = |script: &str| {
            answering(dir.path(), script)
                .test("git@example.com:a/b.git", &Cancel::new())
                .unwrap()
        };
        // Platforms end the connection with an error even when the key is right
        let good = run(
            "echo 'debug1: Server host key: ssh-ed25519 SHA256:abc' >&2; echo 'Authenticated to example.com ([1.2.3.4]:22) using \"publickey\".' >&2; echo 'Hi me!' >&2; exit 1",
        );
        assert!(good.accepted && good.cause.is_none());
        assert_eq!(
            (good.message.as_str(), good.host_key.as_deref()),
            ("Hi me!", Some("ssh-ed25519 SHA256:abc"))
        );
        let args = fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains("StrictHostKeyChecking=yes") && args.contains("BatchMode=yes"));
        assert!(args.ends_with("-- git@example.com "), "{args}");

        let refused = run("echo 'git@example.com: Permission denied (publickey).' >&2; exit 255");
        assert_eq!(
            (refused.accepted, refused.cause),
            (false, Some(Cause::KeyRejected))
        );
        let unknown = run("echo 'Host key verification failed.' >&2; exit 255");
        assert_eq!(unknown.cause, Some(Cause::HostKeyUnknown));

        let missing = Ssh {
            ssh: dir.path().join("nope"),
            ..at(dir.path())
        };
        let error = missing.test("h", &Cancel::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    /// A server that shows this public key, and what `ssh -v` says about it.
    #[cfg(unix)]
    fn showing(key: &SshKey) -> String {
        format!(
            "echo 'debug1: Server host key: ssh-ed25519 {}' >&2\n\
if [ -n \"${{known}}\" ]; then echo '[example.com]:2222 {}' > \"${{known}}\"; fi\n\
echo 'Host key verification failed.' >&2; exit 255",
            key.fingerprint, key.public
        )
    }

    #[cfg(unix)]
    #[test]
    fn only_the_key_and_the_server_that_were_shown_are_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = at(dir.path());
        let shown = ssh.generate("server", "", "").unwrap();
        let other = ssh.generate("other", "", "").unwrap();
        let known = ssh.dir.join("known_hosts");
        fs::write(&known, "older ssh-ed25519 AAAA").unwrap();

        let seen = answering(dir.path(), &showing(&shown))
            .test("ssh://me@example.com:2222/a/b", &Cancel::new())
            .unwrap();
        assert_eq!(seen.address, "ssh://me@example.com:2222");
        assert_eq!(seen.cause, Some(Cause::HostKeyUnknown));
        assert!(!fs::read_to_string(&known).unwrap().contains("example.com"));

        // Somebody else answers by now
        let error = answering(dir.path(), &showing(&other))
            .trust(&seen, &Cancel::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        assert_eq!(fs::read_to_string(&known).unwrap(), "older ssh-ed25519 AAAA");

        fs::remove_file(dir.path().join("all")).unwrap();
        answering(dir.path(), &showing(&shown))
            .trust(&seen, &Cancel::new())
            .unwrap();
        assert_eq!(
            fs::read_to_string(&known).unwrap(),
            format!("older ssh-ed25519 AAAA\n[example.com]:2222 {}\n", shown.public)
        );
        // Every connection went to the same login, host and port
        let calls = fs::read_to_string(dir.path().join("all")).unwrap();
        assert_eq!(calls.matches("-- me@example.com ").count(), 3, "{calls}");
        assert_eq!(calls.matches("-p 2222 ").count(), 3, "{calls}");

        // Without a key there is nothing that could have been compared
        let blind = SshTest {
            host_key: None,
            ..seen
        };
        assert!(ssh.trust(&blind, &Cancel::new()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_jump_host_is_not_taken_for_the_server() {
        let dir = tempfile::tempdir().unwrap();
        // The jump host is another process and writes to the error output
        let run = |script: &str| {
            answering(dir.path(), script)
                .test("git@example.com", &Cancel::new())
                .unwrap()
        };
        let jump = "echo 'debug1: Server host key: ssh-ed25519 SHA256:jump' >&3; ";
        let behind = run(&format!(
            "{jump} echo 'Authenticated to jump ([1.2.3.4]:22).' >&3; \
echo 'debug1: Server host key: ssh-ed25519 SHA256:target' >&2; echo 'Host key verification failed.' >&2; exit 255"
        ));
        assert_eq!(behind.host_key.as_deref(), Some("ssh-ed25519 SHA256:target"));
        assert!(!behind.accepted);
        let stuck = run(&format!(
            "{jump} echo 'Host key verification failed.' >&3; exit 255"
        ));
        assert_eq!((stuck.cause, stuck.host_key), (Some(Cause::HostKeyUnknown), None));
    }

    #[test]
    fn the_file_for_known_servers_follows_the_settings() {
        let ssh = at(Path::new("/home/a b"));
        let usual = ssh.dir.join("known_hosts");
        let first = |settings: &str| ssh.known_hosts(settings);
        assert_eq!(first(""), usual);
        assert_eq!(
            first(&format!(
                "port 22\nuserknownhostsfile {0} {0}2\n",
                usual.display()
            )),
            usual
        );
        assert_eq!(first("userknownhostsfile /x/hosts /y"), Path::new("/x/hosts"));
        assert_eq!(first("userknownhostsfile ~/k"), Path::new("/home/a b/k"));
    }

    #[test]
    fn destinations() {
        let is = |user: &str, host: &str, port: Option<&str>| {
            (user.to_owned(), host.to_owned(), port.map(str::to_owned))
        };
        assert_eq!(destination("github.com").unwrap(), is("git", "github.com", None));
        assert_eq!(
            destination("ssh://me@h:2222/a/b").unwrap(),
            is("me", "h", Some("2222"))
        );
        for bad in [
            "",
            "-oProxyCommand=x",
            "git@-x",
            "https://h/a",
            "ssh://h:x/a",
            "a b",
        ] {
            assert!(destination(bad).is_err(), "{bad}");
        }
    }
}
