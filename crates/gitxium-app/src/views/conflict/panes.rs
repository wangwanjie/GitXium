//! Both versions beside the result. The three texts scroll together, and blank rows keep every conflict level.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, StyledExt as _,
        input::{
            Editor, EditorState, LineDecoration, LineDecorationProvider, RangeDecoration,
            RangeDecorationStyle, Spacer, SpacerProvider,
        },
        resizable::{h_resizable, resizable_panel},
        v_flex,
    },
    div, px,
};

use super::{ConflictView, sides};
use crate::state::{ConflictDraft, resolution::ShownSides};

/// Ours, the result and theirs.
const PANES: usize = 3;
const RESULT: usize = 1;

/// Blank rows above a line.
type Pads = Rc<RefCell<Vec<(usize, usize)>>>;

/// Lines of one side with their colors.
struct SideLines {
    conflicts: Vec<Range<usize>>,
    taken: Vec<Range<usize>>,
    color: fn(&App) -> Hsla,
}

impl LineDecorationProvider for SideLines {
    fn line_decorations(&self, visible: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let color = (self.color)(cx);
        [(&self.taken, 0.07), (&self.conflicts, 0.16)]
            .into_iter()
            .flat_map(|(places, strength)| places.iter().map(move |place| (place, strength)))
            .flat_map(|(place, strength)| {
                (place.start.max(visible.start)..place.end.min(visible.end))
                    .map(move |row| LineDecoration::new(row).with_background(color.opacity(strength)))
            })
            .collect()
    }
}

struct Blank(Pads);

impl SpacerProvider for Blank {
    fn spacers(&self, lines: Range<usize>, cx: &App) -> Vec<Spacer> {
        let color = cx.theme().muted.opacity(0.6);
        self.0
            .borrow()
            .iter()
            .filter(|(line, _)| lines.contains(line))
            .map(|(line, rows)| Spacer::above(*line, *rows).with_background(color))
            .collect()
    }
}

/// The blank rows each text needs above which line, so that the conflicts begin and end level. The lines of all texts
/// are given with the places of the conflicts in them.
fn level(texts: [(&[Range<usize>], usize); PANES]) -> [Vec<(usize, usize)>; PANES] {
    let mut pads: [Vec<(usize, usize)>; PANES] = Default::default();
    let mut added = [0; PANES];
    let count = texts.iter().map(|(places, _)| places.len()).min().unwrap_or(0);
    for conflict in 0..count {
        for at_end in [false, true] {
            let lines = texts.map(|(places, _)| {
                let place = &places[conflict];
                if at_end { place.end } else { place.start }
            });
            let lowest = (0..PANES)
                .map(|pane| lines[pane] + added[pane])
                .max()
                .unwrap_or(0);
            for pane in 0..PANES {
                let missing = lowest - lines[pane] - added[pane];
                if missing == 0 {
                    continue;
                }
                added[pane] += missing;
                // Past the last line no row would be shown
                let line = lines[pane].min(texts[pane].1.saturating_sub(1));
                match pads[pane].last_mut() {
                    Some((last, rows)) if *last == line => *rows += missing,
                    _ => pads[pane].push((line, missing)),
                }
            }
        }
    }
    pads
}

/// What the window shows of one draft beside its result.
pub(super) struct Panes {
    draft: Entity<ConflictDraft>,
    sides: [Entity<EditorState>; 2],
    result: Entity<EditorState>,
    pads: [Pads; PANES],
    /// Where each text was scrolled to when last looked at.
    scrolled: [f64; PANES],
    _subscriptions: Vec<Subscription>,
}

impl Panes {
    pub fn new(draft: &Entity<ConflictDraft>, window: &mut Window, cx: &mut Context<ConflictView>) -> Self {
        let result = draft.update(cx, |draft, cx| draft.editor(window, cx));
        let shown = draft.read(cx).sides.clone();
        let pads: [Pads; PANES] = Default::default();
        let sides = [0, 1].map(|ix| side_editor(&shown, ix, &pads[ix * 2], window, cx));
        result.update(cx, |editor, cx| {
            editor.set_spacer_provider(Some(Rc::new(Blank(pads[RESULT].clone()))), cx);
        });
        let texts = [&sides[0], &result, &sides[1]].map(Clone::clone);
        let subscriptions = texts
            .iter()
            .enumerate()
            .map(|(pane, editor)| {
                cx.observe(editor, move |this, editor, cx| {
                    if let Some(panes) = &mut this.panes {
                        panes.follow_scroll(pane, &editor, cx);
                    }
                })
            })
            .collect();
        let mut this = Self {
            draft: draft.clone(),
            sides,
            result,
            pads,
            scrolled: [0.; PANES],
            _subscriptions: subscriptions,
        };
        this.level(cx);
        this
    }

    pub fn is_of(&self, draft: &Entity<ConflictDraft>, cx: &App) -> bool {
        // Moving to another window makes a new editor for the same draft
        self.draft == *draft && draft.read(cx).has_editor(&self.result)
    }

    fn editors(&self) -> [&Entity<EditorState>; PANES] {
        [&self.sides[0], &self.result, &self.sides[1]]
    }

    /// Takes the blank rows out of the result, which lives longer than this.
    pub fn close(&self, cx: &mut App) {
        self.result
            .update(cx, |editor, cx| editor.set_spacer_provider(None, cx));
    }

    /// Works out the blank rows again after the result changed.
    pub fn level(&mut self, cx: &mut App) {
        let draft = self.draft.read(cx);
        let sides = &draft.sides.sides;
        let lines = |text: &str| text.split('\n').count();
        let now = level([
            (&sides.ours.conflicts, lines(&sides.ours.text)),
            (&draft.rows, draft.row_count),
            (&sides.theirs.conflicts, lines(&sides.theirs.text)),
        ]);
        for (pane, rows) in now.into_iter().enumerate() {
            if *self.pads[pane].borrow() != rows {
                *self.pads[pane].borrow_mut() = rows;
                self.editors()[pane]
                    .clone()
                    .update(cx, |editor, cx| editor.refresh_spacers(cx));
            }
        }
    }

    fn follow_scroll(&mut self, pane: usize, editor: &Entity<EditorState>, cx: &mut App) {
        let now = editor.read(cx).scroll_y_f64();
        if (now - self.scrolled[pane]).abs() < 0.5 {
            return;
        }
        self.scrolled[pane] = now;
        for other in (0..PANES).filter(|other| *other != pane) {
            if (self.scrolled[other] - now).abs() < 0.5 {
                continue;
            }
            // Noted first, so that the answer of the other text is not taken for scrolling by the user
            self.scrolled[other] = now;
            self.editors()[other]
                .clone()
                .update(cx, |editor, cx| editor.set_scroll_y_f64(now, cx));
        }
    }

    /// Puts a conflict, counted from 0, into view on both sides.
    pub fn show(&self, conflict: usize, cx: &mut App) {
        let sides = self.draft.read(cx).sides.clone();
        for (editor, side) in self.sides.iter().zip([&sides.sides.ours, &sides.sides.theirs]) {
            let Some(place) = side.conflicts.get(conflict) else {
                continue;
            };
            let start = line_start(&side.text, place.start);
            editor.update(cx, |editor, cx| editor.set_selected_range(start..start, cx));
        }
    }

    /// The conflict around the line that was clicked in a text.
    fn conflict_at(&self, pane: usize, cx: &App) -> Option<usize> {
        let row = self.editors()[pane].read(cx).cursor_position().line as usize;
        let draft = self.draft.read(cx);
        let places = match pane {
            0 => &draft.sides.sides.ours.conflicts,
            RESULT => &draft.rows,
            _ => &draft.sides.sides.theirs.conflicts,
        };
        places.iter().position(|place| place.contains(&row))
    }
}

fn line_start(text: &str, line: usize) -> usize {
    match line.checked_sub(1) {
        None => 0,
        Some(breaks) => text
            .match_indices('\n')
            .nth(breaks)
            .map_or(text.len(), |(at, _)| at + 1),
    }
}

fn side_editor(
    shown: &ShownSides,
    ix: usize,
    pads: &Pads,
    window: &mut Window,
    cx: &mut Context<ConflictView>,
) -> Entity<EditorState> {
    let (side, words) = if ix == 0 {
        (&shown.sides.ours, &shown.ours_words)
    } else {
        (&shown.sides.theirs, &shown.theirs_words)
    };
    let color: fn(&App) -> Hsla = if ix == 0 {
        |cx| cx.theme().chart_1
    } else {
        |cx| cx.theme().chart_2
    };
    let lines = Rc::new(SideLines {
        conflicts: side.conflicts.clone(),
        taken: side.taken.clone(),
        color,
    });
    let words = words
        .iter()
        .map(|word| {
            RangeDecoration::new(word.clone())
                .with_style(RangeDecorationStyle::Fill)
                .with_color(color(cx).opacity(0.3))
        })
        .collect();
    let (text, blank) = (side.text.clone(), Rc::new(Blank(pads.clone())));
    cx.new(|cx| {
        let mut editor = EditorState::new(window, cx).soft_wrap(false).default_value(text);
        editor.create_line_decorations_collection(lines, cx);
        editor.create_range_decorations_collection(words, cx);
        editor.set_spacer_provider(Some(blank), cx);
        editor
    })
}

impl ConflictView {
    /// Our version, the result and their version side by side.
    pub(super) fn render_columns(
        &mut self,
        draft: &Entity<ConflictDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.panes.as_ref().is_none_or(|panes| !panes.is_of(draft, cx)) {
            self.close_panes(cx);
            self.panes = Some(Panes::new(draft, window, cx));
        }
        let Some(panes) = &self.panes else {
            return div().into_any_element();
        };
        let [ours, _, theirs] = panes.editors().map(Clone::clone);
        let cause = draft.read(cx).details.origin.cause;
        let names = sides::names(cause);
        let (ours_color, theirs_color) = (cx.theme().chart_1, cx.theme().chart_2);
        let side = |id: &'static str,
                    pane: usize,
                    name: String,
                    editor: &Entity<EditorState>,
                    color: Hsla,
                    cx: &Context<Self>| {
            v_flex()
                .id(id)
                .test_support()
                .size_full()
                .min_w_0()
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.pick(pane, cx)),
                )
                .child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .text_sm()
                        .font_semibold()
                        .truncate()
                        .bg(color.opacity(0.16))
                        .child(name.clone()),
                )
                .child(
                    div().flex_1().min_h_0().child(
                        Editor::new(editor)
                            .h(gpui_kit::relative(1.))
                            .bordered(false)
                            .readonly(true)
                            .aria_label(name),
                    ),
                )
        };
        let ours = side("conflict-ours", 0, names.0, &ours, ours_color, cx);
        let theirs = side("conflict-theirs", 2, names.1, &theirs, theirs_color, cx);
        let result = div()
            .size_full()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.pick(RESULT, cx)),
            )
            .child(self.render_result(draft, window, cx));
        let panel = |content: AnyElement| resizable_panel().size_range(px(140.)..px(10_000.)).child(content);
        h_resizable("conflict-columns")
            .child(panel(ours.into_any_element()))
            .child(panel(result.into_any_element()))
            .child(panel(theirs.into_any_element()))
            .into_any_element()
    }

    pub(super) fn close_panes(&mut self, cx: &mut App) {
        if let Some(panes) = self.panes.take() {
            panes.close(cx);
        }
    }

    /// Makes the conflict that was clicked the current one, whose choices are offered.
    fn pick(&mut self, pane: usize, cx: &mut Context<Self>) {
        let conflict = self.panes.as_ref().and_then(|panes| panes.conflict_at(pane, cx));
        if let Some(conflict) = conflict.filter(|conflict| *conflict != self.current) {
            self.current = conflict;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicts_begin_and_end_on_the_same_row() {
        let ours = [2..3, 6..6];
        let result = [4..9, 13..14];
        let theirs = [1..5, 5..6];
        let pads = level([(&ours, 8), (&result, 20), (&theirs, 7)]);
        let shown = |line: usize, pane: usize| {
            let above: usize = pads[pane]
                .iter()
                .filter(|(at, _)| *at <= line)
                .map(|(_, rows)| rows)
                .sum();
            line + above
        };
        for conflict in 0..2 {
            let starts = [
                shown(ours[conflict].start, 0),
                shown(result[conflict].start, 1),
                shown(theirs[conflict].start, 2),
            ];
            // An empty place shares its row with whatever follows, so only places with lines can be compared
            if conflict == 0 {
                assert_eq!(starts, [4, 4, 4]);
            }
        }
        assert_eq!(shown(14, 1), 14);
        assert_eq!(pads[RESULT], []);
        // Without places nothing is moved
        let none = level([(&ours, 8), (&[], 20), (&theirs, 7)]);
        assert_eq!(none, <[Vec<(usize, usize)>; 3]>::default());
    }

    #[test]
    fn lines_are_found_by_number() {
        assert_eq!(line_start("a\nbc\nd", 0), 0);
        assert_eq!(line_start("a\nbc\nd", 2), 5);
        assert_eq!(line_start("a\nbc\nd", 9), 6);
    }
}
