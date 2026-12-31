//! Toolbar, the banner for unfinished operations, and the status bar.

use gitxium_core::{
    journal::next_undo,
    model::{Ongoing, RefKind},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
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

use super::{common, journal, sync_status, wash::soft};
use crate::{
    actions::{
        perform, plain_item,
        registry::{self, Command},
        scene::Scene,
        target::{Object, Target},
    },
    format,
    icons::IconName,
    settings::settings,
    state::RepoState,
};

/// More branches than this are reached through the command palette, which can search.
const MAX_MENU_BRANCHES: usize = 20;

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
        let target = Target::new(repo, Object::of_ref(&info));
        menu = menu.item(
            PopupMenuItem::new(info.name.clone())
                .checked(info.is_head)
                .on_click(move |_, window, cx| {
                    perform(&registry::SWITCH, Some(target.clone()), window, cx);
                }),
        );
    }
    if hidden > 0 {
        menu = menu.label(t!("app.branch.more", count = hidden));
    }
    menu.separator()
        .item(plain_item(&registry::CREATE_BRANCH, repo, cx).icon(Icon::new(IconName::Plus)))
}

fn sync_menu(menu: PopupMenu, repo: &Entity<RepoState>, cx: &App) -> PopupMenu {
    let add = |menu: PopupMenu, commands: &[&'static Command]| {
        commands
            .iter()
            .fold(menu, |menu, command| menu.item(plain_item(command, repo, cx)))
    };
    let menu = add(menu, &[&registry::FETCH])
        .label(t!("app.remote.prune_note"))
        .separator();
    let menu = add(
        menu,
        &[
            &registry::PULL_FAST_FORWARD,
            &registry::PULL,
            &registry::PULL_REBASE,
        ],
    )
    .separator();
    add(
        menu,
        &[&registry::PUSH, &registry::PUSH_TAGS, &registry::FORCE_PUSH],
    )
}

/// Shows and hides the terminal below the page. Its menu has the other ways to one.
fn terminal_button(repo: &Entity<RepoState>, cx: &App) -> impl IntoElement + use<> {
    let state = repo.read(cx);
    let terminals = state.terminals.read(cx);
    let is_shown = terminals.is_visible();
    let is_running = !terminals.tabs().is_empty();
    let (terminals, menu_repo) = (state.terminals.clone(), repo.clone());
    let button = Button::new("terminal")
        .small()
        .icon(
            Icon::new(IconName::SquareTerminal).when(is_running && !is_shown, |icon| {
                // Something goes on out of sight
                icon.text_color(cx.theme().success)
            }),
        )
        .label(registry::TOGGLE_TERMINAL.label())
        .selected(is_shown)
        .tooltip_with_action(
            if is_shown {
                t!("desktop.terminal.hide")
            } else {
                t!("desktop.terminal.show")
            },
            &*registry::TOGGLE_TERMINAL.action(),
            None,
        )
        .on_click(move |_, window, cx| {
            // The key gives a terminal in view the keyboard first; a button that is pressed in is to be let go
            if is_shown {
                terminals.update(cx, |terminals, cx| terminals.hide(cx));
            } else {
                perform(&registry::TOGGLE_TERMINAL, None, window, cx);
            }
        });
    DropdownButton::new("terminal-group")
        .small()
        .button(button)
        .dropdown_menu(move |menu, _, cx| {
            [
                &registry::FILL_TERMINAL,
                &registry::NEW_TERMINAL,
                &registry::SPLIT_TERMINAL_RIGHT,
                &registry::SPLIT_TERMINAL_DOWN,
            ]
            .into_iter()
            .fold(menu, |menu, command| {
                menu.item(plain_item(command, &menu_repo, cx))
            })
            .separator()
            .item(plain_item(&registry::OPEN_TERMINAL, &menu_repo, cx))
        })
}

/// `center` holds simple mode's three pages.
pub fn toolbar(
    repo: &Entity<RepoState>,
    leading: Option<AnyElement>,
    center: Option<AnyElement>,
    window: &Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let simple = settings(cx).simple;
    let state = repo.read(cx);
    let busy = state.is_busy();
    let scene = Scene::of(Some(state), cx);
    let undo_label = scene.undo_label().unwrap_or_else(|| t!("app.common.undo"));
    let can_undo = registry::UNDO.check(&scene, None).is_ok();
    let can_redo = registry::REDO.check(&scene, None).is_ok();
    let label = sync_status::button_label(state, simple);
    let has_changes = state.change_count() > 0;
    let (branch_repo, sync_repo) = (repo.clone(), repo.clone());
    let sync = Button::new("sync")
        .small()
        .icon(Icon::new(IconName::ArrowDownUp))
        .label(label)
        .loading(busy)
        .tooltip(t!("app.sync.tooltip"))
        .on_click(|_, window, cx| perform(&registry::SYNC, None, window, cx));
    // The pages of simple mode need room beside it
    let (least, share) = if simple { (12., 0.25) } else { (18., 0.33) };
    h_flex()
        .id("toolbar")
        .h_11()
        .flex_none()
        .px_3()
        .gap_2()
        .children(leading)
        .child(
            Button::new("branch")
                .small()
                .icon(Icon::new(IconName::GitBranch))
                .label(match state.switching_to() {
                    Some(name) => t!("app.branch.switching", name = name),
                    None => head_label(state),
                })
                .loading(state.switching_to().is_some())
                .dropdown_caret(true)
                .max_w(common::name_limit(rems(least), share, window))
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
                        .dropdown_menu(move |menu, _, cx| sync_menu(menu, &sync_repo, cx)),
                )
            }
        })
        .child(
            h_flex()
                .id("toolbar-center")
                .test_support()
                .flex_1()
                .min_w_0()
                .justify_center()
                .children(center),
        )
        .child(terminal_button(repo, cx))
        .when(!simple, |this| {
            this.child(soft(
                common::icon_button("stash", IconName::Archive, t!("app.command.stash"))
                    .disabled(!has_changes)
                    .on_click(|_, window, cx| perform(&registry::STASH, None, window, cx)),
                has_changes,
            ))
        })
        .child(soft(
            common::icon_button("undo", IconName::Undo2, undo_label)
                .disabled(!can_undo)
                .on_click(|_, window, cx| perform(&registry::UNDO, None, window, cx)),
            can_undo,
        ))
        .child(soft(
            common::icon_button("redo", IconName::Redo2, t!("app.common.redo"))
                .disabled(!can_redo)
                .on_click(|_, window, cx| perform(&registry::REDO, None, window, cx)),
            can_redo,
        ))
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
            .mx_2()
            .mb_2()
            .rounded(cx.theme().radius_lg)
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
                                .on_click(|_, window, cx| perform(&registry::CONTINUE, None, window, cx)),
                        )
                    })
                    .when(can_skip && !simple, |this| {
                        this.child(
                            Button::new("ongoing-skip")
                                .small()
                                .label(t!("app.ongoing.skip"))
                                .on_click(|_, window, cx| perform(&registry::SKIP, None, window, cx)),
                        )
                    })
                    .child(
                        Button::new("ongoing-abort")
                            .small()
                            .label(t!("app.ongoing.abort"))
                            .tooltip(t!("app.ongoing.abort_hint"))
                            .on_click(|_, window, cx| perform(&registry::ABORT, None, window, cx)),
                    )
                    // Not another way to abort: it leads to any earlier point, whatever happened since
                    .child(
                        Button::new("ongoing-snapshots")
                            .small()
                            .ghost()
                            .label(t!("app.ongoing.snapshots"))
                            .tooltip(t!("app.ongoing.snapshots_hint"))
                            .on_click(|_, window, cx| perform(&registry::SHOW_JOURNAL, None, window, cx)),
                    ),
            )
            .into_any_element(),
    )
}

pub fn status_bar(repo: &Entity<RepoState>, cx: &App) -> impl IntoElement + use<> {
    let state = repo.read(cx);
    let theme = cx.theme();
    let shown: Vec<_> = state.running.iter().filter(|running| running.shown).collect();
    // A transfer has progress to show and can be cancelled. Otherwise the first one is what the others wait for
    let leading = shown.iter().find(|running| running.op.long).or(shown.first());
    let waiting = shown.len().saturating_sub(1);
    let running = leading.map(|running| {
        let progress = running.progress.clone();
        let percent = progress.as_ref().and_then(|progress| progress.percent);
        let stage = progress.map(|progress| progress.stage).unwrap_or_default();
        let name = format::operation(&running.op, cx);
        (name, stage, percent, running.op.long)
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
        .text_xs()
        .text_color(theme.muted_foreground)
        .when_some(running, |this, (name, stage, percent, long)| {
            this.child(
                h_flex()
                    .id("running-operation")
                    .test_support()
                    .role(gpui_kit::Role::Status)
                    .aria_label(name.clone())
                    .gap_2()
                    .min_w_0()
                    .child(Spinner::new().xsmall())
                    .child(div().min_w_0().max_w(rems(24.)).truncate().child(name.clone()))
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
                    .when(waiting > 0, |this| {
                        this.child(div().flex_none().child(t!("app.status.waiting", count = waiting)))
                    })
                    .when(long, |this| {
                        this.child(
                            Button::new("cancel-operation")
                                .xsmall()
                                .ghost()
                                .label(t!("app.common.cancel"))
                                .on_click(move |_, _, cx| cancel_repo.read(cx).cancel_running()),
                        )
                    }),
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
        .when_some(sync_status::status(state), |this, text| {
            this.child(
                div()
                    .id("sync-state")
                    .test_support()
                    .aria_label(text.clone())
                    .min_w_0()
                    .truncate()
                    .child(text),
            )
        })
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
        .child(
            Button::new("trouble-open")
                .xsmall()
                .ghost()
                .flex_none()
                .label(t!("trouble.title"))
                .tooltip(t!("trouble.hint"))
                .on_click(|_, window, cx| perform(&registry::TROUBLE, None, window, cx)),
        )
}
