//! Persistent preferences, stored as one JSON file. Windows and tabs are in `session`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use gitxium_core::{
    ai::AiSettings,
    library::{
        Edit, Shelf,
        shelf::{self, FILE, MAX_RECENT},
    },
    model::Whitespace,
    recap,
    safety::CheckOptions,
};
pub use gitxium_core::{
    config::{dir as config_dir, write_atomically},
    library::RecentRepo,
};
use gitxium_i18n::Language;
use gpui_kit::{App, AppContext as _, Global, Task};
use serde::{Deserialize, Serialize};

use crate::{
    desktop::Desktop,
    session::{TabSession, WindowSession},
    state::{filter::RepoFilters, history_layout::HistoryLayout},
    stored,
    views::browse::BrowseLook,
};

/// Where a file goes that could not be read, at least not as a whole.
const BROKEN: &str = "settings.broken.json";
const MAX_IDENTITIES: usize = 6;
const MAX_ENCODINGS: usize = 500;
const MAX_SILENT: usize = 500;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

/// What Space does in lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceKey {
    /// Opens the quick preview.
    #[default]
    Preview,
    /// Stages or ticks, as in 0.1.
    Classic,
}

impl SpaceKey {
    /// For settings written before the choice existed: nobody's habits change behind their back.
    fn before() -> Self {
        Self::Classic
    }
}

/// What is emphasized within changed lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Emphasis {
    /// Only the line as a whole.
    Line,
    #[default]
    Word,
    Character,
}

/// The encoding chosen for a file, which Git does not record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KnownEncoding {
    pub repo: PathBuf,
    pub path: String,
    pub encoding: String,
}

/// A name and email used before, offered again to switch between work and private projects.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KnownIdentity {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Locale code; `None` follows the system.
    pub language: Option<String>,
    pub appearance: Appearance,
    pub light_theme: String,
    pub dark_theme: String,
    /// Simple mode hides the graph, the index and rebasing.
    pub simple: bool,
    pub split_diff: bool,
    pub wrap_diff: bool,
    /// Shows both versions of a conflict above the result instead of beside it.
    pub stacked_conflicts: bool,
    /// Shows the common ancestor of a conflict as well.
    pub conflict_base: bool,
    /// What is looked for before a commit.
    pub checks: CheckOptions,
    pub diff_emphasis: Emphasis,
    /// An overview of all changes next to a diff.
    pub diff_overview: bool,
    /// Unchanged lines shown around each change.
    pub diff_context: usize,
    /// What a diff ignores when it is opened; each one can be changed on its own.
    pub diff_whitespace: Whitespace,
    /// New messages get a `Signed-off-by` line.
    pub sign_off: bool,
    /// Latest first.
    pub encodings: Vec<KnownEncoding>,
    /// Repositories that work without some of their submodules. Latest first.
    pub silent_submodules: Vec<PathBuf>,
    #[serde(default = "SpaceKey::before")]
    pub space: SpaceKey,
    /// Told once that Space can be changed.
    pub space_explained: bool,
    /// The shortcut scheme by its ID in `actions::schemes`; `None` until the user chooses one.
    pub key_scheme: Option<String>,
    /// Told once that the default keys have changed. Only whoever knew the old ones needs to hear it.
    #[serde(default)]
    pub scheme_explained: bool,
    /// The user's own keys by command id; an empty list means none.
    pub keymap: BTreeMap<String, Vec<String>>,
    pub sidebar_width: f32,
    /// The sidebar of professional mode is folded away.
    pub sidebar_hidden: bool,
    pub detail_width: f32,
    pub files_width: f32,
    /// Sizes of the first parts of the other split views, in pixels, by `views::common::Split`.
    pub splits: BTreeMap<String, f32>,
    pub ai: AiSettings,
    /// Minutes between background fetches; 0 switches them off.
    pub auto_fetch_minutes: u32,
    /// Latest first.
    pub identities: Vec<KnownIdentity>,
    pub recent: Vec<RecentRepo>,
    /// Tabs of the only window that versions up to 0.1 had. They move to the session file; see `session::load`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub open_tabs: Vec<PathBuf>,
    pub active_tab: usize,
    /// Columns, rows and details of the history.
    pub history: HistoryLayout,
    /// Saved and recent history filters of each repository.
    pub filters: Vec<RepoFilters>,
    /// Addresses and form of work recaps. The command line reads it as well.
    pub recap: recap::Preferences,
    /// What the window with the files of a version shows.
    pub browse: BrowseLook,
    /// Fonts, tools, the arrangement of the home page and custom actions.
    pub desktop: Desktop,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: None,
            appearance: Appearance::System,
            light_theme: crate::themes::DEFAULT_LIGHT.into(),
            dark_theme: crate::themes::DEFAULT_DARK.into(),
            simple: false,
            split_diff: false,
            wrap_diff: false,
            stacked_conflicts: false,
            conflict_base: false,
            checks: CheckOptions::default(),
            diff_emphasis: Emphasis::default(),
            diff_overview: true,
            diff_context: 3,
            diff_whitespace: Whitespace::Exact,
            sign_off: false,
            encodings: Vec::new(),
            silent_submodules: Vec::new(),
            space: SpaceKey::default(),
            space_explained: false,
            key_scheme: None,
            scheme_explained: true,
            keymap: BTreeMap::new(),
            sidebar_width: 220.,
            sidebar_hidden: false,
            detail_width: 460.,
            files_width: 320.,
            splits: BTreeMap::new(),
            ai: AiSettings::default(),
            auto_fetch_minutes: 10,
            identities: Vec::new(),
            recent: Vec::new(),
            open_tabs: Vec::new(),
            active_tab: 0,
            history: HistoryLayout::default(),
            filters: Vec::new(),
            recap: recap::Preferences::default(),
            browse: BrowseLook::default(),
            desktop: Desktop::default(),
        }
    }
}

impl Settings {
    /// The one window of an older version as a session.
    pub fn legacy_window(&self) -> Option<WindowSession> {
        let tabs: Vec<TabSession> = self
            .open_tabs
            .iter()
            .map(|path| TabSession {
                path: path.clone(),
                ..TabSession::default()
            })
            .collect();
        // Out of range meant the home page
        let active = Some(self.active_tab).filter(|active| *active < tabs.len());
        (!tabs.is_empty()).then(|| WindowSession {
            tabs,
            active,
            ..WindowSession::default()
        })
    }

    pub fn encoding_of(&self, repo: &Path, path: &str) -> Option<&str> {
        let known = self.encodings.iter();
        let mut known = known.filter(|known| known.path == path && known.repo == repo);
        known.next().map(|known| known.encoding.as_str())
    }

    /// `None` goes back to recognizing the encoding.
    pub fn remember_encoding(&mut self, repo: &Path, path: &str, encoding: Option<String>) {
        self.encodings
            .retain(|known| known.path != path || known.repo != repo);
        if let Some(encoding) = encoding {
            let known = KnownEncoding {
                repo: repo.to_owned(),
                path: path.to_owned(),
                encoding,
            };
            self.encodings.insert(0, known);
            self.encodings.truncate(MAX_ENCODINGS);
        }
    }

    /// Whether submodules that are not downloaded are no news here.
    pub fn is_silent_about_submodules(&self, repo: &Path) -> bool {
        self.silent_submodules.iter().any(|known| known == repo)
    }

    pub fn silence_submodules(&mut self, repo: &Path) {
        self.silent_submodules.retain(|known| known != repo);
        self.silent_submodules.insert(0, repo.to_owned());
        self.silent_submodules.truncate(MAX_SILENT);
    }

    pub fn remember_identity(&mut self, person: KnownIdentity) {
        self.identities.retain(|known| *known != person);
        self.identities.insert(0, person);
        self.identities.truncate(MAX_IDENTITIES);
    }
}

/// Loaded settings plus where they are stored.
pub struct AppSettings {
    pub values: Settings,
    dir: PathBuf,
    /// Newest revision handed to a writer, so a slow older write can never win.
    revision: Arc<AtomicU64>,
    write_lock: Arc<Mutex<()>>,
    /// Changes last only as long as this process.
    borrowed: bool,
    /// There was no file, so nobody has used the application here before.
    new: bool,
}

impl Global for AppSettings {}

impl AppSettings {
    /// Reads settings before the first window opens. Values this version does not know fall back to defaults, as does
    /// a broken file as a whole; the file is kept aside then instead of being overwritten.
    pub fn load(dir: PathBuf) -> Self {
        let path = dir.join(FILE);
        if let Some(values) = arranged_before_use(&path) {
            return Self {
                values,
                new: true,
                ..Self::borrow_nothing(dir)
            };
        }
        let values = match std::fs::read(&path) {
            Ok(bytes) => stored::read(&bytes, &path, BROKEN).unwrap_or_else(|| Settings {
                // Whoever has a settings file has used the application before
                space: SpaceKey::before(),
                scheme_explained: false,
                ..Settings::default()
            }),
            Err(_) => Settings::default(),
        };
        Self {
            new: !path.exists() && !dir.join(BROKEN).exists(),
            values,
            dir,
            revision: Arc::default(),
            write_lock: Arc::default(),
            borrowed: false,
        }
    }

    /// The settings of the application for a process next to it. The file belongs to the application, which may change
    /// it any moment, so nothing is ever written.
    pub fn borrow(dir: PathBuf) -> Self {
        let bytes = std::fs::read(dir.join(FILE)).ok();
        let values = bytes.and_then(|bytes| {
            let whole = serde_json::from_slice(&bytes).ok();
            whole.or_else(|| stored::salvage(&bytes))
        });
        Self {
            values: values.unwrap_or_default(),
            dir,
            revision: Arc::default(),
            write_lock: Arc::default(),
            borrowed: true,
            new: false,
        }
    }

    fn borrow_nothing(dir: PathBuf) -> Self {
        Self {
            values: Settings::default(),
            dir,
            revision: Arc::default(),
            write_lock: Arc::default(),
            borrowed: false,
            new: false,
        }
    }

    /// Whether this is the first start. Only the first answer can be yes.
    pub fn take_new(&mut self) -> bool {
        std::mem::take(&mut self.new)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn save(&self, cx: &App) -> Task<()> {
        if self.borrowed {
            return Task::ready(());
        }
        let Ok(bytes) = serde_json::to_vec_pretty(&self.values) else {
            return Task::ready(());
        };
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        let (latest, lock, dir) = (self.revision.clone(), self.write_lock.clone(), self.dir.clone());
        cx.background_spawn(async move {
            let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if latest.load(Ordering::SeqCst) != revision {
                return;
            }
            // Losing a preference is harmless, so a failed write must not interrupt the user
            let _ = write_atomically(&dir, FILE, &bytes);
        })
    }
}

pub fn settings(cx: &App) -> &Settings {
    &cx.global::<AppSettings>().values
}

/// Changes settings, notifies observers and saves in the background. Does nothing when unchanged.
pub fn update_settings(cx: &mut App, edit: impl FnOnce(&mut Settings)) {
    let mut values = settings(cx).clone();
    edit(&mut values);
    if values == *settings(cx) {
        return;
    }
    cx.global_mut::<AppSettings>().values = values;
    cx.global::<AppSettings>().save(cx).detach();
}

/// Puts a repository first in the recent list.
pub fn remember_repo(cx: &mut App, repo: RecentRepo) {
    update_settings(cx, |settings| {
        settings.recent.retain(|other| other.path != repo.path);
        settings.recent.insert(0, repo);
        settings.recent.truncate(MAX_RECENT);
    });
}

/// Puts repositories first in the recent list without opening them. What is known about them is kept.
pub fn list_repos(cx: &mut App, paths: &[PathBuf]) {
    if !paths.is_empty() {
        update_settings(cx, |settings| shelf::list_first(&mut settings.recent, paths));
    }
}

/// Changes the list of repositories for another process. The task ends once that is saved.
pub fn arrange_for_others(cx: &mut App, edits: &[Edit]) -> gitxium_core::Result<(Shelf, Task<()>)> {
    let known = settings(cx);
    let mut shelf = Shelf {
        recent: known.recent.clone(),
        library: known.desktop.library.clone(),
    };
    shelf.apply(edits)?;
    let changed = shelf.clone();
    update_settings(cx, |settings| {
        settings.recent = changed.recent;
        settings.desktop.library = changed.library;
    });
    // A write that is still going on is older than this one and gives way
    let saved = cx.global::<AppSettings>().save(cx);
    Ok((shelf, saved))
}

/// The settings when the command line listed repositories before the application was ever used. Everything else is as
/// for a first start.
fn arranged_before_use(file: &Path) -> Option<Settings> {
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    if stored[shelf::UNUSED] != true {
        return None;
    }
    let mut values = Settings {
        recent: serde_json::from_value(stored["recent"].clone()).unwrap_or_default(),
        ..Settings::default()
    };
    values.desktop.library = serde_json::from_value(stored["desktop"]["library"].clone()).unwrap_or_default();
    Some(values)
}

/// Applies the chosen language to our texts and to the component library's own texts.
pub fn apply_language(cx: &App) {
    match settings(cx).language.as_deref().and_then(Language::from_locale) {
        Some(language) => gitxium_i18n::set_language(language),
        None => gitxium_i18n::follow_system(),
    }
    gpui_kit::component::set_locale(match gitxium_i18n::current_language() {
        Language::ZhHans => "zh-CN",
        Language::ZhHant => "zh-TW",
        Language::En => "en",
        Language::Ja => "ja",
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_settings_fall_back_and_are_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("settings.json"), "{ nope").expect("write");
        let loaded = AppSettings::load(dir.path().into());
        assert_eq!(loaded.values.space, SpaceKey::Classic);
        assert!(!loaded.values.simple);
        assert!(dir.path().join("settings.broken.json").exists());
    }

    #[test]
    fn a_value_of_another_version_costs_nothing_else() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("settings.json");
        let mut chosen = Settings {
            light_theme: "GitXium Sea Salt".into(),
            recent: vec![RecentRepo {
                path: "/repo".into(),
                ..RecentRepo::default()
            }],
            ..Settings::default()
        };
        chosen.desktop.library.groups = vec![gitxium_core::library::Group {
            name: "Work".into(),
            collapsed: true,
        }];
        chosen.history.compact = true;
        let mut stored = serde_json::to_value(&chosen).expect("value");
        // As 0.3.5 did to 0.3.4 with the column of the graph
        let later = serde_json::json!({"column": "later", "width": 4.0, "shown": true});
        let columns = stored["history"]["columns"].as_array_mut().expect("columns");
        columns.insert(0, later);
        let bytes = serde_json::to_vec(&stored).expect("write");
        std::fs::write(&file, &bytes).expect("write");

        assert_eq!(AppSettings::borrow(dir.path().into()).values, chosen);
        assert!(!dir.path().join(BROKEN).exists());
        let mut loaded = AppSettings::load(dir.path().into());
        assert_eq!(loaded.values, chosen);
        assert!(!loaded.take_new());
        // The next change overwrites the file, so what was left out is only in the copy
        assert_eq!(std::fs::read(dir.path().join(BROKEN)).expect("copy"), bytes);
        assert!(file.exists());
    }

    #[test]
    fn repositories_listed_before_the_first_start_are_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let edit = Edit::CreateGroup {
            name: "Work".into(),
            before: None,
        };
        let shelf = gitxium_core::instance::arrange(dir.path(), &[edit]).expect("arrange");
        let mut loaded = AppSettings::load(dir.path().into());
        assert_eq!(loaded.values.desktop.library, shelf.library);
        assert!(loaded.take_new());
        let mut expected = Settings::default();
        expected.desktop.library = shelf.library;
        assert_eq!(loaded.values, expected);
    }

    #[test]
    fn space_keeps_its_meaning_for_those_who_upgrade() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert_eq!(
            AppSettings::load(dir.path().into()).values.space,
            SpaceKey::Preview
        );
        let file = dir.path().join("settings.json");
        std::fs::write(&file, r#"{"simple": false}"#).expect("write");
        assert_eq!(
            AppSettings::load(dir.path().into()).values.space,
            SpaceKey::Classic
        );
        let chosen = Settings::default();
        std::fs::write(&file, serde_json::to_vec(&chosen).expect("write")).expect("write");
        assert_eq!(AppSettings::load(dir.path().into()).values, chosen);
    }

    #[test]
    fn own_keys_survive_and_only_old_files_need_the_new_scheme_explained() {
        let dir = tempfile::tempdir().expect("temp dir");
        let load = || AppSettings::load(dir.path().into()).values;
        assert!(load().scheme_explained);
        let old = r#"{"keymap": {"repository.sync": ["secondary-u"], "repository.fetch": []}}"#;
        std::fs::write(dir.path().join("settings.json"), old).expect("write");
        let settings = load();
        assert_eq!(settings.key_scheme, None);
        assert!(!settings.scheme_explained);
        assert_eq!(settings.keymap["repository.sync"], ["secondary-u"]);
        assert!(settings.keymap["repository.fetch"].is_empty());
    }

    #[test]
    fn encodings_are_remembered_by_file() {
        let mut settings = Settings::default();
        let repo = Path::new("/repo");
        settings.remember_encoding(repo, "a", Some("Big5".into()));
        settings.remember_encoding(repo, "a", Some("gb18030".into()));
        assert_eq!(settings.encoding_of(repo, "a"), Some("gb18030"));
        assert_eq!(settings.encoding_of(Path::new("/other"), "a"), None);
        assert_eq!(settings.encodings.len(), 1);
        settings.remember_encoding(repo, "a", None);
        assert!(settings.encodings.is_empty());
    }

    #[test]
    fn reminders_of_submodules_are_silenced_by_repository() {
        let mut settings = Settings::default();
        let repo = Path::new("/repo");
        settings.silence_submodules(repo);
        settings.silence_submodules(repo);
        assert_eq!(settings.silent_submodules.len(), 1);
        assert!(settings.is_silent_about_submodules(repo));
        assert!(!settings.is_silent_about_submodules(Path::new("/other")));
    }

    #[test]
    fn missing_fields_use_defaults() {
        let loaded: Settings = serde_json::from_str(r#"{"split_diff": true}"#).expect("parse");
        assert!(loaded.split_diff && !loaded.simple);
        assert_eq!(loaded.sidebar_width, 220.);
    }

    #[test]
    fn professional_mode_is_the_default_but_a_saved_mode_stays() {
        let dir = tempfile::tempdir().expect("temp dir");
        let load = || AppSettings::load(dir.path().into()).values.simple;
        assert!(!load());
        for simple in [true, false] {
            let text = format!(r#"{{"simple": {simple}}}"#);
            std::fs::write(dir.path().join(FILE), text).expect("write");
            assert_eq!(load(), simple);
        }
    }
}
