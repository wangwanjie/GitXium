//! Both versions beside the result. The three texts scroll together, and blank rows keep every conflict level.

use std::{ops::Range, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, StyledExt as _, h_flex,
        input::{
            Editor, EditorState, LineDecoration, LineDecorationProvider, RangeDecoration,
            RangeDecorationStyle, RopeExt as _,
        },
        resizable::{h_resizable, resizable_panel},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::super::common::Split;
use super::{ConflictView, HEAD_HEIGHT, sides};
use crate::{
    scrolling,
    state::{ConflictDraft, resolution::ShownSides},
    views::side_texts::{Blank, Linked, Pads, level},
};

/// Ours, the result and theirs.
const PANES: usize = 3;
const RESULT: usize = 1;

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

/// What the window shows of one draft beside its result.
pub(super) struct Panes {
    draft: Entity<ConflictDraft>,
    sides: [Entity<EditorState>; 2],
    result: Entity<EditorState>,
    pads: [Pads; PANES],
    linked: Linked<PANES>,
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
                cx.observe(editor, move |this, _, cx| {
                    if let Some(panes) = &mut this.panes {
                        let texts = panes.editors().map(Clone::clone);
                        panes.linked.follow(texts.each_ref(), pane, cx);
                    }
                })
            })
            .collect();
        let mut this = Self {
            draft: draft.clone(),
            sides,
            result,
            pads,
            linked: Linked::default(),
            _subscriptions: subscriptions,
        };
        this.level(cx);
        this
    }

    pub fn is_of(&self, draft: &Entity<ConflictDraft>, cx: &App) -> bool {
        // Moving to another window makes a new editor for the same draft
        self.draft == *draft && draft.read(cx).result.has_editor(&self.result)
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
        let [ours_rows, theirs_rows] = draft.sides.row_counts;
        let (rows, row_count) = draft.result.rows();
        let now = level([
            (&sides.ours.conflicts, ours_rows),
            (&rows, row_count),
            (&sides.theirs.conflicts, theirs_rows),
        ]);
        for (pane, rows) in now.pads.into_iter().enumerate() {
            if *self.pads[pane].borrow() != rows {
                *self.pads[pane].borrow_mut() = rows;
                self.editors()[pane]
                    .clone()
                    .update(cx, |editor, cx| editor.refresh_spacers(cx));
            }
        }
    }

    /// Puts a conflict, counted from 0, into view on both sides.
    pub fn show(&self, conflict: usize, cx: &mut App) {
        let sides = self.draft.read(cx).sides.clone();
        for (editor, side) in self.sides.iter().zip([&sides.sides.ours, &sides.sides.theirs]) {
            let Some(place) = side.conflicts.get(conflict) else {
                continue;
            };
            editor.update(cx, |editor, cx| {
                let start = editor.text().line_start_offset(place.start);
                editor.set_selected_range(start..start, cx);
            });
        }
    }

    /// The conflict around the line that was clicked in a text.
    fn conflict_at(&self, pane: usize, cx: &App) -> Option<usize> {
        let row = self.editors()[pane].read(cx).cursor_position().line as usize;
        let draft = self.draft.read(cx);
        let (rows, _) = draft.result.rows();
        let places = match pane {
            0 => &draft.sides.sides.ours.conflicts,
            RESULT => &rows,
            _ => &draft.sides.sides.theirs.conflicts,
        };
        places.iter().position(|place| place.contains(&row))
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
                    h_flex()
                        .flex_none()
                        .h(HEAD_HEIGHT)
                        .px_3()
                        .text_sm()
                        .font_semibold()
                        .bg(color.opacity(0.16))
                        .child(div().min_w_0().truncate().child(name.clone())),
                )
                .child(
                    div().flex_1().min_h_0().child(scrolling::editor(
                        editor,
                        Editor::new(editor)
                            .h(gpui_kit::relative(1.))
                            .bordered(false)
                            .readonly(true)
                            .aria_label(name),
                    )),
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
        let panel = |part: usize, content: AnyElement| {
            resizable_panel()
                .when_some(Split::ConflictColumns.chosen_part(part, cx), |this, size| {
                    this.size(size)
                })
                .size_range(px(140.)..px(10_000.))
                .child(content)
        };
        h_resizable("conflict-columns")
            .on_resize(Split::ConflictColumns.keep())
            .child(panel(0, ours.into_any_element()))
            .child(panel(1, result.into_any_element()))
            .child(panel(2, theirs.into_any_element()))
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
