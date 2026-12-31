//! Synchronization in steps: where the branch stands towards its remote, and one operation per step, so nothing is
//! published that was not shown first.
//!
//! A push whose connection breaks may still have arrived. That is written down before sending and only settled by
//! asking the remote, never by pushing again.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::PathBuf,
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    error::{ErrorCode, GitError, Result},
    fingerprint::digest,
    integrate::MergeMode,
    journal,
    model::Oid,
    publish::{PushCommit, PushEffect, PushPlan, PushUpdate, Upstream},
    remote::{Progress, PullMode, PushOptions},
    repo::Repository,
    rewritten::Rewritten,
    runner::Cancel,
};

/// Commits listed per direction; counts are always complete.
pub(crate) const MAX_COMMITS: usize = 50;
const CHECKS_FILE: &str = "sync.json";
const PUSHES_FILE: &str = "pushes.json";
const INCOMPLETE_FILE: &str = "incomplete-pushes.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    /// Nothing is saved yet, so there is nothing to synchronize.
    Unborn,
    /// No branch is checked out.
    Detached,
    NoRemote,
    /// The branch tracks nothing and there are several remotes. A guess could publish in the wrong place.
    ChooseRemote,
    /// The branch is not on the remote yet.
    Unpublished,
    /// The remote has a branch of the same name, which this one does not track.
    SameName,
    /// The tracked branch is no longer on the remote.
    UpstreamGone,
    UpToDate,
    /// Everything downloaded is integrated; own commits are not uploaded.
    Ahead,
    /// Commits are downloaded and not integrated.
    Behind,
    Diverged,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Commits {
    pub count: usize,
    /// Newest first; at most `MAX_COMMITS`.
    pub commits: Vec<PushCommit>,
}

/// A push that was sent without learning how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPush {
    pub remote: String,
    /// Credentials are redacted.
    pub urls: Vec<String>,
    pub updates: Vec<PushUpdate>,
    pub sets_upstream: bool,
    /// What the branch tracked before; only that may be replaced once the push turns out to have arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_upstream: Upstream,
    /// Seconds since the Unix epoch.
    pub time: i64,
}

impl PendingPush {
    pub fn new(plan: &PushPlan) -> Self {
        Self {
            remote: plan.remote.clone(),
            urls: plan.urls.clone(),
            updates: plan.updates.clone(),
            sets_upstream: plan.sets_upstream,
            replaces_upstream: plan.replaces_upstream.clone(),
            time: now(),
        }
    }

    /// Whether both send the same objects to the same refs, whatever was known about the remote before.
    pub fn sends_the_same(&self, other: &Self) -> bool {
        let sent = |push: &Self| -> Vec<(String, Oid)> {
            let updates = push.updates.iter();
            updates
                .map(|update| (update.destination.clone(), update.object.clone()))
                .collect()
        };
        self.remote == other.remote && sent(self) == sent(other)
    }

    /// Whether these updates wrote to every ref this push was about.
    fn is_covered_by(&self, updates: &[PushUpdate]) -> bool {
        self.updates.iter().all(|update| {
            updates
                .iter()
                .any(|newer| newer.destination == update.destination)
        })
    }
}

/// Which addresses of the remote have everything a push sent.
enum Arrival {
    Everywhere,
    InPart,
    Nowhere,
}

/// What asking the remote about a pending push found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushOutcome {
    Arrived,
    /// The remote does not have it, so it is safe to send again.
    NotArrived,
}

/// Where the current branch stands, as of the last time the remote was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncPlan {
    /// Identifies everything the plan is based on; the steps refuse when it no longer holds.
    pub id: String,
    pub state: SyncState,
    pub branch: Option<String>,
    pub head: Option<Oid>,
    pub remotes: Vec<String>,
    /// The one remote the steps talk to.
    pub remote: Option<String>,
    /// The branch there, as `remote/branch`, even when it does not exist yet.
    pub target: Option<String>,
    /// What the remote branch pointed to when it was last asked.
    pub target_id: Option<Oid>,
    /// When the remote was last asked successfully, in seconds since the Unix epoch.
    pub checked_at: Option<i64>,
    pub incoming: Commits,
    pub outgoing: Commits,
    /// The remote branch was replaced, and this branch still builds on what it was before. `outgoing` then also lists
    /// commits that were taken away there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rewritten: Option<Rewritten>,
    /// What an upload would send.
    pub push: Option<PushPlan>,
    /// Pushes with an unknown result, oldest first.
    pub pending: Vec<PendingPush>,
}

impl SyncPlan {
    /// Whether it is unknown how an earlier push to this remote ended. Other remotes do not matter here.
    pub fn has_pending(&self) -> bool {
        self.pending
            .iter()
            .any(|pending| Some(&pending.remote) == self.remote.as_ref())
    }
}

impl Repository {
    /// Works out where the branch stands from what is known locally; contacts nobody. `remote` is the choice for a
    /// branch that tracks nothing.
    pub fn sync_plan(&self, remote: Option<&str>) -> Result<SyncPlan> {
        let remotes = self.remote_names()?;
        let mut plan = SyncPlan {
            id: String::new(),
            state: SyncState::Unborn,
            branch: self.current_branch()?,
            head: self.head_commit()?,
            remotes,
            remote: None,
            target: None,
            target_id: None,
            checked_at: None,
            incoming: Commits::default(),
            outgoing: Commits::default(),
            rewritten: None,
            push: None,
            pending: self.pending_pushes(),
        };
        self.fill(&mut plan, remote)?;
        plan.checked_at = plan.remote.as_deref().and_then(|remote| self.last_check(remote));
        plan.id = digest(format!(
            "{:?}",
            (
                (&plan.state, &plan.branch, &plan.head, &plan.remote),
                (&plan.target, &plan.target_id),
                plan.push.as_ref().map(|push| (&push.urls, &push.updates)),
                plan.rewritten.as_ref().map(|rewritten| &rewritten.fork),
            )
        ));
        Ok(plan)
    }

    fn fill(&self, plan: &mut SyncPlan, chosen: Option<&str>) -> Result<()> {
        if plan.head.is_none() {
            return Ok(());
        }
        let Some(branch) = plan.branch.clone() else {
            plan.state = SyncState::Detached;
            return Ok(());
        };
        let upstream = self.upstream_of(&branch)?;
        let tracked = upstream
            .clone()
            // `.` is another local branch; a removed remote is no remote
            .filter(|(remote, _)| plan.remotes.contains(remote));
        let (remote, name) = match (&tracked, chosen, plan.remotes.as_slice()) {
            (Some((remote, merge)), _, _) => {
                let name = merge.strip_prefix("refs/heads/").unwrap_or(merge);
                (remote.clone(), name.to_owned())
            }
            (None, Some(chosen), _) => {
                self.check_remote_in(chosen, &plan.remotes)?;
                (chosen.to_owned(), branch.clone())
            }
            (None, None, []) => {
                plan.state = SyncState::NoRemote;
                return Ok(());
            }
            (None, None, [only]) => (only.clone(), branch.clone()),
            (None, None, _) => {
                plan.state = SyncState::ChooseRemote;
                return Ok(());
            }
        };
        plan.target = Some(format!("{remote}/{name}"));
        plan.target_id = self.resolve(&format!("refs/remotes/{remote}/{name}")).ok();
        plan.remote = Some(remote);
        let mut only_here = HashSet::new();
        if let Some(theirs) = &plan.target_id {
            [plan.outgoing, plan.incoming] = self.log_sides(theirs, &mut only_here)?;
        }
        let state = match (&tracked, &plan.target_id) {
            (None, Some(_)) => SyncState::SameName,
            (None, None) => SyncState::Unpublished,
            (Some(_), None) => SyncState::UpstreamGone,
            (Some(_), Some(_)) => match (plan.outgoing.count, plan.incoming.count) {
                (0, 0) => SyncState::UpToDate,
                (_, 0) => SyncState::Ahead,
                (0, _) => SyncState::Behind,
                _ => SyncState::Diverged,
            },
        };
        plan.state = state;
        if let (SyncState::Ahead | SyncState::Diverged, Some(target), Some(theirs)) =
            (state, &plan.target, &plan.target_id)
        {
            plan.rewritten = self.find_rewritten(target, theirs, &only_here, plan.incoming.count)?;
        }
        if plan.state == SyncState::UpToDate {
            return self.fill_incomplete(plan);
        }
        if matches!(
            plan.state,
            SyncState::Unpublished | SyncState::UpstreamGone | SyncState::Ahead | SyncState::Diverged
        ) {
            let push = self.push_plan_with(&upload(plan), &plan.remotes, upstream)?;
            if plan.target_id.is_none() {
                plan.outgoing = Commits {
                    count: push.commit_count,
                    commits: push.commits.clone(),
                };
            }
            plan.push = Some(push);
        }
        Ok(())
    }

    /// The remote-tracking branch follows one address. When a push broke off before the others had it, there is still
    /// something to send although nothing here shows it.
    fn fill_incomplete(&self, plan: &mut SyncPlan) -> Result<()> {
        let (Some(remote), Some(target)) = (&plan.remote, &plan.target) else {
            return Ok(());
        };
        let Some(name) = target.strip_prefix(&format!("{remote}/")) else {
            return Ok(());
        };
        let Some(update) = self.left_behind(remote, &format!("refs/heads/{name}")) else {
            return Ok(());
        };
        if update.previous == plan.head {
            return Ok(());
        }
        let mut push = self.push_plan(&upload(plan))?;
        let known = update.previous.as_ref().filter(|id| self.resolve(id).is_ok());
        let range = known.map_or_else(|| "HEAD".to_owned(), |id| format!("{id}..HEAD"));
        let (commits, count) = self.log_range(&[&range], MAX_COMMITS)?;
        push.commit_count = count;
        push.commits = commits
            .iter()
            .map(|commit| PushCommit {
                id: commit.id.clone(),
                subject: commit.subject.clone(),
            })
            .collect();
        plan.outgoing = Commits { count, commits };
        plan.state = SyncState::Ahead;
        plan.push = Some(push);
        Ok(())
    }

    /// What HEAD has and `theirs` lacks, and the other way round. `only_here` gets the complete first side.
    fn log_sides(&self, theirs: &str, only_here: &mut HashSet<Oid>) -> Result<[Commits; 2]> {
        let (mut ours, mut incoming) = (Commits::default(), Commits::default());
        self.git()
            .args(["log", "--left-right", "--no-show-signature", "--encoding=UTF-8"])
            .args(["--format=%m%H%x00%s", &format!("HEAD...{theirs}"), "--"])
            .stream(b'\n', |line| {
                let line = String::from_utf8_lossy(line);
                let side = if line.starts_with('<') {
                    &mut ours
                } else {
                    &mut incoming
                };
                side.count += 1;
                let Some((id, subject)) = line.get(1..).and_then(|line| line.split_once('\0')) else {
                    return true;
                };
                if line.starts_with('<') {
                    only_here.insert(id.to_owned());
                }
                if side.commits.len() < MAX_COMMITS {
                    side.commits.push(PushCommit {
                        id: id.to_owned(),
                        subject: subject.to_owned(),
                    });
                }
                true
            })?;
        Ok([ours, incoming])
    }

    /// Asks the remote for news and works out the plan again. Updates remote-tracking branches, nothing else.
    pub fn sync_check(
        &self,
        remote: Option<&str>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<SyncPlan> {
        let plan = self.sync_plan(remote)?;
        let Some(name) = &plan.remote else {
            return Err(
                GitError::new(ErrorCode::NoUpstream, "there is no single remote to check")
                    .with_hint("Name the remote, or add one first."),
            );
        };
        self.fetch(Some(name), cancel, on_progress)?;
        self.sync_plan(remote)
    }

    /// Integrates exactly the downloaded commits the plan lists. Contacts nobody.
    pub fn sync_integrate(&self, plan: &SyncPlan, mode: PullMode) -> Result<()> {
        let (Some(target), Some(theirs)) = (&plan.target, &plan.target_id) else {
            return Err(GitError::new(
                ErrorCode::NoUpstream,
                "nothing was downloaded that could be integrated",
            )
            .with_hint("Check the remote first."));
        };
        self.still(plan)?;
        // The full name cannot be mistaken for a local branch, and git turns it into a readable message
        let source = format!("refs/remotes/{target}");
        let known = self.only_if(Some(target.clone()), {
            let (source, theirs, head) = (source.clone(), theirs.clone(), plan.head.clone());
            move |repo| {
                if repo.resolve(&source)? == theirs && repo.head_commit()? == head {
                    Ok(())
                } else {
                    Err(GitError::stale("the versions to integrate"))
                }
            }
        });
        match mode {
            PullMode::FastForward => known.merge(&source, MergeMode::FastForwardOnly),
            PullMode::Merge => known.merge(&source, MergeMode::Auto),
            PullMode::NoFastForward => known.merge(&source, MergeMode::NoFastForward),
            PullMode::Rebase => known.rebase(&source),
        }
    }

    /// Sends exactly what the plan lists, after asking the remote whether its branch is still where the plan says.
    ///
    /// Fails with `OutcomeUnknown` when the connection broke: call `verify_pushes` then, never this again.
    pub fn sync_push(
        &self,
        plan: &SyncPlan,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let open = |pending: &PendingPush| Some(&pending.remote) == plan.remote.as_ref();
        if self.pending_pushes().iter().any(open) {
            return Err(outcome_unknown("an earlier push has an unknown result"));
        }
        self.still(plan)?;
        let (Some(push), Some(remote)) = (&plan.push, &plan.remote) else {
            return Err(GitError::invalid("there is nothing to upload"));
        };
        let options = upload(plan);
        let now = self.inspect_push(&options, cancel)?;
        if let [update] = now.updates.as_slice() {
            if update.effect == PushEffect::UpToDate {
                // Someone sent the same commits already; only our record of it is missing
                self.fetch(Some(remote), cancel, on_progress)?;
                self.forget_incomplete(remote, std::slice::from_ref(update))?;
                return self.track(
                    plan.branch.as_deref(),
                    push.sets_upstream,
                    &push.replaces_upstream,
                    plan.target.as_deref(),
                );
            }
            if let Some(previous) = &update.previous
                && plan.target_id == plan.head
                && self.resolve(previous).is_ok()
                && !self.is_ancestor(previous, "HEAD")?
            {
                return Err(GitError::new(
                    ErrorCode::NonFastForward,
                    format!("another address of {remote} still has the version that was replaced"),
                )
                .with_hint("Push with force again: that replaces only what was there before."));
            }
            // Only comparable when it goes exactly to where the remote-tracking branch comes from. Otherwise git itself
            // refuses to replace anything.
            if update.previous != plan.target_id && self.pushes_where_it_fetches(remote)? {
                return Err(GitError::stale(format!(
                    "{} has moved on the remote",
                    plan.target.as_deref().unwrap_or(remote)
                )));
            }
        }
        self.push_planned(&options, push, cancel, on_progress)
            .map_err(|error| {
                let pending = self.pending_pushes();
                if pending.iter().any(|pending| pending.remote == *remote) {
                    outcome_unknown(error.message)
                } else {
                    error
                }
            })
    }

    /// Asks one remote, or all of them, what became of pushes with an unknown result, and settles those. Sends
    /// nothing. `None` when there was nothing to ask. A remote that cannot be asked does not keep the others open.
    pub fn verify_pushes(
        &self,
        remote: Option<&str>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Option<PushOutcome>> {
        let mut worst = None;
        let mut failed = None;
        let wanted = |pending: &PendingPush| remote.is_none_or(|remote| pending.remote == remote);
        for pending in self.pending_pushes().into_iter().filter(wanted) {
            let outcome = match self.verify_push(&pending, cancel, on_progress) {
                Ok(outcome) => outcome,
                Err(error) => {
                    failed.get_or_insert(error);
                    continue;
                }
            };
            if worst != Some(PushOutcome::NotArrived) {
                worst = Some(outcome);
            }
        }
        match failed {
            Some(error) => Err(error),
            None => Ok(worst),
        }
    }

    /// Asks what became of one push, also when it is no longer recorded, and settles it. Sends nothing.
    pub fn verify_push(
        &self,
        pending: &PendingPush,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<PushOutcome> {
        let arrival = if self.check_remote(&pending.remote).is_err() {
            // The remote was removed here, so nobody is left to ask
            Arrival::Nowhere
        } else {
            self.verify(pending, cancel, on_progress)?
        };
        let _guard = self.exclusive();
        let _lock = journal::lock(self)?;
        if self.is_open(pending) {
            self.store_pushes(|pushes| pushes.retain(|other| !other.sends_the_same(pending)))?;
        }
        match arrival {
            Arrival::Everywhere => {
                self.forget_incomplete(&pending.remote, &pending.updates)?;
                Ok(PushOutcome::Arrived)
            }
            Arrival::InPart => {
                self.note_incomplete(pending)?;
                Ok(PushOutcome::NotArrived)
            }
            Arrival::Nowhere => Ok(PushOutcome::NotArrived),
        }
    }

    fn note_incomplete(&self, push: &PendingPush) -> Result<()> {
        let mut incomplete = self.incomplete_pushes();
        let before = incomplete.len();
        // One by one, because what is sent next need not be the same set. Tags have no state here that could hide them.
        for update in push.updates.iter().filter(|update| {
            update.destination.starts_with("refs/heads/") && update.previous.as_ref() != Some(&update.object)
        }) {
            // The oldest one knows best what the remaining addresses had before
            if !incomplete
                .iter()
                .any(|other| other.remote == push.remote && other.is_covered_by(std::slice::from_ref(update)))
            {
                incomplete.push(PendingPush {
                    updates: vec![update.clone()],
                    ..push.clone()
                });
            }
        }
        if incomplete.len() == before {
            return Ok(());
        }
        self.store(INCOMPLETE_FILE, &incomplete)
    }

    /// What an address had before a push to this branch reached only some of them.
    pub(crate) fn left_behind(&self, remote: &str, destination: &str) -> Option<PushUpdate> {
        self.incomplete_pushes()
            .into_iter()
            .filter(|push| push.remote == remote)
            .flat_map(|push| push.updates)
            .find(|update| update.destination == destination)
    }

    /// Pushes that perhaps only some addresses of their remote received.
    fn incomplete_pushes(&self) -> Vec<PendingPush> {
        self.stored(INCOMPLETE_FILE)
    }

    fn forget_incomplete(&self, remote: &str, sent: &[PushUpdate]) -> Result<()> {
        let mut incomplete = self.incomplete_pushes();
        let before = incomplete.len();
        incomplete.retain(|push| !(push.remote == remote && push.is_covered_by(sent)));
        if incomplete.len() == before {
            return Ok(());
        }
        self.store(INCOMPLETE_FILE, &incomplete)
    }

    /// Whether the result of this push is still recorded as unknown.
    pub fn is_open(&self, push: &PendingPush) -> bool {
        self.pending_pushes()
            .iter()
            .any(|pending| pending.sends_the_same(push))
    }

    fn verify(
        &self,
        pending: &PendingPush,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Arrival> {
        let names = pending
            .updates
            .iter()
            .map(|update| update.destination.as_str())
            .collect::<Vec<_>>();
        let everywhere = self.remote_refs_everywhere(&pending.remote, &names, cancel)?;
        let (mut arrived, mut missing) = (false, false);
        let mut fetched = false;
        let expected = everywhere
            .iter()
            .flat_map(|present| pending.updates.iter().map(move |update| (present, update)));
        for (present, update) in expected {
            let has_it = match present.get(&update.destination) {
                Some(id) if *id == update.object => true,
                None => false,
                Some(id) if Some(id) == update.previous.as_ref() => false,
                Some(id) => {
                    // Someone continued from there, or something else took its place
                    if !fetched {
                        self.fetch(Some(&pending.remote), cancel, on_progress)?;
                        fetched = true;
                    }
                    let contained = self
                        .git()
                        .args(["merge-base", "--is-ancestor", &update.object, id])
                        .output()?;
                    contained.code == 0
                }
            };
            arrived |= has_it;
            missing |= !has_it;
        }
        if missing {
            return Ok(if arrived {
                Arrival::InPart
            } else {
                Arrival::Nowhere
            });
        }
        if !fetched {
            self.fetch(Some(&pending.remote), cancel, on_progress)?;
        }
        if let Some(update) = pending.updates.first() {
            let branch = update.source.strip_prefix("refs/heads/");
            let target = update
                .destination
                .strip_prefix("refs/heads/")
                .map(|name| format!("{}/{name}", pending.remote));
            self.track(
                branch,
                pending.sets_upstream,
                &pending.replaces_upstream,
                target.as_deref(),
            )?;
        }
        Ok(Arrival::Everywhere)
    }

    /// Finishes what an interrupted first push would have configured. `target` is a remote and its branch.
    fn track(
        &self,
        branch: Option<&str>,
        wanted: bool,
        replaced: &Upstream,
        target: Option<&str>,
    ) -> Result<()> {
        match (branch, target) {
            (Some(branch), Some(target)) if wanted => {
                let current = self.upstream_of(branch)?;
                // Someone may have chosen another one in the meantime
                if current.is_some() && current != *replaced {
                    return Ok(());
                }
                // Git refuses the short name when a tag or local branch has it as well
                self.set_upstream(branch, Some(&format!("refs/remotes/{target}")))
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn still(&self, plan: &SyncPlan) -> Result<()> {
        // Without an upstream the remote was a choice, which has to be repeated to get the same plan
        if self.sync_plan(plan.remote.as_deref())?.id == plan.id {
            Ok(())
        } else {
            Err(GitError::stale("the versions on one of the two sides"))
        }
    }

    // ---- What outlives the process ----

    /// Pushes nobody knows the result of. A damaged file counts as none, since it could never be settled.
    pub fn pending_pushes(&self) -> Vec<PendingPush> {
        self.stored(PUSHES_FILE)
    }

    /// Written down before sending, so that even a crash leaves the question open. The journal lock must be held.
    pub(crate) fn push_started(&self, plan: &PushPlan) -> Result<PendingPush> {
        let pending = PendingPush::new(plan);
        self.store_pushes(|pushes| pushes.push(pending.clone()))?;
        Ok(pending)
    }

    /// The remote said what happened, which also answers older questions about the same refs.
    pub(crate) fn push_settled(&self, pending: &PendingPush, sent: bool) -> Result<()> {
        self.store_pushes(|pushes| {
            pushes.retain(|other| {
                let superseded =
                    sent && other.remote == pending.remote && other.is_covered_by(&pending.updates);
                other != pending && !superseded
            });
        })?;
        if sent {
            self.forget_incomplete(&pending.remote, &pending.updates)
        } else if pending.urls.len() > 1 {
            // An earlier address may have accepted it before a later one refused or was out of reach
            self.note_incomplete(pending)
        } else {
            Ok(())
        }
    }

    fn store_pushes(&self, change: impl FnOnce(&mut Vec<PendingPush>)) -> Result<()> {
        let mut pushes = self.pending_pushes();
        change(&mut pushes);
        self.store(PUSHES_FILE, &pushes)
    }

    /// Remembers a successful fetch. Only informs, so a failure to write it is no reason to fail the fetch.
    pub(crate) fn note_check(&self, remote: &str) {
        let mut checks: BTreeMap<String, i64> = self.stored(CHECKS_FILE);
        checks.insert(remote.to_owned(), now());
        let _ = self.store(CHECKS_FILE, &checks);
    }

    /// When a remote was last fetched from, in Unix seconds.
    pub(crate) fn last_check(&self, remote: &str) -> Option<i64> {
        let own = self
            .stored::<BTreeMap<String, i64>>(CHECKS_FILE)
            .get(remote)
            .copied();
        own.max(self.fetched_elsewhere(remote))
    }

    /// Fetches by other programs only leave `FETCH_HEAD`, which names the address without credentials and suffix.
    fn fetched_elsewhere(&self, remote: &str) -> Option<i64> {
        let path = self.git_dir().join("FETCH_HEAD");
        let text = fs::read_to_string(&path).ok()?;
        let output = self
            .git()
            .args(["remote", "get-url", "--", remote])
            .output()
            .ok()?;
        let url = output.line();
        let place = url.rsplit_once('@').map_or(url.as_str(), |(_, place)| place);
        let place = place.trim_end_matches('/').trim_end_matches(".git");
        if place.is_empty() || !text.contains(place) {
            return None;
        }
        let modified = fs::metadata(path).ok()?.modified().ok()?;
        i64::try_from(modified.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
    }

    fn stored<T: DeserializeOwned + Default>(&self, name: &str) -> T {
        fs::read(self.own_file(name))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    fn store(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let path = self.own_file(name);
        let data =
            serde_json::to_vec(value).map_err(|error| GitError::new(ErrorCode::Io, error.to_string()))?;
        // Replaced as a whole, so a crash never leaves half a file
        let fresh = path.with_extension("tmp");
        fs::write(&fresh, data)?;
        fs::rename(&fresh, &path)?;
        Ok(())
    }

    fn own_file(&self, name: &str) -> PathBuf {
        self.common_dir().join("gitxium").join(name)
    }
}

/// The current branch to where the plan says, and nothing else.
fn upload(plan: &SyncPlan) -> PushOptions {
    PushOptions {
        remote: plan.remote.clone(),
        branch: plan.branch.clone(),
        ..PushOptions::default()
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}

fn outcome_unknown(message: impl Into<String>) -> GitError {
    GitError::new(ErrorCode::OutcomeUnknown, message)
        .with_hint("Ask the remote whether it arrived before sending anything again.")
}

/// Whether a failed push certainly has a known result: refused by the remote, or never got through to it.
pub fn is_settled(error: &GitError) -> bool {
    let text = error.message.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if error.code == ErrorCode::Cancelled {
        return false;
    }
    if has(&["[rejected]", "[remote rejected]"]) {
        return true;
    }
    if has(&[
        "hung up",
        "disconnect",
        "early eof",
        "broken pipe",
        "reset by peer",
        "timed out",
    ]) {
        return false;
    }
    matches!(
        error.code,
        ErrorCode::NonFastForward
            | ErrorCode::AlreadyExists
            | ErrorCode::AuthFailed
            | ErrorCode::HookFailed
            | ErrorCode::GitNotFound
            | ErrorCode::NotFound
            | ErrorCode::NotARepository
    ) || has(&[
        "could not resolve host",
        "connection refused",
        "failed to connect",
        "couldn't connect",
        "could not connect",
        "does not appear to be a git repository",
        "repository not found",
        "src refspec",
    ])
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::{impact::Change, runner::Git, testing::TestRepo};

    fn quiet(_: Progress) {}

    fn plan(repo: &TestRepo) -> SyncPlan {
        repo.repo.sync_plan(None).unwrap()
    }

    fn check(repo: &TestRepo) -> SyncPlan {
        repo.repo.sync_check(None, &Cancel::new(), &mut quiet).unwrap()
    }

    fn push(repo: &TestRepo, plan: &SyncPlan) -> Result<()> {
        repo.repo.sync_push(plan, &Cancel::new(), &mut quiet)
    }

    // Broken connections are only simulated on Unix
    #[cfg(unix)]
    fn verify(repo: &TestRepo) -> Result<Option<PushOutcome>> {
        repo.repo.verify_pushes(None, &Cancel::new(), &mut quiet)
    }

    fn at(path: &Path, args: &[&str]) -> String {
        Git::at(path).writes().args(args).run().unwrap().line()
    }

    /// Someone else publishes one commit, without this repository noticing.
    fn others_publish(repo: &TestRepo, origin: &Path, file: &str) -> String {
        let clone = repo.sibling("colleague");
        if !clone.exists() {
            repo.git(&["clone", "-q", &origin.to_string_lossy(), &clone.to_string_lossy()]);
        }
        at(&clone, &["pull", "-q", "--no-rebase"]);
        fs::write(clone.join(file), file).unwrap();
        at(&clone, &["add", "-A"]);
        let author = ["-c", "user.name=x", "-c", "user.email=x@example.com"];
        let commit = ["commit", "-q", "-m", "theirs"];
        at(&clone, &[&author[..], &commit[..]].concat());
        at(&clone, &["push", "-q"]);
        at(&clone, &["rev-parse", "HEAD"])
    }

    #[cfg(unix)]
    fn hook(origin: &Path, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let dir = origin.join("test-hooks");
        fs::create_dir_all(&dir).unwrap();
        at(origin, &["config", "core.hooksPath", &dir.to_string_lossy()]);
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn every_starting_point_has_its_own_state() {
        let repo = TestRepo::new();
        assert_eq!(plan(&repo).state, SyncState::Unborn);
        repo.commit("a", "a", "one");
        assert_eq!(plan(&repo).state, SyncState::NoRemote);
        let origin = repo.add_origin();
        assert_eq!(plan(&repo).state, SyncState::UpToDate);
        repo.git(&["checkout", "-q", "--detach"]);
        assert_eq!(plan(&repo).state, SyncState::Detached);
        repo.git(&["checkout", "-q", "-b", "topic"]);
        repo.commit("b", "b", "two");
        let unpublished = plan(&repo);
        assert_eq!(unpublished.state, SyncState::Unpublished);
        assert_eq!(unpublished.target.as_deref(), Some("origin/topic"));
        assert_eq!(unpublished.outgoing.count, 1);
        repo.git(&["push", "-q", "origin", "topic"]);
        assert_eq!(plan(&repo).state, SyncState::SameName);
        repo.git(&["tag", "origin/topic", "main"]);
        repo.repo
            .track(Some("topic"), true, &None, Some("origin/topic"))
            .unwrap();
        // One that was chosen meanwhile stays; the one that was to be replaced does not
        let track = |replaced: &Upstream, target: &str| {
            let track = repo.repo.track(Some("topic"), true, replaced, Some(target));
            track.unwrap();
            repo.repo.upstream_of("topic").unwrap().unwrap().1
        };
        assert_eq!(track(&None, "origin/main"), "refs/heads/topic");
        let old = repo.repo.upstream_of("topic").unwrap();
        assert_eq!(track(&old, "origin/main"), "refs/heads/main");
        let old = repo.repo.upstream_of("topic").unwrap();
        assert_eq!(track(&old, "origin/topic"), "refs/heads/topic");
        repo.git(&["tag", "-d", "origin/topic"]);
        assert_eq!(plan(&repo).state, SyncState::UpToDate);
        at(&origin, &["branch", "-D", "topic"]);
        assert_eq!(check(&repo).state, SyncState::UpstreamGone);
        let second = repo.sibling("second.git");
        repo.git(&["clone", "-q", "--bare", ".", &second.to_string_lossy()]);
        repo.git(&["remote", "add", "second", &second.to_string_lossy()]);
        repo.git(&["checkout", "-q", "-b", "other"]);
        assert_eq!(plan(&repo).state, SyncState::ChooseRemote);
        let chosen = repo.repo.sync_plan(Some("second")).unwrap();
        assert_eq!(chosen.target.as_deref(), Some("second/other"));
        assert!(repo.repo.sync_plan(Some("nowhere")).is_err());
        serde_json::to_string(&chosen).unwrap();
    }

    #[test]
    fn a_first_upload_goes_to_the_chosen_remote_only() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let (origin, second) = (repo.sibling("origin.git"), repo.sibling("second.git"));
        for (name, path) in [("origin", &origin), ("second", &second)] {
            repo.git(&["init", "-q", "--bare", &path.to_string_lossy()]);
            repo.git(&["remote", "add", name, &path.to_string_lossy()]);
        }
        let plan = repo.repo.sync_plan(Some("second")).unwrap();
        assert_eq!((plan.state, plan.checked_at), (SyncState::Unpublished, None));
        let shown = plan.push.as_ref().unwrap();
        assert_eq!(shown.updates[0].destination, "refs/heads/main");
        assert!(shown.sets_upstream && !shown.force);
        push(&repo, &plan).unwrap();
        assert_eq!(at(&second, &["rev-parse", "main"]), plan.head.unwrap());
        assert_eq!(at(&origin, &["for-each-ref"]), "");
        assert_eq!(repo.repo.sync_plan(None).unwrap().state, SyncState::UpToDate);
        assert!(repo.repo.pending_pushes().is_empty());
    }

    #[test]
    fn both_sides_ahead_go_step_by_step() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.commit("mine", "1", "mine");
        let theirs = others_publish(&repo, &origin, "theirs");
        let before = plan(&repo);
        assert_eq!(before.state, SyncState::Ahead);
        let diverged = check(&repo);
        assert!(diverged.checked_at.is_some());
        assert_eq!(diverged.state, SyncState::Diverged);
        assert_eq!((diverged.incoming.count, diverged.outgoing.count), (1, 1));
        assert_eq!(diverged.incoming.commits[0].subject, "theirs");
        // Checking downloaded, but changed neither the branch nor the files
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), before.head.clone().unwrap());
        assert!(!repo.path().join("theirs").exists());
        let integrate =
            |plan: &SyncPlan, mode| repo.repo.sync_integrate(plan, mode).map_err(|error| error.code);
        assert_eq!(
            integrate(&diverged, PullMode::FastForward),
            Err(ErrorCode::NonFastForward)
        );
        assert_eq!(integrate(&before, PullMode::Merge), Err(ErrorCode::StalePlan));
        integrate(&diverged, PullMode::Merge).unwrap();
        assert!(repo.git(&["log", "-1", "--format=%s"]).contains("origin/main"));
        // Integrated and not uploaded is a state of its own that survives until it is
        let merged = plan(&repo);
        assert_eq!((merged.state, merged.outgoing.count), (SyncState::Ahead, 2));
        assert_eq!(at(&origin, &["rev-parse", "main"]), theirs);
        push(&repo, &merged).unwrap();
        assert_eq!(at(&origin, &["rev-parse", "main"]), merged.head.unwrap());
        assert_eq!(plan(&repo).state, SyncState::UpToDate);
    }

    #[test]
    fn a_rebase_and_its_undo_leave_the_remote_alone() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.commit("mine", "1", "mine");
        others_publish(&repo, &origin, "theirs");
        let diverged = check(&repo);
        repo.repo.sync_integrate(&diverged, PullMode::Rebase).unwrap();
        assert_eq!(repo.git(&["log", "--format=%s", "-3"]), "mine\ntheirs\none");
        let id = repo.repo.journal(1).unwrap()[0].id.clone();
        let impact = repo.repo.inspect(&Change::Undo { id }).unwrap();
        assert!(!impact.remote.stays());
        repo.repo.undo().unwrap();
        assert_eq!(plan(&repo).state, SyncState::Diverged);
    }

    #[test]
    fn a_remote_that_moved_after_the_question_gets_nothing() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.commit("mine", "1", "mine");
        let shown = check(&repo);
        let theirs = others_publish(&repo, &origin, "theirs");
        assert_eq!(push(&repo, &shown).unwrap_err().code, ErrorCode::StalePlan);
        assert_eq!(at(&origin, &["rev-parse", "main"]), theirs);
        // The same when this side moved
        let shown = plan(&repo);
        repo.commit("mine", "2", "more");
        assert_eq!(push(&repo, &shown).unwrap_err().code, ErrorCode::StalePlan);
        assert_eq!(plan(&repo).outgoing.count, 2);
        assert!(repo.repo.pending_pushes().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_push_keeps_the_work_and_has_a_known_result() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let old = at(&origin, &["rev-parse", "main"]);
        hook(&origin, "pre-receive", "echo not today >&2; exit 1");
        let mine = repo.commit("mine", "1", "mine");
        let error = push(&repo, &plan(&repo)).unwrap_err();
        assert_ne!(error.code, ErrorCode::OutcomeUnknown, "{}", error.message);
        assert!(repo.repo.pending_pushes().is_empty());
        assert_eq!(at(&origin, &["rev-parse", "main"]), old);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), mine);
        assert_eq!(plan(&repo).state, SyncState::Ahead);
    }

    /// T09: the connection breaks after the remote took the push.
    #[cfg(unix)]
    #[test]
    fn a_push_that_arrived_without_an_answer_is_not_repeated() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.git(&["checkout", "-q", "-b", "topic"]);
        let mine = repo.commit("mine", "1", "mine");
        hook(
            &origin,
            "post-receive",
            "echo x >> \"$GIT_DIR/received\"; kill -9 $PPID",
        );
        let shown = plan(&repo);
        let error = push(&repo, &shown).unwrap_err();
        assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{}", error.message);
        assert_eq!(at(&origin, &["rev-parse", "topic"]), mine);
        // Still open after a restart, and a second attempt sends nothing
        let again = Repository::open(repo.path()).unwrap();
        assert_eq!(again.pending_pushes()[0].updates[0].object, mine);
        assert_eq!(
            push(&repo, &plan(&repo)).unwrap_err().code,
            ErrorCode::OutcomeUnknown
        );
        assert_eq!(fs::read_to_string(origin.join("received")).unwrap(), "x\n");
        assert_eq!(verify(&repo).unwrap(), Some(PushOutcome::Arrived));
        assert_eq!(verify(&repo).unwrap(), None);
        // What the interrupted push would have set up is there as well
        let settled = plan(&repo);
        assert_eq!((settled.state, settled.pending.len()), (SyncState::UpToDate, 0));
        assert_eq!(fs::read_to_string(origin.join("received")).unwrap(), "x\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_push_someone_continued_from_counts_as_arrived() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.commit("mine", "1", "mine");
        hook(&origin, "post-receive", "kill -9 $PPID");
        assert_eq!(
            push(&repo, &plan(&repo)).unwrap_err().code,
            ErrorCode::OutcomeUnknown
        );
        fs::remove_file(origin.join("test-hooks/post-receive")).unwrap();
        others_publish(&repo, &origin, "theirs");
        assert_eq!(verify(&repo).unwrap(), Some(PushOutcome::Arrived));
        assert_eq!(plan(&repo).state, SyncState::Behind);
    }

    #[cfg(unix)]
    #[test]
    fn a_push_that_did_not_arrive_can_be_sent_after_asking() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let mine = repo.commit("mine", "1", "mine");
        hook(&origin, "pre-receive", "kill -9 $PPID");
        assert_eq!(
            push(&repo, &plan(&repo)).unwrap_err().code,
            ErrorCode::OutcomeUnknown
        );
        // It concerns this remote only
        let second = repo.sibling("second.git");
        repo.git(&["init", "-q", "--bare", &second.to_string_lossy()]);
        repo.git(&["remote", "add", "second", &second.to_string_lossy()]);
        repo.git(&["branch", "side"]);
        repo.git(&["checkout", "-q", "side"]);
        push(&repo, &repo.repo.sync_plan(Some("second")).unwrap()).unwrap();
        repo.git(&["checkout", "-q", "main"]);
        // Nobody to ask: the question stays open
        let hidden = repo.sibling("hidden.git");
        fs::rename(&origin, &hidden).unwrap();
        assert!(verify(&repo).is_err());
        assert_eq!(repo.repo.pending_pushes().len(), 1);
        fs::rename(&hidden, &origin).unwrap();
        assert_eq!(verify(&repo).unwrap(), Some(PushOutcome::NotArrived));
        fs::remove_file(origin.join("test-hooks/pre-receive")).unwrap();
        push(&repo, &plan(&repo)).unwrap();
        assert_eq!(at(&origin, &["rev-parse", "main"]), mine);
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_push_leaves_the_question_open() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.commit("mine", "1", "mine");
        hook(&origin, "pre-receive", "touch \"$GIT_DIR/reached\"; sleep 3");
        let (cancel, reached) = (Cancel::new(), origin.join("reached"));
        let shown = plan(&repo);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !reached.exists() {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                cancel.cancel();
            });
            let error = repo.repo.sync_push(&shown, &cancel, &mut quiet).unwrap_err();
            assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{}", error.message);
        });
        assert_eq!(repo.repo.pending_pushes().len(), 1);
        // Cancelled before anything was sent, there is no question
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.add_origin();
        repo.commit("mine", "1", "mine");
        let error = repo
            .repo
            .push(&PushOptions::default(), &cancel, &mut quiet)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(repo.repo.pending_pushes().is_empty());
    }

    #[test]
    fn offline_changes_nothing_and_is_no_open_question() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.add_origin();
        repo.commit("mine", "1", "mine");
        let checked = check(&repo);
        repo.git(&["config", "http.proxy", ""]);
        repo.git(&["remote", "set-url", "origin", "http://127.0.0.1:1/x.git"]);
        let error = repo
            .repo
            .sync_check(None, &Cancel::new(), &mut quiet)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Network, "{}", error.message);
        let error = push(&repo, &plan(&repo)).unwrap_err();
        assert_eq!(error.code, ErrorCode::Network, "{}", error.message);
        let error = repo
            .repo
            .push(&PushOptions::default(), &Cancel::new(), &mut quiet)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Network, "{}", error.message);
        let after = plan(&repo);
        assert!(after.pending.is_empty());
        // The failed attempt does not count as a check
        assert_eq!(after.checked_at, checked.checked_at);
        assert_eq!((after.state, after.outgoing.count), (SyncState::Ahead, 1));
    }

    #[test]
    fn a_push_that_only_one_address_got_has_not_arrived() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let origin = repo.add_origin();
        let second = repo.sibling("second.git");
        repo.git(&[
            "clone",
            "-q",
            "--bare",
            &origin.to_string_lossy(),
            &second.to_string_lossy(),
        ]);
        for place in [&origin, &second] {
            repo.git(&[
                "remote",
                "set-url",
                "--add",
                "--push",
                "origin",
                &place.to_string_lossy(),
            ]);
        }
        let old = repo.git(&["rev-parse", "HEAD"]);
        let new = repo.commit("a", "2", "two");
        // Someone else's push reached the first address only
        repo.git(&["push", "-q", &origin.to_string_lossy(), "main"]);
        let names = ["refs/heads/main"];
        let there = repo
            .repo
            .remote_refs_everywhere("origin", &names, &Cancel::new())
            .unwrap();
        assert_eq!((&there[0][names[0]], &there[1][names[0]]), (&new, &old));
    }

    /// T09, starting from work of others that was merged in.
    #[cfg(unix)]
    #[test]
    fn a_merge_whose_push_got_no_answer_is_neither_made_nor_sent_twice() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        others_publish(&repo, &origin, "theirs");
        repo.commit("mine", "1", "mine");
        repo.repo
            .fetch(Some("origin"), &Cancel::new(), &mut quiet)
            .unwrap();
        repo.repo.merge("origin/main", Default::default()).unwrap();
        let merge = repo.git(&["rev-parse", "HEAD"]);
        hook(
            &origin,
            "post-receive",
            "echo x >> \"$GIT_DIR/received\"; kill -9 $PPID",
        );
        let error = push(&repo, &plan(&repo)).unwrap_err();
        assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{}", error.message);
        assert!(push(&repo, &plan(&repo)).is_err());
        assert_eq!(verify(&repo).unwrap(), Some(PushOutcome::Arrived));
        assert_eq!(fs::read_to_string(origin.join("received")).unwrap(), "x\n");
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), merge);
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
        assert_eq!(plan(&repo).state, SyncState::UpToDate);
    }

    /// With two push addresses the connection breaks after the first one has everything.
    /// `origin` fetches from the first and pushes to both.
    fn with_second_address(repo: &TestRepo) -> (PathBuf, PathBuf) {
        let origin = repo.add_origin();
        let second = repo.sibling("second.git");
        repo.git(&[
            "clone",
            "-q",
            "--bare",
            &origin.to_string_lossy(),
            &second.to_string_lossy(),
        ]);
        for place in [&origin, &second] {
            repo.git(&[
                "remote",
                "set-url",
                "--add",
                "--push",
                "origin",
                &place.to_string_lossy(),
            ]);
        }
        (origin, second)
    }

    #[test]
    fn a_refused_tag_does_not_keep_the_branch_open() {
        let repo = TestRepo::new();
        let old = repo.commit("a", "a", "one");
        let (origin, second) = with_second_address(&repo);
        for place in [&origin, &second] {
            at(place, &["tag", "v1", &old]);
        }
        let mine = repo.commit("mine", "1", "mine");
        repo.git(&["tag", "v1"]);
        let options = PushOptions {
            tags: true,
            ..PushOptions::default()
        };
        let error = repo.repo.push(&options, &Cancel::new(), &mut |_| {}).unwrap_err();
        assert_eq!(error.code, ErrorCode::AlreadyExists);
        assert_eq!(at(&second, &["rev-parse", "main"]), mine);
        let left = plan(&repo);
        if left.state != SyncState::UpToDate {
            push(&repo, &left).unwrap();
        }
        assert_eq!(plan(&repo).state, SyncState::UpToDate);
    }

    #[test]
    fn a_forced_push_reaches_every_address() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let (origin, second) = with_second_address(&repo);
        repo.commit("mine", "1", "mine");
        push(&repo, &plan(&repo)).unwrap();
        let amend = |text: &str| {
            repo.git(&["commit", "-q", "--amend", "-m", text]);
            repo.git(&["rev-parse", "HEAD"])
        };
        let force = || {
            let options = PushOptions {
                force: true,
                ..PushOptions::default()
            };
            repo.repo.push(&options, &Cancel::new(), &mut |_| {})
        };
        let better = amend("better");
        force().unwrap();
        assert_eq!(at(&second, &["rev-parse", "main"]), better);

        // The second one misses a rewrite and gets it later, but only by force
        let away = second.with_extension("away");
        fs::rename(&second, &away).unwrap();
        let best = amend("best");
        force().unwrap_err();
        fs::rename(&away, &second).unwrap();
        assert_eq!(at(&origin, &["rev-parse", "main"]), best);
        let error = push(&repo, &plan(&repo)).unwrap_err();
        assert_eq!(error.code, ErrorCode::NonFastForward);
        force().unwrap();
        assert_eq!(at(&second, &["rev-parse", "main"]), best);
        assert_eq!(plan(&repo).state, SyncState::UpToDate);

        // Work of others is not replaced, even when a fetch has seen it
        let theirs = repo.git(&["commit-tree", "-p", &best, "-m", "theirs", "HEAD^{tree}"]);
        for place in [&origin, &second] {
            let update = format!("{theirs}:refs/heads/main");
            repo.git(&["push", "-q", &place.to_string_lossy(), &update]);
        }
        amend("mine alone");
        assert_eq!(force().unwrap_err().code, ErrorCode::NonFastForward);
        repo.git(&["fetch", "-q"]);
        assert_eq!(force().unwrap_err().code, ErrorCode::NonFastForward);
        assert_eq!(at(&second, &["log", "-1", "--format=%s", "main"]), "theirs");
    }

    #[test]
    fn an_address_out_of_reach_gets_the_commits_later() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let (origin, second) = with_second_address(&repo);
        let mine = repo.commit("mine", "1", "mine");
        let away = second.with_extension("away");
        fs::rename(&second, &away).unwrap();
        push(&repo, &plan(&repo)).unwrap_err();
        assert_eq!(at(&origin, &["rev-parse", "main"]), mine);
        fs::rename(&away, &second).unwrap();
        let rest = plan(&repo);
        assert_eq!((rest.state, rest.outgoing.count), (SyncState::Ahead, 1));
        push(&repo, &rest).unwrap();
        assert_eq!(at(&second, &["rev-parse", "main"]), mine);
        assert_eq!(plan(&repo).state, SyncState::UpToDate);
    }

    #[test]
    fn a_fork_behind_the_fetched_remote_can_be_pushed_to() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let fork = repo.sibling("fork.git");
        repo.git(&[
            "clone",
            "-q",
            "--bare",
            &origin.to_string_lossy(),
            &fork.to_string_lossy(),
        ]);
        let theirs = repo.commit("upstream", "1", "upstream");
        repo.git(&["push", "-q", "origin", "main"]);
        repo.git(&["remote", "set-url", "--push", "origin", &fork.to_string_lossy()]);
        let mine = repo.commit("mine", "1", "mine");
        push(&repo, &plan(&repo)).unwrap();
        assert_eq!(at(&fork, &["rev-parse", "main"]), mine);
        assert_eq!(at(&origin, &["rev-parse", "main"]), theirs);
    }

    #[cfg(unix)]
    #[test]
    fn a_push_to_two_addresses_can_be_finished_after_it_broke_in_between() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let (origin, second) = with_second_address(&repo);
        let mine = repo.commit("mine", "1", "mine");
        hook(&second, "pre-receive", "kill -9 $PPID");
        assert_eq!(
            push(&repo, &plan(&repo)).unwrap_err().code,
            ErrorCode::OutcomeUnknown
        );
        assert_eq!(at(&origin, &["rev-parse", "main"]), mine);
        assert_eq!(verify(&repo).unwrap(), Some(PushOutcome::NotArrived));
        fs::remove_file(second.join("test-hooks/pre-receive")).unwrap();
        // Checking again moves origin/main to what the first address has, which must not hide the rest
        repo.repo.sync_check(None, &Cancel::new(), &mut |_| {}).unwrap();
        let rest = plan(&repo);
        assert_eq!((rest.state, rest.outgoing.count), (SyncState::Ahead, 1));
        push(&repo, &rest).unwrap();
        assert_eq!(at(&second, &["rev-parse", "main"]), mine);
        assert_eq!(plan(&repo).state, SyncState::UpToDate);
    }
}
