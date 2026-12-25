//! The changes of a file as a map next to the text.

use super::*;
use crate::views::overview;

impl DiffPane {
    pub(super) fn render_overview(&self, content: &PreparedDiff, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let marks = content.marks.iter().map(|mark| {
            let color = match (mark.added, mark.removed) {
                (true, true) => theme.warning,
                (true, false) => theme.success,
                _ => theme.danger,
            };
            (mark.from..mark.to, color)
        });
        let marks = marks.collect();
        let top = self.top_place(content, cx).map(|top| top..top);
        let owner = cx.entity().downgrade();
        overview::strip(
            "diff-overview",
            t!("diff.overview"),
            marks,
            top,
            self.overview.clone(),
            move |place, _, cx| {
                let _ = owner.update(cx, |this, cx| this.go_to_place(place, cx));
            },
            cx,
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
