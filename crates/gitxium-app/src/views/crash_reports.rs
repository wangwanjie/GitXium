//! Reading the crash reports kept on this computer. Nothing here sends anything anywhere.

use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::diagnostics;
use crate::{
    crash::{self, Report},
    dialogs::git_output,
    format,
    settings::{AppSettings, settings, update_settings},
    windows,
};

/// Reports as read from disk, with the one on show.
struct CrashReports {
    reports: Vec<(Report, SharedString)>,
    shown: usize,
}

/// Tells once about a crash since the last time.
pub fn mention(cx: &mut App) {
    let config = cx.global::<AppSettings>().dir().to_owned();
    let listed = cx.background_spawn(async move { crash::list(&config) });
    cx.spawn(async move |cx| {
        let Some(newest) = listed.await.into_iter().next() else {
            return;
        };
        cx.update(|cx| {
            if settings(cx).desktop.seen_crash.as_ref() >= Some(&newest.name) {
                return;
            }
            let Some(front) = windows::all(cx).last().map(windows::OpenWindow::id) else {
                return;
            };
            update_settings(cx, |settings| settings.desktop.seen_crash = Some(newest.name));
            windows::later(front, cx, |_, window, cx| {
                struct Crashed;
                window.push_notification(
                    Notification::warning(t!("desktop.crash.happened"))
                        .id::<Crashed>()
                        .autohide(false)
                        .action(|_, _, _| {
                            Button::new("show-crash")
                                .small()
                                .label(t!("desktop.crash.view"))
                                .on_click(|_, window, cx| open(window, cx))
                        }),
                    cx,
                );
            });
        });
    })
    .detach();
}

pub fn open(window: &mut Window, cx: &mut App) {
    let config = cx.global::<AppSettings>().dir().to_owned();
    let read = cx.background_spawn(async move {
        crash::list(&config)
            .into_iter()
            .filter_map(|report| {
                let text = std::fs::read_to_string(&report.path).ok()?;
                Some((report, SharedString::from(text)))
            })
            .collect::<Vec<_>>()
    });
    window
        .spawn(cx, async move |cx| {
            let reports = read.await;
            let _ = cx.update(|window, cx| {
                let view = cx.new(|_| CrashReports { reports, shown: 0 });
                window.open_dialog(cx, move |dialog, window, _| {
                    dialog
                        .entrance(crate::motion::DIALOG)
                        .w(rems(44.).to_pixels(window.rem_size()))
                        .title(t!("desktop.crash.title"))
                        .child(view.clone())
                });
            });
        })
        .detach();
}

impl CrashReports {
    fn remove_all(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<_> = self.reports.drain(..).map(|(report, _)| report.path).collect();
        cx.background_spawn(async move {
            for path in paths {
                let _ = std::fs::remove_file(path);
            }
        })
        .detach();
        self.shown = 0;
        cx.notify();
    }
}

impl Render for CrashReports {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let note = div()
            .text_color(cx.theme().muted_foreground)
            .child(t!("desktop.crash.note"));
        let base = v_flex()
            .id("crash-reports")
            .test_support()
            .gap_3()
            .text_sm()
            .child(note);
        let Some((report, text)) = self.reports.get(self.shown).cloned() else {
            return base.child(t!("desktop.crash.none"));
        };
        let folder = report.path.clone();
        let copied = text.clone();
        base.when(self.reports.len() > 1, |this| {
            this.child(
                h_flex()
                    .gap_1()
                    .max_h(rems(6.))
                    .flex_wrap()
                    .overflow_y_scrollbar()
                    .children(self.reports.iter().enumerate().map(|(ix, (report, _))| {
                        let button = Button::new(("crash", ix))
                            .xsmall()
                            .label(format::date_time(report.time()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.shown = ix;
                                cx.notify();
                            }));
                        if ix == self.shown {
                            button.primary()
                        } else {
                            button
                        }
                    })),
            )
        })
        .child(
            div()
                .id("crash-text")
                .test_support()
                .aria_label(text.clone())
                .child(git_output(text, cx)),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("crash-remove")
                        .label(t!("desktop.crash.remove"))
                        .on_click(cx.listener(|this, _, _, cx| this.remove_all(cx))),
                )
                .child(
                    Button::new("crash-diagnostics")
                        .label(t!("desktop.diagnostics.command"))
                        .on_click(|_, window, cx| diagnostics::open(window, cx)),
                )
                .child(
                    Button::new("crash-folder")
                        .label(t!("desktop.crash.folder"))
                        .on_click(move |_, _, cx| cx.reveal_path(&folder)),
                )
                .child(
                    Button::new("crash-copy")
                        .primary()
                        .label(t!("app.common.copy"))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                        }),
                ),
        )
    }
}
