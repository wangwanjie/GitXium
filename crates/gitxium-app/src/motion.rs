//! Whether animations are shown, and what they have in common. By default the system decides, where people who get
//! dizzy have turned them off.

use std::{cell::Cell, time::Duration};

use gpui_kit::{
    App, AppContext as _, Window,
    base::motion::{Transition, TransitionState},
    component::dialog::DialogEntrance,
};

use crate::{desktop::Motion, settings::settings};

/// Something appears or goes in place, such as the highlight of a row.
pub const FADE: Duration = Duration::from_millis(120);
/// Something small moves to its next place, such as the highlight between rows or the mark of a chosen segment.
pub const SLIDE: Duration = Duration::from_millis(160);
/// A whole panel comes in or goes out.
pub const PANEL: Duration = Duration::from_millis(220);

/// How dialogs come in and go out: they fade and settle over a short distance.
pub const DIALOG: DialogEntrance = DialogEntrance::FadeSlide;

/// Goes from 0 to 1 once, from the first time it is asked for. Only asks for frames until it has arrived.
#[derive(Clone, Default)]
pub struct Run {
    progress: TransitionState<f32>,
    has_begun: Cell<bool>,
}

impl Run {
    /// For what is there from the beginning.
    pub fn finished() -> Self {
        Self {
            has_begun: Cell::new(true),
            ..Self::default()
        }
    }

    /// Has to be called while the element is rendered or painted.
    pub fn sample(&self, duration: Duration, window: &mut Window, cx: &mut App) -> f32 {
        if !self.has_begun.replace(true) {
            self.progress.sample(0., Transition::new(duration), window, cx);
        }
        self.progress
            .sample(1., Transition::new(duration), window, cx)
            .value
    }
}

/// Fades content in when something else takes its place. The first content is there at once.
pub struct Swap<K> {
    shown: Option<K>,
    run: Run,
}

impl<K> Default for Swap<K> {
    fn default() -> Self {
        Self {
            shown: None,
            run: Run::finished(),
        }
    }
}

impl<K: PartialEq> Swap<K> {
    /// The opacity of the content that `key` stands for.
    pub fn sample(&mut self, key: K, window: &mut Window, cx: &mut App) -> f32 {
        if self.shown.as_ref() != Some(&key) && self.shown.replace(key).is_some() {
            self.run = Run::default();
        }
        // It starts half visible: what was asked for is to be seen at once
        0.4 + 0.6 * self.run.sample(FADE, window, cx)
    }
}

/// Applies the preference. Called again when a window comes to the front, as the system's may have changed.
pub fn apply(cx: &mut App) {
    match settings(cx).desktop.motion {
        Motion::Reduced => cx.set_reduce_motion(true),
        Motion::Full => cx.set_reduce_motion(false),
        // Asking may start a process, so it is not done on the way
        Motion::System => {
            let asked = cx.background_spawn(async { system_reduces() });
            cx.spawn(async move |cx| {
                let reduce = asked.await;
                cx.update(|cx| {
                    if settings(cx).desktop.motion == Motion::System {
                        cx.set_reduce_motion(reduce);
                    }
                });
            })
            .detach();
        }
    }
}

#[cfg(target_os = "macos")]
fn system_reduces() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(windows)]
fn system_reduces() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
    let mut animates: i32 = 1;
    // SAFETY: this query writes one BOOL to the address given
    let known =
        unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animates).cast(), 0) };
    known != 0 && animates == 0
}

/// GNOME's setting, which other desktops offer through the same schema.
#[cfg(all(unix, not(target_os = "macos")))]
fn system_reduces() -> bool {
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "enable-animations"])
        .output()
        .is_ok_and(|output| output.stdout.starts_with(b"false"))
}
