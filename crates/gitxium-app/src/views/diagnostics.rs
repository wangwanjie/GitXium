//! Shows a diagnostic package as it would be saved. Nothing here sends anything anywhere.

use std::path::PathBuf;

use gitxium_i18n::{t, translate};
use gpui_kit::{
    App, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        v_flex,
    },
    div, rems,
};

use super::about;
use crate::{
    diagnostics::{self, Part, archive},
    dialogs::output_box,
};

struct Diagnostics {
    /// `None` while it is being put together.
    parts: Option<Vec<(Part, SharedString)>>,
    shown: usize,
}

/// Waits until the window is free, since the package also tells about what it shows.
pub fn open(window: &mut Window, cx: &mut App) {
    window.defer(cx, |window, cx| {
        let work = diagnostics::collect(window, cx);
        let view = cx.new(|cx: &mut Context<Diagnostics>| {
            cx.spawn(async move |this, cx| {
                let parts = work.await;
                let _ = this.update(cx, |this: &mut Diagnostics, cx| {
                    let with_text = |part: Part| {
                        let text = SharedString::from(part.text.clone());
                        (part, text)
                    };
                    this.parts = Some(parts.into_iter().map(with_text).collect());
                    cx.notify();
                });
            })
            .detach();
            Diagnostics {
                parts: None,
                shown: 0,
            }
        });
        window.open_dialog(cx, move |dialog, window, _| {
            dialog
                .entrance(crate::motion::DIALOG)
                .w(rems(44.).to_pixels(window.rem_size()))
                .title(t!("desktop.diagnostics.title"))
                .child(view.clone())
        });
    });
}

/// Where people look for what they have just saved.
fn usual_folder() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

impl Diagnostics {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parts) = &self.parts else {
            return;
        };
        let files = parts.iter().map(|(part, _)| (part.file, part.text.as_bytes()));
        let package = archive::zip(files);
        let picked = cx.prompt_for_new_path(&usual_folder(), Some(&diagnostics::file_name()));
        cx.spawn_in(window, async move |_, cx| {
            let result = match picked.await {
                Ok(Ok(Some(mut path))) => {
                    if path.extension().is_none() {
                        path.set_extension("zip");
                    }
                    cx.background_spawn(async move {
                        std::fs::write(&path, package)
                            .map(|()| path)
                            .map_err(|error| t!("desktop.diagnostics.not_saved", reason = error))
                    })
                    .await
                }
                Ok(Err(_)) => Err(t!("app.file.no_picker")),
                _ => return,
            };
            let _ = cx.update(|window, cx| match result {
                Ok(path) => {
                    // Notices are behind the dialog, which has done its work
                    window.close_dialog(cx);
                    window.push_notification(saved(path), cx);
                }
                Err(reason) => window.push_notification(Notification::error(reason), cx),
            });
        })
        .detach();
    }
}

fn saved(path: PathBuf) -> Notification {
    struct Saved;
    Notification::success(t!("desktop.diagnostics.saved"))
        .id::<Saved>()
        .autohide(false)
        .action(move |_, _, _| {
            let path = path.clone();
            Button::new("show-diagnostics")
                .small()
                .label(t!("desktop.crash.folder"))
                .on_click(move |_, _, cx| cx.reveal_path(&path))
        })
}

impl Render for Diagnostics {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let base = v_flex()
            .id("diagnostics")
            .test_support()
            .gap_3()
            .text_sm()
            .child(div().text_color(muted).child(t!("desktop.diagnostics.note")));
        let Some(parts) = &self.parts else {
            return base.child(
                div()
                    .py_6()
                    .text_center()
                    .text_color(muted)
                    .child(t!("desktop.diagnostics.collecting")),
            );
        };
        let text = parts
            .get(self.shown)
            .map(|(_, text)| text.clone())
            .unwrap_or_default();
        let names = h_flex()
            .gap_1()
            .flex_wrap()
            .children(parts.iter().enumerate().map(|(ix, (part, _))| {
                let button = Button::new(SharedString::from(format!("diagnostics:{}", part.id)))
                    .xsmall()
                    .label(translate(&format!("desktop.diagnostics.part.{}", part.id), &[]))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.shown = ix;
                        cx.notify();
                    }));
                if ix == self.shown {
                    button.primary()
                } else {
                    button
                }
            }));
        base.child(names)
            .child(
                // Another part starts at its top instead of where the last one was scrolled to
                div().id(("diagnostics-text", self.shown)).child(
                    div()
                        .id("diagnostics-text")
                        .test_support()
                        .aria_label(text.clone())
                        .child(output_box(text, 26., cx)),
                ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("diagnostics-report")
                            .ghost()
                            .label(t!("app.about.report"))
                            .tooltip(about::REPORT)
                            .on_click(|_, _, cx| crate::hosting::open(about::REPORT, cx)),
                    )
                    .child(
                        Button::new("diagnostics-save")
                            .primary()
                            .label(t!("desktop.diagnostics.save"))
                            .disabled(parts.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}
