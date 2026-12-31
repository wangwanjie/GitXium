//! Whether animations are shown. By default the system decides, where people who get dizzy have turned them off.

use std::time::Duration;

use gpui_kit::{App, AppContext as _};

use crate::{desktop::Motion, settings::settings};

/// Something appears or goes in place, such as the highlight of a row.
pub const FADE: Duration = Duration::from_millis(120);
/// Something small moves to its next place, such as the highlight between rows or the mark of a chosen segment.
pub const SLIDE: Duration = Duration::from_millis(160);
/// A whole panel comes in or goes out.
#[allow(dead_code, reason = "the panels that use it are built on top of this")]
pub const PANEL: Duration = Duration::from_millis(220);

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
