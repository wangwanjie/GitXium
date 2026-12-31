//! The one check before a tab, a window or the application is closed. Files are on disk anyway; what counts is work
//! that is still running and what exists nowhere but in a window.

use std::{path::PathBuf, rc::Rc, time::Duration};

use gitxium_i18n::t;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, FocusHandle, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, TestSupportExt as _, WeakEntity, Window, WindowId,
    component::{
        ActiveTheme as _, Disableable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogId,
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{updates, windows};

/// How often the open question looks whether the work has ended.
const LOOK_AGAIN: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    /// Tabs of one window, by their worktrees.
    Tabs(WindowId, Vec<PathBuf>),
    Window(WindowId),
    App,
    /// The application, to install the update that was downloaded.
    Update,
    /// The application, once the update is in place. Starts again from this path; without one the installer does it.
    Restart(Option<PathBuf>),
}

pub type Stop = Rc<dyn Fn(&mut App)>;

/// Something that must not simply disappear.
pub struct Work {
    pub text: String,
    /// Still going on, instead of written and not saved.
    pub running: bool,
    /// Ends it in a safe way, where there is one.
    pub stop: Option<Stop>,
}

impl Work {
    pub fn running(text: String, stop: Option<Stop>) -> Self {
        Self {
            text,
            running: true,
            stop,
        }
    }

    pub fn unsaved(text: String) -> Self {
        Self {
            text,
            running: false,
            stop: None,
        }
    }
}

/// The question that is open, so that pressing the close button again does not ask twice.
#[derive(Default)]
struct Asking(Option<(WindowId, WeakEntity<Closing>)>);

impl Global for Asking {}

/// What the user agreed to lose for an update, by its description. Installing takes a moment, and the same question
/// right after it would only be a nuisance.
#[derive(Default)]
struct Agreed(Vec<String>);

impl Global for Agreed {}

/// Everything that is at stake. No shell may be in use while this runs.
fn at_stake(what: &What, cx: &App) -> Vec<Work> {
    let apart = windows::apart(cx).iter().filter(|window| match what {
        What::Tabs(..) => false,
        What::Window(id) => *id == window.handle.window_id(),
        What::App | What::Update | What::Restart(_) => true,
    });
    let apart = apart.flat_map(|window| (window.at_stake)(cx));
    windows::all(cx)
        .iter()
        .flat_map(|window| {
            let tabs = match what {
                What::Tabs(id, tabs) if *id == window.id() => Some(tabs.as_slice()),
                What::Window(id) if *id == window.id() => None,
                What::App | What::Update | What::Restart(_) => None,
                _ => return Vec::new(),
            };
            let shell = windows::shell_of(window.id(), cx);
            shell.map_or_else(Vec::new, |shell| shell.read(cx).at_stake(tabs, cx))
        })
        .chain(apart)
        .collect()
}

/// Closes at once when nothing is at stake, otherwise asks first.
pub fn request(what: What, cx: &mut App) {
    cx.defer(move |cx| {
        if at_stake(&what, cx).is_empty() {
            carry_out(&what, cx);
        } else {
            ask(what, cx);
        }
    });
}

/// Ends the application after an update was installed. Asks only about what was not part of the question before.
pub fn restart(path: Option<PathBuf>, cx: &mut App) {
    cx.defer(move |cx| {
        let what = What::Restart(path);
        let agreed = std::mem::take(&mut cx.default_global::<Agreed>().0);
        let known = |work: &Work| !work.running && agreed.contains(&work.text);
        if at_stake(&what, cx).iter().all(known) {
            carry_out(&what, cx);
        } else {
            ask(what, cx);
        }
    });
}

/// For the close button of the system, which wants an answer right away. `false` keeps the window for now.
pub fn may_close(id: WindowId, cx: &mut App) -> bool {
    let what = What::Window(id);
    let free = at_stake(&what, cx).is_empty();
    if !free {
        cx.defer(move |cx| ask(what, cx));
    }
    free
}

fn carry_out(what: &What, cx: &mut App) {
    match what {
        What::Tabs(id, keys) => windows::drop_tabs(*id, keys.clone(), cx),
        What::Window(id) => windows::close(*id, cx),
        What::App => cx.quit(),
        What::Update => {
            let agreed = at_stake(what, cx).into_iter().map(|work| work.text);
            let agreed = agreed.collect();
            cx.default_global::<Agreed>().0 = agreed;
            updates::install(cx);
        }
        What::Restart(None) => cx.quit(),
        What::Restart(Some(path)) => {
            cx.set_restart_path(path.clone());
            cx.set_restart_arguments(Vec::new());
            cx.restart();
        }
    }
}

fn handle_of(id: WindowId, cx: &App) -> Option<AnyWindowHandle> {
    let shown = windows::all(cx).iter().map(|window| window.handle);
    let apart = windows::apart(cx).iter().map(|window| window.handle);
    shown.chain(apart).find(|handle| handle.window_id() == id)
}

fn ask(what: What, cx: &mut App) {
    let open = cx.default_global::<Asking>().0.clone();
    let open = open.and_then(|(id, open)| Some((id, open.upgrade()?)));
    if let Some((id, _)) = open.filter(|(_, open)| !open.read(cx).answered) {
        // It may be in a window behind this one, and then nothing would seem to happen
        if let Some(handle) = handle_of(id, cx) {
            let _ = handle.update(cx, |_, window, cx| crate::windows::activate(window, cx));
        }
        return;
    }
    let front = cx.active_window().map(|window| window.window_id());
    let id = match &what {
        What::Tabs(id, _) | What::Window(id) => Some(*id),
        What::App | What::Update | What::Restart(_) => {
            // It is about work, so a window that has some will do when no other is there
            let apart = || windows::apart(cx).first().map(|window| window.handle.window_id());
            let known = front.filter(|id| handle_of(*id, cx).is_some());
            known
                .or_else(|| windows::all(cx).first().map(windows::OpenWindow::id))
                .or_else(apart)
        }
    };
    let Some(handle) = id.and_then(|id| handle_of(id, cx)) else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        crate::windows::activate(window, cx);
        let view = cx.new(|cx| Closing::new(what, window, cx));
        cx.default_global::<Asking>().0 = Some((window.window_handle().window_id(), view.downgrade()));
        let (keep, shown) = (view.read(cx).keep.clone(), view.clone());
        let focus_once = std::cell::Cell::new(true);
        let dialog = window.open_dialog(cx, move |dialog, window, cx| {
            if focus_once.replace(false) {
                keep.focus(window, cx);
            }
            let closing = shown.clone();
            dialog
                .entrance(crate::motion::DIALOG)
                .w(rems(32.).to_pixels(window.rem_size()))
                .title(closing.read(cx).title())
                .on_ok(|_, _, _| false)
                // Anything but the button for it means staying
                .on_close(move |_, _, cx| closing.update(cx, |view, _| view.answered = true))
                .child(shown.clone())
        });
        view.update(cx, |view, _| view.dialog = Some(dialog));
    });
}

struct Closing {
    what: What,
    dialog: Option<DialogId>,
    keep: FocusHandle,
    /// The question was answered; the view only lives on while it fades out.
    answered: bool,
}

impl Closing {
    fn new(what: What, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Work ends in many places and windows, so looking is simpler than being told, and only while this is open
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_AGAIN).await;
                let going_on = this.update_in(cx, |this, window, cx| this.look(window, cx));
                if !matches!(going_on, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        Self {
            what,
            dialog: None,
            keep: cx.focus_handle().tab_stop(true),
            answered: false,
        }
    }

    fn title(&self) -> String {
        match &self.what {
            What::Tabs(_, keys) if keys.len() == 1 => t!("app.closing.tab"),
            What::Tabs(_, keys) => t!("app.closing.tabs", count = keys.len()),
            What::Window(_) => t!("app.closing.window"),
            What::App => t!("app.closing.app"),
            What::Update | What::Restart(_) => t!("update.closing"),
        }
    }

    /// Goes on by itself once nothing is at stake any more. Returns whether there is something to wait for.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.answered {
            return false;
        }
        cx.notify();
        if !at_stake(&self.what, cx).is_empty() {
            return true;
        }
        self.finish(window, cx);
        false
    }

    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
        let what = self.what.clone();
        cx.defer(move |cx| carry_out(&what, cx));
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.answered = true;
        cx.default_global::<Asking>().0 = None;
        if let Some(dialog) = self.dialog.take() {
            window.defer(cx, move |window, cx| window.close_dialog_by_id(dialog, cx));
        }
    }

    /// Drops what is not saved. Work that began in the meantime, for example in another window, still has to end.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !at_stake(&self.what, cx).iter().any(|work| work.running) {
            self.finish(window, cx);
        }
    }
}

fn listed(title: String, work: &[&Work], cx: &App) -> impl IntoElement + use<> {
    let lines: Vec<String> = work.iter().map(|work| work.text.clone()).collect();
    v_flex().gap_1().child(div().font_medium().child(title)).children(
        lines
            .into_iter()
            .map(|line| div().pl_3().text_color(cx.theme().muted_foreground).child(line)),
    )
}

impl Render for Closing {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let work = at_stake(&self.what, cx);
        let (running, unsaved): (Vec<&Work>, Vec<&Work>) = work.iter().partition(|work| work.running);
        let stops: Vec<Stop> = running.iter().filter_map(|work| work.stop.clone()).collect();
        let waits = !running.is_empty();
        let stoppable = !stops.is_empty();
        v_flex()
            .id("closing")
            .test_support()
            .gap_3()
            .text_sm()
            .child(
                v_flex()
                    .max_h(rems(20.))
                    .gap_3()
                    .overflow_y_scrollbar()
                    .when(waits, |this| {
                        this.child(listed(t!("app.closing.running"), &running, cx))
                    })
                    .when(!unsaved.is_empty(), |this| {
                        this.child(listed(t!("app.closing.unsaved"), &unsaved, cx))
                    }),
            )
            .child(div().child(if waits {
                t!("app.closing.wait_note")
            } else {
                t!("app.closing.files_note")
            }))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("keep-open")
                            .track_focus(&self.keep)
                            .label(t!("app.closing.keep"))
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .when(waits, |this| {
                        this.child(
                            Button::new("stop-work")
                                .label(t!("app.closing.stop"))
                                .disabled(!stoppable)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    let stops = stops.clone();
                                    cx.defer(move |cx| stops.iter().for_each(|stop| stop(cx)));
                                })),
                        )
                    })
                    .when(!waits, |this| {
                        this.child(
                            Button::new("discard-and-close")
                                .danger()
                                .label(t!("app.closing.discard"))
                                .on_click(cx.listener(|this, _, window, cx| this.discard(window, cx))),
                        )
                    }),
            )
    }
}
