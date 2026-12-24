//! Whether the signature of the shown commit holds. Checking starts `gpg` or `ssh-keygen`, so it never blocks the view.

use gitxium_core::signing::{SignatureCheck, SignatureStatus};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window,
    component::{ActiveTheme as _, Icon, Sizable as _, h_flex, tooltip::Tooltip},
    div,
};

use crate::{icons::IconName, state::RepoState};

pub struct SignatureView {
    repo: Entity<RepoState>,
    commit: Option<String>,
    check: Option<SignatureCheck>,
    checking: Task<()>,
}

impl SignatureView {
    pub fn new(repo: Entity<RepoState>, _: &mut Context<Self>) -> Self {
        Self {
            repo,
            commit: None,
            check: None,
            checking: Task::ready(()),
        }
    }

    pub fn show(&mut self, commit: &str, cx: &mut Context<Self>) {
        if self.commit.as_deref() == Some(commit) {
            return;
        }
        self.commit = Some(commit.to_owned());
        self.check = None;
        let (repo, commit) = (self.repo.read(cx).repo.clone(), commit.to_owned());
        // Replacing the task drops the answer for the commit before
        self.checking = cx.spawn(async move |this, cx| {
            // Moving through the list quickly must not start a program for every commit
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            let check = cx.background_spawn(async move { repo.signature(&commit) }).await;
            let _ = this.update(cx, |this, cx| {
                this.check = check.ok().flatten();
                cx.notify();
            });
        });
        cx.notify();
    }
}

fn describe(status: SignatureStatus, cx: &App) -> (String, IconName, Hsla) {
    let theme = cx.theme();
    match status {
        SignatureStatus::Good => (t!("commit.signature_good"), IconName::Check, theme.success),
        SignatureStatus::Untrusted => (
            t!("commit.signature_untrusted"),
            IconName::Check,
            theme.muted_foreground,
        ),
        SignatureStatus::Bad => (t!("commit.signature_bad"), IconName::TriangleAlert, theme.danger),
        SignatureStatus::Expired => (
            t!("commit.signature_expired"),
            IconName::TriangleAlert,
            theme.warning,
        ),
        SignatureStatus::Revoked => (
            t!("commit.signature_revoked"),
            IconName::TriangleAlert,
            theme.danger,
        ),
        SignatureStatus::Unverifiable => (
            t!("commit.signature_unknown"),
            IconName::CircleAlert,
            theme.muted_foreground,
        ),
    }
}

impl Render for SignatureView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(check) = &self.check else {
            return div().into_any_element();
        };
        let (text, icon, color) = describe(check.status, cx);
        let details = [
            Some(t!("commit.signature_format", name = check.format)),
            check.signer.clone(),
            check.key.clone(),
        ];
        let details = details.into_iter().flatten().collect::<Vec<_>>().join("\n");
        h_flex()
            .id("signature")
            .test_support()
            .role(gpui_kit::Role::Status)
            .aria_label(text.clone())
            .gap_1()
            .text_xs()
            .text_color(color)
            .child(Icon::new(icon).xsmall())
            .child(text)
            .tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx))
            .into_any_element()
    }
}
