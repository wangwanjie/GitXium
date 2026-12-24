//! Cryptographic signatures on commits: which keys there are, which one is used, and whether a signature holds.

use std::{
    path::Path,
    process::{Command, Stdio},
};

use serde::Serialize;

use crate::{
    error::{GitError, Result},
    repo::Repository,
    runner::Git,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyKind {
    #[serde(rename = "openpgp")]
    OpenPgp,
    Ssh,
}

impl KeyKind {
    /// The value of `gpg.format`.
    pub fn format(self) -> &'static str {
        match self {
            Self::OpenPgp => "openpgp",
            Self::Ssh => "ssh",
        }
    }
}

/// A key commits can be signed with. Never contains the secret part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SigningKey {
    pub kind: KeyKind,
    /// The value of `user.signingKey`: a fingerprint, the path of a public key, or the public key itself.
    pub id: String,
    /// Whose key it is, or where it is, in words for people.
    pub label: String,
}

/// Whether a new commit is signed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Sign {
    /// As set up in Git.
    #[default]
    AsConfigured,
    Never,
    With(SigningKey),
}

impl Sign {
    /// Settings that go before the command, and options for `git commit`.
    pub(crate) fn apply(&self, git: Git) -> (Git, Vec<&'static str>) {
        match self {
            Self::AsConfigured => (git, vec![]),
            Self::Never => (git, vec!["--no-gpg-sign"]),
            Self::With(key) => (
                git.args(["-c", &format!("gpg.format={}", key.kind.format())])
                    .args(["-c", &format!("user.signingKey={}", key.id)]),
                vec!["--gpg-sign"],
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    /// The signature holds and the key is trusted.
    Good,
    /// The signature holds, but nothing says that the key belongs to this person.
    Untrusted,
    /// The commit was changed after it was signed.
    Bad,
    /// The signature or its key has expired.
    Expired,
    Revoked,
    /// There is a signature, but the key or the settings to check it are missing.
    Unverifiable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignatureCheck {
    pub status: SignatureStatus,
    /// `openpgp`, `ssh` or `x509`.
    pub format: String,
    pub signer: Option<String>,
    pub key: Option<String>,
}

impl Repository {
    /// Checks the signature of a commit; `None` when it has none. May start `gpg` or `ssh-keygen`.
    pub fn signature(&self, commit: &str) -> Result<Option<SignatureCheck>> {
        let id = self.resolve(commit)?;
        let data = self.git().args(["cat-file", "commit", &id]).run()?.text();
        let header = data.split("\n\n").next().unwrap_or_default();
        let Some(signature) = header.lines().find_map(|line| {
            line.strip_prefix("gpgsig ")
                .or(line.strip_prefix("gpgsig-sha256 "))
        }) else {
            return Ok(None);
        };
        let format = if signature.contains("SSH SIGNATURE") {
            "ssh"
        } else if signature.contains("SIGNED MESSAGE") {
            "x509"
        } else {
            "openpgp"
        };
        // A missing program is one more reason why it cannot be checked, not a failure
        let output = self
            .git()
            .args(["log", "-1", "--no-show-signature"])
            .args(["--format=%G?%x00%GS%x00%GF%x00%GK", &id, "--"])
            .output()?
            .line();
        let mut fields = output
            .split('\0')
            .map(|field| Some(field.to_owned()).filter(|text| !text.is_empty()));
        let mut next = || fields.next().flatten();
        let status = match next().as_deref() {
            Some("G") => SignatureStatus::Good,
            Some("U") => SignatureStatus::Untrusted,
            Some("B") => SignatureStatus::Bad,
            Some("X" | "Y") => SignatureStatus::Expired,
            Some("R") => SignatureStatus::Revoked,
            _ => SignatureStatus::Unverifiable,
        };
        let signer = next();
        let fingerprint = next();
        Ok(Some(SignatureCheck {
            status,
            format: format.to_owned(),
            signer,
            key: fingerprint.or_else(next),
        }))
    }

    /// Keys on this computer that can sign, SSH keys after GPG keys. Programs that are not installed have none.
    pub fn signing_keys(&self) -> Vec<SigningKey> {
        let program = ["gpg.openpgp.program", "gpg.program"]
            .iter()
            .find_map(|key| {
                let output = self
                    .git()
                    .args(["config", "--type=path", "--get", key])
                    .output()
                    .ok()?;
                Some(output.line()).filter(|program| output.code == 0 && !program.is_empty())
            })
            .unwrap_or_else(|| "gpg".into());
        let listed = ask(&program, &["--batch", "--with-colons", "--list-secret-keys"]);
        let mut keys = parse_gpg(&listed.unwrap_or_default());
        let mut ssh = std::env::home_dir().map_or_else(Vec::new, |home| public_keys(&home.join(".ssh")));
        for line in ask("ssh-add", &["-L"]).unwrap_or_default().lines() {
            // Known from its file already
            let known = |key: &(SigningKey, String)| line.starts_with(&key.1);
            if let Some((_, comment)) = parse_public(line)
                && !ssh.iter().any(known)
            {
                let key = SigningKey {
                    kind: KeyKind::Ssh,
                    id: format!("key::{line}"),
                    label: comment.unwrap_or("ssh-agent").to_owned(),
                };
                ssh.push((key, line.to_owned()));
            }
        }
        keys.extend(ssh.into_iter().map(|(key, _)| key));
        keys
    }

    /// Signs all commits of this repository with this key from now on, or none.
    pub fn set_signing(&self, key: Option<&SigningKey>) -> Result<()> {
        if let Some(key) = key
            && (key.id.is_empty() || key.id.contains(['\n', '\0']))
        {
            return Err(GitError::invalid("this is not a key"));
        }
        let target = key.map_or("", |key| key.label.as_str());
        self.mutate("signing.set", target, |git| {
            let set = |name: &str, value: &str| -> Result<()> {
                git.clone()
                    .args(["config", "--local", "--replace-all", name, value])
                    .run()?;
                Ok(())
            };
            if let Some(key) = key {
                set("gpg.format", key.kind.format())?;
                set("user.signingKey", &key.id)?;
            }
            set("commit.gpgSign", if key.is_some() { "true" } else { "false" })
        })
    }
}

/// Runs a program that only lists keys. Arguments are fixed, so nothing the user typed can become an option.
fn ask(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Reads `gpg --with-colons`: `sec` begins a key, `fpr` has its fingerprint and `uid` its owner, both in field 10.
fn parse_gpg(text: &str) -> Vec<SigningKey> {
    let mut keys: Vec<SigningKey> = vec![];
    let mut usable = false;
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let value = fields.get(9).copied().unwrap_or_default();
        match fields[0] {
            "sec" => {
                // Revoked, expired and disabled keys, and those that cannot sign
                let capabilities = fields.get(11).copied().unwrap_or("S");
                usable =
                    !matches!(fields.get(1), Some(&("r" | "e" | "d"))) && capabilities.contains(['s', 'S']);
                if usable {
                    keys.push(SigningKey {
                        kind: KeyKind::OpenPgp,
                        id: String::new(),
                        label: String::new(),
                    });
                }
            }
            "fpr" if usable => {
                if let Some(key) = keys.last_mut().filter(|key| key.id.is_empty()) {
                    key.id = value.to_owned();
                }
            }
            "uid" if usable => {
                if let Some(key) = keys.last_mut().filter(|key| key.label.is_empty()) {
                    // Colons inside the name are escaped
                    key.label = value.replace("\\x3a", ":");
                }
            }
            _ => {}
        }
    }
    keys.retain(|key| !key.id.is_empty());
    keys
}

/// Type and data of a public SSH key, and its comment.
fn parse_public(line: &str) -> Option<(String, Option<&str>)> {
    let mut words = line.trim().splitn(3, ' ');
    let (kind, data) = (words.next()?, words.next()?);
    let known = ["ssh-", "ecdsa-", "sk-"]
        .iter()
        .any(|prefix| kind.starts_with(prefix));
    (known && data.starts_with("AAAA")).then(|| (format!("{kind} {data}"), words.next()))
}

/// Public keys in a folder, each with its type and data to recognize it by.
fn public_keys(folder: &Path) -> Vec<(SigningKey, String)> {
    let Ok(files) = std::fs::read_dir(folder) else {
        return vec![];
    };
    let mut keys = vec![];
    for path in files.flatten().map(|file| file.path()) {
        if path.extension().is_none_or(|extension| extension != "pub") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some((data, comment)) = parse_public(&text) {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let label = match comment {
                Some(comment) => format!("{name} ({comment})"),
                None => name,
            };
            let key = SigningKey {
                kind: KeyKind::Ssh,
                id: path.to_string_lossy().into_owned(),
                label,
            };
            keys.push((key, data));
        }
    }
    keys.sort_by(|a, b| a.0.label.cmp(&b.0.label));
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{commit::CommitOptions, error::ErrorCode, testing::TestRepo};

    #[test]
    fn gpg_keys_are_read_without_the_unusable_ones() {
        let text = "sec:u:255:22:AAAA:1:::u:::scESC:::+::ed25519:::0:\n\
            fpr:::::::::0123ABCD:\n\
            grp:::::::::XYZ:\n\
            uid:u::::1::HASH::Name \\x3a Co <me@example.com>::::::::::0:\n\
            uid:u::::1::HASH::Second <two@example.com>::::::::::0:\n\
            ssb:u:255:18:BBBB:1::::::e:::+::cv25519::\n\
            fpr:::::::::SUBKEY:\n\
            sec:r:255:22:CCCC:1:::u:::scESC:::+::ed25519:::0:\n\
            fpr:::::::::REVOKED:\n\
            uid:r::::1::HASH::Old <old@example.com>::::::::::0:\n";
        let keys = parse_gpg(text);
        assert_eq!(keys.len(), 1);
        assert_eq!(
            (keys[0].id.as_str(), keys[0].label.as_str()),
            ("0123ABCD", "Name : Co <me@example.com>")
        );
        assert!(parse_gpg("").is_empty());
    }

    #[test]
    fn ssh_keys_are_recognized_by_their_content() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("id.pub"), "ssh-ed25519 AAAAC3 me@work\n").unwrap();
        std::fs::write(folder.path().join("cert.pub"), "not a key\n").unwrap();
        std::fs::write(folder.path().join("id"), "SECRET").unwrap();
        let keys = public_keys(folder.path());
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].0.label, "id.pub (me@work)");
        assert_eq!(keys[0].1, "ssh-ed25519 AAAAC3");
        assert!(public_keys(&folder.path().join("missing")).is_empty());
    }

    /// Creates a key without a passphrase; `None` where `ssh-keygen` is missing.
    fn ssh_key(repo: &TestRepo) -> Option<SigningKey> {
        let path = repo.sibling("key");
        let done = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "me@work", "-f"])
            .arg(&path)
            .status();
        done.is_ok_and(|status| status.success()).then(|| SigningKey {
            kind: KeyKind::Ssh,
            id: format!("{}.pub", path.display()),
            label: "key".into(),
        })
    }

    #[test]
    fn a_commit_is_signed_and_its_signature_checked() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "plain");
        assert_eq!(repo.repo.signature("HEAD").unwrap(), None);
        let Some(key) = ssh_key(&repo) else {
            return;
        };
        // Whatever this computer trusts must not matter
        repo.git(&["config", "gpg.ssh.allowedSignersFile", ""]);
        repo.write("a", "b");
        repo.git(&["add", "a"]);
        let options = CommitOptions {
            sign: Sign::With(key.clone()),
            ..CommitOptions::default()
        };
        repo.repo.commit("signed", &options).unwrap();
        let check = repo.repo.signature("HEAD").unwrap().unwrap();
        assert_eq!(check.status, SignatureStatus::Untrusted);
        assert_eq!(check.format, "ssh");

        let public = std::fs::read_to_string(&key.id).unwrap();
        let allowed = repo.sibling("allowed");
        std::fs::write(&allowed, format!("test@example.com {public}")).unwrap();
        repo.git(&["config", "gpg.ssh.allowedSignersFile", &allowed.to_string_lossy()]);
        let check = repo.repo.signature("HEAD").unwrap().unwrap();
        assert_eq!(check.status, SignatureStatus::Good);
        assert_eq!(check.signer.as_deref(), Some("test@example.com"));
        assert!(check.key.unwrap().starts_with("SHA256:"));

        // The same signature on something else
        let forged = repo
            .git(&["cat-file", "commit", "HEAD"])
            .replace("\n\nsigned", "\n\nforged")
            + "\n";
        let forged = repo
            .repo
            .git()
            .writes()
            .args(["hash-object", "-t", "commit", "-w", "--stdin"])
            .stdin(forged)
            .run()
            .unwrap()
            .line();
        let check = repo.repo.signature(&forged).unwrap().unwrap();
        assert_eq!(check.status, SignatureStatus::Bad);
    }

    #[test]
    fn signing_is_switched_on_and_off_for_the_repository() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let Some(key) = ssh_key(&repo) else {
            return;
        };
        repo.repo.set_signing(Some(&key)).unwrap();
        repo.commit("a", "b", "signed");
        assert!(repo.repo.signature("HEAD").unwrap().is_some());
        // Copies made while rewriting are signed as well
        let plan = repo
            .repo
            .rework_plan(crate::rework::ReworkKind::Reword, &["HEAD~1".into()])
            .unwrap();
        repo.repo
            .rework(&plan, &crate::rework::Rework::Reword("first".into()), false)
            .unwrap();
        for commit in ["HEAD", "HEAD~1"] {
            assert!(repo.repo.signature(commit).unwrap().is_some());
        }
        assert_eq!(
            repo.git(&["log", "-1", "--format=%an <%ae>"]),
            "测试者 <test@example.com>"
        );
        let never = CommitOptions {
            allow_empty: true,
            sign: Sign::Never,
            ..CommitOptions::default()
        };
        repo.repo.commit("not signed", &never).unwrap();
        assert_eq!(repo.repo.signature("HEAD").unwrap(), None);
        repo.repo.set_signing(None).unwrap();
        repo.commit("a", "c", "off");
        assert_eq!(repo.repo.signature("HEAD").unwrap(), None);
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["config", "commit.gpgSign"]), "true");
        let broken = SigningKey {
            id: "a\nb".into(),
            ..key
        };
        assert_eq!(
            repo.repo.set_signing(Some(&broken)).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }
}
