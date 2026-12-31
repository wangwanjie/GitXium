//! Commands that take something away: look first, ask when it matters, then do exactly what was shown.

use gitxium_core::impact::{Change, Impact};
use gitxium_core::journal;
use gitxium_core::model::{Actor, JournalEntry};
use gpui_kit::component::notification::Notification;

use super::*;
use crate::impact;

/// Also tells whether a look is already under way, so a double click asks only once.
const CHECKING: &str = "app.impact.checking";

/// The journal action a change is recorded as.
fn action(change: &Change) -> &'static str {
    match change {
        Change::Discard { .. } => "discard",
        Change::RestoreVersion { .. } => "restore_version",
        Change::RestoreFile { .. } | Change::RestoreFiles { .. } => "restore_file",
        Change::StageFile { .. } | Change::StageFiles { .. } => "restore_file.index",
        Change::Reset { .. } => "reset",
        Change::Undo { .. } => "undo",
        Change::RestoreSnapshot { .. } => "restore",
        Change::DeleteBranch { .. } => "branch.delete",
        Change::DeleteTag { .. } => "tag.delete",
        Change::DeleteRemoteBranch { .. } => "remote.branch.delete",
    }
}

/// Not done here by the user.
pub fn is_foreign(entry: &JournalEntry) -> bool {
    entry.actor != Actor::User
}

/// Small steps that one undo takes back run at once; asking about them would only train people to confirm.
fn needs_confirmation(impact: &Impact) -> bool {
    match &impact.change {
        Change::Discard { .. } => {
            impact.counts.total().max(impact.counts.staged) > 1 || !impact.skipped.is_empty()
        }
        Change::RestoreFile { .. } | Change::StageFile { .. } => impact.counts.uncommitted > 0,
        // As with discarding, several files at once are worth a look
        Change::RestoreFiles { .. } | Change::StageFiles { .. } => true,
        // Undo is a promise to take something back, so it has to say when that ends at this computer.
        // Work of an agent or of the command line may come as a surprise as well.
        Change::Undo { .. } => impact.remote.stays() || impact.reverts.iter().any(is_foreign),
        Change::DeleteBranch { .. } | Change::DeleteTag { .. } => {
            impact.blocked_by().is_some()
                || !impact.remote.default_of.is_empty()
                || impact.refs.iter().any(|reference| reference.orphaned > 0)
        }
        Change::RestoreVersion { .. }
        | Change::Reset { .. }
        | Change::RestoreSnapshot { .. }
        | Change::DeleteRemoteBranch { .. } => true,
    }
}

/// Works out what the change does in the background, asks if necessary and carries out just that.
pub fn request(repo: &Entity<RepoState>, change: Change, window: &mut Window, cx: &mut App) {
    request_if(repo, change, window, cx, |_| Ok(()));
}

/// Like `request`, unless `check` finds that this is no longer what the user picked.
pub fn request_if(
    repo: &Entity<RepoState>,
    change: Change,
    _: &mut Window,
    cx: &mut App,
    check: impl FnOnce(&Repository) -> Result<()> + Send + 'static,
) {
    if repo
        .read(cx)
        .running
        .iter()
        .any(|running| running.op.name == CHECKING)
    {
        return;
    }
    let asked = change.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet(CHECKING), cx, move |repo, _, _| {
            check(repo)?;
            repo.inspect(&asked)
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        if let Some(impact) = work.await {
            cx.update(|cx| settle(&repo, impact, cx));
        }
    })
    .detach();
}

fn settle(repo: &Entity<RepoState>, impact: Impact, cx: &mut App) {
    if impact.is_empty() {
        let text = impact.skipped.first().map_or_else(
            || t!("app.impact.nothing"),
            |file| t!("app.impact.only_skipped", name = file.path),
        );
        windows::tell(repo, Notification::info(text), cx);
        return;
    }
    if !needs_confirmation(&impact) {
        carry_out(repo, impact, cx);
        return;
    }
    let repo = repo.clone();
    let shown = repo.clone();
    let question = impact::question(&impact, cx);
    // The user may look at another repository by now
    windows::present(&shown, cx, move |window, cx| {
        impact::ask(question, window, cx, move |_, cx| {
            carry_out(&repo, impact.clone(), cx);
        });
    });
}

fn carry_out(repo: &Entity<RepoState>, impact: Impact, cx: &mut App) {
    let name = action(&impact.change);
    if matches!(impact.change, Change::DeleteRemoteBranch { .. }) {
        run_network(repo, name, cx, move |repo, _, _| {
            repo.carry_out(&impact.change, &impact.state)
        });
    } else {
        run(repo, Op::new(name), cx, move |repo| {
            repo.carry_out(&impact.change, &impact.state)
        });
    }
}

pub fn reset(repo: &Entity<RepoState>, id: String, mode: ResetMode, window: &mut Window, cx: &mut App) {
    request(repo, Change::Reset { revision: id, mode }, window, cx);
}

pub fn restore_version(repo: &Entity<RepoState>, id: String, window: &mut Window, cx: &mut App) {
    request(repo, Change::RestoreVersion { revision: id }, window, cx);
}

pub fn restore_file(repo: &Entity<RepoState>, id: String, path: String, window: &mut Window, cx: &mut App) {
    request(repo, Change::RestoreFile { revision: id, path }, window, cx);
}

/// Drops unstaged changes. With `staged`, staged ones go as well: simple mode has no index to tell them apart.
pub fn discard(
    repo: &Entity<RepoState>,
    paths: Vec<String>,
    staged: bool,
    window: &mut Window,
    cx: &mut App,
) {
    // An empty list means everything to the engine, which nobody selected
    if !paths.is_empty() {
        request(repo, Change::Discard { paths, staged }, window, cx);
    }
}

/// Goes back to the last commit, with staged changes and new files. An empty list means everything to the engine.
pub fn discard_all(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let change = Change::Discard {
        paths: Vec::new(),
        staged: true,
    };
    request(repo, change, window, cx);
}

/// Takes back the newest step that changed something here.
pub fn undo(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let entries = repo.read(cx).journal.value.clone();
    let next = entries.and_then(|entries| journal::next_undo(entries.iter()).map(|entry| entry.id.clone()));
    if let Some(id) = next {
        undo_entry(repo, id, window, cx);
    }
}

/// Takes back this entry, provided it is still the newest one.
pub fn undo_entry(repo: &Entity<RepoState>, id: String, window: &mut Window, cx: &mut App) {
    request(repo, Change::Undo { id }, window, cx);
}

pub fn redo(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("redo"), cx, |repo| repo.redo().map(drop));
}

pub fn restore_snapshot(repo: &Entity<RepoState>, id: String, window: &mut Window, cx: &mut App) {
    request(repo, Change::RestoreSnapshot { id }, window, cx);
}
