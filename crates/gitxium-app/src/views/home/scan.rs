//! Adding all repositories below a folder: search, let the user choose, put them into a group.

use std::{path::PathBuf, rc::Rc};

use gitxium_core::{
    ErrorCode,
    projects::{Found, SCAN_DEPTH, scan},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{Home, home_relative};
use crate::{
    commands::{arrange, folder_name, pick_folder},
    dialogs,
    settings::settings,
};

struct Results {
    found: Vec<(PathBuf, bool)>,
    /// Already arranged, so they are only counted.
    known: usize,
    incomplete: bool,
    group: Entity<InputState>,
}

impl Home {
    pub fn scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            if let Some(folder) = pick_folder(t!("desktop.home.scan_choose"), cx).await {
                let _ = this.update_in(cx, |this, window, cx| this.scan_below(folder, window, cx));
            }
        })
        .detach();
    }

    pub fn scan_below(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        struct Scanning;
        window.push_notification(
            gpui_kit::component::notification::Notification::info(t!("desktop.home.scanning"))
                .id::<Scanning>()
                .autohide(false),
            cx,
        );
        let name = folder_name(&folder);
        let work = cx.background_spawn(async move { scan(&folder, SCAN_DEPTH, &Cancel::new()) });
        cx.spawn_in(window, async move |_, cx| {
            let found = work.await;
            let _ = cx.update(|window, cx| {
                window.remove_notification::<Scanning>(cx);
                match found {
                    Ok(found) => show(found, &name, window, cx),
                    Err(error) if error.code == ErrorCode::Cancelled => {}
                    Err(error) => dialogs::show_error(error, window, cx),
                }
            });
        })
        .detach();
    }
}

fn show(found: Found, name: &str, window: &mut Window, cx: &mut gpui_kit::App) {
    let library = &settings(cx).desktop.library;
    let total = found.repositories.len();
    let fresh: Vec<(PathBuf, bool)> = found
        .repositories
        .into_iter()
        .filter(|path| library.find(path).is_none_or(|entry| entry.group.is_none()))
        .map(|path| (path, true))
        .collect();
    if fresh.is_empty() {
        let text = if total == 0 {
            t!("desktop.home.scan_none")
        } else {
            t!("desktop.home.scan_all_known", count = total)
        };
        window.push_notification(text, cx);
        return;
    }
    let results = cx.new(|cx| {
        let group = cx.new(|cx| InputState::new(window, cx).default_value(name));
        cx.subscribe(&group, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        Results {
            known: total - fresh.len(),
            found: fresh,
            incomplete: found.incomplete,
            group,
        }
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(38.).to_pixels(window.rem_size()))
            .title(t!("desktop.home.scan_title"))
            .child(results.clone())
    });
}

impl Results {
    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.group.read(cx).value().to_string();
        let chosen: Rc<[PathBuf]> = self
            .found
            .iter()
            .filter(|(_, chosen)| *chosen)
            .map(|(path, _)| path.clone())
            .collect();
        window.defer(cx, move |window, cx| {
            window.close_dialog(cx);
            arrange(cx, |library| {
                if let Some(name) = library.add_group(&name) {
                    for path in chosen.iter() {
                        library.place(path, Some(&name), None);
                    }
                }
            });
        });
    }
}

impl Render for Results {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.found.iter().filter(|(_, chosen)| *chosen).count();
        let all = count == self.found.len();
        let has_group = !self.group.read(cx).value().trim().is_empty();
        let quiet = cx.theme().muted_foreground;
        let rows = self.found.iter().enumerate().map(|(ix, (path, chosen))| {
            Checkbox::new(("scan-found", ix))
                .checked(*chosen)
                .label(home_relative(path))
                .on_click(cx.listener(move |this, chosen: &bool, _, cx| {
                    this.found[ix].1 = *chosen;
                    cx.notify();
                }))
        });
        v_flex()
            .id("scan-results")
            .test_support()
            .gap_3()
            .text_sm()
            .child(
                Checkbox::new("scan-all")
                    .checked(all)
                    .label(t!("desktop.home.scan_select_all", count = self.found.len()))
                    .on_click(cx.listener(|this, chosen: &bool, _, cx| {
                        this.found.iter_mut().for_each(|found| found.1 = *chosen);
                        cx.notify();
                    })),
            )
            .child(
                v_flex()
                    .max_h(rems(20.))
                    .gap_2()
                    .overflow_y_scrollbar()
                    .children(rows),
            )
            .when(self.known > 0, |this| {
                let text = t!("desktop.home.scan_known", count = self.known);
                this.child(div().text_color(quiet).child(text))
            })
            .when(self.incomplete, |this| {
                this.child(div().text_color(quiet).child(t!("desktop.home.scan_incomplete")))
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(t!("desktop.home.scan_group"))
                    .child(Input::new(&self.group).aria_label(t!("desktop.home.scan_group"))),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("scan-cancel")
                            .label(t!("app.common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("scan-add")
                            .primary()
                            .label(t!("desktop.home.scan_add", count = count))
                            .disabled(count == 0 || !has_group)
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
    }
}
