//! SSH keys of the user: listing, making and testing them. Private keys are never read here, and no file that is
//! already there is ever replaced.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde::Serialize;

use crate::{
    ai::run_process,
    config::home_dir,
    diagnose::{Cause, from_text},
    error::{ErrorCode, GitError, Result, redact},
    runner::Cancel,
};

const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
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
            if let Some(key) = self.describe(&path)? {
                keys.push(key);
            }
        }
        keys.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(keys)
    }

    /// `None` when the file is no public key.
    fn describe(&self, path: &Path) -> Result<Option<SshKey>> {
        let Ok(text) = fs::read_to_string(path) else {
            return Ok(None);
        };
        let Some(public) = text.lines().find(|line| !line.trim().is_empty()) else {
            return Ok(None);
        };
        let mut command = Command::new(&self.keygen);
        command.arg("-l").arg("-f").arg(path);
        let (known, out, _) = self.run(command, GENERATE_TIMEOUT, &Cancel::new())?;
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
            public: public.trim().to_owned(),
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
        self.describe(&public)?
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

    /// Connects to a server the way Git does, without running anything there. An unknown server is only trusted with
    /// `trust_new`, which stores its key.
    pub fn test(&self, address: &str, trust_new: bool, cancel: &Cancel) -> Result<SshTest> {
        let (user, host, port) = destination(address)?;
        let mut command = Command::new(&self.ssh);
        command
            .args(["-T", "-v", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o"])
            .arg(if trust_new {
                "StrictHostKeyChecking=accept-new"
            } else {
                "StrictHostKeyChecking=yes"
            });
        if let Some(port) = &port {
            command.args(["-p", port]);
        }
        command.arg("--").arg(format!("{user}@{host}"));
        command.env("LC_ALL", "C");
        let (_, out, log) = self.run(command, TEST_TIMEOUT, cancel)?;
        let accepted = log.contains("Authenticated to ") || log.contains("Authentication succeeded");
        let host_key = log
            .lines()
            .find_map(|line| line.split_once("Server host key: "))
            .map(|(_, key)| key.trim().to_owned());
        let said: Vec<&str> = log
            .lines()
            .chain(out.lines())
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("debug1:") && !is_noise(line))
            .collect();
        let message = redact(&crate::handover::plain(&said.join("\n")));
        Ok(SshTest {
            host,
            accepted,
            cause: if accepted { None } else { from_text(&message) },
            message,
            host_key,
        })
    }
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
                "#!/bin/sh\nprintf '%s ' \"$@\" > {}/args\n{script}\n",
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
        let run = |script: &str, trust| {
            answering(dir.path(), script)
                .test("git@example.com:a/b.git", trust, &Cancel::new())
                .unwrap()
        };
        // Platforms end the connection with an error even when the key is right
        let good = run(
            "echo 'debug1: Server host key: ssh-ed25519 SHA256:abc' >&2; echo 'Authenticated to example.com ([1.2.3.4]:22) using \"publickey\".' >&2; echo 'Hi me!' >&2; exit 1",
            false,
        );
        assert!(good.accepted && good.cause.is_none());
        assert_eq!(
            (good.message.as_str(), good.host_key.as_deref()),
            ("Hi me!", Some("ssh-ed25519 SHA256:abc"))
        );
        let args = fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains("StrictHostKeyChecking=yes") && args.contains("BatchMode=yes"));
        assert!(args.ends_with("-- git@example.com "), "{args}");

        let refused = run(
            "echo 'git@example.com: Permission denied (publickey).' >&2; exit 255",
            false,
        );
        assert_eq!(
            (refused.accepted, refused.cause),
            (false, Some(Cause::KeyRejected))
        );
        let unknown = run("echo 'Host key verification failed.' >&2; exit 255", false);
        assert_eq!(unknown.cause, Some(Cause::HostKeyUnknown));
        run("exit 0", true);
        let args = fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains("StrictHostKeyChecking=accept-new"));

        let missing = Ssh {
            ssh: dir.path().join("nope"),
            ..at(dir.path())
        };
        let error = missing.test("h", false, &Cancel::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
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
