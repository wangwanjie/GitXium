//! The widths of tabs that come and go. A new tab grows into its place, and what a closed one leaves is closed slowly
//! enough for the eye to follow. Tabs are used as before meanwhile: the space of a closed one is only a margin.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{App, IntoElement, Pixels, Styled as _, Window, canvas, px};

use crate::motion::{self, Run};

/// Between two tabs, in rems: `gap_1` of the title bar.
const GAP: f32 = 0.25;

struct Gap {
    /// How many tabs are before it.
    at: usize,
    width: Pixels,
    run: Run,
    is_closed: Cell<bool>,
}

/// How a tab is laid out in this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Slot {
    /// How much of its width it may take already, from 0 to 1.
    pub open: f32,
    pub before: Pixels,
    pub after: Pixels,
}

#[derive(Default)]
pub(super) struct Widths {
    opening: HashMap<PathBuf, (Run, Cell<bool>)>,
    gaps: Vec<Gap>,
    measured: Rc<RefCell<HashMap<PathBuf, Pixels>>>,
}

impl Widths {
    pub fn open(&mut self, path: &Path) {
        self.opening.insert(path.to_owned(), Default::default());
    }

    pub fn is_opening(&self, path: &Path) -> bool {
        self.opening.contains_key(path)
    }

    /// `ix` is where the tab was.
    pub fn close(&mut self, path: &Path, ix: usize) {
        self.opening.remove(path);
        for gap in &mut self.gaps {
            if gap.at > ix {
                gap.at -= 1;
            }
        }
        // One that was never drawn leaves nothing
        if let Some(width) = self.measured.borrow_mut().remove(path) {
            self.gaps.push(Gap {
                at: ix,
                width,
                run: Run::default(),
                is_closed: Default::default(),
            });
        }
    }

    /// A child for a tab, which must be positioned.
    pub fn measure(&self, path: &Path) -> impl IntoElement + use<> {
        let (measured, path) = (self.measured.clone(), path.to_owned());
        canvas(
            move |bounds, _, _| {
                measured.borrow_mut().insert(path, bounds.size.width);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Asks for further frames as long as something moves.
    pub fn slot(&self, path: &Path, ix: usize, count: usize, window: &mut Window, cx: &mut App) -> Slot {
        let gap = window.rem_size() * GAP;
        let mut slot = Slot {
            open: 1.,
            before: px(0.),
            after: px(0.),
        };
        if let Some((run, is_done)) = self.opening.get(path) {
            slot.open = run.sample(motion::SLIDE, window, cx);
            slot.before -= gap * (1. - slot.open);
            is_done.set(slot.open >= 1.);
        }
        for left in &self.gaps {
            // Before the tab that followed it. The last one is followed by none, so it is behind the one before it
            let is_last = ix + 1 == count && left.at >= count;
            if left.at == ix || is_last {
                let share = 1. - left.run.sample(motion::SLIDE, window, cx);
                left.is_closed.set(share <= 0.);
                let width = (left.width + gap) * share;
                if is_last {
                    slot.after += width;
                } else {
                    slot.before += width;
                }
            }
        }
        slot
    }

    /// Forgets what has come to rest. Called before the tabs are laid out.
    pub fn tidy(&mut self, tabs: usize) {
        if tabs == 0 {
            // Nothing is left that could move up
            self.gaps.clear();
        }
        self.opening.retain(|_, (_, is_done)| !is_done.get());
        self.gaps.retain(|gap| !gap.is_closed.get());
    }
}
