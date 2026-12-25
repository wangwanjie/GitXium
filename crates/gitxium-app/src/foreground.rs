//! Writes down how long the UI thread was kept busy, for measurements with the `driver` feature.
//!
//! `GITXIUM_FOREGROUND_LOG=<file>` turns it on. Each line is the time since the start of the application, how long the
//! thread was blocked (both in milliseconds), the kind of work and where it comes from. See docs/PERFORMANCE.md.

use std::{fs::File, io::Write as _, time::Duration};

use gpui_kit::{App, profiler::journal::ForegroundEvent, profiler::journal::ForegroundJournalEntry};

/// Shorter pieces of work are of no interest and would only make the log long.
const SHORTEST: Duration = Duration::from_millis(1);
const PACE: Duration = Duration::from_millis(50);

pub fn log(cx: &App) {
    let Some(path) = std::env::var_os("GITXIUM_FOREGROUND_LOG") else {
        return;
    };
    let mut collector = cx.foreground_journal().collector();
    let executor = cx.background_executor().clone();
    let started = executor.now();
    let timer = executor.clone();
    executor
        .spawn(async move {
            let Ok(mut file) = File::create(path) else {
                return;
            };
            loop {
                timer.timer(PACE).await;
                for entry in collector.collect_unseen().entries {
                    let ForegroundJournalEntry::Event(event) = entry else {
                        continue;
                    };
                    let took = event.duration();
                    if took < SHORTEST {
                        continue;
                    }
                    let (kind, source) = match event {
                        ForegroundEvent::TaskPoll(task) => {
                            let place = task.location;
                            ("task", format!("{}:{}", place.file(), place.line()))
                        }
                        ForegroundEvent::Action(_) => ("action", String::new()),
                        ForegroundEvent::Input(input) => ("input", input.kind.to_owned()),
                        ForegroundEvent::Draw(_) => ("draw", String::new()),
                        ForegroundEvent::View(view) => ("view", format!("{} {:?}", view.name, view.phase)),
                        // Presenting waits for the screen, and small polls were not in one piece
                        ForegroundEvent::Present(_) | ForegroundEvent::SmallPolls(_) => continue,
                    };
                    let at = event.start_time().saturating_duration_since(started);
                    let line = format!(
                        "{:.0} {:.1} {kind} {source}\n",
                        at.as_secs_f64() * 1000.,
                        took.as_secs_f64() * 1000.
                    );
                    if file.write_all(line.as_bytes()).is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
}
