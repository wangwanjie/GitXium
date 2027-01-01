//! A package for reports about problems: what GitXium runs on, how it is set up, what the repository is like and what
//! went wrong lately. It is made on request, shown in full and only ever written to a file the user chooses.
//!
//! Everything is picked by name. What nobody thought about, such as a new setting, is left out instead of let through,
//! and texts that come from Git lose whatever could belong to the user; see `scrub`.

pub mod archive;
mod scrub;
mod system;

use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures::future::{Either, select};
use gitxium_core::{
    ErrorCode, GitError,
    facts::Facts,
    model::{JournalEntry, Remote, Status, Worktree},
    submodule::Submodule,
};
use gpui_kit::{App, AppContext as _, Entity, Global, Task, Window};
use serde_json::{Value, json};

use self::scrub::Scrubber;
use crate::{
    actions::registry,
    crash,
    settings::{AppSettings, Settings, settings},
    state::{RefIndex, RepoState},
    windows,
};

const KEPT_FAILURES: usize = 30;
const OPERATIONS: usize = 30;
const CRASHES: usize = 5;
/// Git may hang on a broken network drive, which is just when someone needs the rest.
const LONGEST: Duration = Duration::from_secs(5);

/// One file of the package.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    /// Also the key of its title.
    pub id: &'static str,
    pub file: &'static str,
    pub text: String,
}

/// Something that failed, as it was. Only in memory, and cleaned before it gets into a package.
struct Failure {
    time: u64,
    operation: Option<&'static str>,
    error: GitError,
}

#[derive(Default)]
struct Failures(VecDeque<Failure>);

impl Global for Failures {}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Remembers a failure the user was told about. Its details, shown later, are not another one.
pub fn note(operation: Option<&'static str>, error: &GitError, cx: &mut App) {
    if error.code == ErrorCode::Cancelled {
        return;
    }
    let known = &mut cx.default_global::<Failures>().0;
    let same = |other: &Failure| other.error.code == error.code && other.error.message == error.message;
    if operation.is_none() && known.iter().any(same) {
        return;
    }
    known.push_front(Failure {
        time: now(),
        operation,
        error: error.clone(),
    });
    known.truncate(KEPT_FAILURES);
}

/// The names an open repository would give away. Shared with the views, so that taking them costs nothing.
struct Names {
    root: PathBuf,
    refs: Option<Arc<RefIndex>>,
    remotes: Option<Arc<Vec<Remote>>>,
    worktrees: Option<Arc<Vec<Worktree>>>,
    submodules: Option<Arc<Vec<Submodule>>>,
    status: Option<Arc<Status>>,
}

impl Names {
    fn of(state: &RepoState) -> Self {
        Self {
            root: state.path(),
            refs: state.refs.value.clone(),
            remotes: state.remotes.value.clone(),
            worktrees: state.worktrees.value.clone(),
            submodules: state.submodules.value.clone(),
            status: state.status.value.clone(),
        }
    }

    fn hide(&self, scrubber: &mut Scrubber) {
        scrubber.hide_path(&self.root);
        for info in self.refs.iter().flat_map(|refs| refs.refs.iter()) {
            scrubber.hide_name(&info.name);
            scrubber.hide_name(&info.full_name);
        }
        for remote in self.remotes.iter().flat_map(|all| all.iter()) {
            scrubber.hide_name(&remote.name);
        }
        for worktree in self.worktrees.iter().flat_map(|all| all.iter()) {
            scrubber.hide_path(&worktree.path);
        }
        for module in self.submodules.iter().flat_map(|all| all.iter()) {
            scrubber.hide_name(&module.name);
            scrubber.hide_name(&module.path);
        }
        if let Some(status) = &self.status {
            for change in status
                .staged
                .iter()
                .chain(&status.unstaged)
                .chain(&status.conflicts)
            {
                scrubber.hide_name(&change.path);
            }
        }
    }
}

/// What has to be read on the interface thread.
struct Gathered {
    environment: BTreeMap<&'static str, String>,
    settings: Value,
    people: Vec<String>,
    names: Vec<Names>,
    /// Numbers about the repository in front.
    counts: Option<Value>,
    /// Texts of what could not be read there.
    unread: Vec<(&'static str, GitError)>,
    journal: Option<Arc<Vec<JournalEntry>>>,
    failures: Vec<(u64, Option<&'static str>, GitError)>,
    config: PathBuf,
}

/// Collects everything for the window. The shells must not be in use.
pub fn collect(window: &Window, cx: &mut App) -> Task<Vec<Part>> {
    let front = windows::shell_of(window.window_handle().window_id(), cx);
    let front = front.and_then(|shell| shell.read(cx).workspace());
    let front = front.map(|workspace| workspace.read(cx).state.clone());
    let gathered = gather(front.as_ref(), window, cx);
    let repo = front.map(|state| state.read(cx).repo.clone());
    let git = cx.background_spawn(async move {
        let version = gitxium_core::runner::git_version();
        (version, repo.map(|repo| repo.facts()))
    });
    let limit = cx.background_executor().timer(LONGEST);
    cx.background_spawn(async move {
        let (version, facts) = match select(git, limit).await {
            Either::Left((found, _)) => found,
            Either::Right(_) => (None, None),
        };
        compose(gathered, version, facts)
    })
}

fn gather(front: Option<&Entity<RepoState>>, window: &Window, cx: &App) -> Gathered {
    let current = settings(cx);
    let open: Vec<Entity<RepoState>> = windows::all(cx)
        .iter()
        .filter_map(|window| windows::shell_of(window.id(), cx))
        .flat_map(|shell| shell.read(cx).states(cx))
        .collect();
    let size = window.viewport_size();
    let mut environment = BTreeMap::from([
        ("arch", std::env::consts::ARCH.to_owned()),
        ("gitxium", env!("CARGO_PKG_VERSION").to_owned()),
        ("language", gitxium_i18n::current_language().code().to_owned()),
        ("scale", window.scale_factor().to_string()),
        ("tabs_open", open.len().to_string()),
        (
            "window",
            format!("{:.0} x {:.0}", f32::from(size.width), f32::from(size.height)),
        ),
        ("windows_open", windows::all(cx).len().to_string()),
    ]);
    if let Some(specs) = window.gpu_specs() {
        environment.insert("graphics", specs.device_name);
        environment.insert(
            "graphics_driver",
            format!("{} {}", specs.driver_name, specs.driver_info),
        );
    }
    let people = current
        .identities
        .iter()
        .flat_map(|person| [person.name.clone(), person.email.clone()]);
    let failures = cx.try_global::<Failures>().map(|failures| {
        let all = failures.0.iter();
        all.map(|failure| (failure.time, failure.operation, failure.error.clone()))
            .collect()
    });
    let state = front.map(|state| state.read(cx));
    Gathered {
        environment,
        settings: telling(current, crate::ai::is_ready(&current.ai)),
        people: people.collect(),
        names: open.iter().map(|state| Names::of(state.read(cx))).collect(),
        counts: state.map(counts),
        unread: state.map(unread).unwrap_or_default(),
        journal: state.and_then(|state| state.journal.value.clone()),
        failures: failures.unwrap_or_default(),
        config: cx.global::<AppSettings>().dir().to_owned(),
    }
}

fn length<T>(all: &Option<Arc<Vec<T>>>) -> Option<usize> {
    all.as_ref().map(|all| all.len())
}

fn counts(state: &RepoState) -> Value {
    let status = state.status();
    let kinds = state.refs.value.as_ref().map(|refs| {
        let mut kinds = BTreeMap::<String, usize>::new();
        for info in &refs.refs {
            *kinds.entry(format!("{:?}", info.kind)).or_default() += 1;
        }
        kinds
    });
    json!({
        "refs": kinds,
        "remotes": state.remotes.value.as_ref().map(|remotes| {
            remotes.iter().map(|remote| scrub::transport(&remote.fetch_url)).collect::<Vec<_>>()
        }),
        "worktrees": length(&state.worktrees.value),
        "submodules": length(&state.submodules.value),
        "stashes": length(&state.stashes.value),
        "local_files": length(&state.local_files.value),
        "operations_running": state.running.iter().map(|running| running.op.name).collect::<Vec<_>>(),
        "status": status.map(|status| json!({
            "on_branch": status.branch.is_some(),
            "has_commits": status.head.is_some(),
            "object_id_length": status.head.as_ref().map(|id| id.len()),
            "has_upstream": status.upstream.is_some(),
            "ahead": status.ahead,
            "behind": status.behind,
            "staged": status.staged.len(),
            "unstaged": status.unstaged.len(),
            "conflicts": status.conflicts.len(),
            "ongoing": status.ongoing.map(|ongoing| format!("{ongoing:?}")),
        })),
    })
}

fn unread(state: &RepoState) -> Vec<(&'static str, GitError)> {
    [
        ("status", &state.status.error),
        ("refs", &state.refs.error),
        ("remotes", &state.remotes.error),
        ("stashes", &state.stashes.error),
        ("worktrees", &state.worktrees.error),
        ("submodules", &state.submodules.error),
        ("journal", &state.journal.error),
        ("history", &state.history.error),
    ]
    .into_iter()
    .filter_map(|(name, error)| Some((name, error.clone()?)))
    .collect()
}

/// Settings that are told as they are. None of them can hold anything but a choice, a number, or the name of a font
/// or theme.
const TOLD: [&str; 43] = [
    "language",
    "appearance",
    "light_theme",
    "dark_theme",
    "simple",
    "split_diff",
    "wrap_diff",
    "stacked_conflicts",
    "conflict_base",
    "diff_emphasis",
    "diff_overview",
    "diff_context",
    "diff_whitespace",
    "sign_off",
    "space",
    "key_scheme",
    "sidebar_width",
    "sidebar_hidden",
    "detail_width",
    "files_width",
    "auto_fetch_minutes",
    "desktop.text_size",
    "desktop.text_font",
    "desktop.code_font",
    "desktop.code_size",
    "desktop.light_code",
    "desktop.dark_code",
    "desktop.motion",
    "desktop.frosted",
    "desktop.transparency",
    "desktop.double_shift",
    "desktop.terminal_height",
    "desktop.restore_windows",
    "desktop.exact_time",
    "desktop.open_files",
    "desktop.updates",
    "desktop.updates_checked",
    "desktop.terminal.font",
    "desktop.terminal.text_size",
    "desktop.terminal.history",
    "desktop.terminal.cursor",
    "desktop.terminal.may_copy",
    "desktop.terminal.ask_before_paste",
];
/// Lists of which only the length is told.
const COUNTED: [&str; 5] = ["encodings", "filters", "identities", "recent", "desktop.actions"];
const SHELLS: [&str; 10] = [
    "bash",
    "cmd",
    "dash",
    "fish",
    "ksh",
    "nu",
    "powershell",
    "pwsh",
    "sh",
    "zsh",
];

/// The settings without anything personal.
fn telling(settings: &Settings, has_ai: bool) -> Value {
    let whole = serde_json::to_value(settings).unwrap_or_default();
    let at = |name: &str| whole.pointer(&format!("/{}", name.replace('.', "/")));
    let mut told = serde_json::Map::new();
    for name in TOLD {
        // Nested values would bring along what nobody looked at
        if let Some(value) = at(name).filter(|value| !value.is_object() && !value.is_array()) {
            told.insert(name.to_owned(), value.clone());
        }
    }
    for name in COUNTED {
        let count = at(name).and_then(Value::as_array).map(Vec::len);
        told.insert(format!("{name} (count)"), json!(count));
    }
    let shell = settings.desktop.terminal.shell.as_ref().map(|shell| {
        let name = Path::new(shell).file_stem().unwrap_or_default().to_string_lossy();
        let known = SHELLS.into_iter().find(|known| *known == name);
        known.unwrap_or("(another program)")
    });
    told.insert("desktop.terminal.shell".into(), json!(shell));
    told.insert("ai".into(), json!(has_ai));
    // The file can be edited by hand, so the names are checked
    let keys: BTreeMap<&String, &Vec<String>> = settings
        .keymap
        .iter()
        .filter(|(id, _)| registry::ALL.iter().any(|command| command.id == **id))
        .filter(|(_, keys)| {
            keys.iter()
                .all(|keys| crate::actions::keymap::parse(keys).is_some())
        })
        .collect();
    told.insert("keymap".into(), json!(keys));
    Value::Object(told)
}

fn time(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds).map_or_else(|_| seconds.to_string(), |time| time.to_string())
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn compose(gathered: Gathered, git: Option<(u32, u32)>, facts: Option<Result<Facts, GitError>>) -> Vec<Part> {
    let mut scrubber = Scrubber::new();
    for person in &gathered.people {
        scrubber.hide_person(person);
    }
    for names in &gathered.names {
        names.hide(&mut scrubber);
    }
    let mut environment = gathered.environment;
    environment.insert("made", time(now() as i64));
    environment.insert(
        "git",
        git.map_or_else(|| "unknown".into(), |(major, minor)| format!("{major}.{minor}")),
    );
    environment.extend(system::facts());
    let environment = environment
        .iter()
        .map(|(name, value)| format!("{name}: {value}\n"));
    let mut parts = vec![
        Part {
            id: "environment",
            file: "environment.txt",
            text: environment.collect(),
        },
        Part {
            id: "settings",
            file: "settings.json",
            text: pretty(&gathered.settings),
        },
    ];
    if let Some(counts) = gathered.counts {
        let describe = |error: &GitError| scrubber.error(error);
        let unread: BTreeMap<_, _> = gathered
            .unread
            .iter()
            .map(|(name, error)| (*name, describe(error)))
            .collect();
        let facts = match &facts {
            Some(Ok(facts)) => json!(facts),
            Some(Err(error)) => json!({ "error": describe(error) }),
            None => json!("not known in time"),
        };
        parts.push(Part {
            id: "repository",
            file: "repository.json",
            text: pretty(&json!({ "facts": facts, "counts": counts, "unread": unread })),
        });
    }
    if !gathered.failures.is_empty() {
        let failures = gathered.failures.iter().map(|(at, operation, error)| {
            let operation = operation.unwrap_or("-");
            format!("{}  {operation}\n{}\n", time(*at as i64), scrubber.error(error))
        });
        parts.push(Part {
            id: "failures",
            file: "failures.txt",
            text: failures.collect::<Vec<_>>().join("\n"),
        });
    }
    if let Some(journal) = gathered.journal.filter(|journal| !journal.is_empty()) {
        // What they were about stays here; what was done is a fixed name
        let operations = journal.iter().take(OPERATIONS).map(|entry| {
            let outcome = if entry.success { "done" } else { "failed" };
            let undone = if entry.undone_by.is_some() { ", undone" } else { "" };
            let action = if scrub::is_identifier(&entry.action) {
                &entry.action
            } else {
                "(unknown)"
            };
            format!(
                "{}  {:?}  {action}  {outcome}{undone}\n",
                time(entry.time),
                entry.actor
            )
        });
        parts.push(Part {
            id: "operations",
            file: "operations.txt",
            text: operations.collect(),
        });
    }
    let crashes: Vec<String> = crash::list(&gathered.config)
        .iter()
        .take(CRASHES)
        .filter_map(|report| {
            let text = std::fs::read_to_string(&report.path).ok()?;
            Some(format!("{}\n{}", time(report.time()), scrubber.report(&text)))
        })
        .collect();
    if !crashes.is_empty() {
        parts.push(Part {
            id: "crashes",
            file: "crashes.txt",
            text: crashes.join("\n\n"),
        });
    }
    parts
}

/// Made of the time only, so that several do not replace each other.
pub fn file_name() -> String {
    let time = jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S").to_string();
    format!("GitXium-diagnostics-{time}.zip")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{desktop::OwnAction, settings::KnownIdentity};

    #[test]
    fn settings_tell_choices_and_nothing_personal() {
        let mut settings = Settings {
            key_scheme: Some("jetbrains".into()),
            ..Settings::default()
        };
        settings.identities.push(KnownIdentity {
            name: "Secret Person".into(),
            email: "secret@example.com".into(),
        });
        settings.open_tabs.push("/home/secret/project".into());
        settings.silent_submodules.push("/home/secret/project".into());
        settings.desktop.trusted.insert("/home/secret".into(), "x".into());
        settings.desktop.terminal.shell = Some("/home/secret/bin/fish".into());
        settings.desktop.actions.push(OwnAction::default());
        settings
            .keymap
            .insert(registry::PUSH.id.into(), vec!["secondary-u".into()]);
        settings
            .keymap
            .insert("secret.command".into(), vec!["secondary-u".into()]);
        let told = telling(&settings, true);
        assert!(!told.to_string().contains("ecret"), "{told}");
        assert_eq!(told["key_scheme"], "jetbrains");
        assert_eq!(told["desktop.terminal.shell"], "fish");
        assert_eq!(told["identities (count)"], 1);
        assert_eq!(told["keymap"][registry::PUSH.id][0], "secondary-u");
        settings.desktop.terminal.shell = Some("/opt/secret-shell".into());
        assert_eq!(
            telling(&settings, false)["desktop.terminal.shell"],
            "(another program)"
        );
    }

    /// A setting that was renamed would silently be missing.
    #[test]
    fn every_told_setting_exists() {
        let whole = serde_json::to_value(Settings::default()).unwrap();
        for name in TOLD.iter().chain(&COUNTED) {
            let path = format!("/{}", name.replace('.', "/"));
            assert!(whole.pointer(&path).is_some(), "{name}");
        }
    }
}
