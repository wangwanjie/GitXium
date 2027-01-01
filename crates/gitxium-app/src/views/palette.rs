//! Command palette: every command, branches to switch to, places to go to and recent repositories. Commands that need an object
//! which is not selected ask for it in a second step.

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc};

use gitxium_core::{
    model::{ChangeKind, FileChange, RefInfo, RefKind},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyContext,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IndexPath, WindowExt as _,
        command::{Command, CommandGroup, CommandItem, CommandState},
        h_flex,
        kbd::Kbd,
    },
    div,
    prelude::FluentBuilder as _,
    relative, rems,
};

use super::common;
use crate::{
    actions::{
        APP_CONTEXT, perform, perform_custom,
        registry::{self, Command as Registered, Scope},
        scene::{Need, Scene},
        target::{FileSource, Files, Kind, Object, Target},
    },
    commands::{self, CustomId},
    format,
    icons::IconName,
    scrolling,
    settings::settings,
    state::{
        CommitList, RefIndex, RepoState,
        filter::{SavedFilter, filters},
    },
};

/// More hits than this are only announced: nobody reads them, and typing on narrows them down.
const MAX_FOUND: usize = 100;
/// Without a query there is nothing to rank by, so only a few objects are shown.
const MAX_SUGGESTED: usize = 20;
/// Tags, commits and files share the list with everything else.
const MAX_PLACES: usize = 8;
const MIN_TYPED: usize = 2;

/// A command as offered when the palette opened.
pub struct Offer {
    command: &'static Registered,
    /// Taken when the palette opened: what is selected later is not what the entry named.
    object: Option<Object>,
    label: String,
    search: String,
    /// Why it cannot run now.
    reason: Option<String>,
    /// Simple mode: choosing the entry only leads to professional mode.
    needs_professional: bool,
}

pub fn offers(scene: &Scene, selection: &dyn Fn(Kind) -> Option<Object>) -> Vec<Offer> {
    registry::ALL
        .iter()
        .filter(|command| {
            let listed = match command.scope {
                Scope::App => true,
                Scope::Repository => scene.repo.is_some(),
                Scope::List => false,
            };
            listed
                && !command.is_hidden(scene.settings)
                && !command.menu_only
                && command.id != registry::PALETTE.id
        })
        .map(|command| {
            let object = command.wants.and_then(selection);
            let label = command.label_for(object.as_ref(), scene);
            let label = if command.opens_page() {
                // All of them are called like the host, and here no menu tells what they are about
                t!(
                    "app.palette.about",
                    name = label,
                    object = page_subject(command, object.as_ref())
                )
            } else {
                label
            };
            let needs_professional = command.advanced && scene.settings.simple;
            let label = if needs_professional {
                t!("app.palette.needs_professional", name = label)
            } else {
                label
            };
            Offer {
                command,
                // Long names are shortened in the label, but are typed in full
                search: format!(
                    "{} {} {}",
                    label.to_lowercase(),
                    object
                        .as_ref()
                        .map(Object::name)
                        .unwrap_or_default()
                        .to_lowercase(),
                    command.search_text()
                ),
                label,
                reason: command
                    .check_offer(scene, object.as_ref())
                    .err()
                    .filter(|_| !needs_professional),
                needs_professional,
                object,
            }
        })
        .collect()
}

#[cfg(test)]
impl Offer {
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// What the web page of a command shows.
fn page_subject(command: &Registered, object: Option<&Object>) -> String {
    let kind = match command.wants {
        Some(Kind::Commit) => t!("hosting.subject.commit"),
        Some(Kind::Ref) => t!("hosting.subject.ref"),
        Some(Kind::Remote) => t!("hosting.subject.remote"),
        Some(Kind::Files) => t!("hosting.subject.file"),
        _ => t!("hosting.subject.project"),
    };
    match object {
        Some(object) => format!("{kind} {}", crate::format::shortened(&object.name())),
        None => kind,
    }
}

/// An object found by the current query.
#[derive(Clone)]
struct Found {
    object: Object,
    label: String,
    note: String,
    icon: IconName,
    reason: Option<String>,
}

#[derive(Default)]
struct Results {
    found: Vec<Found>,
    /// Hits beyond the ones listed.
    more: usize,
}

/// What a row does when chosen.
#[derive(Clone)]
enum Choice {
    Offer(usize),
    Object(Object),
    /// Goes to a tag, a commit or a file.
    Place(&'static Registered, Object),
    Custom(CustomId),
    Project(PathBuf),
    Search(SavedFilter),
}

pub struct Palette {
    state: Entity<CommandState>,
    offers: Rc<Vec<Offer>>,
    /// The command that waits for its object, in the second step.
    asking: Option<&'static Registered>,
    repo: Option<Entity<RepoState>>,
    query: String,
    results: Results,
    /// Tags, commits and files that match, in this order.
    places: [Results; 3],
    /// Files of the worktree, listed when they are first searched for.
    files: Option<Arc<Vec<String>>>,
    generation: u64,
    /// The query changed: whatever is first now gets marked, not what is in the place of the former mark.
    mark_first: bool,
}

impl Palette {
    pub fn new(
        offers: Vec<Offer>,
        asking: Option<&'static Registered>,
        repo: Option<Entity<RepoState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            offers: Rc::new(offers),
            asking,
            repo,
            query: String::new(),
            results: Results::default(),
            places: Default::default(),
            files: None,
            generation: 0,
            mark_first: false,
        };
        this.find(cx);
        this
    }

    fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.query = query.trim().to_lowercase();
        self.mark_first = true;
        self.find(cx);
        cx.notify();
    }

    /// Looks up objects in the background: a repository can have a hundred thousand branches.
    fn find(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let Some(repo) = &self.repo else {
            return;
        };
        let state = repo.read(cx);
        let command = self.asking.unwrap_or(&registry::SWITCH);
        let words: Vec<String> = self.query.split_whitespace().map(str::to_owned).collect();
        // Everything small is matched right here; refs and commits may be many
        let source = match command.wants {
            Some(Kind::Ref) => Source::Refs(state.refs.value.clone().unwrap_or_default()),
            Some(Kind::Commit) => Source::Commits(state.history.value.clone().unwrap_or_default()),
            Some(Kind::Remote) => {
                let remotes = state.remotes.value.clone().unwrap_or_default();
                Source::Few(remotes.iter().cloned().map(Object::Remote).collect())
            }
            Some(Kind::Stash) => {
                let stashes = state.stashes.value.clone().unwrap_or_default();
                Source::Few(stashes.iter().cloned().map(Object::Stash).collect())
            }
            Some(Kind::Worktree) => {
                let worktrees = state.worktrees.value.clone().unwrap_or_default();
                Source::Few(worktrees.iter().cloned().map(Object::Worktree).collect())
            }
            Some(Kind::Submodule) => {
                let modules = state.submodules.value.clone().unwrap_or_default();
                Source::Few(modules.iter().cloned().map(Object::Submodule).collect())
            }
            _ => return,
        };
        let asking = self.asking.is_some();
        self.find_places(&words, cx);
        let limit = if words.is_empty() && !asking {
            MAX_SUGGESTED
        } else {
            MAX_FOUND
        };
        cx.spawn(async move |this, cx| {
            let (objects, more) = cx
                .background_spawn(async move { source.search(command, &words, limit) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.results = Results {
                    found: this.describe(command, objects, cx),
                    more,
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// What to do with each kind of place. Simple mode has no list to find a commit in, so it is previewed there.
    fn place_commands(cx: &App) -> [&'static Registered; 3] {
        if settings(cx).simple {
            [
                &registry::PREVIEW_REF,
                &registry::PREVIEW_COMMIT,
                &registry::PREVIEW_FILES,
            ]
        } else {
            [
                &registry::SHOW_REF,
                &registry::SHOW_COMMIT,
                &registry::PREVIEW_FILES,
            ]
        }
    }

    /// Looks for tags, commits and files once something is typed: without a query there are only too many.
    fn find_places(&mut self, words: &[String], cx: &mut Context<Self>) {
        if self.asking.is_some() || words.iter().map(|word| word.chars().count()).sum::<usize>() < MIN_TYPED {
            self.places = Default::default();
            return;
        }
        let Some(repo) = &self.repo else {
            return;
        };
        let state = repo.read(cx);
        let refs = state.refs.value.clone().unwrap_or_default();
        let commits = state.history.value.clone().unwrap_or_default();
        let (repository, known) = (state.repo.clone(), self.files.clone());
        let (generation, words) = (self.generation, words.to_vec());
        cx.spawn(async move |this, cx| {
            let (files, found) = cx
                .background_spawn(async move {
                    // A bare repository has none
                    let files = known.unwrap_or_else(|| {
                        let listed = repository.worktree_files(&Cancel::new());
                        Arc::new(listed.unwrap_or_default())
                    });
                    let found = [
                        Source::Tags(refs).search(&registry::SHOW_REF, &words, MAX_PLACES),
                        Source::Commits(commits).search(&registry::SHOW_COMMIT, &words, MAX_PLACES),
                        Source::Files(files.clone()).search(&registry::PREVIEW_FILES, &words, MAX_PLACES),
                    ];
                    (files, found)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.files = Some(files);
                if this.generation != generation {
                    return;
                }
                let commands = Self::place_commands(cx);
                let mut commands = commands.into_iter();
                this.places = found.map(|(objects, more)| Results {
                    found: commands
                        .next()
                        .map(|command| this.describe(command, objects, cx))
                        .unwrap_or_default(),
                    more,
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn describe(&self, command: &Registered, objects: Vec<Object>, cx: &App) -> Vec<Found> {
        let scene = Scene::of(self.repo.as_ref().map(|repo| repo.read(cx)), cx);
        let commits = self
            .repo
            .as_ref()
            .and_then(|repo| repo.read(cx).history.value.clone());
        objects
            .into_iter()
            .map(|object| {
                let (label, note, icon) = match &object {
                    Object::Commit(id) => {
                        let commit = commits.as_ref().and_then(|list| list.row(list.position(id)?));
                        (
                            commit.map_or_else(|| id.clone(), |commit| subject(commit.subject())),
                            format::short_id(id).to_owned(),
                            IconName::GitCommitHorizontal,
                        )
                    }
                    Object::Ref { info, .. } => {
                        let note = if info.is_head {
                            t!("repo.sidebar.current")
                        } else {
                            String::new()
                        };
                        (info.name.clone(), note, common::marked_icon(info))
                    }
                    Object::Files(files) => {
                        let path = files.single().map_or("", |file| file.path.as_str());
                        let (folder, name) = format::split_path(path);
                        (name.to_owned(), folder.to_owned(), IconName::File)
                    }
                    Object::Remote(remote) => {
                        (remote.name.clone(), remote.fetch_url.clone(), IconName::Globe)
                    }
                    Object::Stash(stash) => (
                        format::stash_title(&stash.message),
                        format::relative(stash.time),
                        IconName::Archive,
                    ),
                    Object::Worktree(worktree) => (
                        object.name(),
                        worktree.path.display().to_string(),
                        IconName::FolderTree,
                    ),
                    _ => (object.name(), String::new(), command.icon),
                };
                Found {
                    reason: command.check(&scene, Some(&object)).err(),
                    object,
                    label,
                    note,
                    icon,
                }
            })
            .collect()
    }

    /// Rows and what they do, group by group.
    fn groups(&self, cx: &App) -> Vec<(String, Vec<(CommandItem, Choice)>)> {
        let words: Vec<&str> = self.query.split_whitespace().collect();
        let mut groups = Vec::new();
        if self.asking.is_none() {
            for (scope, title) in [
                (Scope::Repository, t!("app.palette.repository")),
                (Scope::App, t!("app.palette.general")),
            ] {
                // Among equally good hits, those that work now come first
                let mut rows: Vec<(u8, bool, usize)> = self
                    .offers
                    .iter()
                    .enumerate()
                    .filter(|(_, offer)| offer.command.scope == scope)
                    .filter_map(|(ix, offer)| {
                        let rank = rank(offer, &self.query, &words)?;
                        Some((rank, offer.reason.is_some(), ix))
                    })
                    .collect();
                rows.sort();
                let rows = rows
                    .into_iter()
                    .map(|(_, _, ix)| (offer_item(&self.offers[ix]), Choice::Offer(ix)))
                    .collect();
                groups.push((title, rows));
            }
        }
        let title = match self.asking {
            Some(command) => command.label().trim_end_matches('…').to_owned(),
            None => t!("app.palette.branches"),
        };
        let found: Vec<_> = self
            .results
            .found
            .iter()
            .map(|found| {
                let item = row(
                    found.icon,
                    &found.label,
                    found.reason.clone().unwrap_or_else(|| found.note.clone()),
                    None,
                );
                (
                    item.disabled(found.reason.is_some()),
                    Choice::Object(found.object.clone()),
                )
            })
            .collect();
        groups.push((title, found));
        // Simple mode has no page to show them on
        if let Some(repo) = self
            .repo
            .as_ref()
            .filter(|_| self.asking.is_none() && !settings(cx).simple)
        {
            let searches = filters(&repo.read(cx).path(), cx)
                .saved
                .into_iter()
                .filter(|saved| {
                    let text = saved.name.to_lowercase();
                    words.iter().all(|word| text.contains(word))
                })
                .map(|saved| {
                    let note = [saved.text.clone(), saved.form.summary()].join(" ");
                    let item = row(IconName::Funnel, &saved.name, note.trim().to_owned(), None);
                    (item, Choice::Search(saved))
                })
                .collect();
            groups.push((t!("app.search.saved_group"), searches));
        }
        if self.asking.is_none() {
            groups.push((t!("desktop.custom.title"), self.custom(&words, cx)));
            let titles = [
                t!("desktop.palette.tags"),
                t!("desktop.palette.commits"),
                t!("desktop.palette.files"),
            ];
            let commands = Self::place_commands(cx);
            for ((title, command), results) in titles.into_iter().zip(commands).zip(&self.places) {
                let rows = results.found.iter().map(|found| {
                    let item = row(found.icon, &found.label, found.note.clone(), None);
                    (item, Choice::Place(command, found.object.clone()))
                });
                groups.push((title, rows.collect()));
            }
            let projects = registry::project_names(settings(cx))
                .into_iter()
                .filter(|(path, name)| {
                    let text = format!("{name} {}", path.display()).to_lowercase();
                    words.iter().all(|word| text.contains(word))
                })
                .map(|(path, name)| {
                    (
                        row(IconName::FolderGit2, &name, String::new(), None),
                        Choice::Project(path),
                    )
                })
                .collect();
            groups.push((t!("app.home.recent"), projects));
        }
        groups.retain(|(_, rows)| !rows.is_empty());
        groups
    }

    /// Whether a row can be confirmed; `row` is its place in its group.
    fn can_choose(&self, choice: &Choice, row: usize) -> bool {
        match choice {
            Choice::Offer(ix) => self.offers[*ix].reason.is_none(),
            Choice::Object(_) => self
                .results
                .found
                .get(row)
                .is_some_and(|found| found.reason.is_none()),
            Choice::Project(_) | Choice::Search(_) | Choice::Place(..) | Choice::Custom(_) => true,
        }
    }

    fn custom(&self, words: &[&str], cx: &App) -> Vec<(CommandItem, Choice)> {
        let Some(repo) = &self.repo else {
            return Vec::new();
        };
        commands::custom_actions(Some(repo.read(cx)), cx)
            .into_iter()
            .map(|(id, action)| (commands::custom_name(&id, &action), id))
            .filter(|(name, _)| {
                let name = name.to_lowercase();
                words.iter().all(|word| name.contains(word))
            })
            .map(|(name, id)| {
                (
                    row(IconName::Command, &name, String::new(), None),
                    Choice::Custom(id),
                )
            })
            .collect()
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let target = |object: Object| match (&self.repo, object.kind()) {
            (Some(repo), kind) if kind != Kind::Project => Target::new(repo, object),
            _ => Target::outside(object),
        };
        let (command, target) = match choice {
            Choice::Search(saved) => {
                window.close_dialog(cx);
                if let Some(repo) = &self.repo {
                    commands::open_search(repo, saved, cx);
                }
                return;
            }
            Choice::Custom(id) => {
                window.close_dialog(cx);
                perform_custom(id, window, cx);
                return;
            }
            Choice::Place(command, object) => (command, Some(target(object))),
            Choice::Project(path) => (&registry::OPEN_PROJECT, Some(target(Object::Project(path)))),
            Choice::Object(object) => (self.asking.unwrap_or(&registry::SWITCH), Some(target(object))),
            Choice::Offer(ix) => {
                let offer = &self.offers[ix];
                if offer.needs_professional {
                    // Only the mode changes; the command itself has to be chosen again, knowingly
                    (&registry::TOGGLE_MODE, None)
                } else if offer.object.is_none() && offer.command.can_ask() {
                    self.asking = Some(offer.command);
                    self.results = Results::default();
                    self.query.clear();
                    self.state.update(cx, |state, cx| state.set_query("", window, cx));
                    self.find(cx);
                    cx.notify();
                    return;
                } else {
                    (offer.command, offer.object.clone().map(target))
                }
            }
        };
        // Closing gives the focus back to where it was before the command runs
        window.close_dialog(cx);
        perform(command, target, window, cx);
    }
}

/// Everything objects are looked up in.
enum Source {
    Refs(Arc<RefIndex>),
    Commits(CommitList),
    Few(Vec<Object>),
    Tags(Arc<RefIndex>),
    /// Paths below the worktree.
    Files(Arc<Vec<String>>),
}

impl Source {
    fn search(self, command: &Registered, words: &[String], limit: usize) -> (Vec<Object>, usize) {
        let matches = |text: &str| {
            let text = text.to_lowercase();
            words.iter().all(|word| text.contains(word.as_str()))
        };
        let mut total: usize = 0;
        let mut out = Vec::new();
        let mut add = |object: Object| {
            total += 1;
            if out.len() < limit {
                out.push(object);
            }
        };
        match self {
            Self::Refs(refs) => {
                let mut kinds = vec![RefKind::LocalBranch, RefKind::RemoteBranch, RefKind::Tag];
                if command.needs.contains(&Need::LocalBranch) {
                    kinds = vec![RefKind::LocalBranch];
                } else if command.needs.contains(&Need::Tag) {
                    kinds = vec![RefKind::Tag];
                } else if command.needs.contains(&Need::Branch) {
                    kinds.pop();
                }
                let exact = words.join(" ");
                let wanted = |info: &&RefInfo| registry::is_selectable(info) && matches(&info.name);
                // A full name typed out must not hide behind longer names that contain it
                for kind in &kinds {
                    let mut hits: Vec<&RefInfo> = refs.of_kind(*kind).filter(wanted).collect();
                    hits.sort_by_key(|info| !info.name.eq_ignore_ascii_case(&exact));
                    hits.into_iter().for_each(|info| add(Object::of_ref(info)));
                }
            }
            Self::Commits(list) => {
                let start = words.join(" ");
                for commit in list.iter() {
                    if matches(commit.subject()) || matches(commit.author()) || commit.id_starts_with(&start)
                    {
                        add(Object::Commit(commit.id()));
                    }
                }
            }
            Self::Tags(refs) => {
                let tags = refs.of_kind(RefKind::Tag);
                tags.filter(|info| matches(&info.name))
                    .for_each(|info| add(Object::of_ref(info)));
            }
            Self::Files(paths) => {
                // A match in the name is meant more often than one in the folder
                let name = |path: &str| format::split_path(path).1.to_lowercase();
                let in_name = |path: &&String| words.iter().any(|word| name(path).contains(word.as_str()));
                let hits: Vec<&String> = paths.iter().filter(|path| matches(path)).collect();
                let (first, rest): (Vec<&String>, Vec<&String>) = hits.into_iter().partition(in_name);
                for path in first.into_iter().chain(rest) {
                    add(file_object(path));
                }
            }
            Self::Few(objects) => {
                for object in objects {
                    if matches(&object.name()) {
                        add(object);
                    }
                }
            }
        }
        (out, total.saturating_sub(limit))
    }
}

fn file_object(path: &str) -> Object {
    let file = FileChange {
        path: path.to_owned(),
        old_path: None,
        kind: ChangeKind::Modified,
        additions: None,
        deletions: None,
        is_submodule: false,
    };
    Object::Files(Files::new(FileSource::Worktree, vec![file]))
}

fn subject(text: &str) -> String {
    if text.is_empty() {
        t!("app.history.no_subject")
    } else {
        text.to_owned()
    }
}

/// Lower is better; `None` when a word is missing. The name counts more than aliases and Git words.
fn rank(offer: &Offer, query: &str, words: &[&str]) -> Option<u8> {
    if !words.iter().all(|word| offer.search.contains(word)) {
        return None;
    }
    let label = offer.label.to_lowercase();
    Some(if label == query {
        0
    } else if label.starts_with(query) {
        1
    } else if offer.command.words.split(' ').any(|word| word == query) {
        2
    } else if label.contains(query) {
        3
    } else {
        4
    })
}

fn offer_item(offer: &Offer) -> CommandItem {
    row(
        offer.command.icon,
        &offer.label,
        offer.reason.clone().unwrap_or_default(),
        Some(offer.command),
    )
    .disabled(offer.reason.is_some())
}

fn row(icon: IconName, label: &str, note: String, command: Option<&'static Registered>) -> CommandItem {
    let text = SharedString::from(label.to_owned());
    let accessible = if note.is_empty() {
        label.to_owned()
    } else {
        format!("{label}, {note}")
    };
    // The palette is a dialog outside the shell, so the shortcut must be looked up in the shell's context
    let action = command.map(Registered::action);
    CommandItem::new().label(accessible).child(move |window, cx| {
        let binding = action.as_ref().and_then(|action| {
            let context = KeyContext::parse(APP_CONTEXT).ok()?;
            window.highest_precedence_binding_for_action_in_context(&**action, context)
        });
        let key = binding.and_then(|binding| {
            let key = binding.keystrokes().first()?;
            Some(Kbd::new(key.inner().clone()))
        });
        h_flex()
            .w_full()
            .gap_2()
            .child(Icon::new(icon).text_color(cx.theme().muted_foreground))
            .child(div().flex_1().min_w_0().truncate().child(text.clone()))
            .when(!note.is_empty(), |this| {
                this.child(
                    div()
                        .max_w(relative(0.6))
                        .flex_none()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(note.clone()),
                )
            })
            .children(key)
    })
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let groups = self.groups(cx);
        if std::mem::take(&mut self.mark_first) {
            let first = groups.iter().enumerate().find_map(|(section, (_, rows))| {
                let row = (0..rows.len()).find(|row| self.can_choose(&rows[*row].1, *row))?;
                Some(IndexPath::new(row).section(section))
            });
            if first.is_some() {
                // The list takes the new rows only while it is drawn
                let state = self.state.clone();
                window.defer(cx, move |window, cx| {
                    state.update(cx, |state, cx| state.set_selected_index(first, window, cx));
                });
            }
        }
        let choices: Rc<Vec<Vec<Choice>>> = Rc::new(
            groups
                .iter()
                .map(|(_, rows)| rows.iter().map(|(_, choice)| choice.clone()).collect())
                .collect(),
        );
        let placeholder = match self.asking.and_then(|command| command.wants) {
            Some(Kind::Commit) => t!("app.palette.pick_commit"),
            Some(Kind::Ref) => t!("app.palette.pick_ref"),
            Some(Kind::Remote) => t!("app.palette.pick_remote"),
            Some(Kind::Stash) => t!("app.palette.pick_stash"),
            Some(Kind::Worktree) => t!("app.palette.pick_worktree"),
            Some(Kind::Submodule) => t!("repo.palette.pick_submodule"),
            _ => t!("app.palette.placeholder"),
        };
        let count = self.results.more;
        let (typed, confirmed) = (cx.entity().downgrade(), cx.entity().downgrade());
        let list = groups
            .into_iter()
            .fold(
                Command::new(&self.state)
                    .bordered(false)
                    .rounded(cx.theme().radius_lg)
                    .placeholder(placeholder)
                    .filterable(false)
                    .max_h(rems(24.)),
                |command, (title, rows)| {
                    let items = rows.into_iter().map(|(item, _)| item);
                    command.group(CommandGroup::new().label(title).items(items))
                },
            )
            // Below the list, so that it is seen without scrolling to the end
            .footer(move |_, _, cx| {
                let more = t!("app.palette.more", count = count);
                div()
                    .id("palette-more")
                    .test_support()
                    .aria_label(more.clone())
                    .when(count == 0, |this| this.hidden())
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(more)
            })
            .on_query(move |query, _, cx| {
                let _ = typed.update(cx, |this, cx| this.set_query(query, cx));
            })
            .on_confirm(move |index: IndexPath, window, cx| {
                let choice = choices.get(index.section).and_then(|rows| rows.get(index.row));
                if let Some(choice) = choice.cloned() {
                    let _ = confirmed.update(cx, |this, cx| this.choose(choice, window, cx));
                }
            });
        scrolling::slim(list)
    }
}

pub fn show(palette: Entity<Palette>, window: &mut Window, cx: &mut App) {
    let focus_once = Rc::new(Cell::new(true));
    window.open_dialog(cx, move |dialog, window, _| {
        let (palette, focus_once) = (palette.clone(), focus_once.clone());
        dialog
            .entrance(crate::motion::DIALOG)
            .close_button(false)
            .p_0()
            .w(rems(38.).to_pixels(window.rem_size()))
            .content(move |content, window, cx| {
                if focus_once.replace(false) {
                    let state = palette.read(cx).state.clone();
                    window.defer(cx, move |window, cx| {
                        state.update(cx, |state, cx| state.focus(window, cx));
                    });
                }
                content.child(palette.clone())
            })
    });
}
