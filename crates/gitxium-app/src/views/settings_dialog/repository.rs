//! Settings of the repository in front. They are kept in its own Git configuration.

use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Window,
    component::{Disableable as _, switch::Switch},
};

use super::parts::{Group, Row};
use crate::{
    commands,
    state::{Load, RepoState},
    windows,
};

#[derive(Default)]
pub struct RepositorySettings {
    /// `None` when no repository is open.
    repo: Option<Entity<RepoState>>,
    remembers: Load<bool>,
}

impl RepositorySettings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let owner = cx.entity().downgrade();
        let id = window.window_handle().window_id();
        // The command that opens the settings still holds the window's shell
        cx.defer(move |cx| {
            let workspace = windows::shell_of(id, cx).and_then(|shell| shell.read(cx).workspace());
            let repo = workspace.map(|workspace| workspace.read(cx).state.clone());
            let _ = owner.update(cx, |this, cx| {
                this.repo = repo;
                this.read(cx);
                cx.notify();
            });
        });
        Self::default()
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = &self.repo else {
            return;
        };
        let repo = repo.read(cx).repo.clone();
        let generation = self.remembers.begin();
        let value = cx.background_spawn(async move { repo.remembers_conflicts() });
        cx.spawn(async move |this, cx| {
            let value = value.await;
            let _ = this.update(cx, |this, cx| {
                this.remembers.finish(generation, value);
                cx.notify();
            });
        })
        .detach();
    }

    fn remember(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let work = commands::remember_conflicts(&repo, on, cx);
        self.remembers.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            work.await;
            // Whatever came of it is what is shown
            let _ = this.update(cx, |this, cx| this.read(cx));
        })
        .detach();
    }

    pub fn group(&self, this: &Entity<Self>, cx: &App) -> Option<Group> {
        let name = self.repo.as_ref()?.read(cx).repo.name();
        let title = t!("merge_traps.memory.setting");
        let owner = this.downgrade();
        let control = Switch::new("setting-remember-conflicts")
            .checked(self.remembers.value == Some(true))
            .disabled(self.remembers.value.is_none())
            .accessibility_label(title.clone())
            .on_click(move |on: &bool, _, cx| {
                let _ = owner.update(cx, |this, cx| this.remember(*on, cx));
            });
        let row = Row::new(title, t!("merge_traps.memory.hint"), control);
        Some(Group::new(t!("merge_traps.memory.group", name = name), vec![row]))
    }
}
