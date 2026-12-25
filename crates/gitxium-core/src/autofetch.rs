//! Fetching in the background: never asks for a password, never leaves a trace when there is nothing new, and backs off
//! while the remote cannot be reached.

use std::time::Duration;

use crate::{
    error::{GitError, Result},
    repo::Repository,
    runner::{Cancel, Git},
};

/// However often it failed, it is tried again after this time.
const LONGEST: Duration = Duration::from_secs(6 * 60 * 60);

/// What one round found.
#[derive(Debug, Clone, Default)]
pub struct Round {
    /// Remotes that had something new.
    pub updated: Vec<String>,
    /// The first failure; the other remotes were still asked.
    pub error: Option<GitError>,
}

/// The time until the next round: the interval, doubled with each failure in a row.
pub fn next_round(interval: Duration, failures: u32) -> Duration {
    let factor = 1u32.checked_shl(failures).unwrap_or(u32::MAX);
    interval.saturating_mul(factor).min(LONGEST.max(interval))
}

impl Repository {
    /// Asks every remote that `fetch` would ask, one after the other.
    pub fn fetch_silently(&self, cancel: &Cancel) -> Result<Round> {
        let settings = SshCommand::of(self)?;
        let mut round = Round::default();
        for remote in self.fetched_by_default()? {
            match self.fetch_if_news(&remote, |git| silent(git, &settings), cancel) {
                Ok(true) => round.updated.push(remote),
                Ok(false) => {}
                Err(error) => {
                    round.error.get_or_insert(error);
                }
            }
            if cancel.is_cancelled() {
                break;
            }
        }
        Ok(round)
    }
}

/// How the user has SSH set up, as far as that can be extended.
struct SshCommand(Option<String>);

impl SshCommand {
    fn of(repo: &Repository) -> Result<Self> {
        if std::env::var_os("GIT_SSH").is_some() {
            return Ok(Self(None));
        }
        let configured = match std::env::var("GIT_SSH_COMMAND") {
            Ok(command) => command,
            Err(_) => repo
                .git()
                .args(["config", "--get", "core.sshCommand"])
                .output()?
                .line(),
        };
        let command = if configured.is_empty() {
            "ssh".into()
        } else {
            configured
        };
        // Other programs, such as plink, do not know these options
        let is_openssh = command
            .split_whitespace()
            .next()
            .is_some_and(|program| program == "ssh" || program.ends_with("/ssh"));
        Ok(Self(is_openssh.then(|| {
            format!("{command} -oBatchMode=yes -oConnectTimeout=20")
        })))
    }
}

/// Switches off everything that could put a question on the screen or hang for a long time.
fn silent(git: Git, ssh: &SshCommand) -> Git {
    let git = git
        // An empty program is not run, and keeps Git from looking for another one
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GCM_INTERACTIVE", "never")
        .args(["-c", "credential.interactive=false"])
        .args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=30"]);
    match &ssh.0 {
        Some(command) => git.env("GIT_SSH_COMMAND", command),
        None => git,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn waits_longer_after_each_failure() {
        let minutes = |count: u64| Duration::from_secs(count * 60);
        assert_eq!(next_round(minutes(10), 0), minutes(10));
        assert_eq!(next_round(minutes(10), 2), minutes(40));
        assert_eq!(next_round(minutes(10), 60), LONGEST);
        assert_eq!(
            next_round(LONGEST * 2, 3),
            LONGEST * 2,
            "never more often than asked for"
        );
    }

    #[test]
    fn leaves_no_trace_without_news() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin().to_string_lossy().into_owned();
        let entries = || repo.repo.journal(10).unwrap().len();
        let round = repo.repo.fetch_silently(&Cancel::new()).unwrap();
        assert!(round.updated.is_empty() && round.error.is_none());
        assert_eq!(entries(), 0);

        let tip = repo.commit("a", "b", "two");
        let local = repo.path().to_string_lossy().into_owned();
        repo.git(&["-C", &origin, "fetch", "-q", &local, "main:refs/heads/main"]);
        let round = repo.repo.fetch_silently(&Cancel::new()).unwrap();
        assert_eq!(round.updated, ["origin"]);
        assert_eq!(repo.repo.resolve("origin/main").unwrap(), tip);
        assert_eq!(entries(), 1);
        assert!(
            repo.repo
                .fetch_silently(&Cancel::new())
                .unwrap()
                .updated
                .is_empty()
        );

        // One that cannot be reached is reported, and the others are still asked
        repo.git(&[
            "remote",
            "add",
            "aaa",
            &repo.sibling("missing.git").to_string_lossy(),
        ]);
        repo.commit("a", "c", "three");
        repo.git(&["-C", &origin, "fetch", "-q", &local, "main:refs/heads/main"]);
        let round = repo.repo.fetch_silently(&Cancel::new()).unwrap();
        assert_eq!(round.updated, ["origin"]);
        assert!(round.error.is_some());
    }

    #[test]
    fn a_remote_without_a_refspec_never_has_news() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.add_origin();
        repo.git(&["config", "--unset-all", "remote.origin.fetch"]);
        for _ in 0..2 {
            let round = repo.repo.fetch_silently(&Cancel::new()).unwrap();
            assert!(round.updated.is_empty() && round.error.is_none());
        }
        assert_eq!(repo.repo.journal(10).unwrap(), vec![]);
    }

    #[test]
    fn keeps_the_users_own_ssh_command() {
        let repo = TestRepo::new();
        let command = || SshCommand::of(&repo.repo).unwrap().0;
        if std::env::var_os("GIT_SSH").is_some() || std::env::var_os("GIT_SSH_COMMAND").is_some() {
            return;
        }
        repo.git(&["config", "core.sshCommand", "ssh -i key"]);
        assert!(command().unwrap().starts_with("ssh -i key -oBatchMode=yes"));
        repo.git(&["config", "core.sshCommand", "plink.exe -batch"]);
        assert_eq!(command(), None);
    }
}
