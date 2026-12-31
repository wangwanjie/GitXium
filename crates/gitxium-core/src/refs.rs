//! Branches and tags.

use std::path::PathBuf;

use crate::{
    error::{ErrorCode, GitError, Result},
    model::{RefInfo, RefKind},
    repo::{Repository, check_revision},
};

/// Separated by NUL, which no field can contain. Without `refname:short`: git looks for other refs of the same name to
/// shorten each one, which takes longer than everything else.
const FORMAT: &str = "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(HEAD)%00%(upstream:short)%00%(upstream:track,nobracket)%00%(worktreepath)%00%(committerdate:unix)%00%(*committerdate:unix)%00%(taggerdate:unix)%00%(symref)";

/// What `Repository::upstream_choice` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamChoice {
    /// Full name of a ref that can be tracked right away.
    Known(String),
    /// Not known here. The remote may have it since the last fetch, or it is still to be created.
    Unknown { remote: String, branch: String },
}

/// Where `git switch` goes.
pub(crate) struct Destination {
    pub args: Vec<String>,
    /// Full name of a branch that exists.
    pub target: String,
}

impl Repository {
    /// All branches and tags, excluding internal snapshot refs.
    pub fn refs(&self) -> Result<Vec<RefInfo>> {
        let output = self
            .git()
            .args(["for-each-ref", FORMAT, "refs/heads", "refs/remotes", "refs/tags"])
            .run()?
            .text();
        Ok(output.lines().filter_map(parse_ref).collect())
    }

    /// Creates a branch; starts from HEAD when `start` is empty.
    pub fn create_branch(&self, name: &str, start: Option<&str>, checkout: bool) -> Result<()> {
        self.check_ref_name("refs/heads/", name)?;
        if checkout {
            self.require_worktree()?;
        }
        let start = start.filter(|start| !start.is_empty());
        // Without a start point no file changes
        let mut overwrite = "--no-overwrite-ignore";
        if let Some(start) = start {
            let target = self.resolve(start)?;
            if checkout {
                overwrite = self.guard_ignored(&target)?;
            }
        }
        let own = match start {
            Some(start) => self.is_work_of_its_own(name, start)?,
            None => false,
        };
        self.mutate("branch.create", name, |git| {
            // The name of the start point is passed on, so starting from the remote branch of this name also tracks it
            let track: &[&str] = if own { &["--no-track"] } else { &[] };
            let git = if checkout {
                git.args(["switch", "-q", overwrite])
                    .args(track)
                    .args(["-c", name])
            } else {
                git.arg("branch").args(track).args(["--", name])
            };
            git.args(start).run()?;
            Ok(())
        })
    }

    /// Whether the new branch only starts at a remote branch of another name. Git would track that one, and the first
    /// push would then go to `origin/release` instead of a branch of its own. An explicit setting is left to git.
    fn is_work_of_its_own(&self, name: &str, start: &str) -> Result<bool> {
        // Every short name of a remote branch has one
        if !start.contains('/') {
            return Ok(false);
        }
        let full = self
            .git()
            .args(["rev-parse", "--verify", "-q", "--symbolic-full-name", start])
            .output()?;
        let full = full.line();
        let Some(remote) = full.strip_prefix("refs/remotes/") else {
            return Ok(false);
        };
        if self.strip_remote(remote)? == name {
            return Ok(false);
        }
        let setting = self
            .git()
            .args(["config", "--get", "branch.autoSetupMerge"])
            .output()?;
        Ok(setting.code != 0)
    }

    /// What a typed upstream stands for: a branch that is known here, or one that a remote may not have yet.
    pub fn upstream_choice(&self, branch: &str, text: &str) -> Result<UpstreamChoice> {
        self.check_ref_name("refs/heads/", branch)?;
        check_revision(text)?;
        let text = text.strip_prefix("refs/remotes/").unwrap_or(text);
        let exists = |full: &str| -> Result<bool> {
            let output = self
                .git()
                .args(["show-ref", "--verify", "--quiet", full])
                .output()?;
            Ok(output.code == 0)
        };
        let tracked = format!("refs/remotes/{text}");
        if exists(&tracked)? {
            return Ok(UpstreamChoice::Known(tracked));
        }
        if text.starts_with("refs/") {
            return Ok(UpstreamChoice::Known(text.to_owned()));
        }
        let remotes = self.remote_names()?;
        // Remote names may contain slashes, so the longest match wins
        let named = remotes
            .iter()
            .filter_map(|remote| Some((remote, text.strip_prefix(remote.as_str())?.strip_prefix('/')?)))
            .min_by_key(|(_, name)| name.len());
        let (remote, name) = if let Some((remote, name)) = named {
            (remote.clone(), name)
        } else {
            // A branch cannot follow itself, so its own name means the one on the remote
            let local = format!("refs/heads/{text}");
            if text != branch && exists(&local)? {
                return Ok(UpstreamChoice::Known(local));
            }
            let current = self.upstream_of(branch)?.map(|(remote, _)| remote);
            let remote = match (current.filter(|name| remotes.contains(name)), &remotes[..]) {
                (Some(remote), _) => remote,
                (None, [only]) => only.clone(),
                (None, []) => {
                    return Err(
                        GitError::new(ErrorCode::NoUpstream, "this repository has no remote")
                            .with_hint("Add a remote first."),
                    );
                }
                (None, _) => {
                    return Err(GitError::new(
                        ErrorCode::NoUpstream,
                        format!("several remotes could have {text}"),
                    )
                    .with_hint(format!("Name the remote as well, such as {}/{text}.", remotes[0])));
                }
            };
            let tracked = format!("refs/remotes/{remote}/{text}");
            if exists(&tracked)? {
                return Ok(UpstreamChoice::Known(tracked));
            }
            (remote, text)
        };
        self.check_ref_name("refs/heads/", name)?;
        Ok(UpstreamChoice::Unknown {
            remote,
            branch: name.to_owned(),
        })
    }

    /// Switches branches; a remote branch name creates a tracking branch with the same name.
    pub fn switch(&self, name: &str) -> Result<()> {
        let Some(destination) = self.destination(name)? else {
            return Ok(());
        };
        let overwrite = self.guard_ignored(&destination.target)?;
        self.mutate("switch", name, |git| {
            git.args(["switch", "-q", overwrite])
                .args(&destination.args)
                .run()?;
            Ok(())
        })
    }

    /// What a name to switch to stands for; `None` when it is the current branch before its first commit.
    pub(crate) fn destination(&self, name: &str) -> Result<Option<Destination>> {
        check_revision(name)?;
        self.require_worktree()?;
        let exists = |full: &str| -> Result<bool> {
            let output = self
                .git()
                .args(["show-ref", "--verify", "--quiet", full])
                .output()?;
            Ok(output.code == 0)
        };
        let local = |name: &str| format!("refs/heads/{name}");
        let mut args: Vec<String> = vec![];
        let remote = format!("refs/remotes/{name}");
        let target = if exists(&local(name))? {
            args.extend(["--no-guess".into(), name.to_owned()]);
            local(name)
        } else if exists(&remote)? {
            let short = self.strip_remote(name)?;
            if exists(&local(&short))? {
                args.extend(["--no-guess".into(), short.clone()]);
                local(&short)
            } else {
                args.extend(["--track".into(), "-c".into(), short, remote.clone()]);
                remote
            }
        } else {
            let mut found = vec![];
            for candidate in self.refs()? {
                if candidate.kind == RefKind::RemoteBranch && self.strip_remote(&candidate.name)? == name {
                    found.push(candidate.full_name);
                }
            }
            match &found[..] {
                [only] => {
                    args.extend(["--track".into(), "-c".into(), name.to_owned(), only.clone()]);
                    only.clone()
                }
                [] if self.ongoing_unborn(name)? => return Ok(None),
                [] => {
                    return Err(
                        GitError::new(ErrorCode::NotFound, format!("no branch named {name}"))
                            .with_hint("Fetch the latest branches or create this one."),
                    );
                }
                _ => {
                    return Err(
                        GitError::invalid(format!("several remotes have a branch named {name}"))
                            .with_hint(format!("Use the full name, such as {}.", found.join(" or "))),
                    );
                }
            }
        };
        Ok(Some(Destination { args, target }))
    }

    /// The current branch exists only in HEAD until the first commit.
    fn ongoing_unborn(&self, name: &str) -> Result<bool> {
        Ok(self.current_branch()?.as_deref() == Some(name))
    }

    /// `None` when HEAD is detached.
    pub(crate) fn current_branch(&self) -> Result<Option<String>> {
        let output = self.git().args(["symbolic-ref", "-q", "HEAD"]).output()?;
        Ok(output.line().strip_prefix("refs/heads/").map(str::to_owned))
    }

    /// Removes the remote from `origin/topic`. Remote names may contain slashes, so the longest match wins.
    fn strip_remote(&self, name: &str) -> Result<String> {
        let remotes = self.git().arg("remote").run()?.text();
        let branch = remotes
            .lines()
            .filter_map(|remote| name.strip_prefix(remote)?.strip_prefix('/'))
            .min_by_key(|branch| branch.len())
            .or_else(|| name.split_once('/').map(|(_, branch)| branch));
        Ok(branch.unwrap_or(name).to_owned())
    }

    /// Checks out a commit with a detached HEAD.
    pub fn checkout_detached(&self, revision: &str) -> Result<()> {
        self.require_worktree()?;
        let target = self.resolve(revision)?;
        let overwrite = self.guard_ignored(&target)?;
        self.mutate("checkout.detached", revision, |git| {
            git.args(["switch", "-q", overwrite, "--detach", &target]).run()?;
            Ok(())
        })
    }

    /// Renames a branch.
    pub fn rename_branch(&self, from: &str, to: &str) -> Result<()> {
        self.check_ref_name("refs/heads/", from)?;
        self.check_ref_name("refs/heads/", to)?;
        self.mutate("branch.rename", &format!("{from} → {to}"), |git| {
            git.args(["branch", "-m", "--", from, to]).run()?;
            Ok(())
        })
    }

    /// Deletes a local branch; fails when it is unmerged and `force` is false.
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        self.check_ref_name("refs/heads/", name)?;
        self.mutate("branch.delete", name, |git| {
            let option = if force { "-D" } else { "-d" };
            git.args(["branch", option, "--", name]).run().map_err(|error| {
                if error.message.contains("not fully merged") {
                    return GitError {
                        code: ErrorCode::ConfirmationRequired,
                        hint: Some(
                            "Some commits exist only on this branch. Force the deletion to go ahead.".into(),
                        ),
                        ..error
                    };
                }
                if error.message.contains("not found") {
                    return GitError {
                        code: ErrorCode::NotFound,
                        ..error
                    };
                }
                error
            })?;
            Ok(())
        })
    }

    /// Sets the upstream; `None` removes it.
    pub fn set_upstream(&self, branch: &str, upstream: Option<&str>) -> Result<()> {
        self.check_ref_name("refs/heads/", branch)?;
        if let Some(upstream) = upstream {
            check_revision(upstream)?;
        }
        self.mutate("branch.set_upstream", branch, |git| {
            match upstream {
                Some(upstream) => {
                    git.args([
                        "branch",
                        "-q",
                        &format!("--set-upstream-to={upstream}"),
                        "--",
                        branch,
                    ])
                    .run()?;
                }
                None => {
                    let key = format!("branch.{branch}.merge");
                    // Removing what is not there is fine
                    if self.git().args(["config", "--get", &key]).output()?.code == 0 {
                        git.args(["branch", "--unset-upstream", "--", branch]).run()?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Creates a tag; annotated when `message` is given.
    pub fn create_tag(&self, name: &str, target: &str, message: Option<&str>) -> Result<()> {
        self.create_tag_with(name, target, message, false)
    }

    /// Like `create_tag`. A signed tag uses the key of the user's configuration and always has a message.
    pub fn create_tag_with(&self, name: &str, target: &str, message: Option<&str>, sign: bool) -> Result<()> {
        self.check_ref_name("refs/tags/", name)?;
        let target = self.resolve(if target.is_empty() { "HEAD" } else { target })?;
        let message = message.filter(|message| !message.trim().is_empty());
        if sign && message.is_none() {
            return Err(GitError::invalid("a signed tag needs a message")
                .with_hint("Say what this version is, then create the tag."));
        }
        self.mutate("tag.create", name, |git| {
            let git = git.arg("tag");
            let git = match message {
                Some(message) => git
                    .args([if sign { "-s" } else { "-a" }, "--cleanup=whitespace", "-F", "-"])
                    .stdin(message),
                None => git,
            };
            git.args(["--", name, &target]).run().map_err(|error| {
                if sign && error.message.contains("unable to sign") {
                    return error.with_hint(
                        "No usable signing key. Set user.signingkey, and gpg.format for an SSH key, then retry.",
                    );
                }
                error
            })?;
            Ok(())
        })
    }

    /// Deletes a local tag.
    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.check_ref_name("refs/tags/", name)?;
        self.mutate("tag.delete", name, |git| {
            git.args(["tag", "-d", "--", name]).run().map_err(|error| {
                if error.message.contains("not found") {
                    return GitError {
                        code: ErrorCode::NotFound,
                        ..error
                    };
                }
                error
            })?;
            Ok(())
        })
    }

    /// Validates a name supplied by the user, so it can be neither an option nor special syntax such as `@{-1}`.
    pub fn check_ref_name(&self, namespace: &str, name: &str) -> Result<()> {
        check_name(namespace, name)
    }
}

/// The same for a branch when there is no repository yet.
pub(crate) fn check_branch(name: &str) -> Result<()> {
    check_name("refs/heads/", name)
}

fn check_name(namespace: &str, name: &str) -> Result<()> {
    if name.starts_with('-') || name == "HEAD" || !is_ref_name(&format!("{namespace}{name}")) {
        return Err(GitError::invalid(format!("invalid name: {name:?}"))
            .with_hint("Avoid spaces and the characters ~ ^ : ? * [ \\, and do not start with a dash."));
    }
    Ok(())
}

/// The rules of `git check-ref-format` for a full name.
fn is_ref_name(name: &str) -> bool {
    let forbidden = |byte: u8| byte <= b' ' || byte == 0x7f || b"~^:?*[\\".contains(&byte);
    name.contains('/')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name.bytes().any(forbidden)
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

fn parse_ref(line: &str) -> Option<RefInfo> {
    let fields: Vec<&str> = line.split('\0').collect();
    let [
        full_name,
        object,
        peeled,
        head,
        upstream,
        track,
        worktree,
        time,
        peeled_time,
        tag_time,
        symbolic,
    ] = fields[..]
    else {
        return None;
    };
    // `origin/HEAD` only repeats another branch
    if !symbolic.is_empty() {
        return None;
    }
    let (kind, prefix) = if full_name.starts_with("refs/heads/") {
        (RefKind::LocalBranch, "refs/heads/")
    } else if full_name.starts_with("refs/remotes/") {
        (RefKind::RemoteBranch, "refs/remotes/")
    } else {
        (RefKind::Tag, "refs/tags/")
    };
    let name = full_name.strip_prefix(prefix)?;
    let count = |word: &str| {
        track
            .split(", ")
            .find_map(|part| part.strip_prefix(word)?.trim().parse().ok())
            .unwrap_or(0)
    };
    let is_head = head == "*";
    Some(RefInfo {
        name: name.to_owned(),
        full_name: full_name.to_owned(),
        kind,
        target: if peeled.is_empty() { object } else { peeled }.to_owned(),
        is_head,
        upstream: (!upstream.is_empty()).then(|| upstream.to_owned()),
        ahead: count("ahead"),
        behind: count("behind"),
        upstream_gone: track == "gone",
        worktree: (!is_head && !worktree.is_empty()).then(|| PathBuf::from(worktree)),
        time: [peeled_time, time, tag_time]
            .iter()
            .find_map(|time| time.parse().ok())
            .unwrap_or(0),
        tagged: tag_time.parse().ok(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runner::Git, testing::TestRepo};

    #[test]
    fn judges_names_like_git() {
        let dir = tempfile::tempdir().unwrap();
        let mut names: Vec<String> = [
            "a", "a/b", "", "/", "/a", "a/", "a//b", ".a", "a/.b", "a.", "a./b", "a..b", "a.lock",
            "a.lock/b", "a.locked", "@", "@{", "a@{1}", "a@b", "{", "HEAD", "-a", "分支", "a b", "a\u{a0}b",
            "\u{85}", "a\\b", "...", "a/@",
        ]
        .map(str::to_owned)
        .into();
        // Every character that fits into an argument, alone in the middle of a name
        names.extend((1..=127u8).map(|byte| format!("x{}y", char::from(byte))));
        for name in names {
            let full = format!("refs/heads/{name}");
            let git = crate::runner::Git::at(dir.path()).args(["check-ref-format", &full]);
            assert_eq!(is_ref_name(&full), git.output().unwrap().code == 0, "{name:?}");
        }
    }

    #[test]
    fn lists_branches_and_tags() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "a", "one");
        repo.add_origin();
        repo.git(&["remote", "set-head", "origin", "main"]);
        repo.commit("a", "b", "two");
        repo.repo.create_tag("v1", &first, Some("说明")).unwrap();
        repo.repo.create_branch("功能/一", Some(&first), false).unwrap();
        // The same short name for a branch and a tag
        repo.repo.create_tag("main", &first, None).unwrap();
        repo.repo.checkpoint("internal refs exist").unwrap();
        let worktree = repo.sibling("wt");
        repo.repo.add_worktree(&worktree, "功能/一", false).unwrap();
        let refs = repo.repo.refs().unwrap();
        let names: Vec<_> = refs.iter().map(|item| (item.kind, item.name.as_str())).collect();
        assert_eq!(
            names,
            [
                (RefKind::LocalBranch, "main"),
                (RefKind::LocalBranch, "功能/一"),
                (RefKind::RemoteBranch, "origin/main"),
                (RefKind::Tag, "main"),
                (RefKind::Tag, "v1"),
            ]
        );
        let main = &refs[0];
        assert!(main.is_head && main.worktree.is_none() && main.time > 0);
        assert_eq!((main.ahead, main.behind), (1, 0));
        assert_eq!(main.upstream.as_deref(), Some("origin/main"));
        assert!(refs[1].worktree.is_some());
        assert_eq!(refs[4].target, first, "annotated tags are peeled");
        assert_eq!((refs[3].tagged, refs[3].made()), (None, refs[3].time));
        repo.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
        assert!(repo.repo.refs().unwrap()[0].upstream_gone);
    }

    #[test]
    fn annotated_tags_have_a_time_of_their_own() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "a", "one");
        let dated = Git::at(repo.path())
            .writes()
            .env("GIT_COMMITTER_DATE", "1900000000 +0000")
            .args(["tag", "-a", "-m", "note", "later", &first]);
        dated.run().unwrap();
        repo.git(&["tag", "light", &first]);
        let refs = repo.repo.refs().unwrap();
        let tag = |name: &str| refs.iter().find(|info| info.name == name).unwrap();
        assert_eq!(tag("later").made(), 1_900_000_000);
        // That of its commit is known as well
        assert_eq!(tag("later").time, tag("main").time);
        assert_eq!(tag("light").made(), tag("main").time);
    }

    #[test]
    fn a_bare_repository_refuses_to_check_out() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "a", "one");
        repo.git(&["branch", "topic"]);
        // What a server stores, copied to this computer
        let path = repo.sibling("copy.git");
        repo.git(&["clone", "-q", "--bare", ".", &path.to_string_lossy()]);
        let bare = Repository::open(&path).unwrap();
        for result in [
            bare.switch("topic"),
            bare.checkout_detached(&first),
            bare.create_branch("new", None, true),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::NoWorktree);
            assert!(error.hint.is_some());
        }
        assert_eq!(bare.current_branch().unwrap().as_deref(), Some("main"));
        assert!(bare.journal(10).unwrap().is_empty(), "a refusal was recorded");
        // Needs no files
        bare.create_branch("new", Some("topic"), false).unwrap();
        assert_eq!(bare.resolve("refs/heads/new").unwrap(), first);
    }

    #[test]
    fn only_a_branch_of_the_same_name_tracks_its_start() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.add_origin();
        repo.git(&[
            "push",
            "-q",
            "origin",
            "main:team/release",
            "main:same",
            "main:here",
        ]);
        repo.git(&["fetch", "-q"]);
        let create = |name: &str, start: &str, checkout: bool| {
            repo.repo.create_branch(name, Some(start), checkout).unwrap();
            repo.repo.upstream_of(name).unwrap().map(|(_, merge)| merge)
        };
        assert_eq!(create("mine", "origin/team/release", true), None);
        assert_eq!(create("quiet", "refs/remotes/origin/team/release", false), None);
        assert_eq!(create("same", "origin/same", false).unwrap(), "refs/heads/same");
        assert_eq!(create("here", "origin/here", true).unwrap(), "refs/heads/here");
        assert_eq!(create("local/a", "main", false), None);
        assert_eq!(create("local/b", "local/a", false), None);
        repo.git(&["config", "branch.autoSetupMerge", "true"]);
        let asked = create("asked", "origin/team/release", false);
        assert_eq!(asked.unwrap(), "refs/heads/team/release");
    }

    #[test]
    fn a_typed_upstream_may_not_exist_yet() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let choice = |text: &str| repo.repo.upstream_choice("me/topic", text);
        assert_eq!(choice("me/topic").unwrap_err().code, ErrorCode::NoUpstream);
        repo.add_origin();
        repo.git(&["branch", "me/topic"]);
        let known = |name: &str| UpstreamChoice::Known(name.into());
        let unknown = |remote: &str, branch: &str| UpstreamChoice::Unknown {
            remote: remote.into(),
            branch: branch.into(),
        };
        for text in ["origin/main", "refs/remotes/origin/main"] {
            assert_eq!(choice(text).unwrap(), known("refs/remotes/origin/main"));
        }
        assert_eq!(choice("main").unwrap(), known("refs/heads/main"));
        // The own name with and without the remote
        assert_eq!(choice("me/topic").unwrap(), unknown("origin", "me/topic"));
        assert_eq!(choice("origin/me/topic").unwrap(), unknown("origin", "me/topic"));
        assert_eq!(choice("other").unwrap(), unknown("origin", "other"));
        for text in ["-x", "origin/", "a..b", ""] {
            assert!(choice(text).is_err(), "{text}");
        }
        // With several remotes only the tracked one may be assumed
        // Newer versions of git refuse to add such a name, but it may be configured already
        repo.git(&["config", "remote.origin/me.url", "."]);
        assert_eq!(choice("origin/me/topic").unwrap(), unknown("origin/me", "topic"));
        assert_eq!(choice("me/topic").unwrap_err().code, ErrorCode::NoUpstream);
        repo.git(&["branch", "-q", "--set-upstream-to=origin/main", "me/topic"]);
        assert_eq!(choice("me/topic").unwrap(), unknown("origin", "me/topic"));
    }

    #[test]
    fn switching_to_a_remote_branch_tracks_it() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.add_origin();
        repo.git(&["push", "-q", "origin", "main:feature/x", "main:other"]);
        repo.git(&["fetch", "-q"]);
        repo.repo.switch("origin/feature/x").unwrap();
        assert_eq!(repo.repo.current_branch().unwrap().as_deref(), Some("feature/x"));
        assert_eq!(
            repo.git(&["rev-parse", "--abbrev-ref", "@{u}"]),
            "origin/feature/x"
        );
        repo.repo.switch("main").unwrap();
        repo.repo.switch("origin/feature/x").unwrap();
        repo.repo.switch("other").unwrap();
        assert_eq!(repo.git(&["rev-parse", "--abbrev-ref", "@{u}"]), "origin/other");
        assert_eq!(repo.repo.switch("missing").unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn rejects_dangerous_names() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        for name in [
            "-D", "--force", "", "a b", "a..b", "HEAD", "@{-1}", "x.lock", "a\0b",
        ] {
            let results = [
                repo.repo.create_branch(name, None, false),
                repo.repo.rename_branch("main", name),
                repo.repo.delete_branch(name, true),
                repo.repo.create_tag(name, "HEAD", None),
                repo.repo.delete_tag(name),
            ];
            for result in results {
                assert_eq!(result.unwrap_err().code, ErrorCode::InvalidArgument, "{name:?}");
            }
        }
        assert!(repo.repo.create_branch("ok", Some("--orphan"), false).is_err());
        assert!(repo.repo.switch("--detach").is_err());
    }

    #[test]
    fn signs_tags_on_request() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let sign = |name: &str, message| repo.repo.create_tag_with(name, "HEAD", message, true);
        assert_eq!(sign("v1", None).unwrap_err().code, ErrorCode::InvalidArgument);
        let key = repo.sibling("key");
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status();
        if !made.is_ok_and(|status| status.success()) {
            // Without the tool there is nothing to sign with
            return;
        }
        repo.git(&["config", "gpg.format", "ssh"]);
        repo.git(&[
            "config",
            "user.signingkey",
            &repo.sibling("missing").to_string_lossy(),
        ]);
        assert!(sign("v1", Some("one")).is_err());
        assert!(repo.repo.resolve("v1").is_err(), "nothing is left behind");
        repo.git(&["config", "user.signingkey", &key.to_string_lossy()]);
        sign("v1", Some("第一版")).unwrap();
        assert!(
            repo.git(&["cat-file", "tag", "v1"])
                .contains("BEGIN SSH SIGNATURE")
        );
        repo.repo.create_tag("v2", "HEAD", Some("plain")).unwrap();
        assert!(!repo.git(&["cat-file", "tag", "v2"]).contains("SIGNATURE"));
    }

    #[test]
    fn reports_conflicting_branch_states() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.repo.create_branch("topic", None, true).unwrap();
        repo.commit("a", "b", "only on topic");
        repo.repo.switch("main").unwrap();
        let code = |result: Result<()>| result.unwrap_err().code;
        assert_eq!(
            code(repo.repo.delete_branch("topic", false)),
            ErrorCode::ConfirmationRequired
        );
        assert_eq!(
            code(repo.repo.create_branch("topic", None, false)),
            ErrorCode::AlreadyExists
        );
        assert_eq!(
            code(repo.repo.rename_branch("main", "topic")),
            ErrorCode::AlreadyExists
        );
        assert_eq!(
            code(repo.repo.delete_branch("missing", false)),
            ErrorCode::NotFound
        );
        assert_eq!(code(repo.repo.delete_tag("missing")), ErrorCode::NotFound);
        repo.write("a", "dirty");
        assert_eq!(code(repo.repo.switch("topic")), ErrorCode::DirtyWorktree);
        repo.repo.delete_branch("topic", true).unwrap();
    }
}
