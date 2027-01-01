//! How the screens of one terminal tab share its area. Plain data: positions are fractions of the area, and views
//! turn them into pixels.

/// Neither side of a divider becomes smaller than this part of what they share.
const MIN_SHARE: f32 = 0.1;
/// More screens in one tab could not be read any more.
pub const MAX_PANES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Side by side.
    Row,
    /// One above the other.
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toward {
    Left,
    Right,
    Up,
    Down,
}

/// Part of an area whose sides have the length 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const WHOLE: Self = Self {
        x: 0.,
        y: 0.,
        width: 1.,
        height: 1.,
    };

    fn halves(self, axis: Axis, share: f32) -> (Self, Self) {
        match axis {
            Axis::Row => {
                let width = self.width * share;
                (
                    Self { width, ..self },
                    Self {
                        x: self.x + width,
                        width: self.width - width,
                        ..self
                    },
                )
            }
            Axis::Column => {
                let height = self.height * share;
                (
                    Self { height, ..self },
                    Self {
                        y: self.y + height,
                        height: self.height - height,
                        ..self
                    },
                )
            }
        }
    }

    fn right(self) -> f32 {
        self.x + self.width
    }

    fn bottom(self) -> f32 {
        self.y + self.height
    }

    /// The same with rows and columns exchanged.
    fn turned(self) -> Self {
        Self {
            x: self.y,
            y: self.x,
            width: self.height,
            height: self.width,
        }
    }
}

/// A line between two sides that can be dragged. The number stays valid until the layout changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Divider {
    pub number: usize,
    pub axis: Axis,
    /// The area both sides share.
    pub area: Rect,
    /// The part of it the first side has.
    pub share: f32,
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Pane(u64),
    Split {
        axis: Axis,
        share: f32,
        sides: Box<(Node, Node)>,
    },
}

/// Never empty: a tab without a screen is closed.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout(Node);

impl Layout {
    pub fn new(pane: u64) -> Self {
        Self(Node::Pane(pane))
    }

    /// Divides the area of a pane and gives the right or lower half to a new one. `false` when there is no such pane
    /// or there are too many already.
    pub fn split(&mut self, pane: u64, axis: Axis, new: u64) -> bool {
        if self.panes().len() >= MAX_PANES {
            return false;
        }
        let Some(node) = self.0.find(pane) else {
            return false;
        };
        *node = Node::Split {
            axis,
            share: 0.5,
            sides: Box::new((Node::Pane(pane), Node::Pane(new))),
        };
        true
    }

    /// Takes a pane out and gives its area to the other side. Returns the pane before it, or after it when it was the
    /// first, and `None` when it was the last one left, which stays.
    pub fn remove(&mut self, pane: u64) -> Option<u64> {
        let panes = self.panes();
        let ix = panes.iter().position(|known| *known == pane)?;
        let next = if ix > 0 { ix - 1 } else { 1 };
        self.0.remove(pane).then(|| panes.get(next).copied())?
    }

    /// All panes with their places, from left to right and top to bottom.
    pub fn places(&self) -> Vec<(u64, Rect)> {
        let mut places = Vec::new();
        self.0.visit(
            Rect::WHOLE,
            &mut |pane, area| places.push((pane, area)),
            &mut |_| {},
        );
        places
    }

    pub fn panes(&self) -> Vec<u64> {
        self.places().into_iter().map(|(pane, _)| pane).collect()
    }

    pub fn dividers(&self) -> Vec<Divider> {
        let mut dividers = Vec::new();
        self.0.visit(Rect::WHOLE, &mut |_, _| {}, &mut |mut divider| {
            divider.number = dividers.len();
            dividers.push(divider);
        });
        dividers
    }

    /// Gives the first side of a divider this part of the shared area.
    pub fn set_share(&mut self, number: usize, wanted: f32) {
        let mut left = number;
        if wanted.is_finite()
            && let Some(share) = self.0.share(&mut left)
        {
            *share = wanted.clamp(MIN_SHARE, 1. - MIN_SHARE);
        }
    }

    /// The pane a step away: the closest one in that direction, and of several the one with the longest common edge.
    pub fn neighbour(&self, pane: u64, toward: Toward) -> Option<u64> {
        let turned = matches!(toward, Toward::Up | Toward::Down);
        let backward = matches!(toward, Toward::Left | Toward::Up);
        // Everything below only thinks of left and right
        let places = self.places().into_iter();
        let places: Vec<(u64, Rect)> = places
            .map(|(pane, area)| (pane, if turned { area.turned() } else { area }))
            .collect();
        let (_, from) = *places.iter().find(|(known, _)| *known == pane)?;
        let common = |area: &Rect| area.bottom().min(from.bottom()) - area.y.max(from.y);
        // Positions are sums of fractions
        const NEAR: f32 = 1e-4;
        let touches = |area: &Rect| {
            let gap = if backward {
                from.x - area.right()
            } else {
                area.x - from.right()
            };
            gap.abs() < NEAR && common(area) > NEAR
        };
        places
            .iter()
            .filter(|(_, area)| touches(area))
            // Of equal ones the first counts, but `max_by` returns the last
            .rev()
            .max_by(|(_, a), (_, b)| common(a).total_cmp(&common(b)))
            .map(|(pane, _)| *pane)
    }
}

impl Node {
    fn find(&mut self, pane: u64) -> Option<&mut Self> {
        if *self == Self::Pane(pane) {
            return Some(self);
        }
        match self {
            Self::Pane(_) => None,
            Self::Split { sides, .. } => {
                let (first, second) = &mut **sides;
                first.find(pane).or_else(|| second.find(pane))
            }
        }
    }

    fn remove(&mut self, pane: u64) -> bool {
        let Self::Split { sides, .. } = self else {
            return false;
        };
        let (first, second) = &mut **sides;
        let other = if *first == Self::Pane(pane) {
            second
        } else if *second == Self::Pane(pane) {
            first
        } else {
            return first.remove(pane) || second.remove(pane);
        };
        let other = std::mem::replace(other, Self::Pane(pane));
        *self = other;
        true
    }

    fn visit(&self, area: Rect, pane: &mut dyn FnMut(u64, Rect), divider: &mut dyn FnMut(Divider)) {
        match self {
            Self::Pane(id) => pane(*id, area),
            Self::Split { axis, share, sides } => {
                divider(Divider {
                    number: 0,
                    axis: *axis,
                    area,
                    share: *share,
                });
                let (first, second) = area.halves(*axis, *share);
                sides.0.visit(first, pane, divider);
                sides.1.visit(second, pane, divider);
            }
        }
    }

    /// Finds a divider, counted in the order `visit` comes by.
    fn share(&mut self, left: &mut usize) -> Option<&mut f32> {
        let Self::Split { share, sides, .. } = self else {
            return None;
        };
        if *left == 0 {
            return Some(share);
        }
        *left -= 1;
        let (first, second) = &mut **sides;
        first.share(left).or_else(|| second.share(left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ```text
    /// 1 | 2
    ///   |---
    ///   | 3|4
    /// ```
    fn sample() -> Layout {
        let mut layout = Layout::new(1);
        assert!(layout.split(1, Axis::Row, 2));
        assert!(layout.split(2, Axis::Column, 3));
        assert!(layout.split(3, Axis::Row, 4));
        layout
    }

    #[test]
    fn a_split_halves_the_area_of_one_pane() {
        let layout = sample();
        let area = |x, y, width, height| Rect { x, y, width, height };
        assert_eq!(
            layout.places(),
            [
                (1, area(0., 0., 0.5, 1.)),
                (2, area(0.5, 0., 0.5, 0.5)),
                (3, area(0.5, 0.5, 0.25, 0.5)),
                (4, area(0.75, 0.5, 0.25, 0.5)),
            ]
        );
        let total: f32 = layout
            .places()
            .iter()
            .map(|(_, area)| area.width * area.height)
            .sum();
        assert!((total - 1.).abs() < 1e-6);
    }

    #[test]
    fn unknown_and_too_many_panes_are_refused() {
        let mut layout = Layout::new(1);
        assert!(!layout.split(9, Axis::Row, 2));
        assert_eq!(layout, Layout::new(1));
        for pane in 2..=MAX_PANES as u64 {
            assert!(layout.split(1, Axis::Row, pane));
        }
        assert!(!layout.split(1, Axis::Row, 99));
        assert_eq!(layout.panes().len(), MAX_PANES);
    }

    #[test]
    fn a_closed_pane_leaves_its_area_to_the_other_side() {
        let mut layout = sample();
        assert_eq!(layout.remove(9), None);
        assert_eq!(layout.remove(3), Some(2));
        assert_eq!(layout.places()[2].1.width, 0.5);
        // What is next to it can be divided itself
        assert_eq!(layout.remove(1), Some(2));
        assert_eq!(layout.panes(), [2, 4]);
        assert_eq!(layout.remove(2), Some(4));
        assert_eq!(layout.remove(4), None);
        assert_eq!(layout, Layout::new(4));
    }

    #[test]
    fn steps_lead_to_what_is_seen_there() {
        let layout = sample();
        for (from, toward, to) in [
            (1, Toward::Left, None),
            (1, Toward::Up, None),
            (2, Toward::Left, Some(1)),
            (2, Toward::Down, Some(3)),
            (3, Toward::Left, Some(1)),
            (3, Toward::Right, Some(4)),
            (4, Toward::Up, Some(2)),
            (4, Toward::Right, None),
            (9, Toward::Left, None),
        ] {
            assert_eq!(layout.neighbour(from, toward), to, "{from} {toward:?}");
        }
        // Of several the one that takes up most of the edge
        let mut layout = sample();
        layout.set_share(1, 0.3);
        assert_eq!(layout.neighbour(1, Toward::Right), Some(3));
        layout.set_share(1, 0.7);
        assert_eq!(layout.neighbour(1, Toward::Right), Some(2));
    }

    #[test]
    fn dividers_move_within_limits() {
        let mut layout = sample();
        let dividers = layout.dividers();
        let axes: Vec<_> = dividers
            .iter()
            .map(|divider| (divider.number, divider.axis))
            .collect();
        assert_eq!(axes, [(0, Axis::Row), (1, Axis::Column), (2, Axis::Row)]);
        layout.set_share(2, 0.8);
        assert_eq!(layout.dividers()[2].share, 0.8);
        layout.set_share(0, -3.);
        assert_eq!(layout.dividers()[0].share, MIN_SHARE);
        layout.set_share(0, 7.);
        assert_eq!(layout.dividers()[0].share, 1. - MIN_SHARE);
        let before = layout.clone();
        layout.set_share(0, f32::NAN);
        layout.set_share(3, 0.5);
        assert_eq!(layout, before);
    }
}
