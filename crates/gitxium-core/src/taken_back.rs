//! Changes that were merged, taken back, and would now be left out without a word.
//!
//! Git goes by history, not by content: once a commit is part of a branch, merging it again brings nothing, even if a
//! revert removed all of it in the meantime. Whoever merges the same branch again misses code and sees no conflict.
//! Taking back the revert first is what brings the changes in.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{
    error::{ErrorCode, GitError, Result},
    integration::{IntegrationPlan, Strategy},
    model::Oid,
    prediction::{Tried, can_replay},
    repo::Repository,
    rewrite::CommitTitle,
    runner::Cancel,
};

/// Commits whose messages are read, the latest first. Reading more would keep the user waiting.
pub const MAX_SEARCHED: usize = 20_000;
/// Reverts that are reported; the latest matter most.
pub const MAX_FOUND: usize = 20;
/// Commits named for each of them.
pub const MAX_NAMED: usize = 20;
/// Reverts that are looked at in detail.
const MAX_CANDIDATES: usize = 200;
/// Commits of a reverted merge that are looked at.
const MAX_OF_MERGE: usize = 1000;
/// Comparing changes reads every diff, so more commits than this on both sides are not compared.
pub(crate) const MAX_COMPARED: usize = 5_000;
const REVERTS: &str = "This reverts commit ";

/// A revert that keeps changes out although their history counts as included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenBack {
    /// The commit to revert in order to get the changes back.
    pub revert: CommitTitle,
    /// What it took back: a single commit, or a merge.
    pub original: CommitTitle,
    pub is_merge: bool,
    /// The commits of the other side whose changes are left out, latest first; at most `MAX_NAMED`.
    pub commits: Vec<CommitTitle>,
    pub count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TakenBackSearch {
    /// Latest first, which also is the order to take them back in.
    pub found: Vec<TakenBack>,
    /// Too much history to look at all of it, so there may be more.
    pub incomplete: bool,
}

impl TakenBackSearch {
    pub fn reverts(&self) -> Vec<Oid> {
        self.found.iter().map(|found| found.revert.id.clone()).collect()
    }

    pub fn commit_count(&self) -> usize {
        self.found.iter().map(|found| found.count).sum()
    }
}

/// A commit that says it takes others back.
#[derive(Debug, Clone)]
pub(crate) struct Revert {
    pub title: CommitTitle,
    /// Each with the parent that a reverted merge was compared with, if the message names it.
    targets: Vec<(Oid, Option<Oid>)>,
}

/// The reverts of some commits that still count: those that were taken back themselves are left out.
#[derive(Debug, Default)]
pub(crate) struct Reverts {
    /// By the commit that is taken back.
    pub standing: BTreeMap<Oid, Standing>,
    /// Too much history to look at all of it.
    pub incomplete: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Standing {
    pub by: CommitTitle,
    kept: Option<Oid>,
    /// Position in the history, latest first.
    rank: usize,
}

/// The IDs a message names, as Git writes them.
fn targets(message: &str) -> Vec<(Oid, Option<Oid>)> {
    // Git breaks the line for merges, and people wrap messages
    let text = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let id = |text: &str| -> Option<Oid> {
        let id: String = text.chars().take_while(char::is_ascii_hexdigit).collect();
        (7..=64).contains(&id.len()).then(|| id.to_ascii_lowercase())
    };
    text.match_indices(REVERTS)
        .filter_map(|(at, _)| {
            let rest = &text[at + REVERTS.len()..];
            let target = id(rest)?;
            let kept = rest[target.len()..]
                .strip_prefix(", reversing changes made to ")
                .and_then(id);
            Some((target, kept))
        })
        .collect()
}

impl Repository {
    /// What `strategy` would leave out because it was taken back before. Changes nothing.
    pub fn taken_back_for(
        &self,
        plan: &IntegrationPlan,
        strategy: Strategy,
        cancel: &Cancel,
    ) -> Result<TakenBackSearch> {
        if plan.unrelated {
            return Ok(TakenBackSearch::default());
        }
        match strategy {
            // The commits of this side are the ones that get applied, on top of the other one
            Strategy::Rebase => self.taken_back(&plan.source_head, &plan.head, true, cancel),
            _ => self.taken_back(&plan.head, &plan.source_head, false, cancel),
        }
    }

    /// Changes of `source` that were part of `target` until a revert there took them out again.
    ///
    /// `copies` also finds commits that `target` had under another ID: a rebase leaves those out as well.
    pub fn taken_back(
        &self,
        target: &str,
        source: &str,
        copies: bool,
        cancel: &Cancel,
    ) -> Result<TakenBackSearch> {
        let (target, source) = (self.resolve(target)?, self.resolve(source)?);
        // Only reverts the source does not have itself
        let reverts = self.reverts_between(&source, &target, cancel)?;
        let mut search = TakenBackSearch {
            found: vec![],
            incomplete: reverts.incomplete,
        };
        if reverts.standing.is_empty() {
            return Ok(search);
        }
        // Taken back over there as well, so both sides agree
        let own = self.reverts_between(&target, &source, cancel)?;
        let mut candidates: Vec<(Oid, Standing)> = reverts
            .standing
            .into_iter()
            .filter(|(id, _)| !own.standing.contains_key(id))
            .collect();
        candidates.sort_by_key(|(_, standing)| standing.rank);
        if candidates.len() > MAX_CANDIDATES {
            search.incomplete = true;
            candidates.truncate(MAX_CANDIDATES);
        }
        let ids: Vec<Oid> = candidates.iter().map(|(id, _)| id.clone()).collect();
        let (strange, foreign) = (self.outside_of(&ids, &target)?, self.outside_of(&ids, &source)?);
        let equal = if copies {
            self.equal_changes(&target, &source, cancel)?
        } else {
            HashSet::new()
        };
        let view = can_replay().then(|| self.scratch_view()).transpose()?;
        let tree = self
            .git()
            .args(["rev-parse", &format!("{target}^{{tree}}")])
            .run()?
            .line();
        let mut seen = HashSet::new();
        let parents_of: HashMap<Oid, Vec<Oid>> = self
            .raw_commits(&ids)?
            .into_iter()
            .map(|commit| (commit.id, commit.parents))
            .collect();
        for (id, Standing { by, kept, .. }) in candidates {
            let parents = parents_of.get(&id).cloned().unwrap_or_default();
            // Most reverts have nothing to do with the other side, and the checks below take a process each
            if parents.len() < 2 && foreign.contains(&id) && !equal.contains(&id) {
                continue;
            }
            // A message can claim anything, for example after it was copied to another branch
            if strange.contains(&id) || !self.is_ancestor(&id, &by.id)? || self.is_revert_of_change(&id)? {
                continue;
            }
            let is_merge = parents.len() > 1;
            let lost = if is_merge {
                let kept = kept
                    .and_then(|kept| parents.iter().find(|parent| parent.starts_with(&kept)))
                    .unwrap_or(&parents[0]);
                let others: Vec<&Oid> = parents.iter().filter(|parent| *parent != kept).collect();
                self.brought_by(kept, &others, &source, &equal, cancel)?
            } else if !foreign.contains(&id) || equal.contains(&id) {
                vec![id.clone()]
            } else {
                vec![]
            };
            if lost.is_empty() || !seen.insert(by.id.clone()) {
                continue;
            }
            if let Some(view) = &view
                && let Tried::Tree(result) =
                    view.try_merge(Some(&by.id), &target, &format!("{}^1", by.id), cancel)?
                && result == tree
            {
                // Somebody brought the changes back in another way
                continue;
            }
            if search.found.len() == MAX_FOUND {
                search.incomplete = true;
                break;
            }
            search.found.push(TakenBack {
                revert: by,
                original: self.title(&id)?,
                is_merge,
                count: lost.len(),
                commits: self.titles(&lost[..lost.len().min(MAX_NAMED)])?,
            });
        }
        Ok(search)
    }

    /// The commits that a merge brought in from its other parents and that `source` has as well. Those that the kept
    /// side had under another ID already are left out: reverting the merge did not take them back.
    fn brought_by(
        &self,
        kept: &str,
        others: &[&Oid],
        source: &str,
        equal: &HashSet<Oid>,
        cancel: &Cancel,
    ) -> Result<Vec<Oid>> {
        let mut brought: Vec<Oid> = vec![];
        for other in others {
            let compared = self.count_compared(kept, other)? <= MAX_COMPARED;
            let output = self
                .git()
                .cancel(cancel)
                .args(["rev-list", "--no-merges", "--topo-order", "--right-only"])
                .args(compared.then_some("--cherry-pick"))
                .arg(format!("--max-count={MAX_OF_MERGE}"))
                .arg(format!("{kept}...{other}"))
                .run()?
                .text();
            let found: Vec<Oid> = output.lines().map(str::to_owned).collect();
            let foreign = self.outside_of(&found, source)?;
            brought.extend(
                found
                    .into_iter()
                    .filter(|id| !foreign.contains(id) || equal.contains(id)),
            );
        }
        let mut seen = HashSet::new();
        brought.retain(|id| seen.insert(id.clone()));
        Ok(brought)
    }

    /// Which of these commits are not part of the history of `tip`.
    fn outside_of(&self, commits: &[Oid], tip: &str) -> Result<HashSet<Oid>> {
        if commits.is_empty() {
            return Ok(HashSet::new());
        }
        let output = self
            .git()
            .args(["rev-list", "--stdin"])
            .stdin(format!("{}\n^{tip}\n", commits.join("\n")))
            .run()?
            .text();
        let outside: HashSet<&str> = output.lines().collect();
        Ok(commits
            .iter()
            .filter(|id| outside.contains(id.as_str()))
            .cloned()
            .collect())
    }

    /// Whether a commit only removes something, being the revert of a change. Reverting that one brought the change
    /// back, so nothing is missing.
    fn is_revert_of_change(&self, commit: &str) -> Result<bool> {
        let (mut id, mut removes) = (commit.to_owned(), false);
        // A revert of a revert of a revert is about as far as people go
        for _ in 0..10 {
            let Some((target, _)) = targets(&self.message_of(&id)?).into_iter().next() else {
                break;
            };
            let Ok(target) = self.resolve(&target) else {
                break;
            };
            removes = !removes;
            id = target;
        }
        Ok(removes)
    }

    /// Commits of `target` whose change `source` has under another ID.
    fn equal_changes(&self, target: &str, source: &str, cancel: &Cancel) -> Result<HashSet<Oid>> {
        if self.count_compared(target, source)? > MAX_COMPARED {
            return Ok(HashSet::new());
        }
        let output = self
            .git()
            .cancel(cancel)
            .args(["rev-list", "--cherry-mark", "--left-only", "--no-merges"])
            .arg(format!("{target}...{source}"))
            .run()?
            .text();
        Ok(output
            .lines()
            .filter_map(|line| line.strip_prefix('='))
            .map(str::to_owned)
            .collect())
    }

    /// How many commits only one of both has.
    pub(crate) fn count_compared(&self, a: &str, b: &str) -> Result<usize> {
        let output = self
            .git()
            .args(["rev-list", "--count", "--no-merges"])
            .arg(format!("--max-count={}", MAX_COMPARED + 1))
            .arg(format!("{a}...{b}"))
            .run()?;
        output
            .line()
            .parse()
            .map_err(|_| GitError::invalid("unexpected rev-list output"))
    }

    /// The reverts among the commits of `from..to` that still count.
    pub(crate) fn reverts_between(&self, from: &str, to: &str, cancel: &Cancel) -> Result<Reverts> {
        let mut count = 0;
        let mut found: Vec<Revert> = vec![];
        self.git()
            .cancel(cancel)
            .args(["log", "-z", "--topo-order", "--no-show-signature"])
            .args(["--encoding=UTF-8", "--format=%H%n%P%n%B"])
            .arg(format!("--max-count={}", MAX_SEARCHED + 1))
            .args([&format!("{from}..{to}"), "--"])
            .stream(0, |record| {
                count += 1;
                let text = String::from_utf8_lossy(record);
                let mut parts = text.splitn(3, '\n');
                if let (Some(id), Some(parents), Some(message)) = (parts.next(), parts.next(), parts.next()) {
                    let targets = targets(message);
                    // Merges only repeat what the commits they bring in say
                    if !targets.is_empty() && !parents.contains(' ') {
                        found.push(Revert {
                            title: CommitTitle {
                                id: id.to_owned(),
                                subject: message.lines().next().unwrap_or_default().trim_end().to_owned(),
                            },
                            targets,
                        });
                    }
                }
                count <= MAX_SEARCHED
            })?;
        let mut reverts = Reverts {
            standing: BTreeMap::new(),
            incomplete: count > MAX_SEARCHED,
        };
        let full = self.full_ids(found.iter().flat_map(|revert| &revert.targets))?;
        // Latest first: whatever took a revert back is known before the revert itself
        for (rank, revert) in found.into_iter().enumerate() {
            if reverts.standing.contains_key(&revert.title.id) {
                continue;
            }
            for (target, kept) in revert.targets {
                let Some(id) = full.get(&target) else {
                    continue;
                };
                reverts.standing.entry(id.clone()).or_insert_with(|| Standing {
                    by: revert.title.clone(),
                    kept,
                    rank,
                });
            }
        }
        Ok(reverts)
    }

    /// Shortened IDs with the commits they stand for, as far as those exist.
    fn full_ids<'a>(&self, ids: impl Iterator<Item = &'a (Oid, Option<Oid>)>) -> Result<HashMap<Oid, Oid>> {
        let ids: Vec<&Oid> = ids.map(|(id, _)| id).collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let input: String = ids.iter().map(|id| format!("{id}\n")).collect();
        let output = self
            .git()
            .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
            .stdin(input)
            .run()?
            .text();
        // One line for each, in the same order; missing and ambiguous ones say so instead of a type
        Ok(ids
            .into_iter()
            .zip(output.lines())
            .filter_map(|(id, line)| Some((id.clone(), line.strip_suffix(" commit")?.to_owned())))
            .collect())
    }

    /// A commit on top of `base` for each revert that takes it back, made without index and worktree.
    pub(crate) fn with_restored(&self, base: &str, reverts: &[Oid]) -> Result<Oid> {
        if !can_replay() {
            return Err(GitError::invalid(
                "this version of Git cannot bring the changes back before a rebase",
            )
            .with_hint("Update Git to 2.40 or newer, or bring them back on the other branch first."));
        }
        let sign = self.signs_commits()?.then_some("-S");
        let mut tip = base.to_owned();
        for revert in reverts {
            if !self.is_ancestor(revert, base)? {
                return Err(GitError::stale("the reverts on the other branch"));
            }
            let tree = match self.try_merge(Some(revert), &tip, &format!("{revert}^1"), &Cancel::new())? {
                Tried::Tree(tree) => tree,
                Tried::Conflicts(files) => {
                    // Not the code of a conflict, because there is nothing to resolve or to abort
                    return Err(GitError::new(
                        ErrorCode::InvalidArgument,
                        format!("bringing the changes back conflicts in {}", files.join(", ")),
                    )
                    .with_hint(
                        "Nothing was changed. Bring them back on the other branch first, or merge instead of rebasing.",
                    ));
                }
            };
            let subject = self.title(revert)?.subject;
            // The names Git gives as well
            let subject = match subject.strip_prefix("Revert \"") {
                Some(rest) => format!("Reapply \"{rest}"),
                None => format!("Revert \"{subject}\""),
            };
            tip = self
                .git()
                .writes()
                .args(["commit-tree", &tree, "-p", &tip])
                .args(sign)
                .args(["-F", "-"])
                .stdin(format!("{subject}\n\n{REVERTS}{revert}.\n"))
                .run()?
                .line();
        }
        Ok(tip)
    }

    /// Only takes the reverts back, for branches that count as merged already.
    pub fn restore_taken_back(&self, plan: &IntegrationPlan, reverts: &[Oid]) -> Result<()> {
        self.replay(crate::integrate::OngoingKind::Revert, reverts, 1, &|| {
            if self.resolve("HEAD")? == plan.head && self.current_branch()? == plan.branch {
                return Ok(());
            }
            Err(GitError::stale("the current branch"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{integration::RebaseOptions, testing::TestRepo};

    fn head(repo: &TestRepo) -> Oid {
        repo.git(&["rev-parse", "HEAD"])
    }

    /// `topic` with two commits was merged into `main` and reverted there. Then both went on.
    fn reverted() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("base", "base", "base");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("one", "1", "topic one");
        repo.commit("two", "2", "topic two");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main");
        repo.git(&["merge", "-q", "--no-edit", "topic"]);
        repo.git(&["revert", "--no-edit", "-m", "1", "HEAD"]);
        repo.commit("later", "later", "later");
        repo
    }

    fn go_on(repo: &TestRepo) {
        repo.git(&["switch", "-q", "topic"]);
        repo.commit("three", "3", "topic three");
        repo.git(&["switch", "-q", "main"]);
    }

    fn search(repo: &TestRepo, strategy: Strategy) -> TakenBackSearch {
        let plan = repo.repo.integration_plan("topic").unwrap();
        repo.repo.taken_back_for(&plan, strategy, &Cancel::new()).unwrap()
    }

    fn subjects(commits: &[CommitTitle]) -> Vec<&str> {
        commits.iter().map(|title| title.subject.as_str()).collect()
    }

    fn integrate(repo: &TestRepo, strategy: Strategy) -> Result<()> {
        let reverts = search(repo, strategy).reverts();
        assert!(!reverts.is_empty());
        let plan = repo.repo.integration_plan("topic").unwrap();
        repo.repo
            .integrate_restoring(&plan, strategy, RebaseOptions::default(), &reverts)
    }

    #[test]
    fn a_reverted_merge_is_named_and_brought_back_in_one_step() {
        for strategy in [Strategy::Merge, Strategy::MergeCommit, Strategy::Squash] {
            let repo = reverted();
            go_on(&repo);
            let found = search(&repo, strategy);
            assert!(!found.incomplete);
            let [only] = &found.found[..] else {
                panic!("{found:?}");
            };
            assert!(only.is_merge && only.revert.subject.starts_with("Revert \"Merge branch"));
            assert_eq!(
                (subjects(&only.commits), only.count),
                (vec!["topic two", "topic one"], 2)
            );
            let before = head(&repo);
            // Without it the files are missing and nothing says so
            let plan = repo.repo.integration_plan("topic").unwrap();
            repo.repo.integrate(&plan, strategy).unwrap();
            assert!(!repo.path().join("one").exists() && repo.path().join("three").exists());
            repo.repo.undo().unwrap();
            assert_eq!(head(&repo), before);

            integrate(&repo, strategy).unwrap();
            assert_eq!((repo.read("one"), repo.read("three")), ("1".into(), "3".into()));
            repo.repo.undo().unwrap();
            assert_eq!(head(&repo), before);
            assert_eq!(repo.git(&["status", "--porcelain"]), "");
        }
    }

    #[test]
    fn what_was_there_before_the_merge_is_not_missing() {
        let repo = TestRepo::new();
        repo.commit("base", "base", "base");
        repo.git(&["switch", "-qc", "topic"]);
        let one = repo.commit("one", "1", "topic one");
        repo.commit("two", "2", "topic two");
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["cherry-pick", &one]);
        repo.git(&["merge", "-q", "--no-edit", "topic"]);
        repo.git(&["revert", "--no-edit", "-m", "1", "HEAD"]);
        assert_eq!(repo.read("one"), "1");
        let found = search(&repo, Strategy::Merge);
        assert_eq!(subjects(&found.found[0].commits), ["topic two"]);
    }

    #[test]
    fn a_branch_without_new_commits_can_be_brought_back_too() {
        let repo = reverted();
        let plan = repo.repo.integration_plan("topic").unwrap();
        assert_eq!(plan.incoming_count, 0);
        let reverts = search(&repo, Strategy::Merge).reverts();
        repo.repo.restore_taken_back(&plan, &reverts).unwrap();
        assert_eq!(repo.read("two"), "2");
        // The revert does not count any more, and the old plan is not carried out twice
        assert!(search(&repo, Strategy::Merge).found.is_empty());
        assert_eq!(
            repo.repo.restore_taken_back(&plan, &reverts).unwrap_err().code,
            ErrorCode::StalePlan
        );
        // Until somebody takes the changes out once more
        repo.git(&["revert", "--no-edit", "HEAD"]);
        assert_eq!(search(&repo, Strategy::Merge).found.len(), 1);
    }

    #[test]
    fn single_commits_and_a_rebase() {
        let repo = TestRepo::new();
        repo.commit("base", "base", "base");
        let shared = repo.commit("shared", "x", "shared");
        repo.git(&["switch", "-qc", "topic"]);
        repo.git(&["revert", "--no-edit", &shared]);
        repo.commit("t", "t", "topic");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main");
        // The other branch took it back on purpose, and merging it does what it says
        assert!(search(&repo, Strategy::Merge).found.is_empty());
        let found = search(&repo, Strategy::Rebase);
        assert_eq!(subjects(&found.found[0].commits), ["shared"]);
        assert!(!found.found[0].is_merge);
        let before = head(&repo);
        integrate(&repo, Strategy::Rebase).unwrap();
        assert_eq!(repo.read("shared"), "x");
        assert_eq!(
            repo.git(&["log", "-3", "--format=%s"]),
            "main\nReapply \"shared\"\ntopic"
        );
        repo.repo.undo().unwrap();
        assert_eq!(head(&repo), before);
        // Both sides took it back
        repo.git(&["revert", "--no-edit", &shared]);
        assert!(search(&repo, Strategy::Rebase).found.is_empty());
    }

    #[test]
    fn a_rebase_leaves_out_copies_that_were_taken_back() {
        let repo = TestRepo::new();
        repo.commit("base", "base", "base");
        repo.git(&["branch", "topic"]);
        let fix = repo.commit("fix", "fixed", "fix");
        repo.commit("m", "m", "main");
        repo.git(&["switch", "-q", "topic"]);
        repo.commit("t", "t", "topic");
        repo.git(&["cherry-pick", &fix]);
        repo.git(&["revert", "--no-edit", "HEAD"]);
        repo.git(&["switch", "-q", "main"]);
        // Merging compares contents, so the fix stays
        assert!(search(&repo, Strategy::Merge).found.is_empty());
        assert_eq!(search(&repo, Strategy::Rebase).found.len(), 1);
        integrate(&repo, Strategy::Rebase).unwrap();
        assert_eq!(repo.read("fix"), "fixed");
    }

    #[test]
    fn what_is_back_or_only_claimed_does_not_count() {
        // Copied again by hand
        let repo = reverted();
        repo.write("one", "1");
        repo.write("two", "2");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "again"]);
        assert!(search(&repo, Strategy::Merge).found.is_empty());

        let repo = reverted();
        repo.git(&["reset", "-q", "--hard", "HEAD~2"]);
        let foreign = repo.git(&["commit-tree", "HEAD^{tree}", "-m", "foreign"]);
        for claim in [&foreign, &"1234567".to_owned(), &"f".repeat(40)] {
            repo.commit("c", claim, &format!("Say so\n\nThis reverts commit {claim}."));
        }
        assert!(search(&repo, Strategy::Merge).found.is_empty());
        // A revert that was reverted removed code before and brings it back now
        let gone = repo.git(&["rev-parse", "HEAD~3^2"]);
        repo.git(&["revert", "--no-edit", &gone]);
        let revert = head(&repo);
        repo.git(&["branch", "-f", "topic"]);
        repo.git(&["revert", "--no-edit", &revert]);
        assert!(search(&repo, Strategy::Merge).found.is_empty());
    }

    #[test]
    fn a_failure_in_between_leaves_nothing_half_done() {
        let repo = reverted();
        go_on(&repo);
        let before = head(&repo);
        repo.write("three", "mine");
        assert!(integrate(&repo, Strategy::Merge).is_err());
        assert_eq!((head(&repo), repo.read("three")), (before.clone(), "mine".into()));
        assert!(!repo.repo.ongoing_blocks());
        std::fs::remove_file(repo.path().join("three")).unwrap();
        // The place is taken by another file now, so bringing the old one back stops first
        repo.commit("one", "other", "another one");
        let error = integrate(&repo, Strategy::Merge).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict, "{error:?}");
        repo.repo.abort_ongoing().unwrap();
        assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "another one");
        // A rebase finds out before it starts
        repo.git(&["switch", "-q", "topic"]);
        let plan = repo.repo.integration_plan("main").unwrap();
        let found = repo
            .repo
            .taken_back_for(&plan, Strategy::Rebase, &Cancel::new())
            .unwrap();
        let error = repo
            .repo
            .integrate_restoring(
                &plan,
                Strategy::Rebase,
                RebaseOptions::default(),
                &found.reverts(),
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
        assert!(!repo.repo.ongoing_blocks());
    }

    #[test]
    fn messages_are_read_the_way_git_writes_them() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let merge = format!("Revert \"x\"\n\nThis reverts commit {a}, reversing\nchanges made to {b}.\n");
        assert_eq!(targets(&merge), [(a.clone(), Some(b))]);
        assert_eq!(targets(&format!("This reverts commit {a}.")), [(a, None)]);
        assert!(targets("This reverts commit abc. This reverts commit \"x\"").is_empty());
    }
}
