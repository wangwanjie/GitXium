//! Whether the next commit would be made under another name than usual here.

use std::fs;

use crate::{commit::Author, error::Result, journal, repo::Repository};

/// Commits made here, by the log of HEAD, that are looked at.
const RECENT: usize = 50;
/// Fewer commits than this under one name are no habit.
const HABIT: usize = 3;

/// The identity in use is not the one this repository has seen from this user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityNotice {
    /// Who the next commit would be by.
    pub now: Author,
    /// Who the recent ones made here are by.
    pub usual: Author,
    /// How many of those there are.
    pub commits: usize,
}

impl Repository {
    /// Compares the identity in use with the commits that were made in this folder. The log of HEAD tells those from
    /// commits that were fetched.
    ///
    /// Says nothing without a habit, and nothing about an address that was used here before: switching back and forth
    /// is no mistake.
    pub fn identity_notice(&self) -> Result<Option<IdentityNotice>> {
        let info = self.identity_info()?;
        let (Some(name), Some(email)) = (info.name, info.email) else {
            return Ok(None);
        };
        let now = Author {
            name: name.value,
            email: email.value,
        };
        if self.accepted_identities().contains(&now.email.to_lowercase()) {
            return Ok(None);
        }
        let output = self
            .git()
            .args(["log", "-g", "-z", "--no-show-signature", "--max-count=500"])
            .args(["--encoding=UTF-8", "--format=%gn%n%ge%n%ae%n%gs", "HEAD", "--"])
            .output()?;
        // There is no log before the first commit
        if output.code != 0 {
            return Ok(None);
        }
        let text = output.text();
        let mut people: Vec<(Author, usize)> = vec![];
        let mut seen = 0;
        for record in text.split('\0') {
            let fields: Vec<&str> = record.splitn(4, '\n').collect();
            let [name, email, author, action] = fields[..] else {
                continue;
            };
            let committed = action.starts_with("commit");
            if !committed && !action.starts_with("gitxium: commit") {
                continue;
            }
            if [email, author].iter().any(|used| used.eq_ignore_ascii_case(&now.email)) {
                return Ok(None);
            }
            if !committed {
                continue;
            }
            seen += 1;
            let known = people
                .iter_mut()
                .find(|(person, _)| person.email.eq_ignore_ascii_case(email));
            match known {
                Some((_, count)) => *count += 1,
                None => people.push((
                    Author {
                        name: name.to_owned(),
                        email: email.to_owned(),
                    },
                    1,
                )),
            }
            if seen == RECENT {
                break;
            }
        }
        let usual = people.into_iter().max_by_key(|(_, count)| *count);
        Ok(usual
            .filter(|(_, count)| *count >= HABIT)
            .map(|(usual, commits)| IdentityNotice {
                now,
                usual,
                commits,
            }))
    }

    /// Never mentions this address in this repository again. A note of GitXium's own, which no commit contains.
    pub fn accept_identity(&self, email: &str) -> Result<()> {
        let mut accepted = self.accepted_identities();
        let email = email.trim().to_lowercase();
        if !accepted.contains(&email) {
            accepted.push(email);
            fs::create_dir_all(journal::folder(self))?;
            fs::write(self.accepted_file(), accepted.join("\n"))?;
        }
        Ok(())
    }

    fn accepted_file(&self) -> std::path::PathBuf {
        journal::folder(self).join("accepted-identities")
    }

    fn accepted_identities(&self) -> Vec<String> {
        let text = fs::read_to_string(self.accepted_file()).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }
}
