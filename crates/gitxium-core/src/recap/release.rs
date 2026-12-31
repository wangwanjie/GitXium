//! What changed between two versions of one repository, by everybody.

use std::{
    cmp::{Ordering, Reverse},
    collections::HashSet,
};

use jiff::tz::TimeZone;
use serde::Serialize;

use super::{Entry, log, period::day_in, read_log, unite};
use crate::{
    error::Result,
    model::Oid,
    repo::{Repository, check_revision},
    runner::Cancel,
};

/// Without an earlier version the notes would hold the whole history, which nobody reads.
pub const MOST: usize = 2_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Version {
    /// As the user knows it, such as `v1.2`.
    pub name: String,
    pub id: Oid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseNotes {
    /// `None` for the first version: everything up to `to` is new.
    pub from: Option<Version>,
    pub to: Version,
    /// Day of the last commit, in local time.
    pub date: String,
    /// Latest first.
    pub commits: Vec<Entry>,
    /// Commits left out because the earlier version has a copy of them.
    pub already_there: usize,
    /// There are more commits than were read.
    pub truncated: bool,
}

impl ReleaseNotes {
    /// The same without some commits.
    #[must_use]
    pub fn without(mut self, left_out: &HashSet<Oid>) -> Self {
        self.commits.retain(|commit| !left_out.contains(&commit.id));
        self
    }
}

/// `refs/tags/v1` is called `v1`.
pub fn short_name(name: &str) -> &str {
    ["refs/tags/", "refs/heads/", "refs/remotes/"]
        .into_iter()
        .find_map(|kind| name.strip_prefix(kind))
        .unwrap_or(name)
}

/// A tag read as a version: `app-v1.2.0-rc1` is the number 1.2 of `app-`, before its release.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Number<'a> {
    /// What tells the versions of several programs in one repository apart.
    series: &'a str,
    parts: Vec<u64>,
    /// Empty for a release.
    early: &'a str,
}

impl<'a> Number<'a> {
    fn read(tag: &'a str) -> Option<Self> {
        let start = tag.find(|c: char| c.is_ascii_digit())?;
        let (series, rest) = tag.split_at(start);
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let (number, rest) = rest.split_at(end);
        let mut parts: Vec<u64> = number
            .split('.')
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        // 1.0 and 1.0.0 are the same
        while parts.last() == Some(&0) {
            parts.pop();
        }
        Some(Self {
            series: series.trim_end_matches(['v', 'V']),
            parts,
            early: rest.split('+').next().unwrap_or_default(),
        })
    }

    fn is_early(&self) -> bool {
        !self.early.is_empty()
    }
}

impl Ord for Number<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let early = match (self.is_early(), other.is_early()) {
            (true, true) => naturally(self.early, other.early),
            (one, two) => two.cmp(&one),
        };
        self.parts.cmp(&other.parts).then(early)
    }
}

impl PartialOrd for Number<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// `rc9` comes before `rc10`.
fn naturally(one: &str, two: &str) -> Ordering {
    let pieces = |text: &str| -> Vec<(u64, String)> {
        let mut pieces: Vec<(u64, String)> = vec![];
        let mut digits = String::new();
        for c in text.chars().chain(['\0']) {
            if c.is_ascii_digit() {
                digits.push(c);
                continue;
            }
            if !digits.is_empty() {
                pieces.push((digits.parse().unwrap_or(u64::MAX), String::new()));
                digits.clear();
            }
            match pieces.last_mut() {
                Some((_, letters)) if !letters.is_empty() => letters.push(c),
                _ => pieces.push((0, c.to_string())),
            }
        }
        pieces
    };
    pieces(one).cmp(&pieces(two))
}

/// Orders names of tags by the version they stand for, so that `v1.9` comes before `v1.10` and a candidate before its
/// release. Names without a number come first.
pub fn by_version(one: &str, two: &str) -> Ordering {
    let number = |name| Number::read(name).map(|number| (number.series, number));
    let by_number = match (number(one), number(two)) {
        (Some((one_series, one)), Some((two_series, two))) => {
            naturally(one_series, two_series).then_with(|| one.cmp(&two))
        }
        (one, two) => one.is_some().cmp(&two.is_some()),
    };
    by_number
        .then_with(|| naturally(one, two))
        .then_with(|| one.cmp(two))
}

struct Tag {
    name: String,
    commit: Oid,
    time: i64,
}

/// The version before `name`. `tags` are not that version itself.
fn previous<'a>(name: &str, tags: &'a [Tag]) -> Option<&'a Tag> {
    let numbered = || {
        tags.iter()
            .filter_map(|tag| Some((Number::read(&tag.name)?, tag)))
    };
    let own = Number::read(name);
    // A branch or a commit continues the series that was tagged last
    let series = match &own {
        Some(own) => own.series,
        None => {
            let newest = numbered().max_by_key(|(number, tag)| (tag.time, number.clone()));
            match newest {
                Some((number, _)) => number.series,
                // Names without numbers
                None => return tags.iter().max_by_key(|tag| tag.time),
            }
        }
    };
    let earlier = || {
        numbered()
            .filter(|(number, _)| number.series == series)
            .filter(|(number, _)| own.as_ref().is_none_or(|own| number < own))
    };
    let highest = |found: &mut dyn Iterator<Item = (Number<'a>, &'a Tag)>| {
        found
            .max_by(|(one, _), (two, _)| one.cmp(two))
            .map(|(_, tag)| tag)
    };
    // The notes of a release tell what is new since the last release, not since its own candidates
    let is_release = own.as_ref().is_some_and(|own| !own.is_early());
    let releases = is_release.then(|| highest(&mut earlier().filter(|(number, _)| !number.is_early())));
    releases.flatten().or_else(|| highest(&mut earlier()))
}

impl Repository {
    /// Tags that do not point at `commit`; with `merged` only those in its history.
    fn other_tags(&self, commit: &str, merged: bool) -> Result<Vec<Tag>> {
        let mut git = self.git().args([
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(creatordate:unix)",
        ]);
        if merged {
            git = git.arg(format!("--merged={commit}"));
        }
        let output = git.arg("refs/tags/").run()?;
        let tags = output.text();
        let read = |line: &str| {
            let mut fields = line.split('\0');
            let (name, object, peeled) = (fields.next()?, fields.next()?, fields.next()?);
            Some(Tag {
                name: name.strip_prefix("refs/tags/")?.to_owned(),
                commit: if peeled.is_empty() { object } else { peeled }.to_owned(),
                time: fields.next()?.parse().unwrap_or_default(),
            })
        };
        let tags = tags.lines().filter_map(read);
        Ok(tags.filter(|tag| tag.commit != commit).collect())
    }

    /// The tag whose version comes before a tag, a branch or a commit; `None` when there is none.
    pub fn previous_tag(&self, revision: &str) -> Result<Option<String>> {
        let commit = self.resolve(revision)?;
        let is_tag = |name: &str| {
            let full = format!("refs/tags/{name}");
            let found = self.git().args(["rev-parse", "--verify", "-q", &full]).output()?;
            Ok::<_, crate::error::GitError>(found.code == 0)
        };
        let name = short_name(revision);
        // `release-2` may be a branch, which says nothing about versions
        let is_branch = revision.starts_with("refs/heads/") || revision.starts_with("refs/remotes/");
        let name = if !is_branch && is_tag(name)? { name } else { "" };
        let merged = self.other_tags(&commit, true)?;
        if let Some(tag) = previous(name, &merged) {
            return Ok(Some(tag.name.clone()));
        }
        // Some projects tag on release branches that are never merged back
        let all = self.other_tags(&commit, false)?;
        Ok(match Number::read(name) {
            Some(_) => previous(name, &all).map(|tag| tag.name.clone()),
            None => None,
        })
    }

    /// The commits that `to` has and `from` does not; without `from` all that lead to `to`.
    pub fn release_notes(
        &self,
        from: Option<&str>,
        to: &str,
        merges: bool,
        cancel: &Cancel,
    ) -> Result<ReleaseNotes> {
        check_revision(to)?;
        let version = |name: &str| -> Result<Version> {
            Ok(Version {
                id: self.resolve(name)?,
                name: short_name(name).to_owned(),
            })
        };
        let (from, to) = (from.map(version).transpose()?, version(to)?);
        let between = |old: Option<&Oid>, new: &Oid| {
            let git = log(self, merges, cancel)
                .arg(format!("--max-count={}", MOST + 1))
                .arg(new);
            let git = match old {
                Some(old) => git.arg(format!("^{old}")),
                None => git,
            };
            read_log(git.arg("--"), |_, _| true)
        };
        let mut commits = between(from.as_ref().map(|from| &from.id), &to.id)?;
        let truncated = commits.len() > MOST;
        commits.truncate(MOST);
        let mut commits = unite(commits);
        let mut already_there = 0;
        if let Some(from) = &from {
            // Fixes that were picked for the earlier version are no news
            let old = between(Some(&to.id), &from.id)?;
            let old: HashSet<_> = old.iter().map(Entry::key).collect();
            let before = commits.len();
            commits.retain(|commit| !old.contains(&commit.key()));
            already_there = before - commits.len();
        }
        commits.sort_by_key(|commit| Reverse(commit.time));
        let time = self
            .git()
            .args(["log", "-1", "--no-show-signature", "--format=%ct", &to.id, "--"])
            .run()?;
        Ok(ReleaseNotes {
            date: day_in(time.line().parse().unwrap_or_default(), &TimeZone::system()),
            from,
            to,
            commits,
            already_there,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(names: &[&str]) -> Vec<Tag> {
        let tags = names.iter().enumerate();
        tags.map(|(ix, name)| Tag {
            name: (*name).to_owned(),
            commit: String::new(),
            time: ix as i64,
        })
        .collect()
    }

    #[test]
    fn the_previous_version_goes_by_number() {
        let known = tags(&[
            "v1.0.0",
            "v1.9",
            "v1.10",
            "nightly",
            "v2.0.0-rc9",
            "v2.0.0-rc10",
            "v1.10.1",
        ]);
        let cases = [
            ("v2.0.0", Some("v1.10.1")),
            ("v2.0.0-rc11", Some("v2.0.0-rc10")),
            ("v2.0.0-rc10", Some("v2.0.0-rc9")),
            ("2.0", Some("v1.10.1")),
            ("v1.10.0", Some("v1.9")),
            ("v1.0", None),
            // A branch: the highest version there is
            ("", Some("v2.0.0-rc10")),
        ];
        for (name, expected) in cases {
            let found = previous(name, &known).map(|tag| tag.name.as_str());
            assert_eq!(found, expected, "{name}");
        }
        // Only candidates came before
        let early = tags(&["v1.0-beta", "v1.0-rc.1"]);
        assert_eq!(previous("v1.0", &early).unwrap().name, "v1.0-rc.1");
    }

    #[test]
    fn names_are_ordered_by_version() {
        let sorted = [
            "latest",
            "v0.9.0",
            "v0.10.0-rc2",
            "v0.10.0-rc10",
            "v0.10.0",
            "1.2",
            "v1.10",
            "app-v0.1",
        ];
        for (ix, one) in sorted.iter().enumerate() {
            for (other_ix, other) in sorted.iter().enumerate() {
                assert_eq!(by_version(one, other), ix.cmp(&other_ix), "{one} {other}");
            }
        }
    }

    #[test]
    fn programs_in_one_repository_have_versions_of_their_own() {
        let known = tags(&["app-v1.0", "lib-v0.9", "app-v1.1", "lib-v1.0"]);
        let found = |name| previous(name, &known).map(|tag| tag.name.as_str());
        assert_eq!(found("app-v2.0"), Some("app-v1.1"));
        assert_eq!(found("lib-v1.0.1"), Some("lib-v1.0"));
        assert_eq!(found("tool-v1.0"), None);
        assert_eq!(found(""), Some("lib-v1.0"));
        // Dates and names work as well
        let days = tags(&["release-2026-09-30", "release-2026-10-01"]);
        assert_eq!(
            previous("release-2026-12-31", &days).unwrap().name,
            "release-2026-10-01"
        );
        let names = tags(&["alpha", "beta"]);
        assert_eq!(previous("gamma", &names).unwrap().name, "beta");
        assert!(previous("gamma", &[]).is_none());
    }
}
