//! Publishing to a remote: works out exactly which refs would be sent, so that what is shown before a push and what
//! the push does are the same list.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{
    error::{ErrorCode, GitError, Result, redact},
    model::Oid,
    remote::{Progress, PushOptions, run_network},
    repo::Repository,
    runner::Cancel,
    sync::is_settled,
};

/// What sending a ref does to the remote, as far as that is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushEffect {
    /// The remote does not have this ref yet.
    Create,
    /// The remote ref moves.
    Update,
    /// The remote already has exactly this.
    UpToDate,
    /// A tag with this name exists and points elsewhere; the remote will refuse.
    Occupied,
    /// The remote was not asked.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushUpdate {
    /// Full name of the local ref.
    pub source: String,
    /// Full name on the remote.
    pub destination: String,
    /// The object the remote ref will point to; for annotated tags the tag itself.
    pub object: Oid,
    pub effect: PushEffect,
    /// What the remote ref points to now, or pointed to at the last fetch.
    pub previous: Option<Oid>,
}

/// The complete list of what one push sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPlan {
    pub remote: String,
    /// Where it goes. Credentials are redacted.
    pub urls: Vec<String>,
    pub updates: Vec<PushUpdate>,
    /// The branch starts tracking its new remote branch.
    pub sets_upstream: bool,
    /// The remote and full ref it tracks until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_upstream: Upstream,
    /// Commits on the remote branch may be replaced (always with a lease).
    pub force: bool,
    /// Commits that no known branch of this remote contains yet, newest first; at most `MAX_COMMITS`.
    pub commits: Vec<PushCommit>,
    /// How many there are in total.
    pub commit_count: usize,
    /// The remote was asked for its current refs.
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushCommit {
    pub id: Oid,
    pub subject: String,
}

/// Commits listed in a plan; the count is always complete.
const MAX_COMMITS: usize = 50;

impl PushPlan {
    /// Whether carrying out the plan would send anything.
    pub fn is_up_to_date(&self) -> bool {
        !self.updates.is_empty()
            && self
                .updates
                .iter()
                .all(|update| update.effect == PushEffect::UpToDate)
    }

    /// Whether an earlier confirmation of `self` also covers `other`.
    fn promises_the_same(&self, other: &Self) -> bool {
        let same_ref = |(a, b): (&PushUpdate, &PushUpdate)| {
            a.source == b.source && a.destination == b.destination && a.object == b.object
        };
        self.remote == other.remote
            && self.urls == other.urls
            && self.sets_upstream == other.sets_upstream
            && self.replaces_upstream == other.replaces_upstream
            && self.force == other.force
            && self.updates.len() == other.updates.len()
            && self.updates.iter().zip(&other.updates).all(same_ref)
    }
}

/// The remote and the full ref there that a branch tracks.
pub(crate) type Upstream = Option<(String, String)>;

impl Repository {
    /// Works out what `push` would send, from what is known locally.
    pub fn push_plan(&self, options: &PushOptions) -> Result<PushPlan> {
        self.refs_to_send(options).map(|(plan, _)| plan)
    }

    /// The same for a caller that has just read the names of the remotes and what the checked out branch tracks.
    pub(crate) fn push_plan_with(
        &self,
        options: &PushOptions,
        remotes: &[String],
        upstream: Upstream,
    ) -> Result<PushPlan> {
        self.refs_to_send_with(options, Some((remotes, upstream)))
            .map(|(plan, _)| plan)
    }

    /// Like `push_plan`, and also asks the remote what it has now. Changes nothing, not even remote-tracking branches.
    pub fn inspect_push(&self, options: &PushOptions, cancel: &Cancel) -> Result<PushPlan> {
        let mut plan = self.push_plan(options)?;
        let names: Vec<&str> = plan
            .updates
            .iter()
            .map(|update| update.destination.as_str())
            .collect();
        let mut everywhere = Vec::new();
        for (ix, place) in self.push_places(&plan.remote)?.iter().enumerate() {
            match self.refs_at(place, &names, cancel) {
                Ok(refs) => everywhere.push(refs),
                Err(error) if ix == 0 || error.code == ErrorCode::Cancelled => return Err(error),
                // A mirror out of reach must not keep the others from getting anything; the push itself reports it
                Err(_) => everywhere.push(HashMap::new()),
            }
        }
        for update in &mut plan.updates {
            let mut present = everywhere.iter().map(|place| place.get(&update.destination));
            // One address without it is enough to have something to send
            let previous = present
                .clone()
                .find(|id| *id != Some(&update.object))
                .or_else(|| present.next())
                .flatten()
                .cloned();
            update.effect = match &previous {
                None => PushEffect::Create,
                Some(id) if *id == update.object => PushEffect::UpToDate,
                Some(_) if update.destination.starts_with("refs/tags/") => PushEffect::Occupied,
                Some(_) => PushEffect::Update,
            };
            update.previous = previous;
        }
        plan.checked = true;
        Ok(plan)
    }

    /// What these full ref names point to on the remote right now, asked with `ls-remote`. Missing ones are left out.
    /// With several push addresses this is about the first one, like the remote-tracking branches.
    pub fn remote_refs(&self, remote: &str, names: &[&str], cancel: &Cancel) -> Result<HashMap<String, Oid>> {
        let place = self.push_places(remote)?.swap_remove(0);
        self.refs_at(&place, names, cancel)
    }

    /// The same for every push address on its own: a push goes to all of them and can break off in between.
    pub fn remote_refs_everywhere(
        &self,
        remote: &str,
        names: &[&str],
        cancel: &Cancel,
    ) -> Result<Vec<HashMap<String, Oid>>> {
        self.push_places(remote)?
            .iter()
            .map(|place| self.refs_at(place, names, cancel))
            .collect()
    }

    /// Whether a push goes to the one address the remote-tracking branches come from.
    pub(crate) fn pushes_where_it_fetches(&self, remote: &str) -> Result<bool> {
        Ok(self.push_places(remote)? == [remote])
    }

    /// Never empty.
    fn push_places(&self, remote: &str) -> Result<Vec<String>> {
        self.check_remote(remote)?;
        let push_urls = self
            .git()
            .args(["remote", "get-url", "--push", "--all", "--", remote])
            .run()?
            .text();
        let fetch_url = self.git().args(["remote", "get-url", "--", remote]).run()?.line();
        let places: Vec<String> = push_urls
            .lines()
            // By name when possible, because settings such as a proxy belong to the name
            .map(|url| if url == fetch_url { remote } else { url })
            .map(str::to_owned)
            .collect();
        if places.is_empty() {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("{remote} has no address"),
            ));
        }
        Ok(places)
    }

    fn refs_at(&self, place: &str, names: &[&str], cancel: &Cancel) -> Result<HashMap<String, Oid>> {
        let mut git = self
            .git()
            .cancel(cancel)
            .args(["ls-remote", "--refs", "--", place]);
        git = match names {
            [only] => git.arg(only),
            _ => git.args(["refs/heads/*", "refs/tags/*"]),
        };
        let output = git.run()?.text();
        let names: HashSet<&str> = names.iter().copied().collect();
        Ok(output
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(_, name)| names.contains(name))
            .map(|(id, name)| (name.to_owned(), id.to_owned()))
            .collect())
    }

    /// Pushes.
    ///
    /// Always names the refs to send: configuration such as `push = refs/*` or a mirror remote would otherwise
    /// publish the internal snapshots, which contain uncommitted files.
    pub fn push(
        &self,
        options: &PushOptions,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        self.send(options, None, cancel, on_progress)
    }

    /// Pushes only if that still sends exactly what `plan` lists; fails with `StalePlan` otherwise.
    pub fn push_planned(
        &self,
        options: &PushOptions,
        plan: &PushPlan,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        self.send(options, Some(plan), cancel, on_progress)
    }

    fn send(
        &self,
        options: &PushOptions,
        expected: Option<&PushPlan>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        // Refused before anything is recorded; checked again below, where no other writer can interfere
        let (plan, label) = self.refs_to_send(options)?;
        let check = |plan: &PushPlan| match expected {
            Some(expected) if !expected.promises_the_same(plan) => {
                Err(GitError::stale(format!("what goes to {}", expected.remote)))
            }
            _ => Ok(()),
        };
        check(&plan)?;
        self.mutate("push", &format!("{label} → {}", plan.remote), |git| {
            let (plan, _) = self.refs_to_send(options)?;
            check(&plan)?;
            let remote = &plan.remote;
            let mut git = git
                .args(["-c", &format!("remote.{remote}.mirror=false")])
                // Only what the plan lists, whatever `push.followTags` says
                .args(["push", "--progress", "--no-follow-tags"]);
            if self.pushes_submodules()? {
                // Sending commits of other repositories along would go beyond the plan, so git only verifies them
                git = git.arg("--recurse-submodules=check");
            }
            if plan.sets_upstream {
                git = git.arg("--set-upstream");
            }
            if plan.force {
                for update in plan
                    .updates
                    .iter()
                    .filter(|update| update.source.starts_with("refs/heads/"))
                {
                    if let Some(expected) = self.replaceable(&plan, update)? {
                        git = git.arg(format!("--force-with-lease={}:{expected}", update.destination));
                        continue;
                    }
                    // The second option also refuses when a background fetch has seen commits this branch never contained
                    git = git
                        .arg(format!("--force-with-lease={}", update.destination))
                        .arg("--force-if-includes");
                }
            }
            git = git.args(["--", remote]);
            let every_tag = options.refs.is_empty()
                && options.tag.is_none()
                && (options.tags || options.tags_only);
            for update in &plan.updates {
                if !(every_tag && update.source.starts_with("refs/tags/")) {
                    git = git.arg(format!("{}:{}", update.source, update.destination));
                }
            }
            if every_tag {
                // A repository may have more tags than fit on a command line
                git = git.arg("refs/tags/*:refs/tags/*");
            }
            if cancel.is_cancelled() {
                return Err(GitError::new(ErrorCode::Cancelled, "cancelled before anything was sent"));
            }
            let pending = self.push_started(&plan)?;
            let result = run_network(git, cancel, on_progress);
            let settled = result.as_ref().map_or_else(is_settled, |()| true);
            if settled {
                self.push_settled(&pending, result.is_ok())?;
            }
            result.map_err(|mut error| {
                if error.message.contains("remote ref updated since checkout") {
                    error.code = ErrorCode::NonFastForward;
                    error.hint = Some("The remote has commits you have not merged yet. Pull first.".into());
                } else if error.code == ErrorCode::AlreadyExists {
                    error.hint = Some(
                        "The remote already has a tag with this name that points elsewhere. Use another name."
                            .into(),
                    );
                } else if crate::fixes::names_files(&error) {
                    error.hint = Some(
                        "The remote does not accept a file. Take it out of the commits that were not pushed yet, then push again."
                            .into(),
                    );
                } else if !settled {
                    error.hint = Some(
                        "The remote may have received it before the connection ended. Fetch and compare before pushing again."
                            .into(),
                    );
                }
                error
            })
        })
    }

    /// What a forced push may replace at each of several addresses; `None` leaves it to git, which is right for one.
    ///
    /// Git compares with the remote-tracking branch and moves it as soon as the first address has accepted, so every
    /// further address would be refused. A named value does not move, but git then no longer checks that the branch
    /// contained it once.
    fn replaceable(&self, plan: &PushPlan, update: &PushUpdate) -> Result<Option<String>> {
        if plan.urls.len() < 2 {
            return Ok(None);
        }
        let known = if update.previous.as_ref() == Some(&update.object) {
            // The first address has it from an earlier attempt
            match self.left_behind(&plan.remote, &update.destination) {
                // Empty means that nothing may be there
                Some(earlier) => earlier.previous.unwrap_or_default(),
                None => return Ok(None),
            }
        } else {
            match &update.previous {
                Some(previous) => previous.clone(),
                None => return Ok(None),
            }
        };
        if !known.is_empty() && !self.has_contained(&update.source, &known)? {
            return Err(GitError::new(
                ErrorCode::NonFastForward,
                format!("{} has commits this branch never contained", plan.remote),
            )
            .with_hint("The remote has commits you have not merged yet. Pull first."));
        }
        Ok(Some(known))
    }

    /// Whether the branch contains the commit or did so at some time.
    fn has_contained(&self, branch: &str, commit: &str) -> Result<bool> {
        let past = self
            .git()
            .args(["log", "-g", "--no-show-signature", "--format=^%H", branch, "--"])
            .output()?;
        // Without a log of the branch only its present counts
        let past = if past.code == 0 {
            past.text()
        } else {
            String::new()
        };
        let output = self
            .git()
            .args(["rev-list", "--count", "--stdin"])
            .stdin(format!("{commit}\n^{branch}\n{past}"))
            .run()?;
        Ok(output.line() == "0")
    }

    /// The refs to send, and how the journal names them.
    fn refs_to_send(&self, options: &PushOptions) -> Result<(PushPlan, String)> {
        self.refs_to_send_with(options, None)
    }

    /// `known` holds the names of the remotes and what the branch to send tracks.
    fn refs_to_send_with(
        &self,
        options: &PushOptions,
        known: Option<(&[String], Upstream)>,
    ) -> Result<(PushPlan, String)> {
        if !options.refs.is_empty() {
            return self.chosen_refs(options);
        }
        let given = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let tag = given(&options.tag);
        if let Some(tag) = &tag {
            self.check_ref_name("refs/tags/", tag)?;
        }
        let every_tag = tag.is_none() && (options.tags || options.tags_only);
        let branch = match given(&options.branch).filter(|_| tag.is_none()) {
            Some(branch) => {
                self.check_ref_name("refs/heads/", &branch)?;
                Some(branch)
            }
            None => self.current_branch()?,
        };
        if branch.is_none() && !every_tag && tag.is_none() {
            return Err(GitError::invalid("no branch is checked out")
                .with_hint("Create a branch here first, or choose which branch to push."));
        }
        let (remotes, upstream) = match (known, &branch) {
            (Some((remotes, upstream)), _) => (remotes.to_vec(), upstream),
            (None, Some(branch)) => (self.remote_names()?, self.upstream_of(branch)?),
            (None, None) => (self.remote_names()?, None),
        };
        let tracked_now = upstream.clone();
        let upstream = upstream.filter(|(remote, _)| remote != ".");
        let remote = match (given(&options.remote), &upstream) {
            (Some(remote), _) => remote,
            (None, Some((remote, _))) => remote.clone(),
            (None, None) => {
                match remotes.as_slice() {
                    [only] => only.clone(),
                    [] => {
                        return Err(
                            GitError::new(ErrorCode::NoUpstream, "this repository has no remote")
                                .with_hint("Add a remote first."),
                        );
                    }
                    // A guess could publish private work in the wrong place
                    _ => {
                        return Err(GitError::new(
                            ErrorCode::NoUpstream,
                            "there are several remotes and no upstream that says which one to use",
                        )
                        .with_hint("Name the remote to push to."));
                    }
                }
            }
        };
        self.check_remote_in(&remote, &remotes)?;
        // The checked out branch only helped to find the remote; it must not be published with the tags
        let branch = branch.filter(|_| !options.tags_only && tag.is_none());
        let renamed = given(&options.destination).filter(|_| branch.is_some());
        if let Some(name) = &renamed {
            self.check_ref_name("refs/heads/", name)?;
        }

        let mut updates = vec![];
        if let Some(branch) = &branch {
            let source = format!("refs/heads/{branch}");
            let destination = match (&renamed, &upstream) {
                (Some(name), _) => format!("refs/heads/{name}"),
                (None, Some((tracked, merge))) if *tracked == remote => merge.clone(),
                _ => source.clone(),
            };
            let object = self.object_of(&source)?;
            let previous = destination
                .strip_prefix("refs/heads/")
                .and_then(|name| self.object_of(&format!("refs/remotes/{remote}/{name}")).ok());
            updates.push(PushUpdate {
                source,
                destination,
                object,
                effect: PushEffect::Unknown,
                previous,
            });
        }
        let pattern = match (&tag, every_tag) {
            (Some(tag), _) => Some(format!("refs/tags/{tag}")),
            (None, true) => Some("refs/tags".to_owned()),
            _ => None,
        };
        if let Some(pattern) = pattern {
            let output = self
                .git()
                .args(["for-each-ref", "--format=%(refname)%00%(objectname)", &pattern])
                .run()?
                .text();
            for (name, object) in output.lines().filter_map(|line| line.split_once('\0')) {
                // `refs/tags/v1` is also the folder of `refs/tags/v1/beta`
                if tag.is_some() && name != pattern {
                    continue;
                }
                updates.push(PushUpdate {
                    source: name.to_owned(),
                    destination: name.to_owned(),
                    object: object.to_owned(),
                    effect: PushEffect::Unknown,
                    previous: None,
                });
            }
        }
        if updates.is_empty() {
            return Err(match &tag {
                Some(tag) => GitError::new(ErrorCode::NotFound, format!("no tag named {tag:?}"))
                    .with_hint("It may have been deleted. Refresh and try again."),
                None => GitError::new(ErrorCode::NotFound, "there are no tags to push")
                    .with_hint("Create a tag first."),
            });
        }
        let label = match (&branch, &tag) {
            (Some(branch), _) => branch.clone(),
            (None, Some(tag)) => tag.clone(),
            (None, None) => "tags".to_owned(),
        };
        let urls = self.push_urls(&remote)?;
        let (commits, commit_count) = self.unpublished(&remote, &updates)?;
        let plan = PushPlan {
            urls,
            sets_upstream: branch.is_some() && (upstream.is_none() || renamed.is_some()),
            replaces_upstream: tracked_now.filter(|_| renamed.is_some()),
            force: options.force && branch.is_some(),
            commits,
            commit_count,
            updates,
            remote,
            checked: false,
        };
        Ok((plan, label))
    }

    fn push_urls(&self, remote: &str) -> Result<Vec<String>> {
        let output = self
            .git()
            .args(["remote", "get-url", "--push", "--all", "--", remote])
            .run()?;
        Ok(output.text().lines().map(redact).collect())
    }

    /// Plans sending branches and tags that were picked one by one.
    fn chosen_refs(&self, options: &PushOptions) -> Result<(PushPlan, String)> {
        let remote = options
            .remote
            .clone()
            .filter(|remote| !remote.is_empty())
            .ok_or_else(|| GitError::invalid("name the remote to push to"))?;
        self.check_remote(&remote)?;
        let mut updates: Vec<PushUpdate> = vec![];
        // Tracking is set for all or none, and must never move a branch away from another remote
        let (mut untracked, mut elsewhere) = (false, false);
        for name in &options.refs {
            if updates.iter().any(|update| update.source == *name) {
                continue;
            }
            let mut destination = name.clone();
            let mut previous = None;
            if let Some(branch) = name.strip_prefix("refs/heads/") {
                self.check_ref_name("refs/heads/", branch)?;
                match self.upstream_of(branch)? {
                    Some((tracked, merge)) if tracked == remote => destination = merge,
                    Some(_) => elsewhere = true,
                    None => untracked = true,
                }
                previous = destination
                    .strip_prefix("refs/heads/")
                    .and_then(|name| self.object_of(&format!("refs/remotes/{remote}/{name}")).ok());
            } else if let Some(tag) = name.strip_prefix("refs/tags/") {
                self.check_ref_name("refs/tags/", tag)?;
            } else {
                return Err(GitError::invalid(format!("not a branch or tag: {name:?}")));
            }
            updates.push(PushUpdate {
                source: name.clone(),
                destination,
                object: self.object_of(name)?,
                effect: PushEffect::Unknown,
                previous,
            });
        }
        let label = crate::branches::label(updates.iter().map(|update| update.source.as_str()));
        let (commits, commit_count) = self.unpublished(&remote, &updates)?;
        let plan = PushPlan {
            urls: self.push_urls(&remote)?,
            sets_upstream: untracked && !elsewhere,
            replaces_upstream: None,
            force: false,
            commits,
            commit_count,
            updates,
            remote,
            checked: false,
        };
        Ok((plan, label))
    }

    /// Full object ID a ref points to, without peeling tags.
    pub(crate) fn object_of(&self, name: &str) -> Result<Oid> {
        let output = self.git().args(["rev-parse", "--verify", "-q", name]).output()?;
        if output.code != 0 {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("{name} does not exist or has no commits"),
            )
            .with_hint("Save a first version, or check the name."));
        }
        Ok(output.line())
    }

    /// Commits the remote is not known to have. Sending a tag publishes its commits, so they count as well.
    fn unpublished(&self, remote: &str, updates: &[PushUpdate]) -> Result<(Vec<PushCommit>, usize)> {
        let kinds = self
            .git()
            .args(["cat-file", "--batch-check=%(objecttype)"])
            .stdin(
                updates
                    .iter()
                    .map(|update| format!("{}^{{}}\n", update.object))
                    .collect::<String>(),
            )
            .run()?
            .text();
        // Tags may also name files or folders, which have no history
        let tips: String = updates
            .iter()
            .zip(kinds.lines())
            .filter(|(_, kind)| *kind == "commit")
            .map(|(update, _)| format!("{}\n", update.object))
            .collect();
        if tips.is_empty() {
            return Ok((vec![], 0));
        }
        let mut commits = vec![];
        let mut count = 0;
        let known = format!("--remotes={remote}");
        self.git()
            .args(["log", "--stdin", "--no-show-signature", "--encoding=UTF-8"])
            .args(["--format=%H%x00%s", "--not", &known])
            .stdin(tips)
            .stream(b'\n', |line| {
                count += 1;
                if commits.len() < MAX_COMMITS {
                    let line = String::from_utf8_lossy(line);
                    if let Some((id, subject)) = line.split_once('\0') {
                        commits.push(PushCommit {
                            id: id.to_owned(),
                            subject: subject.to_owned(),
                        });
                    }
                }
                true
            })?;
        Ok((commits, count))
    }

    /// Whether the configuration makes a push also send commits of submodules.
    fn pushes_submodules(&self) -> Result<bool> {
        let read = |key: &str| -> Result<Option<String>> {
            let output = self.git().args(["config", "--get", key]).output()?;
            Ok((output.code == 0).then(|| output.line()))
        };
        Ok(match read("push.recurseSubmodules")? {
            Some(value) => matches!(value.as_str(), "on-demand" | "only"),
            None => read("submodule.recurse")?.is_some_and(|value| value != "false"),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::{runner::Git, testing::TestRepo};

    fn quiet(_: Progress) {}

    fn refs(path: &Path) -> String {
        Git::at(path)
            .args(["for-each-ref", "--format=%(refname) %(objectname)"])
            .run()
            .unwrap()
            .line()
    }

    fn one_tag(name: &str) -> PushOptions {
        PushOptions {
            tag: Some(name.into()),
            ..PushOptions::default()
        }
    }

    #[test]
    fn one_tag_is_sent_alone() {
        let repo = TestRepo::new();
        let published = repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        let draft = repo.commit("a", "b", "not published");
        for name in ["v1", "v2"] {
            repo.repo.create_tag(name, "HEAD", Some("note")).unwrap();
        }
        repo.git(&["checkout", "-q", "-b", "draft"]);
        // Settings that would make plain git send more
        repo.git(&["config", "push.followTags", "true"]);
        repo.git(&["config", "remote.origin.push", "refs/*:refs/*"]);
        repo.git(&["config", "push.default", "matching"]);
        // A setting that would make plain git start tracking
        repo.git(&["config", "push.autoSetupRemote", "true"]);
        let options = one_tag("v1");
        let plan = repo.repo.inspect_push(&options, &Cancel::new()).unwrap();
        assert_eq!(plan.updates.len(), 1);
        assert_eq!(plan.updates[0].destination, "refs/tags/v1");
        assert_eq!(plan.updates[0].effect, PushEffect::Create);
        // The tag carries its commit along, which the plan has to say
        assert_eq!(plan.commit_count, 1);
        assert_eq!(plan.commits[0].id, draft);
        assert!(!plan.sets_upstream && !plan.force);
        let local = || {
            repo.git(&[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ])
        };
        let before = (repo.tracking_config(), local());
        assert!(before.0.contains("branch.main.remote\norigin"), "{}", before.0);
        repo.repo
            .push_planned(&options, &plan, &Cancel::new(), &mut quiet)
            .unwrap();
        assert_eq!((repo.tracking_config(), local()), before);
        let tag = repo.git(&["rev-parse", "refs/tags/v1"]);
        assert_eq!(
            refs(&origin),
            format!("refs/heads/main {published}\nrefs/tags/v1 {tag}")
        );
        assert_eq!(repo.repo.upstream_of("draft").unwrap(), None);
        let plan = repo.repo.inspect_push(&options, &Cancel::new()).unwrap();
        assert!(plan.is_up_to_date());
        assert_eq!(
            repo.repo.push_plan(&one_tag("missing")).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert!(repo.repo.push_plan(&one_tag("--all")).is_err());
    }

    #[test]
    fn a_tag_taken_on_the_remote_is_reported_and_never_replaced() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.git(&["push", "-q", "origin", "HEAD:refs/tags/v1"]);
        let before = refs(&origin);
        repo.commit("a", "b", "two");
        repo.repo.create_tag("v1", "HEAD", None).unwrap();
        // Without a checked out branch the only remote is still found
        repo.repo.checkout_detached("HEAD").unwrap();
        let options = PushOptions {
            force: true,
            ..one_tag("v1")
        };
        let plan = repo.repo.inspect_push(&options, &Cancel::new()).unwrap();
        assert_eq!(plan.updates[0].effect, PushEffect::Occupied);
        assert!(!plan.force);
        let error = repo.repo.push(&options, &Cancel::new(), &mut quiet).unwrap_err();
        assert_eq!(error.code, ErrorCode::AlreadyExists, "{}", error.message);
        assert_eq!(refs(&origin), before);
    }

    #[test]
    fn a_plan_is_void_once_something_else_would_be_sent() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.commit("a", "b", "two");
        let options = PushOptions::default();
        let plan = repo.repo.inspect_push(&options, &Cancel::new()).unwrap();
        assert_eq!(plan.updates[0].effect, PushEffect::Update);
        assert_eq!(plan.commit_count, 1);
        repo.commit("a", "c", "three");
        let before = refs(&origin);
        let entries = repo.repo.journal(100).unwrap().len();
        let push = |plan: &PushPlan| {
            repo.repo
                .push_planned(&options, plan, &Cancel::new(), &mut quiet)
                .map_err(|error| error.code)
        };
        assert_eq!(push(&plan), Err(ErrorCode::StalePlan));
        assert_eq!(refs(&origin), before);
        assert_eq!(repo.repo.journal(100).unwrap().len(), entries);
        let plan = repo.repo.push_plan(&options).unwrap();
        assert_eq!(plan.commit_count, 2);
        push(&plan).unwrap();
    }

    #[test]
    fn a_new_name_on_the_remote_replaces_the_tracked_branch() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let origin = repo.add_origin();
        repo.git(&["checkout", "-q", "-b", "topic", "--track", "origin/main"]);
        let latest = repo.commit("a", "b", "two");
        let before = Git::at(&origin).args(["rev-parse", "main"]).run().unwrap().line();
        let options = |name: &str| PushOptions {
            remote: Some("origin".into()),
            branch: Some("topic".into()),
            destination: Some(name.into()),
            ..PushOptions::default()
        };
        assert!(repo.repo.push_plan(&options("bad..name")).is_err());
        let options = options("me/topic");
        let plan = repo.repo.inspect_push(&options, &Cancel::new()).unwrap();
        assert_eq!(plan.updates[0].destination, "refs/heads/me/topic");
        assert_eq!(plan.updates[0].effect, PushEffect::Create);
        assert!(plan.sets_upstream);
        // Looking changes nothing
        let tracked = |name: &str| Some(("origin".to_owned(), format!("refs/heads/{name}")));
        assert_eq!(repo.repo.upstream_of("topic").unwrap(), tracked("main"));
        assert_eq!(plan.replaces_upstream, tracked("main"));
        repo.repo
            .push_planned(&options, &plan, &Cancel::new(), &mut quiet)
            .unwrap();
        assert_eq!(repo.repo.upstream_of("topic").unwrap(), tracked("me/topic"));
        let at = |name: &str| Git::at(&origin).args(["rev-parse", name]).run().unwrap().line();
        assert_eq!((at("me/topic"), at("main")), (latest, before));
        // Following a local branch counts as well
        repo.git(&["branch", "-q", "--set-upstream-to=main", "topic"]);
        let plan = repo.repo.push_plan(&options).unwrap();
        let local = Some((".".to_owned(), "refs/heads/main".to_owned()));
        assert_eq!(plan.replaces_upstream, local);
    }

    #[test]
    fn plans_name_the_chosen_remote_and_the_tracked_branch() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.add_origin();
        let second = repo.sibling("second.git");
        repo.git(&["clone", "-q", "--bare", ".", &second.to_string_lossy()]);
        repo.repo.add_remote("second", &second.to_string_lossy()).unwrap();
        repo.git(&["push", "-q", "origin", "HEAD:renamed"]);
        repo.repo.set_upstream("main", Some("origin/renamed")).unwrap();
        let plan = |remote: Option<&str>| {
            let plan = repo
                .repo
                .push_plan(&PushOptions {
                    remote: remote.map(str::to_owned),
                    ..PushOptions::default()
                })
                .unwrap();
            (plan.remote, plan.updates[0].destination.clone())
        };
        assert_eq!(plan(None), ("origin".into(), "refs/heads/renamed".into()));
        assert_eq!(plan(Some("second")), ("second".into(), "refs/heads/main".into()));
        assert!(
            repo.repo
                .push_plan(&PushOptions {
                    remote: Some("nowhere".into()),
                    ..PushOptions::default()
                })
                .is_err()
        );
    }

    #[test]
    fn a_ref_counts_as_present_only_at_every_push_address() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        let origin = repo.add_origin();
        let second = repo.sibling("second.git");
        repo.git(&["init", "-q", "--bare", &second.to_string_lossy()]);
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
        let counts = || -> Vec<usize> {
            let there = repo
                .repo
                .remote_refs_everywhere("origin", &["refs/heads/main"], &Cancel::new());
            there.unwrap().iter().map(HashMap::len).collect()
        };
        assert_eq!(counts(), [1, 0]);
        // The first address alone decides what a push would do, like the remote-tracking branch
        let first = repo
            .repo
            .remote_refs("origin", &["refs/heads/main"], &Cancel::new())
            .unwrap();
        assert_eq!(first.len(), 1);
        repo.git(&["push", "-q", "origin", "main"]);
        assert_eq!(counts(), [1, 1]);
    }
}
