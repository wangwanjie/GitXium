//! How the list of commits looks: columns, height of the rows and where the details are. Stored in the settings.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    /// The lines between commits. Only shown while neighbours in the list are neighbours in the history.
    Graph,
    /// Branches and message. Always there, and takes the space the others leave.
    Subject,
    Author,
    Date,
    Id,
}

impl Column {
    pub const ALL: [Self; 5] = [Self::Graph, Self::Subject, Self::Author, Self::Date, Self::Id];

    /// In rems, so that columns grow with the text.
    fn default_width(self) -> f32 {
        match self {
            Self::Graph | Self::Subject => 0.,
            Self::Author => 7.,
            Self::Date => 5.8,
            Self::Id => 5.,
        }
    }

    fn min_width(self) -> f32 {
        match self {
            // Room for one line
            Self::Graph => 1.2,
            _ => MIN_WIDTH,
        }
    }

    fn clamp(self, width: f32) -> f32 {
        width.clamp(self.min_width(), MAX_WIDTH)
    }
}

pub const MIN_WIDTH: f32 = 3.;
pub const MAX_WIDTH: f32 = 30.;
/// Between two columns, in rems.
pub const GAP: f32 = 0.5;
/// What the message keeps while other columns can still give way.
const MESSAGE_WIDTH: f32 = 12.;
/// With less than this for the message, whole columns stay away.
pub const LEAST_MESSAGE: f32 = 8.;
/// What the graph keeps where even the author has given way.
const NARROW_GRAPH: f32 = 3.;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnLayout {
    pub column: Column,
    /// In rems. 0 for a graph as wide as its lines need.
    pub width: f32,
    pub shown: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailPlace {
    Right,
    #[default]
    Below,
    Hidden,
}

impl DetailPlace {
    /// For settings written before the choice existed: nobody's page is rearranged behind their back.
    fn before() -> Self {
        Self::Right
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryLayout {
    /// From left to right.
    columns: Vec<ColumnLayout>,
    pub compact: bool,
    /// Commits the current branch does not contain stand back.
    pub dim: bool,
    #[serde(default = "DetailPlace::before")]
    pub detail: DetailPlace,
    /// Of the details below the list, in pixels.
    pub detail_height: f32,
    /// Of message and files where the diff is beside them, in pixels.
    pub info_width: f32,
    /// Of message and files where the diff is below them, in pixels.
    pub info_height: f32,
    /// How much of message and files the message takes; `None` fits it to its text.
    pub message_share: Option<f32>,
    /// The files of a commit as a tree of folders instead of a plain list.
    pub tree: bool,
}

impl Default for HistoryLayout {
    fn default() -> Self {
        let column = |column: Column| ColumnLayout {
            column,
            width: column.default_width(),
            shown: column != Column::Id,
        };
        Self {
            columns: Column::ALL.map(column).to_vec(),
            compact: false,
            dim: true,
            detail: DetailPlace::default(),
            detail_height: 380.,
            info_width: 380.,
            info_height: 340.,
            message_share: None,
            tree: true,
        }
    }
}

impl HistoryLayout {
    /// The same for settings that know nothing of the layout at all.
    pub fn before() -> Self {
        Self {
            detail: DetailPlace::before(),
            ..Self::default()
        }
    }

    /// All columns, each once, whatever the settings file says.
    pub fn columns(&self) -> Vec<ColumnLayout> {
        let mut columns: Vec<ColumnLayout> = Vec::new();
        for known in self.columns.iter().chain(&Self::default().columns) {
            if columns.iter().any(|column| column.column == known.column) {
                continue;
            }
            let width = if known.width.is_finite() {
                known.width
            } else {
                known.column.default_width()
            };
            let automatic = known.column == Column::Graph && width <= 0.;
            let column = ColumnLayout {
                width: if automatic { 0. } else { known.column.clamp(width) },
                shown: known.shown || known.column == Column::Subject,
                ..*known
            };
            // Settings from before the graph had a column of its own: it was drawn in front of the message
            let message = columns.iter().position(|column| column.column == Column::Subject);
            match message.filter(|_| known.column == Column::Graph && !self.knows(Column::Graph)) {
                Some(ix) => columns.insert(ix, column),
                None => columns.push(column),
            }
        }
        columns
    }

    fn knows(&self, column: Column) -> bool {
        self.columns.iter().any(|known| known.column == column)
    }

    pub fn shown(&self) -> Vec<ColumnLayout> {
        let mut columns = self.columns();
        columns.retain(|column| column.shown);
        columns
    }

    fn edit(&mut self, column: Column, edit: impl FnOnce(&mut ColumnLayout)) {
        let mut columns = self.columns();
        if let Some(known) = columns.iter_mut().find(|known| known.column == column) {
            edit(known);
        }
        self.columns = columns;
    }

    pub fn toggle(&mut self, column: Column) {
        self.edit(column, |column| column.shown ^= true);
    }

    pub fn resize(&mut self, column: Column, width: f32) {
        self.edit(column, |known| known.width = column.clamp(width));
    }

    pub fn reset_width(&mut self, column: Column) {
        self.edit(column, |known| known.width = column.default_width());
    }

    /// Puts a column where another one is.
    pub fn place(&mut self, column: Column, at: Column) {
        let mut columns = self.columns();
        let position =
            |columns: &[ColumnLayout], wanted| columns.iter().position(|known| known.column == wanted);
        if let (Some(from), Some(to)) = (position(&columns, column), position(&columns, at)) {
            let moved = columns.remove(from);
            columns.insert(to, moved);
        }
        self.columns = columns;
    }

    /// Swaps a column with its neighbour on screen. Returns whether there is one.
    pub fn step(&mut self, column: Column, right: bool) -> bool {
        let shown = self.shown();
        let neighbour = shown
            .iter()
            .position(|known| known.column == column)
            .and_then(|ix| {
                let next = if right { Some(ix + 1) } else { ix.checked_sub(1) };
                shown.get(next?)
            });
        if let Some(neighbour) = neighbour {
            self.place(column, neighbour.column);
        }
        neighbour.is_some()
    }

    /// In rems.
    pub fn row_height(&self) -> f32 {
        if self.compact { 1.5 } else { 2. }
    }
}

/// The columns there is room for in a list this wide, with the widths they really have. The message takes what is left.
/// In a narrow list the author gives way first, then the graph. Where that is not enough, whole columns stay away until
/// the list is wider: the message is what tells one commit from another, and the details have everything else.
pub fn fit(columns: &mut Vec<ColumnLayout>, room: f32) {
    for next in [Some(Column::Id), Some(Column::Author), Some(Column::Date), None] {
        let mut tried = columns.clone();
        shrink(&mut tried, room);
        let gone = columns.iter().position(|known| Some(known.column) == next);
        if message_width(&tried, room) >= LEAST_MESSAGE || next.is_none() {
            *columns = tried;
            return;
        }
        if let Some(ix) = gone {
            columns.remove(ix);
        }
    }
}

/// Narrows columns without taking any away.
pub fn shrink(columns: &mut [ColumnLayout], room: f32) {
    let mut missing = MESSAGE_WIDTH - message_width(columns, room);
    for (column, least) in [(Column::Author, MIN_WIDTH), (Column::Graph, NARROW_GRAPH)] {
        if let Some(known) = columns.iter_mut().find(|known| known.column == column) {
            let given = missing.min(known.width - least).max(0.);
            known.width -= given;
            missing -= given;
        }
    }
}

/// What the other columns leave to the message.
fn message_width(columns: &[ColumnLayout], room: f32) -> f32 {
    let others = columns.iter().filter(|known| known.column != Column::Subject);
    let taken: f32 = others.map(|known| known.width + GAP).sum();
    room - taken
}

/// The boundary between two neighbours while it is dragged. Only these two change, so that everything else stays where
/// it is and the boundary stays below the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Boundary {
    left: ColumnLayout,
    right: ColumnLayout,
    /// How much the message can lose.
    spare: f32,
}

impl Boundary {
    /// The one on the left of a column. `columns` are those on screen, with the widths they really have.
    pub fn before(column: Column, columns: &[ColumnLayout], room: f32) -> Option<Self> {
        let ix = columns.iter().position(|known| known.column == column)?;
        Some(Self {
            left: *columns.get(ix.checked_sub(1)?)?,
            right: columns[ix],
            spare: (message_width(columns, room) - MESSAGE_WIDTH).max(0.),
        })
    }

    /// The column a double click sets back: the one whose other side leads away from the message.
    pub fn owner(column: Column, columns: &[ColumnLayout]) -> Option<Column> {
        let place = |wanted| columns.iter().position(|known| known.column == wanted);
        let (ix, message) = (place(column)?, place(Column::Subject)?);
        let owner = if ix <= message { ix.checked_sub(1)? } else { ix };
        Some(columns[owner].column)
    }

    /// Moves it to the right by this much, or to the left, as far as both neighbours allow.
    pub fn move_by(&self, distance: f32, layout: &mut HistoryLayout) {
        // How much a column can lose and gain
        let room = |known: &ColumnLayout| match known.column {
            Column::Subject => (self.spare, f32::MAX),
            column => (
                (known.width - column.min_width()).max(0.),
                (MAX_WIDTH - known.width).max(0.),
            ),
        };
        let ((left_loses, left_gains), (right_loses, right_gains)) = (room(&self.left), room(&self.right));
        let distance = distance.clamp(-left_loses.min(right_gains), left_gains.min(right_loses));
        for (known, change) in [(&self.left, distance), (&self.right, -distance)] {
            if known.column != Column::Subject {
                layout.resize(known.column, known.width + change);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(layout: &HistoryLayout) -> Vec<Column> {
        layout.shown().iter().map(|column| column.column).collect()
    }

    #[test]
    fn columns_are_moved_resized_and_hidden() {
        let mut layout = HistoryLayout::default();
        assert_eq!(
            order(&layout),
            [Column::Graph, Column::Subject, Column::Author, Column::Date]
        );
        layout.toggle(Column::Graph);
        layout.toggle(Column::Id);
        layout.place(Column::Id, Column::Subject);
        assert_eq!(
            order(&layout),
            [Column::Id, Column::Subject, Column::Author, Column::Date]
        );
        layout.toggle(Column::Author);
        // The hidden one in between does not count as a neighbour
        assert!(layout.step(Column::Subject, true));
        assert_eq!(order(&layout), [Column::Id, Column::Date, Column::Subject]);
        assert!(!layout.step(Column::Id, false) && !layout.step(Column::Subject, true));
        layout.resize(Column::Date, 1000.);
        layout.toggle(Column::Subject);
        assert_eq!(layout.shown()[1].width, MAX_WIDTH);
        assert_eq!(order(&layout).len(), 3, "the message cannot be hidden");
    }

    #[test]
    fn odd_settings_are_repaired() {
        let text = r#"{"columns": [
            {"column": "date", "width": -4, "shown": true},
            {"column": "date", "width": 9, "shown": false},
            {"column": "subject", "width": 0, "shown": false}
        ]}"#;
        let layout: HistoryLayout = serde_json::from_str(text).expect("read");
        assert_eq!(
            order(&layout),
            [Column::Date, Column::Graph, Column::Subject, Column::Author]
        );
        assert_eq!(layout.shown()[0].width, MIN_WIDTH);
        assert!(layout.dim);
    }

    #[test]
    fn settings_without_a_column_for_the_graph_keep_their_order_and_widths() {
        let text = r#"{"columns": [
            {"column": "id", "width": 6, "shown": true},
            {"column": "subject", "width": 0, "shown": true},
            {"column": "date", "width": 19.5, "shown": true},
            {"column": "author", "width": 9, "shown": false}
        ]}"#;
        let mut layout: HistoryLayout = serde_json::from_str(text).expect("read");
        let columns: Vec<_> = layout
            .columns()
            .iter()
            .map(|known| (known.column, known.width, known.shown))
            .collect();
        assert_eq!(
            columns,
            [
                (Column::Id, 6., true),
                (Column::Graph, 0., true),
                (Column::Subject, MIN_WIDTH, true),
                (Column::Date, 19.5, true),
                (Column::Author, 9., false),
            ]
        );
        // Once moved it stays where it was put, also after it was stored
        layout.place(Column::Graph, Column::Date);
        layout.toggle(Column::Graph);
        let text = serde_json::to_string(&layout).expect("write");
        let mut again: HistoryLayout = serde_json::from_str(&text).expect("read");
        assert_eq!(again.columns(), layout.columns());
        again.toggle(Column::Graph);
        assert_eq!(
            order(&again),
            [Column::Id, Column::Subject, Column::Date, Column::Graph]
        );
    }

    /// Left edges of the columns, as rows and header place them.
    fn edges(layout: &HistoryLayout, room: f32) -> Vec<(Column, f32)> {
        let mut columns = layout.shown();
        for known in &mut columns {
            if known.width == 0. {
                known.width = 2.4;
            }
        }
        shrink(&mut columns, room);
        let message = message_width(&columns, room);
        let mut x = 0.;
        let mut edges = vec![];
        for known in columns {
            edges.push((known.column, x));
            x += GAP
                + if known.column == Column::Subject {
                    message
                } else {
                    known.width
                };
        }
        edges
    }

    #[test]
    fn a_boundary_follows_the_pointer_in_every_order() {
        use Column::{Author, Date, Graph, Id, Subject};
        let orders = [
            [Graph, Subject, Author, Date, Id],
            [Id, Date, Subject, Graph, Author],
            [Author, Graph, Date, Id, Subject],
            [Subject, Id, Author, Graph, Date],
        ];
        for columns in orders {
            for hidden in [None, Some(Graph), Some(Author), Some(Date), Some(Id)] {
                // Wide, and so narrow that the author has given way
                for room in [90., 27.] {
                    let layout = HistoryLayout {
                        columns: columns
                            .iter()
                            .map(|column| ColumnLayout {
                                column: *column,
                                width: column.default_width(),
                                shown: Some(*column) != hidden,
                            })
                            .collect(),
                        ..HistoryLayout::default()
                    };
                    let before = edges(&layout, room);
                    let mut shown = layout.shown();
                    for known in &mut shown {
                        if known.width == 0. {
                            known.width = 2.4;
                        }
                    }
                    shrink(&mut shown, room);
                    for ix in 1..shown.len() {
                        let boundary = Boundary::before(shown[ix].column, &shown, room).expect("inside");
                        for distance in [-0.7, 0.7] {
                            let mut moved = layout.clone();
                            boundary.move_by(distance, &mut moved);
                            let after = edges(&moved, room);
                            let shift = after[ix].1 - before[ix].1;
                            let about =
                                format!("{columns:?} without {hidden:?} in {room}, {ix} by {distance}");
                            if room > 50. {
                                let last = after.iter().zip(&before).enumerate();
                                for (other, (after, before)) in last {
                                    let wanted = if other == ix { distance } else { 0. };
                                    assert!((after.1 - before.1 - wanted).abs() < 0.01, "{about}");
                                }
                            }
                            // Where there is no room it stops, but never runs ahead or away
                            assert!(shift * distance > -0.01 && shift.abs() < 0.71, "{about}: {shift}");
                        }
                    }
                    assert_eq!(Boundary::before(shown[0].column, &shown, room), None);
                }
            }
        }
    }

    #[test]
    fn a_double_click_sets_each_column_back() {
        let mut layout = HistoryLayout::default();
        layout.toggle(Column::Id);
        layout.place(Column::Author, Column::Graph);
        let shown = layout.shown();
        let owners: Vec<_> = shown
            .iter()
            .filter_map(|known| Boundary::owner(known.column, &shown))
            .collect();
        assert_eq!(owners, [Column::Author, Column::Graph, Column::Date, Column::Id]);
        layout.resize(Column::Graph, 9.);
        layout.reset_width(Column::Graph);
        assert_eq!(layout.shown()[1].width, 0.);
    }

    #[test]
    fn a_narrow_list_leaves_the_message_readable() {
        let mut columns = HistoryLayout::default().shown();
        columns[0].width = 10.;
        let widths = |columns: &[ColumnLayout]| columns.iter().map(|known| known.width).collect::<Vec<_>>();
        fit(&mut columns, 60.);
        assert_eq!(widths(&columns), [10., MIN_WIDTH, 7., 5.8]);
        shrink(&mut columns, 30.);
        assert_eq!(columns[2].width, MIN_WIDTH);
        assert!(
            (message_width(&columns, 30.) - MESSAGE_WIDTH).abs() < 0.01 || columns[0].width == NARROW_GRAPH
        );
        // Nothing is left to give
        shrink(&mut columns, 10.);
        assert_eq!((columns[0].width, columns[2].width), (NARROW_GRAPH, MIN_WIDTH));
    }

    #[test]
    fn columns_stay_away_where_the_message_would_not_fit() {
        use Column::{Author, Date, Graph, Id, Subject};
        let mut layout = HistoryLayout::default();
        layout.toggle(Id);
        layout.resize(Graph, 3.);
        let fitted = |room: f32| {
            let mut columns = layout.shown();
            fit(&mut columns, room);
            columns
        };
        let names = |room: f32| -> Vec<Column> { fitted(room).iter().map(|known| known.column).collect() };
        assert_eq!(names(60.), [Graph, Subject, Author, Date, Id]);
        assert_eq!(names(24.), [Graph, Subject, Author, Date]);
        assert_eq!(names(19.), [Graph, Subject, Date]);
        assert_eq!(names(13.), [Graph, Subject]);
        for room in 12..80 {
            let columns = fitted(room as f32);
            let left = message_width(&columns, room as f32);
            assert!(left >= LEAST_MESSAGE, "{left} in {room}");
        }
        // Nothing more can go, however little there is
        assert_eq!(names(2.), [Graph, Subject]);
    }

    #[test]
    fn details_begin_below_but_stay_where_they_were() {
        assert_eq!(HistoryLayout::default().detail, DetailPlace::Below);
        let read = |text: &str| serde_json::from_str::<HistoryLayout>(text).expect("read").detail;
        assert_eq!(read(r#"{"compact": true}"#), DetailPlace::Right);
        assert_eq!(read(r#"{"detail": "right"}"#), DetailPlace::Right);
        assert_eq!(read(r#"{"detail": "hidden"}"#), DetailPlace::Hidden);
        let settings = |text: &str| serde_json::from_str::<crate::settings::Settings>(text).expect("read");
        assert_eq!(settings("{}").history.detail, DetailPlace::Right);
        assert_eq!(
            crate::settings::Settings::default().history.detail,
            DetailPlace::Below
        );
    }
}
