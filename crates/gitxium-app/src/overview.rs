//! How the repositories on the home page stand. Asked in the background, a few at a time and not again right away,
//! so that a long list neither starts dozens of git processes nor asks the network.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gitxium_core::{Repository, projects::Glance};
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

#[derive(Default)]
pub struct Overviews {
    known: HashMap<PathBuf, Known>,
    waiting: VecDeque<PathBuf>,
    asked: Vec<PathBuf>,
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

    /// Asks about repositories in the order given, except for what was just asked.
    pub fn refresh(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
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
