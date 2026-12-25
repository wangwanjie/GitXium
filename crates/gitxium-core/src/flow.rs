//! Git Flow without the `git-flow` program, using the same settings, so that both can be used side by side.
//!
//! Finishing takes several steps and may stop at a conflict. How far it got is read from the repository, never from a
//! counter: that way it stays right when somebody finishes the merge elsewhere or takes a step back.

use std::fs;

use serde::{Deserialize, Serialize};

use crate::{
    error::{ErrorCode, GitError, Result},
    integrate::OngoingKind,
    model::{Oid, RefInfo, RefKind},
    repo::Repository,
    runner::Git,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowKind {
    Feature,
    Bugfix,
    Release,
    Hotfix,
}

impl FlowKind {
    pub const ALL: [Self; 4] = [Self::Feature, Self::Bugfix, Self::Release, Self::Hotfix];

    /// Releases and hotfixes also go to the main branch and get a tag.
    pub fn is_published(self) -> bool {
        matches!(self, Self::Release | Self::Hotfix)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowConfig {
    /// Holds what is released.
    pub main: String,
    /// Where finished work comes together.
    pub develop: String,
    pub feature: String,
    pub bugfix: String,
    pub release: String,
    pub hotfix: String,
    /// Put before the version to name its tag; may be empty.
    pub version_tag: String,
}

impl Default for FlowConfig {
    fn default() -> Self {
        Self {
            main: "main".into(),
            develop: "develop".into(),
            feature: "feature/".into(),
            bugfix: "bugfix/".into(),
            release: "release/".into(),
            hotfix: "hotfix/".into(),
            version_tag: String::new(),
        }
    }
}

impl FlowConfig {
    pub fn prefix(&self, kind: FlowKind) -> &str {
        match kind {
            FlowKind::Feature => &self.feature,
            FlowKind::Bugfix => &self.bugfix,
            FlowKind::Release => &self.release,
            FlowKind::Hotfix => &self.hotfix,
        }
    }

    /// The kind of a branch and its name without the prefix.
    pub fn parse<'a>(&self, branch: &'a str) -> Option<(FlowKind, &'a str)> {
        FlowKind::ALL.into_iter().find_map(|kind| {
            let name = branch.strip_prefix(self.prefix(kind))?;
            (!self.prefix(kind).is_empty() && !name.is_empty()).then_some((kind, name))
        })
    }

    /// Keys of the `git-flow` program with their values.
    fn entries(&self) -> [(&'static str, &str); 7] {
        [
            ("gitflow.branch.master", &self.main),
            ("gitflow.branch.develop", &self.develop),
            ("gitflow.prefix.feature", &self.feature),
            ("gitflow.prefix.bugfix", &self.bugfix),
            ("gitflow.prefix.release", &self.release),
            ("gitflow.prefix.hotfix", &self.hotfix),
            ("gitflow.prefix.versiontag", &self.version_tag),
        ]
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishOptions {
    /// Message of the tag; the version by default.
    pub message: Option<String>,
    pub keep_branch: bool,
}

/// What finishing a branch will do, for telling the user beforehand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FinishPlan {
    pub kind: FlowKind,
    pub branch: String,
    /// Branches it is merged into, in this order.
    pub targets: Vec<String>,
    pub tag: Option<String>,
    /// Commits that are not in the first target yet.
    pub commits: usize,
}

/// Written when finishing starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Started {
    kind: FlowKind,
    branch: String,
    tip: Oid,
    options: FinishOptions,
    main: String,
    develop: String,
    main_before: Oid,
    develop_before: Oid,
    /// The branch or commit that was checked out.
    came_from: String,
    detached: bool,
    tag: Option<String>,
}

/// A finish that has stopped on the way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingFinish {
    pub kind: FlowKind,
    pub branch: String,
    /// The branch the unfinished or next merge goes into; `None` when only tidying up is left.
    pub target: Option<String>,
    /// A merge waits for its conflicts to be resolved or to be committed.
    pub merging: bool,
    pub conflicts: usize,
}

impl Repository {
    /// The settings; `None` when Git Flow is not set up here.
    pub fn flow_config(&self) -> Result<Option<FlowConfig>> {
        let output = self
            .git()
            .args([
                "config",
                "-z",
                "--get-regexp",
                r"^gitflow\.(branch|prefix)\.[a-z]+$",
            ])
            .output()?
            .text();
        let read = |key: &str| {
            output
                .split('\0')
                .filter_map(|record| record.split_once('\n'))
                .filter(|(name, _)| *name == key)
                .map(|(_, value)| value.to_owned())
                .next_back()
        };
        let (Some(main), Some(develop)) = (read("gitflow.branch.master"), read("gitflow.branch.develop"))
        else {
            return Ok(None);
        };
        let usual = FlowConfig::default();
        Ok(Some(FlowConfig {
            main,
            develop,
            feature: read("gitflow.prefix.feature").unwrap_or(usual.feature),
            bugfix: read("gitflow.prefix.bugfix").unwrap_or(usual.bugfix),
            release: read("gitflow.prefix.release").unwrap_or(usual.release),
            hotfix: read("gitflow.prefix.hotfix").unwrap_or(usual.hotfix),
            version_tag: read("gitflow.prefix.versiontag").unwrap_or_default(),
        }))
    }

    /// Saves the settings and creates the development branch if there is none. The checked out branch stays.
    pub fn flow_init(&self, config: &FlowConfig) -> Result<()> {
        self.check_ref_name("refs/heads/", &config.main)?;
        self.check_ref_name("refs/heads/", &config.develop)?;
        if config.main == config.develop {
            return Err(GitError::invalid(
                "the main and the development branch must differ",
            ));
        }
        for kind in FlowKind::ALL {
            let prefix = config.prefix(kind);
            self.check_ref_name("refs/heads/", &format!("{prefix}x"))?;
            if prefix.is_empty()
                || FlowKind::ALL
                    .iter()
                    .any(|other| *other != kind && config.prefix(*other) == prefix)
            {
                return Err(GitError::invalid(
                    "every kind of branch needs a prefix of its own",
                ));
            }
        }
        self.check_ref_name("refs/tags/", &format!("{}1", config.version_tag))?;
        let refs = self.refs()?;
        if local(&refs, &config.main).is_none() {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("there is no branch named {}", config.main),
            )
            .with_hint("Name an existing branch as the main one, or make the first commit."));
        }
        self.mutate("flow.init", &config.develop, |git| {
            for (key, value) in config.entries() {
                git.clone().args(["config", key, value]).run()?;
            }
            if local(&refs, &config.develop).is_none() {
                let shared = refs.iter().find(|info| {
                    info.kind == RefKind::RemoteBranch
                        && info
                            .name
                            .split_once('/')
                            .is_some_and(|(_, name)| name == config.develop)
                });
                // Somebody else may have started already
                let git = match shared {
                    Some(shared) => git.args([
                        "branch",
                        "-q",
                        "--track",
                        "--",
                        &config.develop,
                        &shared.full_name,
                    ]),
                    None => {
                        // The short name could mean a tag
                        let main = format!("refs/heads/{}", config.main);
                        git.args(["branch", "-q", "--no-track", "--", &config.develop, &main])
                    }
                };
                git.run()?;
            }
            Ok(())
        })
    }

    fn require_flow(&self) -> Result<FlowConfig> {
        self.flow_config()?.ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, "Git Flow is not set up in this repository")
                .with_hint("Set it up first; it only saves names and creates the development branch.")
        })
    }

    /// Creates a branch of this kind and switches to it.
    pub fn flow_start(&self, kind: FlowKind, name: &str) -> Result<()> {
        let config = self.require_flow()?;
        let branch = format!("{}{name}", config.prefix(kind));
        if name.is_empty() {
            return Err(GitError::invalid("the name is missing"));
        }
        self.check_ref_name("refs/heads/", &branch)?;
        let refs = self.refs()?;
        if kind.is_published() {
            // Two at once would compete for the next version
            let other = refs.iter().find(|info| {
                info.kind == RefKind::LocalBranch
                    && info.name != branch
                    && config.parse(&info.name).is_some_and(|(found, _)| found == kind)
            });
            if let Some(other) = other {
                return Err(GitError::new(
                    ErrorCode::AlreadyExists,
                    format!("{} is not finished yet", other.name),
                )
                .with_hint("Finish or delete it first."));
            }
            let tag = format!("{}{name}", config.version_tag);
            if refs
                .iter()
                .any(|info| info.kind == RefKind::Tag && info.name == tag)
            {
                return Err(GitError::new(
                    ErrorCode::AlreadyExists,
                    format!("the version {tag} exists already"),
                )
                .with_hint("Choose another version."));
            }
        }
        let base = if kind == FlowKind::Hotfix {
            &config.main
        } else {
            &config.develop
        };
        let start = format!("refs/heads/{base}");
        self.guard_ignored(&self.resolve(&start)?)?;
        self.mutate("flow.start", &branch, |git| {
            git.args([
                "switch",
                "-q",
                "--no-overwrite-ignore",
                "--no-track",
                "-c",
                &branch,
                &start,
            ])
            .run()?;
            // The `git-flow` program looks here
            self.git()
                .writes()
                .args(["config", &format!("gitflow.branch.{branch}.base"), base])
                .run()?;
            Ok(())
        })
    }

    /// Works out what finishing would do, and refuses what cannot work. Reads only.
    pub fn flow_finish_plan(&self, branch: &str) -> Result<FinishPlan> {
        self.prepare_finish(branch).map(|(plan, _)| plan)
    }

    fn prepare_finish(&self, branch: &str) -> Result<(FinishPlan, Started)> {
        let config = self.require_flow()?;
        let (kind, name) = config.parse(branch).ok_or_else(|| {
            GitError::invalid(format!(
                "{branch} is not a feature, bugfix, release or hotfix branch"
            ))
        })?;
        let refs = self.refs()?;
        let find = |name: &str| {
            local(&refs, name)
                .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("there is no branch named {name}")))
        };
        let (info, main, develop) = (find(branch)?, find(&config.main)?, find(&config.develop)?);
        let targets = if kind.is_published() {
            vec![main, develop]
        } else {
            vec![develop]
        };
        for used in targets.iter().chain([&info]) {
            if let Some(path) = &used.worktree {
                return Err(GitError::new(
                    ErrorCode::ConfirmationRequired,
                    format!(
                        "{} is checked out in another worktree: {}",
                        used.name,
                        path.display()
                    ),
                )
                .with_hint("Switch that worktree to another branch or remove it first."));
            }
        }
        let tag = kind
            .is_published()
            .then(|| format!("{}{name}", config.version_tag));
        if let Some(tag) = &tag {
            self.check_ref_name("refs/tags/", tag)?;
            if refs
                .iter()
                .any(|info| info.kind == RefKind::Tag && info.name == *tag)
            {
                return Err(
                    GitError::new(ErrorCode::AlreadyExists, format!("the tag {tag} exists already"))
                        .with_hint("Delete the tag, or rename the branch to another version."),
                );
            }
        }
        let count = self
            .git()
            .args([
                "rev-list",
                "--count",
                &format!("{}..{}", targets[0].target, info.target),
            ])
            .run()?;
        let current = self.current_branch()?;
        let started = Started {
            kind,
            branch: branch.to_owned(),
            tip: info.target.clone(),
            options: FinishOptions::default(),
            main: config.main.clone(),
            develop: config.develop.clone(),
            main_before: main.target.clone(),
            develop_before: develop.target.clone(),
            detached: current.is_none(),
            came_from: match current {
                Some(branch) => branch,
                None => self.resolve("HEAD")?,
            },
            tag: tag.clone(),
        };
        let plan = FinishPlan {
            kind,
            branch: branch.to_owned(),
            targets: targets.iter().map(|target| target.name.clone()).collect(),
            tag,
            commits: count.line().parse().unwrap_or(0),
        };
        Ok((plan, started))
    }

    /// Merges the branch where it belongs, tags a version and deletes the branch. Stops at a conflict; then resolve
    /// it and call `flow_continue`, or go back with `flow_abort`.
    pub fn flow_finish(&self, branch: &str, options: &FinishOptions) -> Result<()> {
        if self.flow_pending()?.is_some() {
            return Err(
                GitError::new(ErrorCode::Conflict, "another branch is still being finished")
                    .with_hint("Continue or abort that first."),
            );
        }
        if self.ongoing_blocks() {
            return Err(
                GitError::new(ErrorCode::Conflict, "another operation is still in progress")
                    .with_hint("Continue or abort it first."),
            );
        }
        self.prepare_finish(branch)?;
        self.mutate("flow.finish", branch, |_| {
            // Once more: only now nobody else can interfere
            let (_, mut started) = self.prepare_finish(branch)?;
            started.options = options.clone();
            let dirty = self
                .git()
                .args(["status", "--porcelain", "--untracked-files=no"])
                .run()?;
            if !dirty.stdout.is_empty() {
                return Err(
                    GitError::new(ErrorCode::DirtyWorktree, "there are uncommitted changes")
                        .with_hint("Commit or stash them first."),
                );
            }
            let path = self.flow_file();
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(
                &path,
                serde_json::to_vec(&started).map_err(|error| GitError::invalid(error.to_string()))?,
            )?;
            let result = self.advance_flow(&started);
            if result.is_err() && !self.is_under_way(&started)? {
                // Nothing came of it, so the user should be where they were
                self.go_back_to_start(&started)?;
            }
            result
        })
    }

    fn flow_file(&self) -> std::path::PathBuf {
        self.git_dir().join("gitxium").join("flow.json")
    }

    fn tip_of(&self, branch: &str) -> Result<Oid> {
        self.resolve(&format!("refs/heads/{branch}"))
    }

    fn contains(&self, target: &str, commit: &str) -> Result<bool> {
        let output = self
            .git()
            .args(["merge-base", "--is-ancestor", commit, target])
            .output()?;
        Ok(output.code == 0)
    }

    fn tag_target(&self, started: &Started) -> Option<Oid> {
        let tag = started.tag.as_ref()?;
        self.resolve(&format!("refs/tags/{tag}")).ok()
    }

    /// Whether anything has been done that is neither complete nor taken back.
    fn is_under_way(&self, started: &Started) -> Result<bool> {
        Ok(self.flow_merge(started)?
            || self.tip_of(&started.main)? != started.main_before
            || self.tip_of(&started.develop)? != started.develop_before)
    }

    /// Whether the unfinished merge is one of ours.
    fn flow_merge(&self, started: &Started) -> Result<bool> {
        if self.ongoing_kind() != Some(OngoingKind::Merge) {
            return Ok(false);
        }
        let head = self.resolve("MERGE_HEAD")?;
        Ok(head == started.tip || self.tag_target(started) == Some(head))
    }

    /// The branch that still lacks something.
    fn next_target(&self, started: &Started) -> Result<Option<String>> {
        if started.kind.is_published()
            && !self.contains(&format!("refs/heads/{}", started.main), &started.tip)?
        {
            return Ok(Some(started.main.clone()));
        }
        let wanted = self.tag_target(started).unwrap_or_else(|| started.tip.clone());
        if !self.contains(&format!("refs/heads/{}", started.develop), &wanted)? {
            return Ok(Some(started.develop.clone()));
        }
        Ok(None)
    }

    fn started_finish(&self) -> Result<Option<Started>> {
        let Ok(data) = fs::read(self.flow_file()) else {
            return Ok(None);
        };
        let Ok(started) = serde_json::from_slice::<Started>(&data) else {
            return Ok(None);
        };
        let exists = |branch: &str| self.tip_of(branch).is_ok();
        if !exists(&started.main) || !exists(&started.develop) || !self.is_under_way(&started)? {
            return Ok(None);
        }
        let merging = self.flow_merge(&started)?;
        let tagged = started.tag.is_none() || self.tag_target(&started).is_some();
        let deleted = !exists(&started.branch);
        // Without its branch a finish is over: either it is complete, or somebody gave it up
        let over = !merging
            && (deleted || (tagged && started.options.keep_branch && self.next_target(&started)?.is_none()));
        Ok((!over).then_some(started))
    }

    /// The finish that waits to be continued, if any.
    pub fn flow_pending(&self) -> Result<Option<PendingFinish>> {
        let Some(started) = self.started_finish()? else {
            return Ok(None);
        };
        let merging = self.flow_merge(&started)?;
        Ok(Some(PendingFinish {
            target: if merging {
                self.current_branch()?
            } else {
                self.next_target(&started)?
            },
            merging,
            conflicts: self.conflicted()?.len(),
            kind: started.kind,
            branch: started.branch,
        }))
    }

    fn require_pending(&self) -> Result<Started> {
        self.started_finish()?.ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, "no branch is being finished")
                .with_hint("It may have been completed or taken back already.")
        })
    }

    /// Goes on after the conflicts have been resolved.
    pub fn flow_continue(&self) -> Result<()> {
        let started = self.require_pending()?;
        self.mutate("flow.continue", &started.branch, |git| {
            if !self.conflicted()?.is_empty() {
                return Err(
                    GitError::new(ErrorCode::Conflict, "some files still have conflicts")
                        .with_hint("Resolve every conflicted file, then continue."),
                );
            }
            if self.flow_merge(&started)? {
                quiet(git).args(["commit", "--no-edit"]).run()?;
            }
            if self.ongoing_blocks() {
                return Err(
                    GitError::new(ErrorCode::Conflict, "another operation is still in progress")
                        .with_hint("Continue or abort it first."),
                );
            }
            self.advance_flow(&started)
        })
    }

    /// Takes back everything that finishing has done so far, and returns to the branch it was started from.
    pub fn flow_abort(&self) -> Result<()> {
        let started = self.require_pending()?;
        self.mutate("flow.abort", &started.branch, |git| {
            let merged = [Some(started.tip.clone()), self.tag_target(&started)];
            for (name, before) in [
                (&started.main, &started.main_before),
                (&started.develop, &started.develop_before),
            ] {
                if self.tip_of(name)? == *before {
                    continue;
                }
                let parents = self
                    .git()
                    .args(["rev-parse", &format!("refs/heads/{name}^@")])
                    .run()?
                    .text();
                // Only the merge that finishing makes is ours; anything else is work of the user
                let ours = match parents.lines().collect::<Vec<_>>()[..] {
                    [first, second] => first == before && merged.contains(&Some(second.to_owned())),
                    _ => false,
                };
                if !ours {
                    return Err(GitError::new(
                        ErrorCode::ConfirmationRequired,
                        format!(
                            "{name} has commits that finishing {} did not make",
                            started.branch
                        ),
                    )
                    .with_hint("Nothing was changed. Continue instead, or go back to a snapshot."));
                }
            }
            if self.flow_merge(&started)? {
                quiet(git).args(["merge", "--abort"]).run()?;
            }
            // Away from the branches first, so that moving them does not make files look changed
            let head = self.resolve("HEAD")?;
            self.git()
                .writes()
                .args(["switch", "-q", "--detach", &head])
                .run()?;
            for (name, before) in [
                (&started.main, &started.main_before),
                (&started.develop, &started.develop_before),
            ] {
                self.git()
                    .writes()
                    .args([
                        "update-ref",
                        "-m",
                        "flow: abort",
                        &format!("refs/heads/{name}"),
                        before,
                    ])
                    .run()?;
            }
            if let (Some(tag), Some(_)) = (&started.tag, self.tag_target(&started)) {
                self.git().writes().args(["tag", "-d", "--", tag]).run()?;
            }
            self.go_back_to_start(&started)
        })
    }

    fn go_back_to_start(&self, started: &Started) -> Result<()> {
        let git = self
            .git()
            .writes()
            .args(["switch", "-q", "--no-overwrite-ignore"]);
        if started.detached {
            git.arg("--detach").arg(&started.came_from)
        } else {
            git.args(["--no-guess", &started.came_from])
        }
        .run()?;
        Ok(())
    }

    /// Does whatever is left. Every step looks first whether it is done, so this can be called again at any point.
    fn advance_flow(&self, started: &Started) -> Result<()> {
        if started.kind.is_published() {
            self.merge_into(&started.main, &started.tip, &started.branch)?;
            if let Some(tag) = &started.tag
                && self.tag_target(started).is_none()
            {
                let message = started.options.message.as_deref().map(str::trim);
                let message = message.filter(|message| !message.is_empty()).unwrap_or(tag);
                self.git()
                    .writes()
                    .args(["tag", "-a", "--cleanup=whitespace", "-F", "-", "--", tag])
                    .arg(format!("refs/heads/{}", started.main))
                    .stdin(message)
                    .run()?;
            }
        }
        // Merging the tag instead of the branch lets `git describe` find the version from here
        let (wanted, name) = match (self.tag_target(started), &started.tag) {
            (Some(target), Some(tag)) => (target, format!("refs/tags/{tag}")),
            _ => (started.tip.clone(), started.branch.clone()),
        };
        self.merge_into(&started.develop, &wanted, &name)?;
        if self.current_branch()?.as_ref() != Some(&started.develop) {
            self.enter(&started.develop)?;
        }
        if started.options.keep_branch {
            return Ok(());
        }
        // Deleting is only right when the work has really arrived, whatever was merged under these names
        let mut targets = vec![&started.develop];
        if started.kind.is_published() {
            targets.push(&started.main);
        }
        for target in targets {
            if !self.contains(&format!("refs/heads/{target}"), &started.tip)? {
                return Err(GitError::new(
                    ErrorCode::Conflict,
                    format!(
                        "{target} does not contain {}, so the branch was kept",
                        started.branch
                    ),
                )
                .with_hint("Merge the branch there yourself and continue, or abort."));
            }
        }
        // Commits made meanwhile are not merged, so the branch must stay
        if self.tip_of(&started.branch).is_ok_and(|tip| tip != started.tip) {
            return Err(GitError::new(
                ErrorCode::StalePlan,
                format!("{} has new commits, so it was kept", started.branch),
            )
            .with_hint("Everything it had before is merged. Finish it again to add the rest."));
        }
        if self.tip_of(&started.branch).is_ok() {
            self.git()
                .writes()
                .args(["branch", "-q", "-D", "--", &started.branch])
                .run()?;
        }
        Ok(())
    }

    fn enter(&self, branch: &str) -> Result<()> {
        self.guard_ignored(&self.tip_of(branch)?)?;
        self.git()
            .writes()
            .args(["switch", "-q", "--no-overwrite-ignore", "--no-guess", branch])
            .run()?;
        Ok(())
    }

    fn merge_into(&self, target: &str, commit: &str, name: &str) -> Result<()> {
        if self.contains(&format!("refs/heads/{target}"), commit)? {
            return Ok(());
        }
        if self.current_branch()?.as_deref() != Some(target) {
            self.enter(target)?;
        }
        self.guard_ignored_merge(commit)?;
        // Git writes the name it is given into the merge message, so the short one is better unless it means a tag
        let full = format!("refs/heads/{name}");
        let source = [name, &full]
            .into_iter()
            .find(|name| self.resolve(name).is_ok_and(|id| id == commit))
            .unwrap_or(commit);
        quiet(self.git().writes())
            .args(["merge", "--no-edit", "--no-ff", "--no-overwrite-ignore", source])
            .run()?;
        // Settings such as `branch.<name>.mergeOptions` can stop it before the commit
        if !self.contains(&format!("refs/heads/{target}"), commit)? {
            return Err(GitError::new(
                ErrorCode::Conflict,
                format!("the merge into {target} has not been committed"),
            )
            .with_hint("Look at the result, then continue or abort."));
        }
        Ok(())
    }
}

fn local<'a>(refs: &'a [RefInfo], name: &str) -> Option<&'a RefInfo> {
    refs.iter()
        .find(|info| info.kind == RefKind::LocalBranch && info.name == name)
}

fn quiet(git: Git) -> Git {
    git.env("GIT_EDITOR", ":")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn repo() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("a", "base\n", "one");
        repo.repo
            .flow_init(&FlowConfig {
                version_tag: "v".into(),
                ..FlowConfig::default()
            })
            .unwrap();
        repo
    }

    fn names(repo: &TestRepo) -> String {
        repo.git(&[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads",
            "refs/tags",
        ])
    }

    /// A release whose merge into the development branch conflicts.
    fn conflicting() -> TestRepo {
        let repo = repo();
        repo.repo.flow_start(FlowKind::Release, "1.0").unwrap();
        repo.commit("a", "release\n", "on release");
        repo.repo.switch("develop").unwrap();
        repo.commit("a", "develop\n", "on develop");
        let error = repo
            .repo
            .flow_finish("release/1.0", &FinishOptions::default())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        repo
    }

    #[test]
    fn sets_up_with_the_keys_of_the_program() {
        let repo = TestRepo::new();
        assert_eq!(repo.repo.flow_config().unwrap(), None);
        assert!(repo.repo.flow_start(FlowKind::Feature, "x").is_err());
        assert!(
            repo.repo.flow_init(&FlowConfig::default()).is_err(),
            "no commit yet"
        );
        repo.commit("a", "a", "one");
        let config = FlowConfig {
            feature: "功能/".into(),
            ..FlowConfig::default()
        };
        repo.repo.flow_init(&config).unwrap();
        assert_eq!(repo.git(&["config", "gitflow.branch.master"]), "main");
        assert_eq!(repo.git(&["config", "gitflow.prefix.feature"]), "功能/");
        assert_eq!(repo.repo.flow_config().unwrap(), Some(config.clone()));
        assert_eq!(names(&repo), "develop\nmain");
        repo.repo.undo().unwrap();
        assert_eq!(repo.repo.flow_config().unwrap(), None);
        assert_eq!(names(&repo), "main");
        for broken in [
            FlowConfig {
                develop: "main".into(),
                ..config.clone()
            },
            FlowConfig {
                release: "功能/".into(),
                ..config.clone()
            },
            FlowConfig {
                hotfix: String::new(),
                ..config.clone()
            },
            FlowConfig {
                main: "--x".into(),
                ..config
            },
        ] {
            assert_eq!(
                repo.repo.flow_init(&broken).unwrap_err().code,
                ErrorCode::InvalidArgument
            );
        }
    }

    #[test]
    fn finishes_a_feature_and_takes_it_back_in_one_step() {
        let repo = repo();
        repo.repo.flow_start(FlowKind::Feature, "登录").unwrap();
        let tip = repo.commit("b", "b", "work");
        let plan = repo.repo.flow_finish_plan("feature/登录").unwrap();
        assert_eq!(
            (plan.targets, plan.tag, plan.commits),
            (vec!["develop".to_owned()], None, 1)
        );
        repo.write("a", "dirty");
        let finish = || repo.repo.flow_finish("feature/登录", &FinishOptions::default());
        assert_eq!(finish().unwrap_err().code, ErrorCode::DirtyWorktree);
        repo.write("a", "base\n");
        finish().unwrap();
        assert_eq!(names(&repo), "develop\nmain");
        assert_eq!(
            repo.git(&["rev-parse", "HEAD^2"]),
            tip,
            "a merge commit even for one commit"
        );
        assert_eq!(repo.repo.flow_pending().unwrap(), None);
        repo.repo.undo().unwrap();
        assert_eq!(names(&repo), "develop\nfeature/登录\nmain");
        assert_eq!(
            repo.repo.current_branch().unwrap().as_deref(),
            Some("feature/登录")
        );
        assert_eq!(repo.repo.flow_pending().unwrap(), None);
        assert!(repo.repo.flow_finish_plan("develop").is_err());
    }

    #[test]
    fn a_release_reaches_both_branches_and_gets_its_tag() {
        let repo = repo();
        repo.repo.flow_start(FlowKind::Release, "1.0").unwrap();
        repo.commit("b", "b", "polish");
        assert_eq!(
            repo.repo.flow_start(FlowKind::Release, "1.1").unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        let options = FinishOptions {
            message: Some("第一版".into()),
            keep_branch: true,
        };
        repo.repo.flow_finish("release/1.0", &options).unwrap();
        assert_eq!(names(&repo), "develop\nmain\nrelease/1.0\nv1.0");
        assert_eq!(repo.git(&["tag", "-l", "--format=%(contents:subject)"]), "第一版");
        assert_eq!(
            repo.git(&["rev-parse", "v1.0^{commit}"]),
            repo.git(&["rev-parse", "main"])
        );
        assert_eq!(repo.git(&["describe", "--abbrev=0", "develop"]), "v1.0");
        assert_eq!(repo.repo.flow_pending().unwrap(), None);
        // The version exists now
        assert!(repo.repo.flow_finish_plan("release/1.0").is_err());
        repo.repo.flow_start(FlowKind::Hotfix, "1.0.1").unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), repo.git(&["rev-parse", "main"]));
    }

    #[test]
    fn goes_on_after_a_conflict() {
        let repo = conflicting();
        let pending = repo.repo.flow_pending().unwrap().unwrap();
        assert_eq!(
            (pending.target.as_deref(), pending.merging, pending.conflicts),
            (Some("develop"), true, 1)
        );
        assert_eq!(repo.repo.flow_continue().unwrap_err().code, ErrorCode::Conflict);
        repo.write("a", "both\n");
        repo.git(&["add", "a"]);
        repo.repo.flow_continue().unwrap();
        assert_eq!(names(&repo), "develop\nmain\nv1.0");
        assert_eq!(repo.repo.flow_pending().unwrap(), None);
        assert!(repo.repo.flow_continue().is_err());
        repo.repo.undo().unwrap();
        assert!(
            repo.repo.flow_pending().unwrap().unwrap().merging,
            "back at the conflict"
        );
    }

    #[test]
    fn goes_on_when_the_merge_was_committed_elsewhere() {
        let repo = conflicting();
        repo.write("a", "both\n");
        repo.git(&["add", "a"]);
        repo.git(&["commit", "-q", "--no-edit"]);
        let pending = repo.repo.flow_pending().unwrap().unwrap();
        assert_eq!((pending.target, pending.merging), (None, false));
        repo.repo.flow_continue().unwrap();
        assert_eq!(names(&repo), "develop\nmain\nv1.0");
    }

    #[test]
    fn aborting_takes_back_every_step() {
        let repo = conflicting();
        let main = repo.git(&["rev-parse", "main^1"]);
        repo.repo.flow_abort().unwrap();
        assert_eq!(names(&repo), "develop\nmain\nrelease/1.0");
        assert_eq!(repo.git(&["rev-parse", "main"]), main);
        assert_eq!(repo.repo.current_branch().unwrap().as_deref(), Some("develop"));
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
        assert_eq!(repo.repo.flow_pending().unwrap(), None);
    }

    #[test]
    fn aborting_never_drops_newer_commits() {
        let repo = conflicting();
        repo.git(&["merge", "--abort"]);
        assert!(!repo.repo.flow_pending().unwrap().unwrap().merging);
        repo.repo.switch("main").unwrap();
        repo.commit("c", "c", "newer");
        repo.commit("c", "d", "newest");
        let before = names(&repo);
        assert_eq!(
            repo.repo.flow_abort().unwrap_err().code,
            ErrorCode::ConfirmationRequired
        );
        assert_eq!(names(&repo), before);
    }

    #[test]
    fn aborting_never_takes_a_commit_of_the_user_for_its_own_merge() {
        let repo = repo();
        repo.repo.flow_start(FlowKind::Feature, "x").unwrap();
        repo.commit("a", "feature\n", "on the feature");
        repo.repo.switch("develop").unwrap();
        repo.commit("a", "develop\n", "on develop");
        repo.repo
            .flow_finish("feature/x", &FinishOptions::default())
            .unwrap_err();
        repo.git(&["merge", "--abort"]);
        let refused = || {
            let error = repo.repo.flow_abort().unwrap_err();
            assert_eq!(error.code, ErrorCode::ConfirmationRequired);
        };
        let start = repo.git(&["rev-parse", "HEAD"]);
        let mine = repo.commit("mine", "mine", "mine");
        refused();
        assert_eq!(repo.git(&["rev-parse", "develop"]), mine);
        // Nor a merge of something else
        repo.git(&["reset", "-q", "--hard", &start]);
        repo.git(&["switch", "-qc", "other", "HEAD~"]);
        repo.commit("other", "other", "other");
        repo.git(&["switch", "-q", "develop"]);
        repo.git(&["merge", "-q", "--no-edit", "other"]);
        let merge = repo.git(&["rev-parse", "develop"]);
        refused();
        assert_eq!(repo.git(&["rev-parse", "develop"]), merge);
    }

    #[test]
    fn development_begins_at_the_main_branch_and_not_at_a_tag() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "one");
        repo.git(&["tag", "main"]);
        repo.commit("a", "2", "two");
        repo.repo.flow_init(&FlowConfig::default()).unwrap();
        assert_eq!(
            repo.git(&["rev-parse", "refs/heads/develop"]),
            repo.git(&["rev-parse", "refs/heads/main"])
        );
    }

    #[test]
    fn a_tag_of_the_same_name_is_not_taken_for_the_branch() {
        for (kind, branch) in [(FlowKind::Feature, "feature/x"), (FlowKind::Release, "release/x")] {
            let repo = repo();
            repo.git(&["tag", branch, "main"]);
            repo.commit("d", "d", "ahead of the tag");
            repo.repo.flow_start(kind, "x").unwrap();
            let tip = repo.commit("b", "b", "work");
            repo.repo.flow_finish(branch, &FinishOptions::default()).unwrap();
            repo.git(&["merge-base", "--is-ancestor", &tip, "develop"]);
            assert_eq!(repo.read("b"), "b");
            assert!(repo.repo.tip_of(branch).is_err(), "deleted once it has arrived");
        }
    }

    #[test]
    fn the_branch_stays_until_the_merge_is_committed() {
        let repo = repo();
        repo.repo.flow_start(FlowKind::Feature, "x").unwrap();
        let tip = repo.commit("b", "b", "work");
        repo.git(&["config", "branch.develop.mergeOptions", "--no-commit"]);
        let error = repo
            .repo
            .flow_finish("feature/x", &FinishOptions::default())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(repo.repo.tip_of("feature/x").unwrap(), tip);
        assert!(repo.repo.flow_pending().unwrap().unwrap().merging);
        repo.repo.flow_continue().unwrap();
        assert_eq!(names(&repo), "develop\nmain");
        assert_eq!(repo.git(&["rev-parse", "develop^2"]), tip);
    }

    #[test]
    fn a_foreign_version_tag_does_not_cost_the_branch() {
        let repo = repo();
        repo.repo.flow_start(FlowKind::Release, "1.0").unwrap();
        let tip = repo.commit("a", "release\n", "on release");
        repo.repo.switch("main").unwrap();
        repo.commit("a", "main\n", "on main");
        repo.repo
            .flow_finish("release/1.0", &FinishOptions::default())
            .unwrap_err();
        repo.git(&["tag", "v1.0", "main"]);
        repo.write("a", "both\n");
        repo.git(&["add", "a"]);
        assert_eq!(repo.repo.flow_continue().unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(repo.repo.tip_of("release/1.0").unwrap(), tip);
    }

    #[test]
    fn refuses_branches_that_other_worktrees_use() {
        let repo = repo();
        repo.repo.flow_start(FlowKind::Feature, "x").unwrap();
        repo.commit("b", "b", "work");
        repo.repo
            .add_worktree(&repo.sibling("wt"), "develop", false)
            .unwrap();
        let error = repo
            .repo
            .flow_finish("feature/x", &FinishOptions::default())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfirmationRequired);
        assert_eq!(repo.repo.current_branch().unwrap().as_deref(), Some("feature/x"));
    }
}
