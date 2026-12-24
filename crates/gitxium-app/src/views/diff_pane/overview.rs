//! A narrow map of the whole file: where the changes are and what part is on screen. A click goes to the nearest one.

use gpui_kit::{MouseDownEvent, canvas, fill, point, px, size};

use gpui_kit::StatefulInteractiveElement as _;

use super::*;

const WIDTH: f32 = 12.;

impl DiffPane {
    pub(super) fn render_overview(&self, content: &PreparedDiff, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (added, removed, both) = (theme.success, theme.danger, theme.warning);
        let here = theme.muted_foreground.opacity(0.5);
        let marks = content.marks.clone();
        let top = self.top_place(content, cx);
        let known = self.overview.clone();
        div()
            .id("diff-overview")
            .test_support()
            .role(gpui_kit::Role::Navigation)
            .aria_label(t!("diff.overview"))
            .w(px(WIDTH))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(theme.border)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let bounds = this.overview.get();
                    if bounds.size.height > px(0.) {
                        let place = (event.position.y - bounds.origin.y) / bounds.size.height;
                        this.go_to_place(place, cx);
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| known.set(bounds),
                    move |bounds, (), window, _| {
                        let height = bounds.size.height;
                        let mut bar = |from: f32, to: f32, color| {
                            let origin = point(bounds.origin.x + px(2.), bounds.origin.y + height * from);
                            let size = size(px(WIDTH - 5.), (height * (to - from)).max(px(2.)));
                            window.paint_quad(fill(Bounds::new(origin, size), color));
                        };
                        for mark in &marks {
                            let color = match (mark.added, mark.removed) {
                                (true, true) => both,
                                (true, false) => added,
                                _ => removed,
                            };
                            bar(mark.from, mark.to, color);
                        }
                        if let Some(top) = top {
                            bar(top, top, here);
                        }
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    /// How far down the first visible line is, going by the new version of the file.
    fn top_place(&self, content: &PreparedDiff, cx: &App) -> Option<f32> {
        let top = self.diff.read(cx).top_visible_line(DiffSide::Modified)?.line();
        let last = content.read.hunks().last()?.lines.iter().rev();
        let last = last.filter_map(|line| line.new_line).next()?;
        Some((top.saturating_sub(1) as f32 / last.max(1) as f32).min(1.))
    }

    fn go_to_place(&mut self, place: f32, cx: &mut Context<Self>) {
        let Some(content) = &self.content.value else {
            return;
        };
        let distance = |ix: &usize| (content.changes[*ix].place - place).abs();
        let nearest = (0..content.changes.len()).min_by(|a, b| distance(a).total_cmp(&distance(b)));
        if let Some(ix) = nearest {
            self.go_to_change(ix, cx);
        }
    }
}
