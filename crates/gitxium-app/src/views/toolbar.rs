//! Toolbar, the banner for unfinished operations, and the status bar.

use gitxium_core::{
    journal::{next_redo, next_undo, sent_since},
    model::{Ongoing, RefKind},
    remote::PullMode,
};
use gitxium_i18n::{t, translate};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _, DropdownButton},
        h_flex,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        progress::Progress,
        spinner::Spinner,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{common, journal};
use crate::{
    actions::{StashChanges, Sync},
    commands, format,
    icons::IconName,
    impact::entry_name,
    settings::settings,
    state::RepoState,
};

/// More branches than this are reached through the command palette, which can search.
const MAX_MENU_BRANCHES: usize = 20;

/// What the sync button would do, in plain words.
pub fn sync_label(state: &RepoState, simple: bool) -> String {
    if state.is_busy() {
        return t!("app.sync.running");
    }
    let Some(status) = state.status() else {
        return t!("app.command.sync");
    };
    let no_remote = state
        .remotes
        .value
        .as_ref()
        .is_some_and(|remotes| remotes.is_empty());
    if no_remote {
        return t!("app.sync.connect");
    }
    if status.upstream.is_none() {
        return t!("app.sync.publish");
    }
    if !simple {
        return match (status.ahead, status.behind) {
            (0, 0) => t!("app.command.sync"),
            (ahead, 0) => format!("{} ↑{ahead}", t!("app.command.sync")),
            (0, behind) => format!("{} ↓{behind}", t!("app.command.sync")),
            (ahead, behind) => format!("{} ↑{ahead} ↓{behind}", t!("app.command.sync")),
        };
    }
    match (status.ahead, status.behind) {
        (0, 0) => t!("app.sync.up_to_date"),
        (ahead, 0) => t!("app.sync.ahead", count = ahead),
        (0, behind) => t!("app.sync.behind", count = behind),
        (ahead, behind) => t!("app.sync.diverged", ahead = ahead, behind = behind),
    }
}

/// The checked-out branch, or the commit when HEAD is detached.
fn head_label(state: &RepoState) -> String {
    match state.status() {
        Some(status) => match (&status.branch, &status.head) {
            (Some(branch), _) => branch.clone(),
            (None, Some(head)) => t!("app.branch.detached", id = format::short_id(head)),
            (None, None) => t!("app.branch.none"),
        },
        None => state
            .refs
            .value
            .as_ref()
            .and_then(|refs| refs.head())
            .map_or_else(String::new, |info| info.name.clone()),
    }
}

fn branch_menu(menu: PopupMenu, repo: &Entity<RepoState>, simple: bool, cx: &App) -> PopupMenu {
    let refs = repo.read(cx).refs.value.clone().unwrap_or_default();
    let mut branches: Vec<_> = refs.of_kind(RefKind::LocalBranch).cloned().collect();
    branches.sort_by_key(|info| (!info.is_head, std::cmp::Reverse(info.time)));
    let hidden = branches.len().saturating_sub(MAX_MENU_BRANCHES);
    let mut menu = menu.min_w(px(240.));
    if simple {
        menu = menu.label(t!("app.simple.branch_hint"));
    }
    for info in branches.into_iter().take(MAX_MENU_BRANCHES) {
        let repo = repo.clone();
        let name = info.name.clone();
        menu = menu.item(
            PopupMenuItem::new(info.name.clone())
                .checked(info.is_head)
                .on_click(move |_, _, cx| commands::switch_to(&repo, name.clone(), cx)),
        );
    }
    if hidden > 0 {
        menu = menu.label(t!("app.branch.more", count = hidden));
    }
    let create = repo.clone();
    menu.separator().item(
        PopupMenuItem::new(t!("app.command.branch"))
            .icon(Icon::new(IconName::Plus))
            .on_click(move |_, window, cx| commands::create_branch(&create, None, window, cx)),
    )
}

fn sync_menu(menu: PopupMenu, repo: &Entity<RepoState>) -> PopupMenu {
    let item = |label: String, run: fn(&Entity<RepoState>, &mut Window, &mut App)| {
        let repo = repo.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| run(&repo, window, cx))
    };
    menu.item(item(t!("app.command.fetch"), |repo, window, cx| {
        commands::fetch(repo, None, window, cx)
    }))
    .label(t!("app.remote.prune_note"))
    .separator()
    .item(item(t!("app.pull.fast_forward"), |repo, _, cx| {
        commands::pull(repo, PullMode::FastForward, cx);
    }))
    .item(item(t!("app.pull.merge"), |repo, _, cx| {
        commands::pull(repo, PullMode::Merge, cx)
    }))
    .item(item(t!("app.pull.rebase"), |repo, _, cx| {
        commands::pull(repo, PullMode::Rebase, cx)
    }))
    .separator()
    .item(item(t!("app.command.push"), commands::push))
    .item(item(t!("app.tag.push"), commands::push_tags))
    .item(item(t!("app.force_push.menu"), commands::force_push).danger())
}

/// `center` holds simple mode's three pages.
pub fn toolbar(
    repo: &Entity<RepoState>,
    center: Option<AnyElement>,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let simple = settings(cx).simple;
    let state = repo.read(cx);
    let busy = state.is_busy();
    let entries = state.journal.value.clone().unwrap_or_default();
    let next = next_undo(entries.iter());
    let can_undo = next.is_some_and(|entry| entry.undoable);
    let undo_label = next.map_or_else(
        || t!("app.common.undo"),
        |entry| {
            let name = entry_name(entry, cx);
            if !entry.undoable {
                t!("app.undo.unavailable", name = name)
            } else if sent_since(&entries, &entry.id) {
                t!("app.undo.named_local", name = name)
            } else {
                t!("app.undo.named", name = name)
            }
        },
    );
    let can_redo = next_redo(entries.iter()).is_some();
    let label = sync_label(state, simple);
    let has_changes = state.change_count() > 0;
    let (branch_repo, sync_repo) = (repo.clone(), repo.clone());
    let (undo_repo, redo_repo) = (repo.clone(), repo.clone());
    let sync = Button::new("sync")
        .small()
        .icon(Icon::new(IconName::ArrowDownUp))
        .label(label)
        .loading(busy)
        .tooltip(t!("app.sync.tooltip"))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(Sync), cx));
    h_flex()
        .id("toolbar")
        .h_11()
        .flex_none()
        .px_3()
        .gap_2()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            Button::new("branch")
                .small()
                .icon(Icon::new(IconName::GitBranch))
                .label(head_label(state))
                .dropdown_caret(true)
                .max_w(rems(18.))
                .dropdown_menu(move |menu, _, cx| branch_menu(menu, &branch_repo, simple, cx)),
        )
        .map(|this| {
            if simple {
                this.child(sync)
            } else {
                this.child(
                    DropdownButton::new("sync-group")
                        .small()
                        .button(sync)
                        .dropdown_menu(move |menu, _, _| sync_menu(menu, &sync_repo)),
                )
            }
        })
        .child(h_flex().flex_1().min_w_0().justify_center().children(center))
        .when(!simple, |this| {
            this.child(
                common::icon_button("stash", IconName::Archive, t!("app.command.stash"))
                    .disabled(!has_changes)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(StashChanges), cx)),
            )
        })
        .child(
            common::icon_button("undo", IconName::Undo2, undo_label)
                .disabled(!can_undo)
                .on_click(move |_, window, cx| commands::undo(&undo_repo, window, cx)),
        )
        .child(
            common::icon_button("redo", IconName::Redo2, t!("app.common.redo"))
                .disabled(!can_redo)
                .on_click(move |_, _, cx| commands::redo(&redo_repo, cx)),
        )
}

/// Explains an unfinished merge, rebase and so on, and how to get out of it.
pub fn ongoing_banner(repo: &Entity<RepoState>, cx: &App) -> Option<AnyElement> {
    let status = repo.read(cx).status()?;
    let ongoing = status.ongoing?;
    let conflicts = status.conflicts.len();
    let simple = settings(cx).simple;
    let title = match ongoing {
        _ if simple => t!("app.ongoing.simple"),
        Ongoing::Merge => t!("app.ongoing.merge"),
        Ongoing::Rebase => t!("app.ongoing.rebase"),
        Ongoing::CherryPick => t!("app.ongoing.cherry_pick"),
        Ongoing::Revert => t!("app.ongoing.revert"),
        Ongoing::Bisect => t!("app.ongoing.bisect"),
    };
    let detail = match conflicts {
        0 => t!("app.ongoing.resolved"),
        count => t!("app.ongoing.conflicts", count = count),
    };
    let can_skip = matches!(ongoing, Ongoing::Rebase | Ongoing::CherryPick | Ongoing::Revert);
    let (go, skip, abort) = (repo.clone(), repo.clone(), repo.clone());
    Some(
        h_flex()
            .id("ongoing")
            .test_support()
            .test_support()
            .role(gpui_kit::Role::Status)
            .flex_none()
            .px_3()
            .py_2()
            .gap_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().warning.opacity(0.12))
            .text_sm()
            .child(Icon::new(IconName::GitMerge).text_color(cx.theme().warning))
            .child(div().flex_1().min_w_0().child(format!("{title} {detail}")))
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .when(ongoing != Ongoing::Bisect, |this| {
                        this.child(
                            Button::new("ongoing-continue")
                                .small()
                                .primary()
                                .label(t!("app.ongoing.continue"))
                                .disabled(conflicts > 0)
                                .on_click(move |_, _, cx| commands::continue_ongoing(&go, cx)),
                        )
                    })
                    .when(can_skip && !simple, |this| {
                        this.child(
                            Button::new("ongoing-skip")
                                .small()
                                .label(t!("app.ongoing.skip"))
                                .on_click(move |_, _, cx| commands::skip_ongoing(&skip, cx)),
                        )
                    })
                    .child(
                        Button::new("ongoing-abort")
                            .small()
                            .label(t!("app.ongoing.abort"))
                            .on_click(move |_, _, cx| commands::abort_ongoing(&abort, cx)),
                    ),
            )
            .into_any_element(),
    )
}

/// Operation names are journal actions, except for a few combined commands of the UI.
pub fn op_name(name: &str, cx: &App) -> String {
    if name.starts_with("app.") {
        translate(name, &[])
    } else {
        format::action(name, cx)
    }
}

pub fn status_bar(repo: &Entity<RepoState>, cx: &App) -> impl IntoElement + use<> {
    let state = repo.read(cx);
    let theme = cx.theme();
    let running = state
        .running
        .iter()
        .find(|running| running.op.long)
        .map(|running| {
            let progress = running.progress.clone();
            let percent = progress.as_ref().and_then(|progress| progress.percent);
            let stage = progress.map(|progress| progress.stage).unwrap_or_default();
            (op_name(running.op.name, cx), stage, percent)
        });
    let entries = state.journal.value.clone();
    let latest = entries.as_ref().and_then(|entries| entries.first().cloned());
    // The newest operation is already shown on the left
    let agent = entries.as_ref().and_then(|entries| {
        entries
            .iter()
            .find(|entry| entry.actor == gitxium_core::model::Actor::Agent)
            .filter(|entry| latest.as_ref().is_none_or(|latest| latest.id != entry.id))
            .cloned()
    });
    let cancel_repo = repo.clone();
    h_flex()
        .id("status-bar")
        .h_6()
        .flex_none()
        .px_3()
        .gap_4()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .text_xs()
        .text_color(theme.muted_foreground)
        .when_some(running, |this, (name, stage, percent)| {
            this.child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .child(Spinner::new().xsmall())
                    .child(div().flex_none().child(name.clone()))
                    .child(div().min_w_0().truncate().child(stage))
                    .when_some(percent, |this, percent| {
                        this.child(
                            div().w(rems(7.)).flex_none().child(
                                Progress::new("operation-progress")
                                    .value(f32::from(percent))
                                    .accessibility_label(name),
                            ),
                        )
                        .child(format!("{percent}%"))
                    })
                    .child(
                        Button::new("cancel-operation")
                            .xsmall()
                            .ghost()
                            .label(t!("app.common.cancel"))
                            .on_click(move |_, _, cx| cancel_repo.read(cx).cancel_running()),
                    ),
            )
        })
        .when_some(latest, |this, entry| {
            let undoable = next_undo(entries.iter().flat_map(|entries| entries.iter()))
                .is_some_and(|next| next.undoable && next.id == entry.id);
            let text = format!(
                "{} · {} · {}",
                journal::actor_name(entry.actor),
                format::action(&entry.action, cx),
                format::relative(entry.time)
            );
            this.child(
                h_flex()
                    .min_w_0()
                    .gap_2()
                    .child(div().min_w_0().truncate().child(text))
                    .when(undoable, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_color(theme.primary)
                                .child(t!("app.status.undoable")),
                        )
                    }),
            )
        })
        .child(div().flex_1())
        .when_some(agent, |this, entry| {
            let text: SharedString = t!(
                "app.status.agent",
                action = format::action(&entry.action, cx),
                time = format::relative(entry.time)
            )
            .into();
            this.child(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(Icon::new(IconName::Bot).xsmall())
                    .child(div().min_w_0().truncate().child(text)),
            )
        })
}
