//! How the repositories on the home page stand. Asked in the background, a few at a time and not again right away,
//! so that a long list neither starts dozens of git processes nor asks the network.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gitxium_core::{
    Repository,
    projects::Glance,
    worktree::{Family, family},
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global};

/// Git processes at a time. Each of them reads the whole worktree.
const AT_ONCE: usize = 3;
/// Coming back to the home page sooner than this shows what is known.
const FRESH: Duration = Duration::from_secs(15);

struct Known {
    /// `None` when the folder is gone or cannot be read.
    glance: Option<Glance>,
    at: Instant,
}

/// Which worktrees belong together, by the path that was asked about.
pub type Families = HashMap<PathBuf, Family>;

#[derive(Default)]
pub struct Overviews {
    known: HashMap<PathBuf, Known>,
    waiting: VecDeque<PathBuf>,
    asked: Vec<PathBuf>,
    families: Arc<Families>,
    /// Counts the times the families were read, so that only the latest answer is taken.
    reading: u64,
    /// When the page came into view.
    looked: Option<Instant>,
    #[cfg(test)]
    pub most_at_once: usize,
}

struct Shared(Entity<Overviews>);

impl Global for Shared {}

/// The same for all windows.
pub fn shared(cx: &mut App) -> Entity<Overviews> {
    if let Some(shared) = cx.try_global::<Shared>() {
        return shared.0.clone();
    }
    let created = cx.new(|_| Overviews::default());
    cx.set_global(Shared(created.clone()));
    created
}

impl Overviews {
    /// The outer `None` means that nothing is known yet, the inner one that the repository could not be read.
    pub fn of(&self, path: &Path) -> Option<Option<&Glance>> {
        self.known.get(path).map(|known| known.glance.as_ref())
    }

    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        self.asked.is_empty() && self.waiting.is_empty()
    }

    /// Stays the same in memory until something has changed.
    pub fn families(&self) -> &Arc<Families> {
        &self.families
    }

    /// Finds out which worktrees the repositories have. That takes no process, so it is done for all of them at once.
    pub fn read_families(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.reading += 1;
        let reading = self.reading;
        cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move {
                let found = paths.into_iter().filter_map(|path| {
                    let family = family(&path)?;
                    Some((path, family))
                });
                found.collect::<Families>()
            });
            let families = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.reading == reading && *this.families != families {
                    this.families = Arc::new(families);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Asks about a worktree that has just come on screen, before all that is not. Called whenever it is drawn, so it
    /// is asked again only once the page was left and has come back.
    pub fn show(&mut self, path: &Path, cx: &mut Context<Self>) {
        let is_known = self.known.get(path).is_some_and(|known| {
            let looked = self.looked.unwrap_or(known.at);
            looked.saturating_duration_since(known.at) < FRESH
        });
        if !is_known {
            self.ask_again(path.to_owned(), cx);
        }
    }

    /// Asks about repositories in the order given, except for what was just asked.
    pub fn refresh(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.looked = Some(Instant::now());
        // What is not listed any more need not be asked
        self.waiting.clear();
        let mut seen = HashSet::new();
        for path in paths {
            let is_fresh = self
                .known
                .get(&path)
                .is_some_and(|known| known.at.elapsed() < FRESH);
            if !is_fresh && !self.asked.contains(&path) && seen.insert(path.clone()) {
                self.waiting.push_back(path);
            }
        }
        self.pump(cx);
    }

    /// Something has changed there, so what is known does not count any more.
    pub fn ask_again(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.asked.contains(&path) && !self.waiting.contains(&path) {
            self.waiting.push_front(path);
        }
        self.pump(cx);
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.asked.len() < AT_ONCE {
            let Some(path) = self.waiting.pop_front() else {
                return;
            };
            self.asked.push(path.clone());
            #[cfg(test)]
            {
                self.most_at_once = self.most_at_once.max(self.asked.len());
            }
            cx.spawn(async move |this, cx| {
                let folder = path.clone();
                let glance = cx
                    .background_spawn(async move { Repository::open(&folder)?.glance() })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.asked.retain(|asked| *asked != path);
                    let known = Known {
                        glance: glance.ok(),
                        at: Instant::now(),
                    };
                    this.known.insert(path, known);
                    this.pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }
}
