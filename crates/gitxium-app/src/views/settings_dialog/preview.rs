//! A small change shown by the real viewer, so that fonts, colors and layouts can be judged where they are chosen.

use gitxium_i18n::t;
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _,
        diff::{Diff, DiffFile, DiffHunkSeparator, DiffState},
    },
    div, rems,
};

use super::super::{diff_pane::Look, halves};
use crate::settings::{AppSettings, settings};

/// Enough unchanged lines for every choice of how many are shown.
const SAMPLE: &str = "\
--- a/greet.rs
+++ b/greet.rs
@@ -1,16 +1,17 @@
 use std::fmt;
 
 /// Says hello, politely.
 pub struct Greeting {
     name: String,
     times: usize,
 }
 
 impl Greeting {
     pub fn new(name: &str) -> Self {
-        let times = 1; // once is enough
+        let times = 2; // twice is better
+        let name = name.trim();
         Self { name: name.into(), times }
     }
 }
 
 impl fmt::Display for Greeting {}
";

pub struct Preview {
    diff: Entity<DiffState>,
}

impl Preview {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let files = DiffFile::parse(SAMPLE).unwrap_or_default();
        let look = Look::of(cx);
        let diff = cx.new(|cx| {
            DiffState::new(files, cx)
                .with_mode(look.mode)
                .with_inline_unit(look.unit)
                .with_context_lines(Some(look.context))
        });
        cx.observe_global::<AppSettings>(|this, cx| {
            let look = Look::of(cx);
            this.diff.update(cx, |diff, cx| {
                diff.set_mode(look.mode, cx);
                diff.set_inline_unit(look.unit, cx);
                diff.set_context_lines(Some(look.context), cx);
            });
            cx.notify();
        })
        .detach();
        Self { diff }
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .id("settings-preview")
            .test_support()
            .role(gpui_kit::Role::Group)
            .aria_label(t!("app.settings.preview"))
            .h(rems(13.))
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .child(halves::diff(
                Diff::new(&self.diff)
                    .header_visible(false)
                    .hunk_separator(DiffHunkSeparator::LineInfo)
                    .soft_wrap(settings(cx).wrap_diff),
                &self.diff,
                cx,
            ))
    }
}
