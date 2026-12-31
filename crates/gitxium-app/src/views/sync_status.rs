//! Where the branch stands towards its remote: the text of the sync button, the status bar and the banner for an
//! upload nobody knows the result of. All of it is derived from the repository, so it is still there after a restart.

use gitxium_core::sync::SyncState;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
    },
    div,
};

use crate::{commands, format, icons::IconName, state::RepoState};

/// What the sync button would do, in plain words.
pub fn button_label(state: &RepoState, simple: bool) -> String {
    if state.is_busy() {
        return t!("app.sync.running");
    }
    let Some(plan) = &state.sync.value else {
        return t!("app.command.sync");
    };
    if plan.has_pending() {
        return t!("app.sync.verify");
    }
    let target = plan.target.clone().unwrap_or_default();
    if plan.rewritten.is_some() {
        return t!("branch_sync.rewritten.button", name = target);
    }
    let (ahead, behind) = (plan.outgoing.count, plan.incoming.count);
    match plan.state {
        SyncState::Unborn | SyncState::Detached => t!("app.command.sync"),
        SyncState::NoRemote => t!("app.sync.connect"),
        SyncState::ChooseRemote => t!("app.sync.publish"),
        SyncState::Unpublished => t!("app.sync.publish_to", name = target),
        SyncState::SameName => t!("app.sync.link_to", name = target),
        SyncState::UpstreamGone => t!("app.sync.gone", name = target),
        SyncState::UpToDate if simple => t!("app.sync.up_to_date"),
        SyncState::UpToDate => t!("app.command.sync"),
        SyncState::Ahead => t!("app.sync.ahead", count = ahead, name = target),
        SyncState::Behind => t!("app.sync.behind", count = behind),
        SyncState::Diverged if simple => t!("app.sync.diverged", ahead = ahead, behind = behind),
        SyncState::Diverged => format!("{} ↑{ahead} ↓{behind}", t!("app.command.sync")),
    }
}

/// What is downloaded or saved but not yet where it belongs, and how old that knowledge is.
pub fn status(state: &RepoState) -> Option<String> {
    let plan = state.sync.value.as_ref()?;
    let remote = plan.remote.as_ref()?;
    let mut parts = vec![];
    if let Some(rewritten) = &plan.rewritten {
        // The other commits here are not the user's, so they do not count as something to upload
        parts.push(t!("branch_sync.rewritten.status", count = rewritten.own.count));
    } else if matches!(plan.state, SyncState::Behind | SyncState::Diverged) {
        parts.push(t!("app.sync.not_integrated", count = plan.incoming.count));
    }
    if plan.rewritten.is_none() && matches!(plan.state, SyncState::Ahead | SyncState::Diverged) {
        parts.push(t!("app.sync.not_uploaded", count = plan.outgoing.count));
    }
    parts.push(match plan.checked_at {
        Some(time) => t!("app.sync.checked", name = remote, time = format::relative(time)),
        None => t!("app.sync.never_checked", name = remote),
    });
    Some(parts.join(" · "))
}

/// Stays until the remote was asked, however often GitXium is restarted.
pub fn banner(repo: &Entity<RepoState>, cx: &App) -> Option<AnyElement> {
    let state = repo.read(cx);
    let pending = state.sync.value.as_ref()?.pending.first()?;
    // While one is being sent it is written down as well, which is no reason for alarm
    if state.is_busy() {
        return None;
    }
    let text = t!(
        "app.sync.unknown",
        name = pending.remote,
        time = format::relative(pending.time)
    );
    let repo = repo.clone();
    Some(
        h_flex()
            .id("push-unknown")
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
            .child(Icon::new(IconName::ArrowDownUp).text_color(cx.theme().warning))
            .child(div().flex_1().min_w_0().child(text))
            .child(
                Button::new("push-verify")
                    .small()
                    .primary()
                    .label(t!("app.sync.verify"))
                    .disabled(state.is_busy())
                    .on_click(move |_, window, cx| commands::verify_pushes(&repo, window, cx)),
            )
            .into_any_element(),
    )
}
