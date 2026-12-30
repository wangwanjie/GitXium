//! Changes to remotes, upstreams and tags, and to several branches at once.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    branches::{Deletion, Picked, RemoteRef},
    error::redact,
    fingerprint::Watch,
    model::{RefKind, Risk},
    refs::UpstreamChoice,
    remote::Progress,
    runner::Cancel,
};
use serde_json::{Value, json};

use crate::{
    ops::{Bound, Operation, Preview},
    step::{Moves, Step},
};

#[derive(Debug)]
pub enum RefStep {
    RemoteAdd {
        name: String,
        url: String,
    },
    RemoteSetUrl {
        name: String,
        url: String,
    },
    RemoteRemove {
        name: String,
    },
    SetUpstream {
        branch: String,
        /// Full name of a branch known here; `None` stops following.
        upstream: Option<String>,
    },
    /// Local branches or tags, as they were when they were looked at.
    Delete {
        picked: Vec<Picked>,
        agreed: Deletion,
    },
    DeleteRemoteTags {
        remote: String,
        refs: Vec<RemoteRef>,
    },
    SignTag {
        name: String,
        target: String,
        message: String,
    },
}

fn short(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .unwrap_or(name)
}

fn known_remote(repo: &Repository, name: &str) -> Result<()> {
    if repo.remotes()?.iter().any(|remote| remote.name == name) {
        return Ok(());
    }
    Err(
        GitError::new(ErrorCode::NotFound, format!("no remote named {name:?}"))
            .with_hint("List the remotes to see their names."),
    )
}

pub fn add_remote(repo: &Repository, name: &str, url: &str) -> Result<Operation> {
    repo.check_ref_name("refs/remotes/", name)?;
    if repo.remotes()?.iter().any(|remote| remote.name == name) {
        return Err(GitError::new(
            ErrorCode::AlreadyExists,
            format!("there is a remote named {name} already"),
        )
        .with_hint("Change its address, or choose another name."));
    }
    Ok(RefStep::RemoteAdd {
        name: name.to_owned(),
        url: url.to_owned(),
    }
    .into())
}

pub fn set_remote_url(repo: &Repository, name: &str, url: &str) -> Result<Operation> {
    known_remote(repo, name)?;
    Ok(RefStep::RemoteSetUrl {
        name: name.to_owned(),
        url: url.to_owned(),
    }
    .into())
}

pub fn remove_remote(repo: &Repository, name: &str) -> Result<Operation> {
    known_remote(repo, name)?;
    Ok(RefStep::RemoteRemove {
        name: name.to_owned(),
    }
    .into())
}

fn local_branch(repo: &Repository, name: &str) -> Result<()> {
    repo.check_ref_name("refs/heads/", name)?;
    let refs = repo.refs()?;
    if refs
        .iter()
        .any(|info| info.kind == RefKind::LocalBranch && info.name == name)
    {
        return Ok(());
    }
    Err(GitError::new(
        ErrorCode::NotFound,
        format!("no local branch {name}"),
    ))
}

pub fn set_upstream(repo: &Repository, branch: &str, upstream: Option<&str>) -> Result<Operation> {
    local_branch(repo, branch)?;
    let upstream = match upstream {
        None => None,
        Some(text) => match repo.upstream_choice(branch, text)? {
            UpstreamChoice::Known(full) => Some(full),
            UpstreamChoice::Unknown { remote, branch: name } => {
                return Err(GitError::new(
                    ErrorCode::NoUpstream,
                    format!("{remote}/{name} is not known here"),
                )
                .with_hint("Fetch, in case it exists by now. Pushing the branch creates one of its own name and follows it."));
            }
        },
    };
    Ok(RefStep::SetUpstream {
        branch: branch.to_owned(),
        upstream,
    }
    .into())
}

/// Deletes several local branches, or several tags, in one step. Commits that would only be left in the snapshot need `force`.
pub fn delete(repo: &Repository, namespace: &str, names: &[String], force: bool) -> Result<Operation> {
    let kind = if namespace == "refs/tags/" {
        "tag"
    } else {
        "local branch"
    };
    let refs = repo.refs()?;
    let mut picked: Vec<Picked> = vec![];
    for name in names {
        repo.check_ref_name(namespace, name)?;
        let full = format!("{namespace}{name}");
        let info = refs
            .iter()
            .find(|info| info.full_name == full)
            .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("no {kind} {name}")))?;
        if !picked.iter().any(|known| known.full_name == full) {
            picked.push(Picked {
                full_name: full,
                target: info.target.clone(),
            });
        }
    }
    if picked.is_empty() {
        return Err(GitError::invalid(format!("name at least one {kind}")));
    }
    let agreed = repo.inspect_deletion(&picked)?;
    if let Some(name) = agreed.blocked.keys().next() {
        return Err(GitError::invalid(format!(
            "{name} is checked out, or an unfinished rebase or bisect needs it"
        ))
        .with_hint("Nothing was deleted. Switch to another branch there first, or leave it out."));
    }
    if agreed.lonely_commits > 0 && !force {
        return Err(GitError::new(
            ErrorCode::ConfirmationRequired,
            format!(
                "{} commit(s) would be in no branch or tag any more",
                agreed.lonely_commits
            ),
        )
        .with_hint("Nothing was deleted. Use force to delete them all the same."));
    }
    Ok(RefStep::Delete { picked, agreed }.into())
}

/// Asks the remote what the tags are there, so that only exactly those are deleted.
pub fn delete_remote_tags(
    repo: &Repository,
    remote: &str,
    names: &[String],
    cancel: &Cancel,
) -> Result<Operation> {
    known_remote(repo, remote)?;
    if names.is_empty() {
        return Err(GitError::invalid("name at least one tag"));
    }
    let mut wanted = vec![];
    for name in names {
        repo.check_ref_name("refs/tags/", name)?;
        wanted.push(format!("refs/tags/{name}"));
    }
    wanted.sort();
    wanted.dedup();
    let asked: Vec<&str> = wanted.iter().map(String::as_str).collect();
    let found = repo.remote_refs(remote, &asked, cancel)?;
    let refs = wanted
        .into_iter()
        .map(|name| match found.get(&name) {
            Some(object) => Ok(RemoteRef {
                object: object.clone(),
                name,
            }),
            None => Err(GitError::new(
                ErrorCode::NotFound,
                format!("{remote} has no tag {}", short(&name)),
            )
            .with_hint("Nothing was deleted.")),
        })
        .collect::<Result<_>>()?;
    Ok(RefStep::DeleteRemoteTags {
        remote: remote.to_owned(),
        refs,
    }
    .into())
}

/// Turns the plan for a tag into one for a signed tag, which always has a message.
pub fn signed(operation: Operation) -> Operation {
    match operation {
        Operation::TagCreate {
            name,
            target,
            message,
        } => {
            let message = message.filter(|message| !message.trim().is_empty());
            RefStep::SignTag {
                message: message.unwrap_or_else(|| name.clone()),
                name,
                target,
            }
            .into()
        }
        other => other,
    }
}

fn list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.map(short).collect::<Vec<_>>().join(", ")
}

impl Step for RefStep {
    fn action(&self) -> &'static str {
        match self {
            Self::RemoteAdd { .. } => "remote.add",
            Self::RemoteSetUrl { .. } => "remote.set_url",
            Self::RemoteRemove { .. } => "remote.remove",
            Self::SetUpstream { .. } => "branch.set_upstream",
            Self::Delete { picked, .. }
                if picked.iter().all(|item| item.full_name.starts_with("refs/tags/")) =>
            {
                "tag.delete"
            }
            Self::Delete { .. } => "branch.delete",
            Self::DeleteRemoteTags { .. } => "remote.tag.delete",
            Self::SignTag { .. } => "tag.create",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::RemoteAdd { name, .. }
            | Self::RemoteSetUrl { name, .. }
            | Self::RemoteRemove { name }
            | Self::SignTag { name, .. } => name.clone(),
            Self::SetUpstream { branch, .. } => branch.clone(),
            Self::Delete { picked, .. } => list(picked.iter().map(|item| item.full_name.as_str())),
            Self::DeleteRemoteTags { remote, refs } => {
                format!("{remote}: {}", list(refs.iter().map(|item| item.name.as_str())))
            }
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::DeleteRemoteTags { .. } => Risk::Danger,
            // Nothing but the snapshot has these commits afterwards
            Self::Delete { agreed, .. } if agreed.lonely_commits > 0 => Risk::Danger,
            Self::RemoteAdd { .. } | Self::SignTag { .. } => Risk::Safe,
            _ => Risk::Caution,
        }
    }

    fn undoable(&self) -> bool {
        !matches!(self, Self::DeleteRemoteTags { .. })
    }

    fn writes_remote(&self) -> bool {
        matches!(self, Self::DeleteRemoteTags { .. })
    }

    fn scope(&self) -> Option<String> {
        self.writes_remote()
            .then(|| "only the listed tags on the remote; nothing on this computer".into())
    }

    fn moves(&self) -> Moves {
        match self {
            Self::Delete { picked, .. } => Moves::names(
                picked
                    .iter()
                    .filter_map(|item| Some(item.full_name.strip_prefix("refs/heads/")?.to_owned())),
            ),
            _ => Moves::default(),
        }
    }

    fn watched(&self) -> Vec<Watch> {
        match self {
            Self::RemoteAdd { .. }
            | Self::RemoteSetUrl { .. }
            | Self::RemoteRemove { .. }
            | Self::DeleteRemoteTags { .. } => vec![Watch::Remotes],
            Self::SetUpstream { .. } => vec![Watch::Remotes, Watch::Branches],
            Self::Delete { picked, .. } => picked
                .iter()
                .map(|item| Watch::Revision(item.full_name.clone()))
                .collect(),
            Self::SignTag { name, target, .. } => vec![
                Watch::Revision(format!("refs/tags/{name}")),
                Watch::Revision(target.clone()),
            ],
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        let notes = &mut preview.notes;
        preview.summary = match self {
            Self::RemoteAdd { name, url } => {
                notes.push("Nothing is fetched yet.".into());
                format!("add the remote {name} at {}", redact(url))
            }
            Self::RemoteSetUrl { name, url } => {
                let remotes = repo.remotes()?;
                if let Some(old) = remotes.iter().find(|remote| remote.name == *name) {
                    notes.push(format!("The address was {}.", old.fetch_url));
                }
                format!("change the address of {name} to {}", redact(url))
            }
            Self::RemoteRemove { name } => {
                notes.push("The project on the server stays as it is.".into());
                format!("remove the remote {name} with its remote-tracking branches")
            }
            Self::SetUpstream { branch, upstream } => match upstream {
                Some(upstream) => format!(
                    "let {branch} follow {}",
                    upstream
                        .trim_start_matches("refs/remotes/")
                        .trim_start_matches("refs/heads/")
                ),
                None => format!("let {branch} follow no branch"),
            },
            Self::Delete { picked, agreed } => {
                if agreed.lonely_commits > 0 {
                    notes.push(format!(
                        "{} commit(s) are in no other branch or tag; afterwards only the snapshot has them.",
                        agreed.lonely_commits
                    ));
                }
                if self.action() == "tag.delete" {
                    notes.push("Tags on a remote stay there.".into());
                }
                format!(
                    "{} {}",
                    self.action(),
                    list(picked.iter().map(|item| item.full_name.as_str()))
                )
            }
            Self::DeleteRemoteTags { remote, refs } => {
                preview.remote_queries.push(format!("git ls-remote {remote}"));
                notes.push("Other people lose access to these tags. Local tags stay.".into());
                format!("delete {} tag(s) on {remote}", refs.len())
            }
            Self::SignTag { name, target, .. } => {
                preview.commits = crate::ops::recent_commits(repo, target, 1)?;
                notes.push("The tag stays on this computer until it is pushed.".into());
                format!("create the signed tag {name}")
            }
        };
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match self {
            Self::RemoteAdd { name, url } => {
                repo.add_remote(name, url)?;
                return Ok(json!({ "url": redact(url) }));
            }
            Self::RemoteSetUrl { name, url } => {
                repo.set_remote_url(name, url)?;
                return Ok(json!({ "url": redact(url) }));
            }
            Self::RemoteRemove { name } => repo.remove_remote(name)?,
            Self::SetUpstream { branch, upstream } => {
                repo.set_upstream(branch, upstream.as_deref())?;
                return Ok(json!({ "upstream": upstream }));
            }
            Self::Delete { picked, agreed } => {
                repo.delete_refs_planned(picked, agreed)?;
                return Ok(json!({ "deleted": picked }));
            }
            Self::DeleteRemoteTags { remote, refs } => {
                repo.delete_remote_refs(remote, refs, cancel, on_progress)?;
                return Ok(json!({ "deleted": refs }));
            }
            Self::SignTag {
                name,
                target,
                message,
            } => repo.create_tag_with(name, target, Some(message), true)?,
        }
        Ok(Value::Null)
    }

    fn next_step(&self) -> Option<&'static str> {
        match self {
            Self::RemoteAdd { .. } | Self::RemoteSetUrl { .. } => {
                Some("Fetch from the remote to see its branches.")
            }
            Self::DeleteRemoteTags { .. } => Some("Undo does not bring the tags back there."),
            _ => None,
        }
    }
}
