//! Branch and tag commands.

use gitxium_core::{GitError, impact::Change, model::Remote};

use super::*;

/// Runs work on a branch or tag only while it still points where it did when the command was offered.
/// The interface may lag behind the repository, so this looks again right before the change.
fn run_on_ref(
    repo: &Entity<RepoState>,
    op: Op,
    info: &RefInfo,
    cx: &mut App,
    work: impl Fn(&Repository, &str) -> Result<()> + Send + Sync + 'static,
) {
    let info = info.clone();
    run(repo, op, cx, move |repo| {
        still_there(repo, &info)?;
        work(repo, &info.name)
    });
}

pub(super) fn still_there(repo: &Repository, info: &RefInfo) -> Result<()> {
    if repo.resolve(&info.full_name).ok().as_ref() == Some(&info.target) {
        Ok(())
    } else {
        Err(GitError::stale(&info.name))
    }
}

pub fn switch_to(repo: &Entity<RepoState>, info: &RefInfo, _: &mut Window, cx: &mut App) {
    // Changes that are in the way are looked for first, because Git would only refuse
    if repo.read(cx).status().is_none_or(|status| !status.is_clean()) {
        switch_with_changes(repo, info, cx);
    } else {
        switch_now(repo, info, cx);
    }
}

pub(super) fn switch_now(repo: &Entity<RepoState>, info: &RefInfo, cx: &mut App) {
    run_on_ref(repo, Op::new("switch").on(&info.name), info, cx, |repo, name| {
        repo.switch(name)
    });
}

pub fn checkout_commit(repo: &Entity<RepoState>, id: String, cx: &mut App) {
    run(repo, Op::new("checkout.detached"), cx, move |repo| {
        repo.checkout_detached(&id)
    });
}

/// `start` is the commit or branch to start from; empty means the current commit.
pub fn create_branch(repo: &Entity<RepoState>, start: Option<String>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    // Nothing can be checked out in a bare repository, so the question is left out there
    let toggles = if repo.read(cx).repo.is_bare() {
        Vec::new()
    } else {
        vec![(t!("app.branch.switch_after"), true)]
    };
    prompt(
        Prompt {
            title: t!("app.branch.create_title"),
            note: Some(t!("app.branch.create_note")),
            fields: vec![Field::new(t!("app.branch.name")).placeholder("feature/login")],
            toggles,
            submit: t!("app.common.create"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (name, checkout, start) = (answers.text(0).to_owned(), answers.toggle(0), start.clone());
            run(&repo, Op::new("branch.create").on(&name), cx, move |repo| {
                repo.create_branch(&name, start.as_deref(), checkout)
            });
        },
    );
}

pub fn rename_branch(repo: &Entity<RepoState>, name: String, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.branch.rename_title", name = name),
            note: None,
            fields: vec![Field::new(t!("app.branch.name")).value(name.clone())],
            toggles: Vec::new(),
            submit: t!("app.common.rename"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (from, to) = (name.clone(), answers.text(0).to_owned());
            run(&repo, Op::new("branch.rename").on(&to), cx, move |repo| {
                repo.rename_branch(&from, &to)
            });
        },
    );
}

pub fn set_upstream(repo: &Entity<RepoState>, info: &RefInfo, window: &mut Window, cx: &mut App) {
    let (repo, name) = (repo.clone(), info.name.clone());
    prompt(
        Prompt {
            title: t!("app.branch.upstream_title", name = name),
            note: Some(t!("app.branch.upstream_note")),
            fields: vec![
                Field::new(t!("app.branch.upstream"))
                    .value(info.upstream.clone().unwrap_or_default())
                    .placeholder(format!("origin/{name}"))
                    .optional(),
            ],
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let name = name.clone();
            if let Some(upstream) = answers.optional(0) {
                track(&repo, name, upstream.to_owned(), cx);
            } else {
                run(&repo, Op::new("branch.set_upstream"), cx, move |repo| {
                    repo.set_upstream(&name, None)
                });
            }
        },
    );
}

/// Deletes a branch or tag, after a question when commits exist nowhere else or the remote changes.
pub fn delete_ref(repo: &Entity<RepoState>, info: &RefInfo, window: &mut Window, cx: &mut App) {
    let name = info.name.clone();
    let change = match info.kind {
        RefKind::LocalBranch => Change::DeleteBranch { name },
        RefKind::Tag => Change::DeleteTag { name },
        RefKind::RemoteBranch => {
            let Some((remote, branch)) = split_remote_branch(repo, &name, cx) else {
                return;
            };
            Change::DeleteRemoteBranch { remote, branch }
        }
    };
    let info = info.clone();
    request_if(repo, change, window, cx, move |repo| still_there(repo, &info));
}

/// Remote names may contain slashes, so the configured remotes decide where the name splits.
pub(super) fn split_remote_branch(
    repo: &Entity<RepoState>,
    name: &str,
    cx: &App,
) -> Option<(String, String)> {
    split_remote(repo.read(cx).remotes.value.as_deref()?, name)
}

pub fn split_remote(remotes: &[Remote], name: &str) -> Option<(String, String)> {
    remotes
        .iter()
        .filter_map(|remote| {
            let branch = name.strip_prefix(&remote.name)?.strip_prefix('/')?;
            Some((remote.name.clone(), branch.to_owned()))
        })
        .max_by_key(|(remote, _)| remote.len())
}

pub fn create_tag(repo: &Entity<RepoState>, target: Option<String>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.tag.create_title"),
            note: None,
            fields: vec![
                Field::new(t!("app.tag.name")).placeholder("v1.0.0"),
                Field::new(t!("app.tag.message"))
                    .placeholder(t!("app.tag.message_hint"))
                    .optional(),
            ],
            // Signing takes a key, which nobody in simple mode has asked for
            toggles: if crate::settings::settings(cx).simple {
                Vec::new()
            } else {
                vec![(t!("repo.tag.sign"), false)]
            },
            submit: t!("app.common.create"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let name = answers.text(0).to_owned();
            let sign = answers.toggle(0);
            // A signed tag needs some message, and the name says enough
            let message = answers
                .optional(1)
                .map(str::to_owned)
                .or_else(|| sign.then(|| name.clone()));
            let target = target.clone().unwrap_or_else(|| "HEAD".into());
            run(&repo, Op::new("tag.create").on(&name), cx, move |repo| {
                repo.create_tag_with(&name, &target, message.as_deref(), sign)
            });
        },
    );
}
