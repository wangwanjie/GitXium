//! Both versions next to each other, level with each other, and the bands that connect what belongs together.

use std::{cell::Cell, ops::Range, rc::Rc, sync::Arc};

use gitxium_core::merge::{Choice, HunkState, Plan, Side};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, PathBuilder, Pixels, SharedString, Styled as _,
    Subscription, Task, TestSupportExt as _, Window, canvas,
    component::{
        ActiveTheme as _, h_flex,
        input::{
            Editor, EditorState, LineDecoration, LineDecorationProvider, RangeDecoration,
            RangeDecorationCollection, RangeDecorationStyle,
        },
        v_flex,
    },
    div, point, px,
};

use super::MergeView;
use crate::{
    scrolling,
    state::{
        language,
        marks::Marks,
        merging::{MergeDraft, tint},
        result_text::States,
    },
    views::{
        common::Split,
        halves::Halves,
        overview,
        side_texts::{Blank, Level, Linked, Pads, level},
    },
};

/// Room for the bands between both texts.
const GUTTER: Pixels = px(44.);
/// Lines above a difference that was gone to.
const ABOVE: usize = 4;
/// Lines beyond the visible ones whose words are compared as well, so that scrolling meets them ready.
const AHEAD: usize = 200;

/// Colors the lines of one side by what was decided about them.
struct SideLines {
    plan: Arc<Plan>,
    side: Side,
    sections: Arc<[usize]>,
    states: States,
    current: Rc<Cell<usize>>,
}

/// How strong a side shows: what is not used steps back.
fn strength(side: Side, state: HunkState) -> f32 {
    match (state, side) {
        (HunkState::Chosen(Choice::Left), Side::Right) | (HunkState::Chosen(Choice::Right), Side::Left) => {
            0.06
        }
        (HunkState::Chosen(Choice::Neither), _) => 0.06,
        _ => 0.16,
    }
}

fn side_color(side: Side, cx: &App) -> Hsla {
    match side {
        Side::Left => cx.theme().chart_1,
        Side::Right => cx.theme().chart_2,
    }
}

impl LineDecorationProvider for SideLines {
    fn line_decorations(&self, visible: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let lines = |ix: usize| &self.plan.span(self.side, self.sections[ix]).lines;
        let sections = &self.sections;
        let first = sections
            .partition_point(|section| self.plan.span(self.side, *section).lines.end <= visible.start);
        let color = side_color(self.side, cx);
        (first..sections.len())
            .take_while(|ix| lines(*ix).start < visible.end)
            .flat_map(|ix| {
                let state = self.states.of(self.sections[ix]);
                let mut strength = strength(self.side, state.unwrap_or(HunkState::Edited));
                if self.current.get() == ix {
                    strength += 0.1;
                }
                let lines = lines(ix);
                (lines.start.max(visible.start)..lines.end.min(visible.end))
                    .map(move |row| LineDecoration::new(row).with_background(color.opacity(strength)))
            })
            .collect()
    }
}

/// One side of the window.
struct Pane {
    side: Side,
    editor: Entity<EditorState>,
    words: RangeDecorationCollection,
    /// Lines whose words are marked or being compared.
    known: Range<usize>,
    _compare: Task<()>,
}

pub struct Columns {
    draft: Entity<MergeDraft>,
    plan: Arc<Plan>,
    sections: Arc<[usize]>,
    states: States,
    panes: [Pane; 2],
    level: Level<2>,
    linked: Linked<2>,
    pub current: Rc<Cell<usize>>,
    gutter: Rc<Cell<Bounds<Pixels>>>,
    map: Rc<Cell<Bounds<Pixels>>>,
    marks: Vec<(Range<f32>, usize)>,
    _subscriptions: [Subscription; 2],
}

/// Blank rows above a line and at it.
fn padding(pads: &[(usize, usize)], line: usize) -> usize {
    let until = pads.partition_point(|(at, _)| *at <= line);
    pads[..until].iter().map(|(_, rows)| rows).sum()
}

impl Columns {
    pub fn new(
        draft: &Entity<MergeDraft>,
        name: &str,
        window: &mut Window,
        cx: &mut Context<MergeView>,
    ) -> Self {
        let (plan, sections, states) = {
            let draft = draft.read(cx);
            (
                draft.plan().clone(),
                draft.sections.clone(),
                draft.result.states(),
            )
        };
        let places = |side| -> Vec<Range<usize>> {
            let sections = sections.iter();
            sections
                .map(|section| plan.span(side, *section).lines.clone())
                .collect()
        };
        let (left, right) = (places(Side::Left), places(Side::Right));
        let level = level([
            (&left, plan.line_count(Side::Left).max(1)),
            (&right, plan.line_count(Side::Right).max(1)),
        ]);
        let current = Rc::new(Cell::new(0));
        let panes = [Side::Left, Side::Right].map(|side| {
            let lines = Rc::new(SideLines {
                plan: plan.clone(),
                side,
                sections: sections.clone(),
                states: states.clone(),
                current: current.clone(),
            });
            let pads: Pads = Default::default();
            pads.borrow_mut().clone_from(&level.pads[side as usize]);
            let text = SharedString::from(plan.whole(side).clone());
            let language = language::of(name, plan.line_count(side));
            let editor = cx.new(|cx| {
                let mut editor = EditorState::new(window, cx)
                    .language(language)
                    .line_number(true)
                    .active_line_only_when_focused(true)
                    .soft_wrap(false)
                    .default_value(text);
                editor.create_line_decorations_collection(lines, cx);
                editor.set_spacer_provider(Some(Rc::new(Blank(pads))), cx);
                editor
            });
            let words = editor.update(cx, |editor, cx| {
                editor.create_range_decorations_collection(vec![], cx)
            });
            Pane {
                side,
                editor,
                words,
                known: 0..0,
                _compare: Task::ready(()),
            }
        });
        let subscriptions = [0, 1].map(|ix| {
            cx.observe(&panes[ix].editor, move |this: &mut MergeView, _, cx| {
                if let Some(columns) = &mut this.columns {
                    let texts = columns.panes.each_ref().map(|pane| pane.editor.clone());
                    if let Some(y) = columns.linked.follow(texts.each_ref(), ix, cx) {
                        columns.lead_result(y, cx);
                        cx.notify();
                    }
                }
            })
        });
        // Colored by what was decided, so only the places are worked out here
        let rows = level.tops.last().copied().unwrap_or(0) + plan.line_count(Side::Left).max(1);
        let mut marks = Marks::new(rows);
        for (ix, section) in sections.iter().enumerate() {
            let top = level.tops[ix];
            let lines = |side| plan.span(side, *section).lines.len();
            let height = lines(Side::Left).max(lines(Side::Right));
            // One that is still open must not hide behind others, so the first of a stretch stands for it
            marks.add(top..top + height, ix, |_, _| {});
        }
        Self {
            draft: draft.clone(),
            plan,
            sections,
            states,
            panes,
            level,
            linked: Linked::default(),
            current,
            gutter: Rc::default(),
            map: Rc::default(),
            marks: marks.all,
            _subscriptions: subscriptions,
        }
    }

    pub fn is_of(&self, draft: &Entity<MergeDraft>) -> bool {
        self.draft == *draft
    }

    pub fn search(&self, window: &Window, cx: &mut App) {
        use gpui_kit::Focusable as _;
        let focused = |pane: &&Pane| pane.editor.read(cx).focus_handle(cx).contains_focused(window, cx);
        let pane = self.panes.iter().find(focused).unwrap_or(&self.panes[0]);
        let editor = pane.editor.clone();
        editor.update(cx, |editor, cx| editor.open_search(false, cx));
    }

    /// The first row on screen and how many fit, once the texts were laid out.
    fn view(&self, cx: &App) -> Option<(f64, f64)> {
        let editor = self.panes[0].editor.read(cx);
        let height = f64::from(f32::from(editor.line_height()?));
        let rows = f64::from(f32::from(self.gutter.get().size.height)) / height;
        Some((-editor.scroll_y_f64() / height, rows))
    }

    /// Puts a difference into view on both sides.
    pub fn show(&mut self, ix: usize, cx: &mut App) {
        let Some(top) = self.level.tops.get(ix) else {
            return;
        };
        let height = self.panes[0].editor.read(cx).line_height();
        match height {
            Some(height) => {
                let y = -f64::from(f32::from(height)) * top.saturating_sub(ABOVE) as f64;
                let texts = self.panes.each_ref().map(|pane| pane.editor.clone());
                self.linked.scroll_to(texts.each_ref(), y, cx);
                self.lead_result(y, cx);
            }
            // Before the first layout only the cursor can lead there
            None => {
                for pane in &self.panes {
                    let start = self.plan.span(pane.side, self.sections[ix]).bytes.start;
                    pane.editor
                        .update(cx, |editor, cx| editor.set_selected_range(start..start, cx));
                }
            }
        }
    }

    /// The result goes along with both sides, which are at `y`.
    fn lead_result(&self, y: f64, cx: &mut App) {
        let height = self.panes[0].editor.read(cx).line_height();
        let Some(height) = height.map(|height| f64::from(f32::from(height))) else {
            return;
        };
        let first = -y / height;
        // The line that is looked at, not the one that is about to leave
        let row = first + ABOVE as f64;
        let before = self.level.tops.partition_point(|top| *top as f64 <= row);
        let draft = self.draft.read(cx);
        let line = match before.checked_sub(1) {
            // Up to the first difference everything is the same
            None => row,
            Some(ix) => {
                let section = self.sections[ix];
                let Some(rows) = draft.result.rows_of_section(section) else {
                    return;
                };
                let lines = |side| self.plan.span(side, section).lines.len();
                let height = lines(Side::Left).max(lines(Side::Right)) as f64;
                let below = row - self.level.tops[ix] as f64;
                if below > height {
                    rows.end as f64 + below - height
                } else {
                    // It may have fewer lines than the sides
                    rows.start as f64 + below.min(rows.len() as f64)
                }
            }
        };
        let Some(editor) = draft.result.shown_editor() else {
            return;
        };
        let y = -(line - ABOVE as f64).max(0.) * height;
        editor.update(cx, |editor, cx| editor.set_scroll_y_f64(y, cx));
    }

    /// Compares the words of the lines around the visible ones, in the background.
    pub fn compare_words(&mut self, cx: &mut Context<MergeView>) {
        for ix in 0..self.panes.len() {
            let pane = &mut self.panes[ix];
            let side = pane.side;
            let visible = pane.editor.read(cx).visible_row_range().unwrap_or(0..AHEAD);
            let count = self.plan.line_count(side);
            let visible = visible.start.min(count)..visible.end.min(count);
            if pane.known.start <= visible.start && visible.end <= pane.known.end {
                continue;
            }
            let lines = visible.start.saturating_sub(AHEAD)..(visible.end + AHEAD).min(count);
            pane.known = lines.clone();
            let (plan, sections) = (self.plan.clone(), self.sections.clone());
            let compare = cx.background_spawn(async move {
                let first = sections.partition_point(|ix| plan.span(side, *ix).lines.end <= lines.start);
                sections[first..]
                    .iter()
                    .take_while(|ix| plan.span(side, **ix).lines.start < lines.end)
                    .flat_map(|ix| plan.words_in(side, *ix, lines.clone()))
                    .collect::<Vec<_>>()
            });
            // Replacing the task drops the one for lines that are no longer in view
            pane._compare = cx.spawn(async move |this, cx| {
                let words = compare.await;
                let _ = this.update(cx, |this, cx| {
                    let color = side_color(side, cx).opacity(0.32);
                    let words = words.into_iter().map(|word| {
                        RangeDecoration::new(word)
                            .with_style(RangeDecorationStyle::Fill)
                            .with_color(color)
                    });
                    if let Some(columns) = &this.columns {
                        columns.panes[ix].words.set(words.collect(), cx);
                    }
                });
            });
        }
    }

    /// The difference at a height of the gutter.
    fn hit(&self, y: Pixels, cx: &App) -> Option<usize> {
        let geometry = Geometry::of(self, cx)?;
        let row = f32::from(y - geometry.origin) / f32::from(geometry.height);
        let ix = self
            .level
            .tops
            .partition_point(|top| *top as f32 <= row)
            .checked_sub(1)?;
        let (_, left, right) = geometry.band(self, ix);
        // An empty side still has a line to point at
        (y <= left.end.max(right.end) + px(3.)).then_some(ix)
    }

    /// The color of the map follows what was decided.
    fn overview(&self, cx: &Context<MergeView>) -> AnyElement {
        let marks = self.marks.iter().map(|(place, ix)| {
            let state = self.states.of(self.sections[*ix]).unwrap_or(HunkState::Edited);
            let color = tint(state, cx).unwrap_or(cx.theme().muted);
            (place.clone(), color.opacity(0.9))
        });
        let total = self.level.tops.last().copied().unwrap_or(0) + self.plan.line_count(Side::Left).max(1);
        let here = self.view(cx).map(|(first, rows)| {
            let place = |row: f64| (row / total as f64).clamp(0., 1.) as f32;
            place(first)..place(first + rows)
        });
        let owner = cx.entity().downgrade();
        overview::strip(
            "merge-overview",
            t!("diff.overview"),
            marks.collect(),
            here.map(|here| here.start..here.start),
            self.map.clone(),
            move |place, window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    let Some(columns) = &this.columns else {
                        return;
                    };
                    let distance = |(range, _): &&(Range<f32>, usize)| (range.start - place).abs();
                    let nearest = columns
                        .marks
                        .iter()
                        .min_by(|a, b| distance(a).total_cmp(&distance(b)));
                    if let Some((_, ix)) = nearest {
                        this.go_to(*ix, window, cx);
                    }
                });
            },
            cx,
        )
        .into_any_element()
    }

    pub fn render(&self, titles: &[String; 2], cx: &Context<MergeView>) -> AnyElement {
        let pane = |id: &'static str, ix: usize| {
            div()
                .id(id)
                .test_support()
                .min_w_0()
                .h_full()
                .child(scrolling::editor(
                    &self.panes[ix].editor,
                    Editor::new(&self.panes[ix].editor)
                        .h(gpui_kit::relative(1.))
                        .bordered(false)
                        .readonly(true)
                        .aria_label(titles[ix].clone()),
                ))
        };
        let (left, right) = (pane("merge-left", 0), pane("merge-right", 1));
        let gutter = self.render_gutter(cx);
        let sides = Halves::new("merge-divider", Split::MergeColumns, move |share, _, _| {
            h_flex()
                .size_full()
                .items_stretch()
                // Shares of what the bands leave
                .child(left.flex_grow(share).flex_shrink(1.).flex_basis(px(0.)))
                .child(gutter)
                .child(right.flex_grow(1. - share).flex_shrink(1.).flex_basis(px(0.)))
                .into_any_element()
        })
        .between(GUTTER);
        h_flex()
            .size_full()
            .items_stretch()
            .child(div().flex_1().min_w_0().h_full().child(sides))
            .child(self.overview(cx))
            .into_any_element()
    }

    /// Bands from side to side. The arrow shows where the lines come from; a click on either half takes that side.
    fn render_gutter(&self, cx: &Context<MergeView>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let known = self.gutter.clone();
        v_flex()
            .id("merge-gutter")
            .test_support()
            .flex_none()
            .w(GUTTER)
            .h_full()
            .border_x_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let Some(columns) = &this.columns else {
                        return;
                    };
                    let Some(ix) = columns.hit(event.position.y, cx) else {
                        return;
                    };
                    let is_left = event.position.x < columns.gutter.get().center().x;
                    let choice = if is_left { Choice::Left } else { Choice::Right };
                    this.pick(ix, cx);
                    this.choose(choice, window, cx);
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| known.set(bounds),
                    move |bounds, (), window, cx| {
                        let Some(owner) = owner.upgrade() else {
                            return;
                        };
                        // The texts are laid out by now, so the bands are where their lines are
                        window.with_content_mask(Some(gpui_kit::ContentMask { bounds }), |window| {
                            owner.read_with(cx, |view, cx| {
                                if let Some(columns) = &view.columns {
                                    columns.paint_bands(bounds, window, cx);
                                }
                            });
                        });
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn paint_bands(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
        let Some(geometry) = Geometry::of(self, cx) else {
            return;
        };
        let first = f32::from(bounds.top() - geometry.origin) / f32::from(geometry.height);
        // Long ones may begin far above
        let start = self
            .level
            .tops
            .partition_point(|top| (*top as f32) < first)
            .saturating_sub(1);
        for ix in start..self.sections.len() {
            let (top, left, right) = geometry.band(self, ix);
            if top > bounds.bottom() {
                break;
            }
            if left.end.max(right.end) + px(2.) < bounds.top() {
                continue;
            }
            let state = self.states.of(self.sections[ix]).unwrap_or(HunkState::Edited);
            let Some(color) = tint(state, cx) else {
                continue;
            };
            let strength = if self.current.get() == ix { 0.65 } else { 0.4 };
            paint_band(bounds, &left, &right, color.alpha(strength), window);
            let middle = (left.start + left.end + right.start + right.end) / 4.;
            // Beside a long difference the arrow stays in view
            let bottom = left.end.max(right.end).min(bounds.bottom()) - px(6.);
            let y = middle.clamp(
                top.max(bounds.top()) + px(6.),
                bottom.max(top.max(bounds.top()) + px(6.)),
            );
            paint_arrow(point(bounds.center().x, y), state, color.alpha(1.), window);
        }
    }
}

/// Where rows are on screen.
struct Geometry {
    /// The top of the first row, usually far above the window.
    origin: Pixels,
    height: Pixels,
}

impl Geometry {
    fn of(columns: &Columns, cx: &App) -> Option<Self> {
        let editor = columns.panes[0].editor.read(cx);
        let height = editor.line_height()?;
        let line = editor.visible_row_range()?.start;
        let row = line + padding(&columns.level.pads[0], line);
        Some(Self {
            origin: editor.row_bounds(line)?.top() - height * row as f32,
            height,
        })
    }

    /// The top of a difference, and the heights it covers on both sides.
    fn band(&self, columns: &Columns, ix: usize) -> (Pixels, Range<Pixels>, Range<Pixels>) {
        let top = self.origin + self.height * columns.level.tops[ix] as f32;
        let range = |side| {
            let lines = columns.plan.span(side, columns.sections[ix]).lines.len();
            top..top + self.height * lines as f32
        };
        (top, range(Side::Left), range(Side::Right))
    }
}

fn paint_band(
    bounds: Bounds<Pixels>,
    left: &Range<Pixels>,
    right: &Range<Pixels>,
    color: Hsla,
    window: &mut Window,
) {
    // Nothing on one side still leaves a thin end, which shows the place
    let bottom = |range: &Range<Pixels>| range.end.max(range.start + px(2.));
    // Far beyond the window the shape would only cost precision
    let near = |y: Pixels| y.clamp(bounds.top() - px(2_000.), bounds.bottom() + px(2_000.));
    let (from, to, middle) = (bounds.left(), bounds.right(), bounds.center().x);
    let mut path = PathBuilder::fill();
    path.move_to(point(from, near(left.start)));
    path.cubic_bezier_to(
        point(to, near(right.start)),
        point(middle, near(left.start)),
        point(middle, near(right.start)),
    );
    path.line_to(point(to, near(bottom(right))));
    path.cubic_bezier_to(
        point(from, near(bottom(left))),
        point(middle, near(bottom(right))),
        point(middle, near(bottom(left))),
    );
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// Points at the side the lines come from: both ways for both, a diamond for what is still open or was written by hand.
fn paint_arrow(center: gpui_kit::Point<Pixels>, state: HunkState, color: Hsla, window: &mut Window) {
    let mut triangle = |x: f32, width: f32| {
        let mut path = PathBuilder::fill();
        path.move_to(point(center.x + px(x), center.y - px(4.5)));
        path.line_to(point(center.x + px(x + width), center.y));
        path.line_to(point(center.x + px(x), center.y + px(4.5)));
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    };
    match state {
        HunkState::Chosen(Choice::Left) => triangle(4., -8.),
        HunkState::Chosen(Choice::Right) => triangle(-4., 8.),
        HunkState::Chosen(Choice::Neither) => {}
        HunkState::Chosen(_) => {
            triangle(-2., -7.);
            triangle(2., 7.);
        }
        HunkState::Undecided | HunkState::Edited => {
            triangle(0., -5.);
            triangle(0., 5.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_counts_the_blank_rows_up_to_a_line() {
        let pads = [(2, 3), (5, 1)];
        assert_eq!([0, 2, 4, 5, 9].map(|line| padding(&pads, line)), [0, 3, 3, 4, 4]);
    }
}
