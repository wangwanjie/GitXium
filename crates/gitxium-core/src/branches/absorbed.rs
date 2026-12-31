//! Finds branches whose changes are in the main branch although their commits are not, as after "squash and merge" or
//! "rebase and merge" on a hosting platform.
//!
//! Everything here is answered by a handful of processes for all branches together. Whatever is too old, too large or
//! not clear is left out: a branch that is not recognized costs nothing, one that is wrongly recognized costs work.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
    runner::{Cancel, Git},
};

/// Branches examined at a time.
const MAX_BRANCHES: usize = 300;
/// Commits read that are only on branches.
const MAX_OWN: usize = 20_000;
/// The newest commits of the main branch that are looked at. Branches that started before them are left out.
const MAX_MAIN: usize = 10_000;
/// Commits of one branch that are looked for one by one.
const MAX_REBASED: usize = 100;
/// Changes compared line by line, after file names and modes matched.
const MAX_PATCHES: usize = 2_000;

/// How the changes of a branch got into the main branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Absorbed {
    /// One commit there makes the same change as the whole branch.
    Squashed { commit: Oid, subject: String },
    /// Each commit of the branch has a counterpart there.
    Rebased {
        commits: usize,
        /// The counterpart of the latest one.
        commit: Oid,
        subject: String,
    },
}

impl Absorbed {
    /// The commit of the main branch that completed it.
    pub fn commit(&self) -> &Oid {
        match self {
            Self::Squashed { commit, .. } | Self::Rebased { commit, .. } => commit,
        }
    }

    pub fn subject(&self) -> &str {
        match self {
            Self::Squashed { subject, .. } | Self::Rebased { subject, .. } => subject,
        }
    }
}

/// A commit with its parents.
type Listed = (Oid, Vec<Oid>);
type Key = [u8; 32];

/// The newest part of the main branch, children before parents.
struct Window {
    commits: Vec<Listed>,
    places: HashMap<Oid, usize>,
}

impl Window {
    /// Git lists by date, which is not always the order of the history when a clock was wrong.
    fn new(listed: Vec<Listed>) -> Self {
        let mut places: HashMap<Oid, usize> = HashMap::new();
        for (place, (id, _)) in listed.iter().enumerate() {
            places.insert(id.clone(), place);
        }
        let mut children = vec![0_usize; listed.len()];
        for parent in listed.iter().flat_map(|(_, parents)| parents) {
            if let Some(place) = places.get(parent) {
                children[*place] += 1;
            }
        }
        let mut ready: std::collections::BinaryHeap<std::cmp::Reverse<usize>> = (0..listed.len())
            .filter(|place| children[*place] == 0)
            .map(std::cmp::Reverse)
            .collect();
        let mut order = vec![];
        while let Some(std::cmp::Reverse(place)) = ready.pop() {
            order.push(place);
            for parent in &listed[place].1 {
                if let Some(place) = places.get(parent) {
                    children[*place] -= 1;
                    if children[*place] == 0 {
                        ready.push(std::cmp::Reverse(*place));
                    }
                }
            }
        }
        let mut listed: Vec<Option<Listed>> = listed.into_iter().map(Some).collect();
        let commits: Vec<Listed> = order
            .into_iter()
            .filter_map(|place| listed[place].take())
            .collect();
        for (place, (id, _)) in commits.iter().enumerate() {
            places.insert(id.clone(), place);
        }
        Self { commits, places }
    }
}

/// For each commit of the window, which of the given ones contain it.
struct Reach {
    words: usize,
    bits: Vec<u64>,
}

impl Reach {
    fn new(window: &Window, starts: &[usize]) -> Self {
        let words = starts.len().div_ceil(64).max(1);
        let mut bits = vec![0; words * window.commits.len()];
        for (ix, place) in starts.iter().enumerate() {
            bits[place * words + ix / 64] |= 1 << (ix % 64);
        }
        for (place, (_, parents)) in window.commits.iter().enumerate() {
            for parent in parents {
                if let Some(parent) = window.places.get(parent) {
                    for word in 0..words {
                        bits[parent * words + word] |= bits[place * words + word];
                    }
                }
            }
        }
        Self { words, bits }
    }

    fn contains(&self, start: usize, place: usize) -> bool {
        self.bits[place * self.words + start / 64] & (1 << (start % 64)) != 0
    }

    fn in_all(&self, starts: usize, place: usize) -> bool {
        (0..starts).all(|start| self.contains(start, place))
    }
}

/// A branch and where it left the main branch.
struct Candidate {
    name: String,
    tip: Oid,
    /// Index into the starts of `Reach`.
    base: usize,
    base_id: Oid,
    /// Its own commits with their only parent, oldest first; empty when they cannot be compared one by one.
    own: Vec<(Oid, Oid)>,
}

/// What is known about one difference: which files it touches in what way, and later its lines.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Diff {
    Empty,
    Some(Key),
}

/// Reads at most `limit` commits.
fn read_listed(git: Git, limit: usize) -> Result<Vec<Listed>> {
    let mut listed = vec![];
    git.stream(b'\n', |line| {
        let line = String::from_utf8_lossy(line);
        let mut ids = line.split_whitespace().map(str::to_owned);
        if let Some(id) = ids.next() {
            listed.push((id, ids.collect()));
        }
        listed.len() < limit
    })?;
    Ok(listed)
}

/// A line that only consists of a commit ID starts the next difference; lines of a file always have a sign in front.
fn is_header(line: &[u8]) -> bool {
    matches!(line.len(), 40 | 64) && line.iter().all(u8::is_ascii_hexdigit)
}

/// The part of the lines of a difference that has to match. Line numbers and the text behind them do not, because
/// they move with other changes to the file. Whitespace does: `git patch-id` ignores it, which is too generous here.
#[derive(Default)]
struct Lines {
    hasher: Sha256,
    /// The objects of a file. They only matter when Git shows no lines, as for images.
    objects: Vec<u8>,
}

impl Lines {
    fn add(&mut self, line: &[u8]) {
        if line.starts_with(b"index ") {
            self.objects = line.to_vec();
            return;
        }
        let part = if line.starts_with(b"@@ ") {
            &b"@@"[..]
        } else {
            line
        };
        self.hasher.update(part);
        self.hasher.update(b"\n");
        if line.starts_with(b"Binary files ") {
            self.hasher.update(&self.objects);
        }
    }
}

impl Repository {
    /// Looks at these branches, given by full name and commit, and tells which of them are in `mains` by content.
    /// None of them may be an ancestor of `mains`. The first ones matter most when there are too many.
    ///
    /// Only being cancelled is an error. Anything else that goes wrong means that nothing is known.
    pub(super) fn absorbed(
        &self,
        branches: &[(&str, &Oid)],
        mains: &[Oid],
        cancel: &Cancel,
    ) -> Result<BTreeMap<String, Absorbed>> {
        if branches.is_empty() || mains.is_empty() {
            return Ok(BTreeMap::new());
        }
        // Objects that a partial clone lacks are not worth a download here
        let found = self.offline().find_absorbed(branches, mains, cancel);
        if cancel.is_cancelled() {
            return Err(GitError::new(ErrorCode::Cancelled, "operation cancelled"));
        }
        Ok(found.unwrap_or_default())
    }

    fn find_absorbed(
        &self,
        branches: &[(&str, &Oid)],
        mains: &[Oid],
        cancel: &Cancel,
    ) -> Result<BTreeMap<String, Absorbed>> {
        let branches = &branches[..branches.len().min(MAX_BRANCHES)];
        let mut input: String = branches.iter().map(|(_, tip)| format!("{tip}\n")).collect();
        input.extend(mains.iter().map(|main| format!("^{main}\n")));
        let list = |git: Git| git.cancel(cancel).args(["rev-list", "--parents"]);
        let own = read_listed(
            list(self.git()).args(["--topo-order", "--stdin"]).stdin(input),
            MAX_OWN,
        )?;
        let main = read_listed(
            list(self.git())
                .arg(format!("--max-count={MAX_MAIN}"))
                .args(mains)
                .arg("--"),
            MAX_MAIN,
        )?;
        let window = Window::new(main);
        let own_places: HashMap<&str, usize> = own
            .iter()
            .enumerate()
            .map(|(place, (id, _))| (id.as_str(), place))
            .collect();

        // Where each branch touches the main branch: once where it started, and again for each time it was brought up
        // to date
        let mut starts: Vec<usize> = vec![];
        let mut start_of: HashMap<usize, usize> = HashMap::new();
        let mut touching = vec![];
        for (name, tip) in branches {
            let (mut mine, mut borders) = (HashSet::new(), HashSet::new());
            let mut open = vec![tip.as_str()];
            let mut known = true;
            while let Some(id) = open.pop() {
                match own_places.get(id) {
                    Some(place) => {
                        if mine.insert(*place) {
                            open.extend(own[*place].1.iter().map(String::as_str));
                        }
                    }
                    None => match window.places.get(id) {
                        Some(place) => {
                            borders.insert(*place);
                        }
                        // Older than what was read, or cut off
                        None => {
                            known = false;
                            break;
                        }
                    },
                }
            }
            if !known || mine.is_empty() || borders.is_empty() {
                continue;
            }
            let mut mine: Vec<usize> = mine.into_iter().collect();
            // Parents are listed last
            mine.sort_unstable_by(|a, b| b.cmp(a));
            let mut borders: Vec<usize> = borders.into_iter().collect();
            borders.sort_unstable();
            for place in &borders {
                start_of.entry(*place).or_insert_with(|| {
                    starts.push(*place);
                    starts.len() - 1
                });
            }
            touching.push((*name, *tip, mine, borders));
        }
        if touching.is_empty() {
            return Ok(BTreeMap::new());
        }
        let reach = Reach::new(&window, &starts);
        let candidates: Vec<Candidate> = touching
            .into_iter()
            .filter_map(|(name, tip, mine, borders)| {
                // Only when one of them contains all others is there a single version to compare with
                let base = start_of[&borders[0]];
                if !borders.iter().all(|place| reach.contains(base, *place)) {
                    return None;
                }
                let single = mine.len() > 1 && mine.len() <= MAX_REBASED;
                let single = single && mine.iter().all(|place| own[*place].1.len() == 1);
                let own = mine
                    .iter()
                    .filter(|_| single)
                    .map(|place| (own[*place].0.clone(), own[*place].1[0].clone()))
                    .collect();
                Some(Candidate {
                    name: name.to_owned(),
                    tip: tip.clone(),
                    base,
                    base_id: window.commits[borders[0]].0.clone(),
                    own,
                })
            })
            .collect();

        // Merges are left out: what they bring along is in the commits they merge
        let arrived: Vec<usize> = (0..window.commits.len())
            .filter(|place| window.commits[*place].1.len() == 1 && !reach.in_all(starts.len(), *place))
            .collect();
        if candidates.is_empty() || arrived.is_empty() {
            return Ok(BTreeMap::new());
        }
        let pair = |place: usize| {
            (
                window.commits[place].0.clone(),
                window.commits[place].1[0].clone(),
            )
        };
        let mut wanted: Vec<(Oid, Oid)> = vec![];
        for branch in &candidates {
            wanted.push((branch.tip.clone(), branch.base_id.clone()));
            wanted.extend(branch.own.iter().cloned());
        }
        let first_main = wanted.len();
        wanted.extend(arrived.iter().map(|place| pair(*place)));
        let shapes = self.shapes(&wanted, cancel)?;

        // Reading lines is what costs time, so that is only done where the files are the same
        let (ours, theirs) = shapes.split_at(first_main);
        let looked_for: HashSet<&Diff> = ours.iter().collect();
        let there: HashSet<&Diff> = theirs.iter().collect();
        let worth = |diff: &Diff| *diff != Diff::Empty && looked_for.contains(diff) && there.contains(diff);
        let chosen: Vec<usize> = (0..shapes.len()).filter(|ix| worth(&shapes[*ix])).collect();
        if chosen.is_empty() || chosen.len() > MAX_PATCHES {
            return Ok(BTreeMap::new());
        }
        let pairs: Vec<(Oid, Oid)> = chosen.iter().map(|ix| wanted[*ix].clone()).collect();
        let lines: HashMap<usize, Diff> = chosen.into_iter().zip(self.lines(&pairs, cancel)?).collect();

        // The same lines in the main branch, oldest first
        let mut found: HashMap<Diff, Vec<usize>> = HashMap::new();
        for (ix, place) in arrived.iter().enumerate().rev() {
            if let Some(diff) = lines.get(&(first_main + ix)) {
                found.entry(*diff).or_default().push(*place);
            }
        }
        // What the branch had when it started does not count: it may have been taken back there since
        let since = |branch: &Candidate, ix: usize| -> Vec<usize> {
            let places = lines.get(&ix).and_then(|diff| found.get(diff));
            let places = places.into_iter().flatten().copied();
            places
                .filter(|place| !reach.contains(branch.base, *place))
                .collect()
        };
        let mut matches: Vec<(&Candidate, Vec<usize>)> = vec![];
        let mut next = 0;
        for branch in &candidates {
            let (whole, parts) = (next, next + 1..next + 1 + branch.own.len());
            next = parts.end;
            let mut counterparts = vec![];
            for ix in parts.clone().filter(|ix| shapes[*ix] != Diff::Empty) {
                // In the same order, each one after the one before
                let last = counterparts.last().copied().unwrap_or(usize::MAX);
                match since(branch, ix).into_iter().find(|place| *place < last) {
                    Some(place) => counterparts.push(place),
                    None => {
                        counterparts.clear();
                        break;
                    }
                }
            }
            if counterparts.is_empty() {
                counterparts.extend(since(branch, whole).into_iter().next());
            }
            if !counterparts.is_empty() {
                matches.push((branch, counterparts));
            }
        }
        if matches.is_empty() {
            return Ok(BTreeMap::new());
        }

        let oldest = matches.iter().flat_map(|(_, places)| places).max().copied();
        let messages = self.messages(&window.commits[..=oldest.unwrap_or_default()], cancel)?;
        let subject = |id: &str| {
            let message = messages.get(id).map(String::as_str).unwrap_or_default();
            message.lines().next().unwrap_or_default().to_owned()
        };
        let mut absorbed = BTreeMap::new();
        for (branch, places) in matches {
            let ids: Vec<&Oid> = places.iter().map(|place| &window.commits[*place].0).collect();
            // Once taken back, the changes are only in the branch
            let taken_back = ids.iter().any(|id| {
                let undone = format!("Revert \"{}\"", subject(id));
                let by_id = format!("This reverts commit {id}");
                messages
                    .values()
                    .any(|message| message.starts_with(&undone) || message.contains(&by_id))
            });
            let Some(last) = ids.last().filter(|_| !taken_back) else {
                continue;
            };
            let (commit, subject) = ((*last).clone(), subject(last));
            let how = if ids.len() > 1 {
                Absorbed::Rebased {
                    commits: ids.len(),
                    commit,
                    subject,
                }
            } else {
                Absorbed::Squashed { commit, subject }
            };
            absorbed.insert(branch.name.clone(), how);
        }
        Ok(absorbed)
    }

    /// Differences between commits and the versions given with them, in the same order.
    fn differences(&self, pairs: &[(Oid, Oid)], cancel: &Cancel) -> Git {
        // Git keeps the parent it was given for a commit, so every line has to name one
        let input: String = pairs.iter().map(|(id, base)| format!("{id} {base}\n")).collect();
        self.git()
            .cancel(cancel)
            .args([
                "diff-tree",
                "--stdin",
                "--always",
                "-r",
                "--no-renames",
                "--full-index",
            ])
            .args(["--no-ext-diff", "--no-textconv", "--ignore-submodules=none"])
            .stdin(input)
    }

    /// Which files each difference touches, and whether it adds, changes or removes them.
    fn shapes(&self, pairs: &[(Oid, Oid)], cancel: &Cancel) -> Result<Vec<Diff>> {
        let git = self.differences(pairs, cancel).arg("--raw");
        self.each(git, pairs.len(), |hasher: &mut Sha256, line| {
            // `:<mode> <mode> <object> <object> <status>\t<path>`
            for (ix, field) in line.splitn(5, |byte| *byte == b' ').enumerate() {
                if !matches!(ix, 2 | 3) {
                    hasher.update(field);
                    hasher.update(b" ");
                }
            }
            hasher.update(b"\n");
        })
    }

    fn lines(&self, pairs: &[(Oid, Oid)], cancel: &Cancel) -> Result<Vec<Diff>> {
        let git = self.differences(pairs, cancel).args(["-p", "-U3"]);
        self.each(git, pairs.len(), Lines::add)
    }

    fn each<T: Default + Into<Sha256>>(
        &self,
        git: Git,
        count: usize,
        mut add: impl FnMut(&mut T, &[u8]),
    ) -> Result<Vec<Diff>> {
        let mut found: Vec<Diff> = vec![];
        let mut current: Option<(T, bool)> = None;
        let close = |current: Option<(T, bool)>, found: &mut Vec<Diff>| {
            if let Some((state, filled)) = current {
                let hasher: Sha256 = state.into();
                found.push(if filled {
                    Diff::Some(hasher.finalize().into())
                } else {
                    Diff::Empty
                });
            }
        };
        git.stream(b'\n', |line| {
            if is_header(line) {
                close(current.take(), &mut found);
                current = Some((T::default(), false));
            } else if let Some((state, filled)) = &mut current {
                *filled = true;
                add(state, line);
            }
            true
        })?;
        close(current, &mut found);
        // They are told apart by their order alone
        if found.len() != count {
            return Err(GitError::invalid("unexpected diff-tree output"));
        }
        Ok(found)
    }

    fn messages(&self, commits: &[Listed], cancel: &Cancel) -> Result<HashMap<Oid, String>> {
        let input: String = commits.iter().map(|(id, _)| format!("{id}\n")).collect();
        let output = self
            .git()
            .cancel(cancel)
            .args([
                "log",
                "--no-walk=unsorted",
                "--stdin",
                "-z",
                "--no-show-signature",
            ])
            .args(["--encoding=UTF-8", "--format=%H%n%B"])
            .stdin(input)
            .run()?;
        let text = output.text();
        let messages = text.split('\0').filter_map(|record| {
            let (id, message) = record.split_once('\n')?;
            Some((id.to_owned(), message.to_owned()))
        });
        Ok(messages.collect())
    }
}

impl From<Lines> for Sha256 {
    fn from(lines: Lines) -> Self {
        lines.hasher
    }
}

#[cfg(test)]
mod tests;
