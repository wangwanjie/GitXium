//! What a tab takes along when it moves to another window. Views belong to the window they were made for, so they are
//! made again there and get back what the user had chosen and written.

use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
};

use gitxium_core::model::FileChange;
use serde::{Deserialize, Serialize};

use super::{
    commit_box::CommitDraft,
    diff_pane::DiffLook,
    hosting::HostingLook,
    journal::JournalLook,
    rescue::RescueLook,
    sidebar::{Page, SidebarLook},
    simple::OpenVersion,
    workspace::{FileSpec, Trail},
};
use crate::state::{HistoryScope, filter::FilterForm, repo::Widths};

/// Where the user was in a tab. Holds nothing that was written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabView {
    pub page: Page,
    /// The changed file that is shown, and whether it is the staged version.
    pub file: Option<String>,
    pub staged: bool,
    /// Filter of the list of changes.
    pub filter: String,
    /// Selected commit of the history, and what the history is searched for.
    pub commit: Option<String>,
    pub search: String,
    pub search_content: bool,
    pub search_regex: bool,
    pub scope: HistoryScope,
    pub conditions: FilterForm,
    pub widths: Widths,
    /// The terminals are shown instead of the repository.
    pub terminal: bool,
    /// The terminals are shown below the page, or were before they took its place.
    pub terminal_panel: bool,
    pub sidebar: SidebarLook,
    /// Folders closed in the list of changes of simple mode.
    pub closed_folders: BTreeSet<String>,
    /// The file of the selected commit whose diff is open.
    pub commit_file: Option<String>,
    /// The version that is open in simple mode.
    pub version: Option<OpenVersion>,
    /// The page about a file that is open over the page.
    pub over: Option<FileSpec>,
    pub journal: JournalLook,
    pub rescue: RescueLook,
    pub hosting: HostingLook,
    /// How the diffs next to the changes and next to the history are shown.
    pub changes_diff: DiffLook,
    pub history_diff: DiffLook,
}

impl TabView {
    /// For a repository that is opened anew: how the user arranged it, but not what they were looking at.
    pub fn arrangement(&self) -> Self {
        Self {
            sidebar: self.sidebar.without_search(),
            closed_folders: self.closed_folders.clone(),
            ..Self::default()
        }
    }
}

/// Work of the simple view of changes that is not saved anywhere.
#[derive(Default)]
pub struct SimpleWork {
    pub excluded: HashSet<String>,
    pub settled: bool,
    pub arrived: HashSet<String>,
    /// The files the choices were made for; others are new to the user.
    pub files: Arc<Vec<FileChange>>,
    pub message: CommitDraft,
}

/// The same for professional mode, where the index holds the choice of files.
#[derive(Default)]
pub struct ProfessionalWork {
    pub message: CommitDraft,
}

/// Each mode has its own work, and only the mode in use has views to put it into.
#[derive(Default)]
pub struct Luggage {
    pub view: TabView,
    /// The open page about a file, and where back and forward lead.
    pub trail: Trail,
    pub simple: Option<SimpleWork>,
    pub professional: Option<ProfessionalWork>,
}
