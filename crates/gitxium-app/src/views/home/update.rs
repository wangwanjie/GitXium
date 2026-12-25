//! Moving several repositories forward at once. Only what needs no decision happens; the rest says why it did not.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
};

use gitxium_core::{
    ErrorCode, GitError, Repository,
    projects::{Advance, Skip},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AppContext as _, Context, Window,
    component::{WindowExt as _, notification::Notification},
};

use super::Home;
use crate::{closing::Work, format, settings::settings};

/// Connections at a time, so that servers do not turn the user away.
const AT_ONCE: usize = 2;

pub(super) enum Outcome {
    Waiting,
    Working,
    Done(Advance),
    Failed(GitError),
}

#[derive(Default)]
pub(super) struct Updating {
    waiting: VecDeque<PathBuf>,
    /// Kept after the end, because the reasons are worth reading.
    outcomes: HashMap<PathBuf, Outcome>,
    working: usize,
    cancel: Cancel,
}

fn skipped(reason: Skip) -> String {
    match reason {
        Skip::Bare => t!("desktop.update.bare"),
        Skip::Detached => t!("desktop.update.detached"),
        Skip::NoUpstream => t!("desktop.update.no_upstream"),
        Skip::Ongoing => t!("desktop.update.ongoing"),
        Skip::Diverged => t!("desktop.update.diverged"),
        Skip::ChangesInTheWay => t!("desktop.update.in_the_way"),
    }
}

impl Outcome {
    pub fn text(&self) -> String {
        match self {
            Self::Waiting => t!("desktop.update.waiting"),
            Self::Working => t!("desktop.update.working"),
            Self::Done(Advance::UpToDate) => t!("desktop.update.up_to_date"),
            Self::Done(Advance::Updated { commits, .. }) => t!("desktop.update.updated", count = commits),
            Self::Done(Advance::Skipped { reason }) => skipped(*reason),
            Self::Failed(error) => t!("desktop.update.failed", reason = format::error_title(error)),
        }
    }

    pub fn needs_attention(&self) -> bool {
        matches!(self, Self::Done(Advance::Skipped { .. }) | Self::Failed(_))
    }
}

impl Updating {
    pub fn is_running(&self) -> bool {
        self.working > 0
    }

    pub fn of(&self, path: &Path) -> Option<&Outcome> {
        self.outcomes.get(path)
    }

    pub fn at_stake(&self) -> Option<Work> {
        let cancel = self.cancel.clone();
        self.is_running().then(|| {
            Work::running(
                t!("desktop.update.running"),
                Some(Rc::new(move |_| cancel.cancel())),
            )
        })
    }
}

impl Home {
    pub fn update_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = &settings(cx).desktop.library.entries;
        let paths = entries.iter().map(|entry| entry.path.clone()).collect();
        self.update_these(paths, window, cx);
    }

    pub fn update_these(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.updating.is_running() {
            window.push_notification(t!("desktop.update.running"), cx);
            return;
        }
        if paths.is_empty() {
            window.push_notification(t!("desktop.update.nothing"), cx);
            return;
        }
        self.updating = Updating {
            outcomes: paths
                .iter()
                .map(|path| (path.clone(), Outcome::Waiting))
                .collect(),
            waiting: paths.into(),
            ..Updating::default()
        };
        for _ in 0..AT_ONCE {
            self.update_next(window, cx);
        }
        cx.notify();
    }

    pub(super) fn stop_updating(&mut self, cx: &mut Context<Self>) {
        self.updating.cancel.cancel();
        cx.notify();
    }

    fn update_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.updating.cancel.is_cancelled() {
            // Not started, so there is nothing to tell about them
            for path in std::mem::take(&mut self.updating.waiting) {
                self.updating.outcomes.remove(&path);
            }
        }
        let Some(path) = self.updating.waiting.pop_front() else {
            if !self.updating.is_running() {
                self.finish_updating(window, cx);
            }
            return;
        };
        self.updating.working += 1;
        self.updating.outcomes.insert(path.clone(), Outcome::Working);
        let (folder, cancel) = (path.clone(), self.updating.cancel.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { Repository::open(&folder)?.advance(&cancel, &mut |_| {}) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.updating.working -= 1;
                match result {
                    Err(error) if error.code == ErrorCode::Cancelled => {
                        this.updating.outcomes.remove(&path);
                    }
                    Err(error) => {
                        this.updating
                            .outcomes
                            .insert(path.clone(), Outcome::Failed(error));
                    }
                    Ok(advance) => {
                        this.updating
                            .outcomes
                            .insert(path.clone(), Outcome::Done(advance));
                    }
                }
                this.overviews
                    .update(cx, |overviews, cx| overviews.ask_again(path, cx));
                this.update_next(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_updating(&self, window: &mut Window, cx: &mut Context<Self>) {
        struct Updated;
        let count = |wanted: fn(&Outcome) -> bool| {
            self.updating
                .outcomes
                .values()
                .filter(|outcome| wanted(outcome))
                .count()
        };
        let updated = count(|outcome| matches!(outcome, Outcome::Done(Advance::Updated { .. })));
        let current = count(|outcome| matches!(outcome, Outcome::Done(Advance::UpToDate)));
        let skipped = count(|outcome| matches!(outcome, Outcome::Done(Advance::Skipped { .. })));
        let failed = count(|outcome| matches!(outcome, Outcome::Failed(_)));
        let text = t!(
            "desktop.update.summary",
            updated = updated,
            current = current,
            skipped = skipped,
            failed = failed
        );
        let notice = if skipped + failed > 0 {
            Notification::warning(text)
        } else {
            Notification::success(text)
        };
        window.push_notification(notice.id::<Updated>(), cx);
    }
}
