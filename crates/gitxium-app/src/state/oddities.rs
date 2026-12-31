//! What the list of changes does not tell by itself: files that are kept on this computer only, and changes nobody can
//! see. Also how a refused operation is tried again.

use std::{rc::Rc, sync::Arc};

use gitxium_core::{
    Repository,
    local_files::LocalFile,
    model::Status,
    phantom::{PhantomKind, Phantoms},
};
use gpui_kit::{App, AppContext as _, Context};

use super::{Op, RepoState};

/// Carries out an operation once more.
#[derive(Clone)]
pub struct Retry(Rc<dyn Fn(&mut App)>);

impl Retry {
    pub fn new(run: impl Fn(&mut App) + 'static) -> Self {
        Self(Rc::new(run))
    }

    pub fn run(&self, cx: &mut App) {
        (self.0)(cx);
    }
}

impl std::fmt::Debug for Retry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Retry")
    }
}

impl RepoState {
    pub fn local_files(&self) -> &[LocalFile] {
        self.local_files.value.as_ref().map_or(&[], |files| files)
    }

    /// Lets these local files make way when the operation is started the next time.
    pub fn set_aside_for(&mut self, op: &'static str, names: Vec<String>) {
        self.set_aside_for = Some((op, names));
    }

    /// The repository to run an operation on. Whatever was arranged for another one is off with the first that changes
    /// something; previews in between do not count.
    pub(super) fn repo_for(&mut self, op: &Op) -> Repository {
        if op.quiet {
            return self.repo.clone();
        }
        match self.set_aside_for.take() {
            Some((name, names)) if name == op.name => self.repo.setting_local_files_aside(&names),
            _ => self.repo.clone(),
        }
    }

    /// Files are sorted by path.
    pub fn phantom(&self, path: &str) -> Option<PhantomKind> {
        let files = &self.phantoms.value.as_ref()?.files;
        let at = files.binary_search_by(|file| file.path.as_str().cmp(path)).ok()?;
        Some(files[at].kind)
    }

    /// Looks for changes nobody can see among those just read.
    pub(super) fn load_phantoms(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.status.value.clone() else {
            return;
        };
        // Not queued: a newer status makes the answer about the older one worthless
        let generation = self.phantoms.begin();
        let repo = self.repo.clone();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { find(&repo, &status) }).await;
            let _ = this.update(cx, |this, cx| {
                let before = this.phantoms.value.clone();
                if this.phantoms.finish(generation, found) && before != this.phantoms.value {
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn find(repo: &Repository, status: &Status) -> gitxium_core::Result<Arc<Phantoms>> {
    repo.phantom_changes(&status.unstaged).map(Arc::new)
}
