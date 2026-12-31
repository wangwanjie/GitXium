//! How the list of commits looks: columns, height of the rows and where the details are. Stored in the settings.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    /// Graph, branches and message. Always there, and takes the space the others leave.
    Subject,
    Author,
    Date,
    Id,
}

impl Column {
    pub const ALL: [Self; 4] = [Self::Subject, Self::Author, Self::Date, Self::Id];

    /// In rems, so that columns grow with the text.
    fn default_width(self) -> f32 {
        match self {
            Self::Subject => 0.,
            Self::Author => 7.,
            Self::Date => 5.8,
            Self::Id => 5.,
        }
    }
}

pub const MIN_WIDTH: f32 = 3.;
pub const MAX_WIDTH: f32 = 30.;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnLayout {
    pub column: Column,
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
            columns.push(ColumnLayout {
                width: width.clamp(MIN_WIDTH, MAX_WIDTH),
                shown: known.shown || known.column == Column::Subject,
                ..*known
            });
        }
        columns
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
        self.edit(column, |column| column.width = width.clamp(MIN_WIDTH, MAX_WIDTH));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn order(layout: &HistoryLayout) -> Vec<Column> {
        layout.shown().iter().map(|column| column.column).collect()
    }

    #[test]
    fn columns_are_moved_resized_and_hidden() {
        let mut layout = HistoryLayout::default();
        assert_eq!(order(&layout), [Column::Subject, Column::Author, Column::Date]);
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
        assert_eq!(order(&layout), [Column::Date, Column::Subject, Column::Author]);
        assert_eq!(layout.shown()[0].width, MIN_WIDTH);
        assert!(layout.dim);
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
