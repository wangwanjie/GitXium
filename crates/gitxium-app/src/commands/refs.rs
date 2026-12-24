//! Branch and tag commands.

use gitxium_core::GitError;

use super::*;

/// Runs work on a branch or tag only while it still points where it did when the command was offered.
/// The interface may lag behind the repository, so this looks again right before the change.
fn run_on_ref(
    repo: &Entity<RepoState>,
    op: Op,
    info: &RefInfo,
    cx: &mut App,
    work: impl FnOnce(&Repository, &str) -> Result<()> + Send + 'static,
) {
    let info = info.clone();
    run(repo, op, cx, move |repo| {
        if repo.resolve(&info.full_name).ok().as_ref() != Some(&info.target) {
            return Err(GitError::stale(&info.name));
        }
        work(repo, &info.name)
    });
}

pub fn switch_to(repo: &Entity<RepoState>, info: &RefInfo, _: &mut Window, cx: &mut App) {
    run_on_ref(repo, Op::new("switch"), info, cx, |repo, name| repo.switch(name));
}

pub fn merge_ref(repo: &Entity<RepoState>, info: &RefInfo, mode: MergeMode, cx: &mut App) {
    run_on_ref(repo, Op::new("merge"), info, cx, move |repo, name| {
        repo.merge(name, mode)
    });
}

pub fn rebase_ref(repo: &Entity<RepoState>, info: &RefInfo, _: &mut Window, cx: &mut App) {
    run_on_ref(repo, Op::new("rebase"), info, cx, |repo, name| repo.rebase(name));
}

pub fn checkout_commit(repo: &Entity<RepoState>, id: String, cx: &mut App) {
    run(repo, Op::new("checkout.detached"), cx, move |repo| {
        repo.checkout_detached(&id)
    });
}

/// `start` is the commit or branch to start from; empty means the current commit.
pub fn create_branch(repo: &Entity<RepoState>, start: Option<String>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.branch.create_title"),
            note: Some(t!("app.branch.create_note")),
            fields: vec![Field::new(t!("app.branch.name")).placeholder("feature/login")],
            toggles: vec![(t!("app.branch.switch_after"), true)],
            submit: t!("app.common.create"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (name, checkout, start) = (answers.text(0).to_owned(), answers.toggle(0), start.clone());
            run(&repo, Op::new("branch.create"), cx, move |repo| {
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
            run(&repo, Op::new("branch.rename"), cx, move |repo| {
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
            let (name, upstream) = (name.clone(), answers.optional(0).map(str::to_owned));
            run(&repo, Op::new("branch.set_upstream"), cx, move |repo| {
                repo.set_upstream(&name, upstream.as_deref())
            });
        },
    );
}

/// Deletes a branch or tag. Local ones are recoverable, so only remote branches ask first.
pub fn delete_ref(repo: &Entity<RepoState>, info: &RefInfo, window: &mut Window, cx: &mut App) {
    let name = info.name.clone();
    match info.kind {
        // The snapshot keeps the commits, so deleting an unmerged branch is safe to undo
        RefKind::LocalBranch => run_on_ref(repo, Op::new("branch.delete"), info, cx, |repo, name| {
            repo.delete_branch(name, true)
        }),
        RefKind::Tag => run(repo, Op::new("tag.delete"), cx, move |repo| {
            repo.delete_tag(&name)
        }),
        RefKind::RemoteBranch => {
            let Some((remote, branch)) = split_remote_branch(repo, &name, cx) else {
                return;
            };
            let repo = repo.clone();
            confirm(
                Confirmation {
                    title: t!("app.branch.delete_remote_title", name = name),
                    effect: t!("app.branch.delete_remote_effect", remote = remote),
                    scope: t!("app.branch.delete_remote_scope"),
                    undo: t!("app.confirm.remote_not_undoable"),
                    confirm: t!("app.common.delete"),
                },
                window,
                cx,
                move |_, cx| {
                    let (remote, branch) = (remote.clone(), branch.clone());
                    run_network(&repo, "remote.branch.delete", cx, move |repo, _, _| {
                        repo.delete_remote_branch(&remote, &branch)
                    });
                },
            );
        }
    }
}

/// Remote names may contain slashes, so the configured remotes decide where the name splits.
fn split_remote_branch(repo: &Entity<RepoState>, name: &str, cx: &App) -> Option<(String, String)> {
    let remotes = repo.read(cx).remotes.value.clone()?;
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
            toggles: Vec::new(),
            submit: t!("app.common.create"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let name = answers.text(0).to_owned();
            let message = answers.optional(1).map(str::to_owned);
            let target = target.clone().unwrap_or_else(|| "HEAD".into());
            run(&repo, Op::new("tag.create"), cx, move |repo| {
                repo.create_tag(&name, &target, message.as_deref())
            });
        },
    );
}
