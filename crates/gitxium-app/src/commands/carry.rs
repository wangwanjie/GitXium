//! Switching branches while uncommitted changes are in the way, and putting back what was left on a branch.

use gitxium_core::carry::{Carried, Carry, Obstacle};
use gpui_kit::component::notification::Notification;

use super::{
    refs::{still_there, switch_now},
    *,
};
use crate::{
    actions::{perform, registry},
    impact::listed,
    views::sheet::{self, Part, Sheet},
};

/// Switches right away when no change is in the way, and otherwise asks what happens to them.
pub(super) fn switch_with_changes(repo: &Entity<RepoState>, info: &RefInfo, cx: &mut App) {
    let name = info.name.clone();
    let work = repo.update(cx, |state, cx| {
        let op = Op::quiet("branch_sync.carry.checking").on(&name);
        state.run(op, cx, move |repo, _, _| repo.inspect_switch(&name))
    });
    let (asked, info) = (repo.clone(), info.clone());
    cx.spawn(async move |cx| {
        let obstacle = work.await?;
        cx.update(|cx| {
            let ways = ways(&obstacle);
            if obstacle.files.is_empty() || ways.is_empty() {
                // Something else that began in between is what the user wants now
                if asked.read(cx).changing().is_none() {
                    // Without a way, the message of Git says best what to do
                    switch_now(&asked, &info, cx);
                }
                return;
            }
            let repo = asked.clone();
            windows::present(&asked, cx, move |window, cx| {
                choose_way(&repo, info, obstacle, ways, window, cx);
            });
        });
        Some(())
    })
    .detach();
}

/// What can be done with the changes, the one that is wanted most often first.
fn ways(obstacle: &Obstacle) -> Vec<Carry> {
    let mut ways = vec![];
    if obstacle.misplaced.is_empty() {
        ways.push(Carry::Bring);
    }
    if obstacle.from.is_some() {
        ways.push(Carry::Leave);
    }
    ways
}

fn choose_way(
    repo: &Entity<RepoState>,
    info: RefInfo,
    obstacle: Obstacle,
    ways: Vec<Carry>,
    window: &mut Window,
    cx: &mut App,
) {
    let from = obstacle.from.clone().unwrap_or_default();
    let options = ways
        .iter()
        .map(|way| match way {
            Carry::Bring => (
                t!("branch_sync.carry.bring"),
                t!("branch_sync.carry.bring_hint", name = info.name),
            ),
            Carry::Leave => (
                t!("branch_sync.carry.leave", name = from),
                t!("branch_sync.carry.leave_hint", name = from),
            ),
        })
        .collect();
    let count = obstacle.files.len();
    let mut lines = vec![t!("branch_sync.carry.files", count = count, name = info.name)];
    lines.extend(listed(obstacle.files.iter().cloned(), count));
    let mut parts = vec![Part::Note(lines.join("\n"))];
    if let Some(path) = obstacle.misplaced.first() {
        parts.push(Part::Note(t!("branch_sync.carry.misplaced", path = path)));
    }
    let choice = parts.len();
    parts.push(Part::Choice {
        label: t!("branch_sync.carry.label", count = obstacle.changed),
        options,
        selected: 0,
    });
    parts.push(Part::Note(t!("branch_sync.carry.undo")));
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("branch_sync.carry.title"),
            parts,
            submit: t!("app.branch.switch"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let Some(way) = ways.get(entered.choice(choice)).copied() else {
                return;
            };
            let name = match way {
                Carry::Bring => "switch.bring",
                Carry::Leave => "switch.leave",
            };
            let info = info.clone();
            carry(&repo, Op::new(name).on(&info.name), cx, move |repo| {
                still_there(repo, &info)?;
                repo.switch_with(&info.name, way)
            });
        },
    );
}

/// Puts back the latest changes that were left on the current branch.
pub fn put_back(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    let Some(stash) = repo.read(cx).waiting() else {
        return;
    };
    let id = stash.id.clone();
    carry(repo, Op::new("stash.pop"), cx, move |repo| repo.put_back(&id));
}

fn carry(
    repo: &Entity<RepoState>,
    op: Op,
    cx: &mut App,
    work: impl FnOnce(&Repository) -> Result<Carried> + Send + 'static,
) {
    let work = repo.update(cx, |state, cx| state.run(op, cx, move |repo, _, _| work(repo)));
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let carried = work.await?;
        cx.update(|cx| tell_conflicts(&repo, carried.conflicts.len(), cx));
        Some(())
    })
    .detach();
}

/// Says that some changes need a decision and leads to them.
pub(super) fn tell_conflicts(repo: &Entity<RepoState>, count: usize, cx: &mut App) {
    if count == 0 {
        return;
    }
    let text = t!("branch_sync.carry.conflicts", count = count);
    windows::tell(repo, Notification::warning(text).autohide(false), cx);
    windows::present(repo, cx, |window, cx| {
        perform(&registry::SHOW_CHANGES, None, window, cx);
    });
}
