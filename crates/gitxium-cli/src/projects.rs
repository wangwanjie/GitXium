//! The list of repositories on the home page of the desktop app, and what creates repositories. None of this belongs
//! to a repository, so there is no journal, no plan and no undo; what would be lost for good needs confirmation.

use std::{
    collections::VecDeque,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use clap::{Args, Subcommand};
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    cloning::{CloneFilter, CloneOptions},
    config,
    error::redact,
    instance,
    library::{Edit, Library, Shelf, line, shelf::folder_name},
    model::Actor,
    projects::{Advance, Glance, SCAN_DEPTH, scan},
    remote::{Progress, clone_with},
    runner::Cancel,
    sourcetree,
};
use serde_json::{Value, json};

use crate::{
    args::Cli,
    commands::{Outcome, Reply, directory, reply},
    execute::{Answer, Failure, Gate},
    output,
};

/// Connections at a time, as in the desktop app.
const AT_ONCE: usize = 2;
/// Folders looked at at a time, which stays on this computer.
const LOOKS_AT_ONCE: usize = 4;

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// Groups and repositories, in the order they are shown.
    List {
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
        /// Also look at the branch, the distance to its upstream and the changes. Contacts no remote.
        #[arg(long)]
        status: bool,
    },
    /// List repositories without opening them; in a group, or else among the recent ones.
    Add {
        #[arg(required = true, value_name = "FOLDER")]
        folders: Vec<PathBuf>,
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
        #[arg(long)]
        favorite: bool,
    },
    /// Take repositories off the list. Their folders stay. Needs --yes when a group, a name or a note is lost.
    Remove {
        #[arg(required = true, value_name = "FOLDER")]
        folders: Vec<PathBuf>,
    },
    /// Put repositories into a group, or into another place in it.
    Move {
        #[arg(required = true, value_name = "FOLDER")]
        folders: Vec<PathBuf>,
        #[command(flatten)]
        to: Destination,
        /// In front of this repository of the group; at the end otherwise.
        #[arg(long, value_name = "FOLDER", requires = "group")]
        before: Option<PathBuf>,
    },
    /// Mark repositories as favorites.
    Favorite {
        #[arg(required = true, value_name = "FOLDER")]
        folders: Vec<PathBuf>,
        /// Take the mark away.
        #[arg(long)]
        off: bool,
    },
    /// Give a repository another name or a note in the list; an empty text removes it.
    Describe {
        folder: PathBuf,
        #[arg(long, value_name = "TEXT", required_unless_present = "note")]
        name: Option<String>,
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
    },
    /// Find repositories below a folder.
    Scan {
        folder: PathBuf,
        /// How deep to look.
        #[arg(long, value_name = "N", default_value_t = SCAN_DEPTH)]
        depth: usize,
        /// List all that are found.
        #[arg(long)]
        add: bool,
        /// List all that are found in this group.
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
    },
    /// Fetch and fast-forward the current branch of several repositories. Whatever needs a decision is left alone.
    Update {
        /// All that are arranged on the home page, without folders or a group.
        #[arg(value_name = "FOLDER")]
        folders: Vec<PathBuf>,
        #[arg(long, value_name = "GROUP", conflicts_with = "folders")]
        group: Option<String>,
    },
    /// Forget the recently opened repositories that are not arranged.
    ClearRecent,
    /// Take over bookmarks another client keeps on this computer, with their folders as groups. What is listed already
    /// stays as it is.
    #[command(alias = "import-sourcetree")]
    ImportBookmarks {
        /// Where the other client keeps its lists; found by itself otherwise.
        #[arg(long, value_name = "FOLDER")]
        from: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct Destination {
    #[arg(long, value_name = "GROUP")]
    group: Option<String>,
    /// Out of its group.
    #[arg(long)]
    no_group: bool,
}

#[derive(Debug, Subcommand)]
pub enum GroupCommand {
    List,
    Add {
        name: String,
        /// In front of this group; last otherwise.
        #[arg(long, value_name = "GROUP")]
        before: Option<String>,
    },
    Rename {
        from: String,
        to: String,
    },
    /// Remove a group. Its repositories stay on the list as far as they are favorites, have a name or were opened
    /// recently. Needs --yes unless it is empty.
    Remove {
        name: String,
        /// Take its repositories off the list as well. Their folders stay.
        #[arg(long)]
        with_repositories: bool,
    },
    /// Change the order of the groups.
    Move {
        name: String,
        /// In front of this group; last otherwise.
        #[arg(long, value_name = "GROUP")]
        before: Option<String>,
    },
    /// Fold a group, or all of them.
    Collapse {
        name: Option<String>,
    },
    /// Unfold a group, or all of them.
    Expand {
        name: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct CloneArgs {
    url: String,
    /// The new folder; named after the project otherwise.
    folder: Option<PathBuf>,
    /// Only this many of the latest commits.
    #[arg(long, value_name = "N")]
    depth: Option<u32>,
    /// Check out this branch or tag instead of the default one.
    #[arg(short, long)]
    branch: Option<String>,
    /// Fetch no other branch, now or later.
    #[arg(long)]
    single_branch: bool,
    /// Leave content on the remote until it is needed: `blobs`, `trees`, or files larger than so many bytes.
    #[arg(long, value_name = "WHAT", value_parser = parse_filter)]
    filter: Option<CloneFilter>,
    /// Check out only this folder and the files above it; repeatable.
    #[arg(long = "only", value_name = "FOLDER")]
    folders: Vec<String>,
    #[arg(long)]
    submodules: bool,
    #[command(flatten)]
    listing: Listing,
}

/// Whether a new repository is put on the home page.
#[derive(Debug, Args)]
pub struct Listing {
    /// List it on the home page of the desktop app.
    #[arg(long)]
    add: bool,
    /// List it in this group.
    #[arg(long, value_name = "GROUP")]
    group: Option<String>,
}

pub fn parse_filter(text: &str) -> std::result::Result<CloneFilter, String> {
    match text {
        "blobs" => Ok(CloneFilter::Blobs),
        "trees" => Ok(CloneFilter::Trees),
        number => number
            .parse()
            .map(CloneFilter::LargeBlobs)
            .map_err(|_| "expected blobs, trees or a number of bytes".to_owned()),
    }
}

/// Which repositories the caller may know about. The list has all projects of the user.
pub type Visible<'a> = dyn Fn(&Path) -> bool + 'a;

pub fn load() -> Result<Shelf> {
    Shelf::read(&config::dir())
}

fn place_of(library: &Library, path: &Path) -> Value {
    let entry = library.find(path).cloned().unwrap_or_default();
    json!({
        "path": path,
        "name": entry.alias.clone().unwrap_or_else(|| folder_name(path)),
        "alias": entry.alias,
        "note": entry.note,
        "group": entry.group,
        "favorite": entry.favorite,
        "missing": !path.exists(),
    })
}

/// The home page as data. Repositories the caller may not know about are only counted.
pub fn describe(shelf: &Shelf, visible: &Visible) -> Value {
    let library = &shelf.library;
    let paths: Vec<&Path> = listed(shelf);
    let shown: Vec<_> = paths.iter().filter(|path| visible(path)).collect();
    let groups: Vec<_> = library
        .groups
        .iter()
        .map(|group| {
            json!({
                "name": group.name,
                "collapsed": group.collapsed,
                "repositories": library.of_group(Some(&group.name)).count(),
            })
        })
        .collect();
    json!({
        "groups": groups,
        "repositories": shown.iter().map(|path| place_of(library, path)).collect::<Vec<_>>(),
        "outside_allowed_folders": paths.len() - shown.len(),
    })
}

/// Every repository once, in the order of the page.
pub fn listed(shelf: &Shelf) -> Vec<&Path> {
    let library = &shelf.library;
    let grouped = library
        .groups
        .iter()
        .flat_map(|group| library.of_group(Some(&group.name)));
    let mut paths: Vec<&Path> = grouped.map(|entry| entry.path.as_path()).collect();
    let others = library.entries.iter().map(|entry| entry.path.as_path());
    for path in others.chain(shelf.recent.iter().map(|recent| recent.path.as_path())) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// Changes the list, or shows what would come out.
pub fn change(edits: &[Edit], gate: Gate, visible: &Visible) -> Answer {
    let config = config::dir();
    let before = Shelf::read(&config)?;
    let mut after = before.clone();
    after.apply(edits)?;
    let loses: usize = edits.iter().map(|edit| before.loses(edit)).sum();
    let paths = listed(&after);
    let gone: Vec<_> = listed(&before)
        .into_iter()
        .filter(|path| !paths.contains(path))
        .collect();
    let preview = || {
        json!({
            "changes": edits,
            "loses_arrangement_of": loses,
            "leave_the_list": gone.iter().filter(|path| visible(path)).collect::<Vec<_>>(),
            "leave_the_list_outside_allowed_folders": gone.iter().filter(|path| !visible(path)).count(),
            "undoable": false,
        })
    };
    if gate.dry_run {
        let mut data = json!({ "dry_run": true, "preview": preview() });
        data["result"] = describe(&after, visible);
        return Ok(data);
    }
    if loses > 0 && !gate.confirmed {
        return Err(Failure {
            error: GitError::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "the group, name or note of {loses} repositories is lost, and undo does not bring it back"
                ),
            )
            .with_hint(
                "The folders themselves stay. Show this to the user, then repeat it with confirmation.",
            ),
            preview: None,
            details: Box::new(json!({ "preview": preview() })),
        });
    }
    let shelf = instance::arrange(&config, edits)?;
    let mut data = describe(&shelf, visible);
    data["changed"] = json!(shelf != before);
    Ok(data)
}

/// The worktree a folder belongs to, which is how the desktop app knows repositories.
pub fn root_of(folder: &Path) -> Result<PathBuf> {
    Ok(Repository::open(folder)?.root().to_owned())
}

/// A repository on the list, also when its folder is gone.
pub fn find(shelf: &Shelf, folder: &Path) -> Result<PathBuf> {
    let folder = std::path::absolute(folder)?;
    let real = || dunce::canonicalize(&folder).ok();
    [Some(folder.clone()), real(), root_of(&folder).ok()]
        .into_iter()
        .flatten()
        .find(|path| shelf.lists(path))
        .ok_or_else(|| {
            GitError::new(
                ErrorCode::NotFound,
                format!("{} is not on the home page", folder.display()),
            )
            .with_hint("Look at the list for the folders in it, or add this one first.")
        })
}

/// Runs work for several folders side by side and keeps their order.
fn side_by_side<T: Send>(paths: &[PathBuf], at_once: usize, work: impl Fn(&Path) -> T + Sync) -> Vec<T> {
    let waiting: Mutex<VecDeque<_>> = Mutex::new(paths.iter().enumerate().collect());
    let done = Mutex::new(Vec::new());
    let next = || waiting.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
    std::thread::scope(|scope| {
        for _ in 0..at_once.min(paths.len()) {
            scope.spawn(|| {
                while let Some((ix, path)) = next() {
                    let result = work(path);
                    done.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((ix, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(ix, _)| *ix);
    done.into_iter().map(|(_, result)| result).collect()
}

fn glance(path: &Path) -> Value {
    match Repository::open(path).and_then(|repo| repo.offline().glance()) {
        Ok(glance) => json!(glance),
        Err(error) => json!({ "error": error.code, "message": error.message }),
    }
}

/// Adds how each of the repositories stands.
pub fn add_status(data: &mut Value) {
    let Some(repositories) = data["repositories"].as_array_mut() else {
        return;
    };
    let paths: Vec<PathBuf> = repositories
        .iter()
        .filter_map(|repository| repository["path"].as_str().map(PathBuf::from))
        .collect();
    let found = side_by_side(&paths, LOOKS_AT_ONCE, glance);
    for (repository, status) in repositories.iter_mut().zip(found) {
        repository["status"] = status;
    }
}

/// Moves several repositories forward. `open` decides which of them may be touched.
pub fn update(
    paths: &[PathBuf],
    dry_run: bool,
    cancel: &Cancel,
    open: &(dyn Fn(&Path) -> Result<Repository> + Sync),
) -> Value {
    let one = |path: &Path| -> Value {
        if cancel.is_cancelled() {
            return json!({ "path": path, "result": "not_started" });
        }
        let result = open(path).and_then(|repo| {
            if dry_run {
                let glance: Glance = repo.offline().glance()?;
                return Ok(json!({ "result": "previewed", "status": glance }));
            }
            let advance: Advance = repo.advance(cancel, &mut |_| {})?;
            Ok(json!(advance))
        });
        let mut data = result.unwrap_or_else(
            |error| json!({ "result": "failed", "code": error.code, "message": error.message, "hint": error.hint }),
        );
        data["path"] = json!(path);
        data
    };
    let results = side_by_side(paths, AT_ONCE, one);
    let count = |name: &str| results.iter().filter(|result| result["result"] == name).count();
    let mut data = json!({
        "updated": count("updated"),
        "up_to_date": count("up_to_date"),
        "skipped": count("skipped"),
        "failed": count("failed"),
        "repositories": results,
    });
    if dry_run {
        data["dry_run"] = json!(true);
        data["note"] = json!("The distances are those of the last fetch.");
    }
    data
}

/// All repositories below a folder, and which of them are on the list.
pub fn find_below(folder: &Path, depth: usize, cancel: &Cancel) -> Result<(Vec<PathBuf>, Value)> {
    if !folder.is_dir() {
        return Err(GitError::new(
            ErrorCode::NotFound,
            format!("folder not found: {}", folder.display()),
        ));
    }
    let found = scan(&dunce::canonicalize(folder)?, depth, cancel)?;
    let shelf = load()?;
    let repositories: Vec<_> = found
        .repositories
        .iter()
        .map(|path| json!({ "path": path, "listed": shelf.lists(path) }))
        .collect();
    let data = json!({ "repositories": repositories, "incomplete": found.incomplete });
    Ok((found.repositories, data))
}

/// What a clone or a new repository needs besides its folder.
pub struct Listed<'a> {
    pub add: bool,
    pub group: Option<&'a str>,
}

impl Listed<'_> {
    fn edit(&self, root: &Path) -> Option<Edit> {
        (self.add || self.group.is_some()).then(|| Edit::Add {
            paths: vec![root.to_owned()],
            group: self.group.map(str::to_owned),
            favorite: false,
        })
    }

    /// A mistyped group should show up before anything is downloaded.
    fn check(&self, folder: &Path) -> Result<()> {
        match self.edit(folder) {
            Some(edit) => load()?.apply(&[edit]),
            None => Ok(()),
        }
    }

    /// The repository exists by now, so trouble with the list is told but fails nothing.
    fn finish(&self, repo: &Repository, action: &str) -> Value {
        let mut data = json!({ "action": action, "root": repo.root(), "git_dir": repo.git_dir() });
        if let Some(edit) = self.edit(repo.root()) {
            let result = instance::arrange(&config::dir(), &[edit]);
            data["listed"] = json!(result.is_ok());
            if let Err(error) = result {
                data["note"] = json!(format!("It is not on the home page: {}", error.message));
            }
        }
        data
    }
}

/// The folder name git would choose.
pub fn name_from(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches(['/', '\\']);
    let url = url.strip_suffix("/.git").unwrap_or(url);
    let name = url.rsplit(['/', '\\', ':']).next().unwrap_or_default();
    let name = name.strip_suffix(".git").unwrap_or(name);
    if name.is_empty() || name.starts_with(['.', '-']) {
        return Err(
            GitError::invalid("the address does not tell a name for the folder")
                .with_hint("Name the folder as well."),
        );
    }
    Ok(name.to_owned())
}

pub fn clone(
    url: &str,
    folder: &Path,
    options: &CloneOptions,
    listed: &Listed,
    dry_run: bool,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Answer {
    listed.check(folder)?;
    if dry_run {
        let is_free = !folder.exists()
            || folder
                .read_dir()
                .is_ok_and(|mut entries| entries.next().is_none());
        return Ok(json!({
            "dry_run": true,
            "preview": { "action": "clone", "url": redact(url), "folder": folder, "folder_is_free": is_free },
        }));
    }
    let repo = clone_with(url, folder, options, cancel, on_progress)?;
    let mut data = listed.finish(&repo, "clone");
    data["url"] = json!(redact(url));
    Ok(data)
}

pub fn init(folder: &Path, listed: &Listed, dry_run: bool) -> Answer {
    listed.check(folder)?;
    // Git would quietly do nothing, or put one repository into another
    if folder.is_dir()
        && let Ok(repo) = Repository::open(folder)
    {
        return Err(GitError::new(
            ErrorCode::AlreadyExists,
            format!(
                "{} belongs to the repository {}",
                folder.display(),
                repo.root().display()
            ),
        )
        .into());
    }
    if dry_run {
        return Ok(json!({ "dry_run": true, "preview": { "action": "init", "folder": folder } }));
    }
    let repo = Repository::init(folder)?;
    Ok(listed.finish(&repo, "init"))
}

/// These changes have no plans and no stored results, so taking the options would promise too much.
fn refuse(cli: &Cli) -> Result<()> {
    if cli.request_id.is_some() || cli.plan.is_some() {
        return Err(GitError::invalid(
            "--plan and --request-id are not available for this command",
        ));
    }
    Ok(())
}

fn everything(_: &Path) -> bool {
    true
}

fn edit(cli: &Cli, edits: &[Edit]) -> Outcome {
    let gate = Gate {
        dry_run: cli.dry_run,
        confirmed: cli.yes,
    };
    let data = change(edits, gate, &everything)?;
    let mut text = String::new();
    if cli.dry_run {
        text.push_str("Nothing was changed. This would be the list:\n");
        text.push_str(&list_text(&data["result"], None));
    } else {
        text.push_str(&list_text(&data, None));
    }
    Ok(Reply { data, text })
}

/// `group` leaves out all others.
fn list_text(data: &Value, group: Option<&str>) -> String {
    let empty = vec![];
    let list = |name: &str| data[name].as_array().unwrap_or(&empty).clone();
    let repositories = list("repositories");
    let mut text = String::new();
    let mut section = |title: &str, name: Option<&str>| {
        let rows: Vec<_> = repositories
            .iter()
            .filter(|repository| repository["group"].as_str() == name)
            .collect();
        if rows.is_empty() && name.is_none() {
            return;
        }
        let _ = writeln!(text, "{}", output::one_line(title));
        for row in rows {
            let field = |name: &str| output::one_line(row[name].as_str().unwrap_or_default());
            let star = if row["favorite"] == true { "*" } else { " " };
            let _ = write!(text, "  {star} {}  {}", field("name"), field("path"));
            if row["missing"] == true {
                text.push_str("  (folder is gone)");
            }
            let status = &row["status"];
            if let Some(branch) = status["branch"].as_str() {
                let _ = write!(
                    text,
                    "  [{} +{} -{}, {} changed]",
                    output::one_line(branch),
                    status["ahead"],
                    status["behind"],
                    status["changes"]
                );
            }
            if row["note"].is_string() {
                let _ = write!(text, "  — {}", field("note"));
            }
            text.push('\n');
        }
    };
    for name in list("groups").iter().filter_map(|group| group["name"].as_str()) {
        if group.is_none_or(|group| group == name) {
            section(name, Some(name));
        }
    }
    if group.is_none() {
        section("(no group)", None);
    }
    if text.is_empty() {
        text.push_str("The list is empty.\n");
    }
    text
}

fn within(cli: &Cli, folder: &Path) -> PathBuf {
    directory(cli).join(folder)
}

pub fn run_projects(cli: &Cli, command: Option<&ProjectCommand>) -> Outcome {
    refuse(cli)?;
    let everything_listed = ProjectCommand::List {
        group: None,
        status: false,
    };
    let known = |folders: &[PathBuf]| -> Result<Vec<PathBuf>> {
        let shelf = load()?;
        folders
            .iter()
            .map(|folder| find(&shelf, &within(cli, folder)))
            .collect()
    };
    match command.unwrap_or(&everything_listed) {
        ProjectCommand::List { group, status } => {
            let shelf = load()?;
            let mut data = describe(&shelf, &everything);
            if let Some(group) = group {
                let name = shelf.group(group)?;
                if let Some(repositories) = data["repositories"].as_array_mut() {
                    repositories.retain(|repository| repository["group"] == json!(name));
                }
            }
            if *status {
                add_status(&mut data);
            }
            let text = list_text(&data, group.as_deref());
            Ok(Reply { data, text })
        }
        ProjectCommand::Add {
            folders,
            group,
            favorite,
        } => {
            let paths = folders.iter().map(|folder| root_of(&within(cli, folder)));
            let add = Edit::Add {
                paths: paths.collect::<Result<_>>()?,
                group: group.clone(),
                favorite: *favorite,
            };
            edit(cli, &[add])
        }
        ProjectCommand::Remove { folders } => {
            let paths = known(folders)?;
            edit(cli, &[Edit::Remove { paths }])
        }
        ProjectCommand::Move { folders, to, before } => {
            let before = before.as_ref().map(|before| known(std::slice::from_ref(before)));
            let place = Edit::Place {
                paths: known(folders)?,
                group: to.group.clone(),
                before: before.transpose()?.and_then(|mut found| found.pop()),
            };
            edit(cli, &[place])
        }
        ProjectCommand::Favorite { folders, off } => {
            let paths = known(folders)?;
            edit(
                cli,
                &[Edit::Favorite {
                    paths,
                    favorite: !off,
                }],
            )
        }
        ProjectCommand::Describe { folder, name, note } => {
            let describe = Edit::Describe {
                path: find(&load()?, &within(cli, folder))?,
                alias: name.clone(),
                note: note.clone(),
            };
            edit(cli, &[describe])
        }
        ProjectCommand::Scan {
            folder,
            depth,
            add,
            group,
        } => {
            let (paths, data) = find_below(&within(cli, folder), *depth, &Cancel::new())?;
            if *add || group.is_some() {
                let add = Edit::Add {
                    paths,
                    group: group.clone(),
                    favorite: false,
                };
                return edit(cli, &[add]);
            }
            let mut text = String::new();
            for path in &paths {
                let _ = writeln!(text, "{}", output::one_line(&path.display().to_string()));
            }
            if data["incomplete"] == true {
                text.push_str("The search ended early, so there may be more.\n");
            }
            Ok(Reply { data, text })
        }
        ProjectCommand::Update { folders, group } => {
            let shelf = load()?;
            let paths: Vec<PathBuf> = match group {
                Some(name) => {
                    let name = shelf.group(name)?;
                    let entries = shelf.library.of_group(Some(&name));
                    entries.map(|entry| entry.path.clone()).collect()
                }
                None if folders.is_empty() => shelf
                    .library
                    .entries
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect(),
                None => folders.iter().map(|folder| within(cli, folder)).collect(),
            };
            let open = |path: &Path| Ok(Repository::open(path)?.with_actor(Actor::Cli));
            let data = update(&paths, cli.dry_run, &Cancel::new(), &open);
            let mut text = String::new();
            for one in data["repositories"].as_array().into_iter().flatten() {
                let field = |name: &str| output::one_line(one[name].as_str().unwrap_or_default());
                let _ = writeln!(
                    text,
                    "{}: {} {}{}",
                    field("path"),
                    field("result").replace('_', " "),
                    field("reason").replace('_', " "),
                    field("message")
                );
            }
            Ok(Reply { data, text })
        }
        ProjectCommand::ClearRecent => edit(cli, &[Edit::ClearRecent]),
        ProjectCommand::ImportBookmarks { from } => import(cli, from.as_deref()),
    }
}

fn import(cli: &Cli, from: Option<&Path>) -> Outcome {
    let missing = || GitError::new(ErrorCode::NotFound, "no bookmarks to import were found");
    let folder = match from {
        Some(folder) => within(cli, folder),
        None => sourcetree::folder().ok_or_else(missing)?,
    };
    let found = sourcetree::read(&folder, &Cancel::new())?;
    let shelf = load()?;
    let is_new = |path: &Path| shelf.library.find(path).is_none();
    let (mut edits, mut left_out) = (vec![], vec![]);
    let mut groups: Vec<String> = shelf
        .library
        .groups
        .iter()
        .map(|group| group.name.clone())
        .collect();
    for bookmark in found.bookmarks {
        if bookmark.state != sourcetree::BookmarkState::Ready || !is_new(&bookmark.path) {
            left_out.push(bookmark.path);
            continue;
        }
        let group = bookmark.group.as_deref().and_then(line);
        if let Some(name) = group.as_ref().filter(|name| !groups.contains(name)) {
            groups.push(name.clone());
            edits.push(Edit::CreateGroup {
                name: name.clone(),
                before: None,
            });
        }
        edits.push(Edit::Add {
            paths: vec![bookmark.path.clone()],
            group,
            favorite: false,
        });
        if bookmark.alias.is_some() {
            edits.push(Edit::Describe {
                path: bookmark.path,
                alias: bookmark.alias,
                note: None,
            });
        }
    }
    let mut done = edit(cli, &edits)?;
    done.data["left_out"] = json!(left_out);
    done.data["unreadable"] = json!(found.unreadable);
    if !left_out.is_empty() {
        let _ = writeln!(
            done.text,
            "{} bookmark(s) were left out: listed already, or the folder is no repository.",
            left_out.len()
        );
    }
    Ok(done)
}

pub fn run_groups(cli: &Cli, command: Option<&GroupCommand>) -> Outcome {
    refuse(cli)?;
    let change = match command.unwrap_or(&GroupCommand::List) {
        GroupCommand::List => {
            let data = describe(&load()?, &everything);
            let mut text = String::new();
            for group in data["groups"].as_array().into_iter().flatten() {
                let name = output::one_line(group["name"].as_str().unwrap_or_default());
                let _ = writeln!(text, "{name}  {}", group["repositories"]);
            }
            return reply(&json!({ "groups": data["groups"] }), text);
        }
        GroupCommand::Add { name, before } => Edit::CreateGroup {
            name: name.clone(),
            before: before.clone(),
        },
        GroupCommand::Rename { from, to } => Edit::RenameGroup {
            from: from.clone(),
            to: to.clone(),
        },
        GroupCommand::Remove {
            name,
            with_repositories,
        } => Edit::RemoveGroup {
            name: name.clone(),
            repositories: *with_repositories,
        },
        GroupCommand::Move { name, before } => Edit::MoveGroup {
            name: name.clone(),
            before: before.clone(),
        },
        GroupCommand::Collapse { name } | GroupCommand::Expand { name } => Edit::CollapseGroup {
            name: name.clone(),
            collapsed: matches!(command, Some(GroupCommand::Collapse { .. })),
        },
    };
    edit(cli, &[change])
}

pub fn run_clone(cli: &Cli, args: &CloneArgs, on_progress: &mut (dyn FnMut(Progress) + Send)) -> Outcome {
    refuse(cli)?;
    let folder = match &args.folder {
        Some(folder) => folder.clone(),
        None => name_from(&args.url)?.into(),
    };
    let options = CloneOptions {
        depth: args.depth,
        branch: args.branch.clone(),
        single_branch: args.single_branch,
        filter: args.filter,
        folders: args.folders.clone(),
        submodules: args.submodules,
    };
    // Git is started elsewhere, so a relative source has to be looked up here
    let local = directory(cli).join(&args.url);
    let url = match local.is_dir() {
        true => std::path::absolute(local)
            .map_err(GitError::from)?
            .display()
            .to_string(),
        false => args.url.clone(),
    };
    let folder = std::path::absolute(within(cli, &folder)).map_err(GitError::from)?;
    let cancel = Cancel::new();
    let data = clone(
        &url,
        &folder,
        &options,
        &args.listing.as_listed(),
        cli.dry_run,
        &cancel,
        on_progress,
    )?;
    Ok(created(data, "Cloned into"))
}

pub fn run_init(cli: &Cli, folder: Option<&Path>, listing: &Listing) -> Outcome {
    refuse(cli)?;
    let folder = within(cli, folder.unwrap_or(Path::new("")));
    let folder = std::path::absolute(folder).map_err(GitError::from)?;
    let data = init(&folder, &listing.as_listed(), cli.dry_run)?;
    Ok(created(data, "Created"))
}

fn created(data: Value, verb: &str) -> Reply {
    let mut text = match data["root"].as_str() {
        Some(root) => format!("{verb} {root}\n"),
        None => format!("{:#}\n", data["preview"]),
    };
    if let Some(note) = data["note"].as_str() {
        let _ = writeln!(text, "note: {note}");
    }
    Reply { data, text }
}

impl Listing {
    fn as_listed(&self) -> Listed<'_> {
        Listed {
            add: self.add,
            group: self.group.as_deref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_named_like_git_does() {
        for (url, name) in [
            ("https://host/group/app.git", "app"),
            ("git@host:app.git", "app"),
            ("git@host:group/app/", "app"),
            ("/srv/app/.git", "app"),
            (r"C:\code\app", "app"),
        ] {
            assert_eq!(name_from(url).unwrap(), name, "{url}");
        }
        for url in ["", "/", "https://host/..", "host:-x"] {
            assert!(name_from(url).is_err(), "{url}");
        }
    }
}
