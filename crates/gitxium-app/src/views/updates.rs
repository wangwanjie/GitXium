//! The dialog and the notices about newer versions of GitXium. The work is done in `crate::updates`.

use gitxium_core::{ErrorCode, GitError, update::Release};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        progress::Progress,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    closing::{self, What},
    format,
    updates::{Stage, Updater, updater},
    windows,
};

const PAGE: &str = "https://github.com/wangwanjie/GitXium/releases/latest";

pub struct UpdateView {
    updater: Entity<Updater>,
}

/// Opens the dialog and looks for a newer version, unless one is on its way already.
pub fn open(window: &mut Window, cx: &mut App) {
    let updater = updater(cx);
    let view = cx.new(|cx: &mut Context<UpdateView>| {
        cx.observe(&updater, |_, _, cx| cx.notify()).detach();
        UpdateView {
            updater: updater.clone(),
        }
    });
    updater.update(cx, |updater, cx| {
        updater.dialog = Some(view.downgrade());
        updater.check(cx);
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(28.).to_pixels(window.rem_size()))
            .title(t!("update.title"))
            .child(view.clone())
    });
}

/// Tells about an update in the front window, with the next step one click away.
pub fn notify(stage: &Stage, cx: &mut App) {
    let front = cx.active_window().map(|window| window.window_id());
    let front = front.or_else(|| windows::all(cx).last().map(windows::OpenWindow::id));
    let Some(front) = front else {
        return;
    };
    let text = describe(stage);
    let (ready, failed) = (
        matches!(stage, Stage::Ready(..)),
        matches!(stage, Stage::Failed(..)),
    );
    windows::later(front, cx, move |_, window, cx| {
        struct NewVersion;
        let notice = if failed {
            Notification::error(text)
        } else {
            Notification::info(text)
        };
        let notice = notice.id::<NewVersion>().autohide(false).action(move |_, _, cx| {
            let button = if ready {
                Button::new("notice-update").label(t!("update.restart_and_install"))
            } else {
                Button::new("notice-update").label(t!("update.view"))
            };
            button.small().on_click(cx.listener(move |notice, _, window, cx| {
                notice.dismiss(window, cx);
                if ready {
                    closing::request(What::Update, cx);
                } else {
                    window.defer(cx, open);
                }
            }))
        });
        window.push_notification(notice, cx);
    });
}

fn describe(stage: &Stage) -> String {
    match stage {
        Stage::Idle => t!("update.idle"),
        Stage::Checking => t!("update.checking"),
        Stage::Current => t!("update.current"),
        Stage::Available(release) => t!("update.available", version = release.version),
        Stage::Downloading(release) => t!("update.downloading", version = release.version),
        Stage::Ready(release, _) => t!("update.ready", version = release.version),
        Stage::Installing(release) => t!("update.installing", version = release.version),
        Stage::Installed(release, _) => t!("update.installed", version = release.version),
        Stage::Failed(error, _) => explain(error),
    }
}

/// The general texts for errors speak of Git, which has no part in this.
fn explain(error: &GitError) -> String {
    match error.code {
        ErrorCode::Network => format!("{} {}", format::error_title(error), format::error_hint(error)),
        ErrorCode::NotFound => t!("update.error.no_information"),
        ErrorCode::InvalidArgument => t!("update.error.untrusted"),
        ErrorCode::NotPermitted => t!("update.error.not_permitted"),
        ErrorCode::Cancelled => t!("update.error.declined"),
        _ => t!("update.error.failed"),
    }
}

impl UpdateView {
    fn buttons(&self, stage: &Stage, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let check = |id: &'static str, label: String| {
            let updater = self.updater.clone();
            Button::new(id)
                .label(label)
                .on_click(move |_, _, cx| updater.update(cx, |updater, cx| updater.check(cx)))
        };
        let page = |release: Option<&Release>| {
            let page = release.map_or_else(|| PAGE.to_owned(), |release| release.page.clone());
            Button::new("update-page")
                .label(t!("update.open_page"))
                .on_click(move |_, _, cx| cx.open_url(&page))
        };
        let close_and = |id: &'static str, label: String, what: What| {
            Button::new(id)
                .primary()
                .label(label)
                .on_click(cx.listener(move |_, _, _, cx| closing::request(what.clone(), cx)))
        };
        let buttons = match stage {
            Stage::Checking | Stage::Installing(_) => Vec::new(),
            Stage::Idle | Stage::Current => vec![check("update-check", t!("update.check"))],
            Stage::Available(release) if release.package.is_none() => vec![page(Some(release)).primary()],
            Stage::Available(_) => {
                let updater = self.updater.clone();
                vec![
                    Button::new("update-download")
                        .primary()
                        .label(t!("update.download"))
                        .on_click(move |_, _, cx| updater.update(cx, |updater, cx| updater.download(cx))),
                ]
            }
            Stage::Downloading(_) => {
                let updater = self.updater.clone();
                vec![
                    Button::new("update-stop")
                        .label(t!("app.common.cancel"))
                        .on_click(move |_, _, cx| updater.update(cx, |updater, _| updater.stop())),
                ]
            }
            Stage::Ready(..) => vec![close_and(
                "update-install",
                t!("update.restart_and_install"),
                What::Update,
            )],
            Stage::Installed(_, path) => vec![close_and(
                "update-restart",
                t!("update.restart"),
                What::Restart(Some(path.clone())),
            )],
            Stage::Failed(_, release) => vec![
                page(release.as_ref()),
                check("update-check", t!("update.retry")).primary(),
            ],
        };
        buttons.into_iter().map(IntoElement::into_any_element).collect()
    }
}

impl Render for UpdateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (stage, progress) = {
            let updater = self.updater.read(cx);
            (updater.stage.clone(), updater.progress())
        };
        let muted = cx.theme().muted_foreground;
        let text = SharedString::from(describe(&stage));
        let manual = matches!(&stage, Stage::Available(release) if release.package.is_none());
        let details = match &stage {
            Stage::Failed(error, _) => Some(error.message.clone()),
            _ if manual => Some(t!("update.manual")),
            _ => None,
        };
        let news = stage.release().map(|release| release.page.clone());
        let buttons = self.buttons(&stage, cx);
        v_flex()
            .id("updates")
            .test_support()
            .gap_3()
            .text_sm()
            .child(
                div()
                    .text_color(muted)
                    .child(t!("app.about.version", version = env!("CARGO_PKG_VERSION"))),
            )
            .child(
                div()
                    .id("update-state")
                    .test_support()
                    .aria_label(text.clone())
                    .child(text.clone()),
            )
            .when(matches!(stage, Stage::Downloading(_)), |this| {
                this.child(
                    Progress::new("update-progress")
                        .value(progress * 100.)
                        .accessibility_label(text),
                )
            })
            .children(details.map(|details| div().text_xs().text_color(muted).child(details)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when_some(news, |this, page| {
                        this.child(
                            Button::new("update-news")
                                .ghost()
                                .label(t!("update.whats_new"))
                                .on_click(move |_, _, cx| cx.open_url(&page)),
                        )
                    })
                    .children(buttons),
            )
    }
}
