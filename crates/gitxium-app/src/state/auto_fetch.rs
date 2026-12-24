//! Fetches open repositories now and then. It never speaks up: without a network, or without a stored password, it just
//! waits longer before the next try.

use std::time::Duration;

use gitxium_core::{autofetch::next_round, runner::Cancel, watch::RepoChange};
use gpui_kit::{AppContext as _, Context, Task};

use super::RepoState;
use crate::settings::settings;

/// How often to look whether it is time. Changed settings take effect at the next look.
const LOOK: Duration = Duration::from_secs(30);

/// Stops a fetch whose repository has been closed.
struct StopOnDrop(Cancel);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Runs for as long as the returned task lives.
pub fn start(cx: &mut Context<RepoState>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let mut waited = Duration::ZERO;
        let mut failures = 0;
        loop {
            cx.background_executor().timer(LOOK).await;
            waited += LOOK;
            let due = this.update(cx, |state, cx| {
                let interval = Duration::from_secs(u64::from(settings(cx).auto_fetch_minutes) * 60);
                let busy = state.is_busy() || state.status().is_none_or(|status| status.ongoing.is_some());
                let ready = !interval.is_zero() && !busy && waited >= next_round(interval, failures);
                ready.then(|| state.repo.clone())
            });
            let repo = match due {
                Ok(Some(repo)) => repo,
                Ok(None) => continue,
                Err(_) => return,
            };
            waited = Duration::ZERO;
            let stop = StopOnDrop(Cancel::new());
            let cancel = stop.0.clone();
            let round = cx
                .background_spawn(async move { repo.fetch_silently(&cancel) })
                .await;
            failures = match &round {
                Ok(round) if round.error.is_none() => 0,
                _ => failures.saturating_add(1),
            };
            if round.is_ok_and(|round| !round.updated.is_empty()) {
                let change = RepoChange {
                    files: false,
                    refs: true,
                    journal: true,
                };
                if this.update(cx, |state, cx| state.refresh(change, cx)).is_err() {
                    return;
                }
            }
        }
    })
}
