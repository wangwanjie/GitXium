//! Selecting lines of a diff like rows of a list: by click, with the primary key, with Shift and by dragging. Every view
//! that shows a diff with a menu for its lines uses this, so that they all behave the same.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
    sync::Arc,
};

use gitxium_core::model::{DiffLine, LineKind};
use gpui_kit::{
    App, ClipboardItem, Context, Entity, Focusable as _, InteractiveElement, MouseButton, MouseDownEvent,
    MouseUpEvent, Subscription, Window,
    base::TextSelection,
    component::{
        ActiveTheme as _,
        diff::{
            Diff, DiffDecoration, DiffEvent, DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState,
        },
        input::Copy,
    },
};

use crate::state::patch::{self, PreparedDiff, copy_rows};

/// The selected lines of one diff. The component only knows ranges; this adds lines apart from each other.
pub struct DiffLines {
    diff: Entity<DiffState>,
    content: Option<Arc<PreparedDiff>>,
    hovered: Hovered,
    /// Rows selected one by one, which no range of the component covers. It has no selection of its own then.
    picked: BTreeSet<usize>,
    /// The selection of the component. A press clears that before anybody can ask what it was.
    range: Option<DiffLineRange>,
    /// Where a range starts that Shift extends, and where text picked within a line is.
    anchor: Option<usize>,
    /// The line the left button went down on.
    pressed: Option<DiffLinePosition>,
    _events: Subscription,
}

impl DiffLines {
    pub fn new(diff: &Entity<DiffState>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(diff, |this, _, event: &DiffEvent, cx| match event {
            DiffEvent::SelectionStarted(range) => {
                this.anchor = this.row(range.side(), range.start());
            }
            DiffEvent::SelectionChanged(_) => {
                // The event may be about a selection that has been replaced since
                this.range = this.diff.read(cx).selected_lines();
                if this.range.is_some() {
                    this.picked.clear();
                }
                cx.notify();
            }
            _ => {}
        });
        Self {
            diff: diff.clone(),
            content: None,
            hovered: Hovered::default(),
            picked: BTreeSet::new(),
            range: None,
            anchor: None,
            pressed: None,
            _events: events,
        }
    }

    /// What the diff shows from now on. Rows of the previous one mean other lines in it.
    pub fn show(&mut self, content: Option<Arc<PreparedDiff>>, cx: &mut Context<Self>) {
        self.content = content.filter(|content| content.view.is_some());
        self.forget();
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.forget();
        self.diff.update(cx, |diff, cx| diff.set_selected_lines(None, cx));
        cx.notify();
    }

    /// Whether lines are selected that are not all next to each other.
    pub fn is_scattered(&self) -> bool {
        !self.picked.is_empty()
    }

    /// Follows the pointer, and highlights what the component does not.
    pub fn decorate(this: &Entity<Self>, diff: Diff, cx: &App) -> Diff {
        let lines = this.read(cx);
        let hovered = lines.hovered.clone();
        let picked = lines.content.as_ref().and_then(|content| {
            let path = content.view.as_ref()?.path();
            Some(patch::stretches(content.read.hunks(), path, &lines.picked))
        });
        let color = cx.theme().selection;
        diff.on_line_hover(move |line, _, cx| hovered.set(line, cx))
            .decorations(
                picked
                    .into_iter()
                    .flatten()
                    .map(move |range| DiffDecoration::new(range).with_background(color)),
            )
    }

    /// Listens to the pointer on the element around the diff. It has to be the one with the menu, which is built for the
    /// lines a right click has just selected.
    pub fn listen<E: InteractiveElement>(this: &Entity<Self>, element: E) -> E {
        let (captured, down) = (this.clone(), this.clone());
        let (up, up_out, copied) = (this.clone(), this.clone(), this.clone());
        element
            .capture_any_mouse_down(move |event: &MouseDownEvent, window, cx| {
                let taken = captured.update(cx, |this, cx| {
                    if event.button == MouseButton::Right {
                        this.point_at(cx);
                    } else if this.press_with_key(event, window, cx) {
                        return true;
                    } else if event.button == MouseButton::Left {
                        this.press(cx);
                    }
                    false
                });
                if taken {
                    cx.stop_propagation();
                }
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                down.update(cx, |this, cx| {
                    // The line numbers select lines by themselves
                    let selects = this.diff.read(cx).selected_lines().is_none();
                    this.pressed = this.hovered.line().filter(|_| selects);
                });
            })
            .on_mouse_up(MouseButton::Left, move |event: &MouseUpEvent, window, cx| {
                up.update(cx, |this, cx| this.release(event.click_count, window, cx));
            })
            .on_mouse_up_out(MouseButton::Left, move |event: &MouseUpEvent, window, cx| {
                up_out.update(cx, |this, cx| this.release(event.click_count, window, cx));
            })
            .on_action(move |action: &Copy, window, cx| {
                copied.update(cx, |this, cx| this.copy(action, window, cx));
            })
    }

    fn row(&self, side: DiffSide, line: usize) -> Option<usize> {
        patch::row_of(self.content.as_ref()?.read.hunks(), side, line)
    }

    /// Lets go of all lines, but not of the highlight, which the component draws.
    fn forget(&mut self) {
        self.picked.clear();
        self.range = None;
        self.anchor = None;
        self.pressed = None;
    }

    /// The selected rows, however they were selected.
    pub fn rows(&self, cx: &App) -> BTreeSet<usize> {
        let Some(content) = &self.content else {
            return BTreeSet::new();
        };
        if !self.picked.is_empty() {
            return self.picked.clone();
        }
        let diff = self.diff.read(cx);
        if let Some(range) = diff.selected_lines() {
            return patch::covered_rows(content.read.hunks(), &range);
        }
        // Text picked within a line stands for that line
        self.anchor
            .filter(|_| !diff.selected_text(cx).is_empty())
            .into_iter()
            .collect()
    }

    /// Selects exactly these rows. Where a range of the component covers them it is used, as the keyboard extends that.
    fn set_rows(&mut self, rows: BTreeSet<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = self.content.clone() else {
            return;
        };
        let Some(view) = &content.view else {
            return;
        };
        let across = self.diff.read(cx).mode() == DiffMode::Unified;
        let range = patch::range_of(content.read.hunks(), view.path(), &rows, across);
        self.picked = if range.is_some() { BTreeSet::new() } else { rows };
        self.range = range.clone();
        TextSelection::clear(window, cx);
        // The component hears of the cleared text later and would drop lines that are selected before that
        cx.defer_in(window, move |this, _, cx| {
            this.range = range.clone();
            this.diff
                .update(cx, |diff, cx| diff.set_selected_lines(range, cx));
            cx.notify();
        });
        cx.notify();
    }

    /// A press with the primary key adds a line or takes it out again, with Shift it selects up to that line.
    /// Returns whether the press was one of these.
    fn press_with_key(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (add, extend) = (event.modifiers.secondary(cx), event.modifiers.shift);
        if event.button != MouseButton::Left || !(add || extend) {
            return false;
        }
        let line = self.hovered.line();
        let Some(row) = line.and_then(|line| self.row(line.side(), line.line())) else {
            return false;
        };
        let Some(content) = self.content.clone() else {
            return false;
        };
        let rows = if extend {
            let start = *self.anchor.get_or_insert(row);
            self.span(start, row, cx)
        } else {
            // This very press has made the component forget its range
            let mut rows = match &self.range {
                Some(range) => patch::covered_rows(content.read.hunks(), range),
                None => self.picked.clone(),
            };
            if !rows.remove(&row) {
                rows.insert(row);
            }
            self.anchor = Some(row);
            rows
        };
        self.pressed = None;
        self.set_rows(rows, window, cx);
        self.diff.read(cx).focus_handle(cx).focus(window, cx);
        true
    }

    /// A plain press on a line begins a new selection. Told before the component hears of the press, so that lines
    /// selected afterwards are known to be its own.
    fn press(&mut self, cx: &mut Context<Self>) {
        // Buttons between the lines keep their presses to themselves
        self.pressed = None;
        if self.hovered.line().is_some() {
            self.picked.clear();
            self.range = None;
            self.diff.update(cx, |diff, cx| diff.set_selected_lines(None, cx));
            cx.notify();
        }
    }

    /// Everything between two rows. Side by side only the lines on the side of the first one are next to each other.
    fn span(&self, from: usize, to: usize, cx: &App) -> BTreeSet<usize> {
        let mut rows: BTreeSet<usize> = (from.min(to)..=from.max(to)).collect();
        let content = self.content.as_ref();
        if self.diff.read(cx).mode() == DiffMode::Split
            && let Some(content) = content
        {
            let lines: Vec<&DiffLine> = content.lines().collect();
            let kind = |row: usize| lines.get(row).map(|line| line.kind);
            let ends = [kind(from), kind(to)];
            let other = match ends {
                _ if ends.contains(&Some(LineKind::Removed)) && ends.contains(&Some(LineKind::Added)) => None,
                _ if ends.contains(&Some(LineKind::Removed)) => Some(LineKind::Added),
                _ if ends.contains(&Some(LineKind::Added)) => Some(LineKind::Removed),
                _ => None,
            };
            rows.retain(|row| other.is_none() || kind(*row) != other);
        }
        rows
    }

    /// The button went up: a click selects its line, and text picked over several lines becomes these lines.
    fn release(&mut self, clicks: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pressed) = self.pressed.take() else {
            return;
        };
        let Some(content) = self.content.clone() else {
            return;
        };
        let Some(start) = self.row(pressed.side(), pressed.line()) else {
            return;
        };
        let text = self.diff.read(cx).selected_text(cx);
        let hovered = self.hovered.line();
        let end = match hovered.and_then(|line| self.row(line.side(), line.line())) {
            Some(end) => end,
            // Outside of the text, where it may have scrolled on
            None => patch::text_end(content.read.hunks(), start, pressed.side(), &text),
        };
        self.anchor = Some(start);
        if start != end || text.is_empty() && clicks == 1 {
            let rows = self.span(start, end, cx);
            self.set_rows(rows, window, cx);
        }
        cx.notify();
    }

    /// The component copies its own selection; lines selected one by one are only known here.
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        match &self.content {
            Some(content) if !self.picked.is_empty() => {
                let text = copy_rows(&content.read, &self.picked, false);
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            _ => cx.propagate(),
        }
    }

    /// A right click on another line is about that line, inside the selection about all of it.
    fn point_at(&mut self, cx: &mut Context<Self>) {
        let Some(line) = self.hovered.line() else {
            return;
        };
        let Some(row) = self.row(line.side(), line.line()) else {
            return;
        };
        // Text picked within a line is a selection of its own
        let diff = self.diff.read(cx);
        let has_lines = !self.picked.is_empty() || diff.selected_lines().is_some();
        let has_text = !has_lines && !diff.selected_text(cx).is_empty();
        if has_text || self.rows(cx).contains(&row) {
            return;
        }
        let single = DiffLineRange::new(line.path().clone(), line.side(), line.line(), line.line());
        self.picked.clear();
        self.range = Some(single.clone());
        self.anchor = Some(row);
        self.diff
            .update(cx, |diff, cx| diff.set_selected_lines(Some(single), cx));
    }
}

/// The line under the pointer.
#[derive(Clone, Default)]
struct Hovered {
    line: Rc<RefCell<Option<DiffLinePosition>>>,
    /// Set during the event that brought the pointer here.
    fresh: Rc<Cell<bool>>,
}

impl Hovered {
    fn line(&self) -> Option<DiffLinePosition> {
        self.line.borrow().clone()
    }

    fn set(&self, line: Option<&DiffLinePosition>, cx: &mut App) {
        if line.is_some() {
            self.fresh.set(true);
            let fresh = self.fresh.clone();
            cx.defer(move |_| fresh.set(false));
        } else if self.fresh.get() {
            // Going from line to line, the new one may be told before the old one is left
            return;
        }
        *self.line.borrow_mut() = line.cloned();
    }
}
