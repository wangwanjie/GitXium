//! Display text for times, IDs and errors.

use std::sync::atomic::{AtomicBool, Ordering};

use gitxium_core::{
    ErrorCode, GitError,
    carry::{brought_to, left_on},
    model::ChangeKind,
    projects::{Advance, Skip},
};
use gitxium_i18n::{action_name, t, translate};
use gpui_kit::App;
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

use crate::state::Op;

/// Name of a journal action; simple mode replaces Git jargon with everyday words.
pub fn action(name: &str, cx: &App) -> String {
    action_in(name, crate::settings::settings(cx).simple)
}

pub fn action_in(name: &str, simple: bool) -> String {
    if !simple {
        return action_name(name);
    }
    match name {
        "commit" => t!("app.simple.save"),
        "commit.amend" => t!("app.simple.action.amend"),
        "stage" => t!("app.simple.action.stage"),
        "unstage" => t!("app.simple.action.unstage"),
        "fetch" => t!("app.simple.action.fetch"),
        "pull" => t!("app.simple.action.pull"),
        "push" => t!("app.simple.action.push"),
        _ => action_name(name),
    }
}

pub fn operation(op: &Op, cx: &App) -> String {
    operation_in(op, crate::settings::settings(cx).simple)
}

/// Names an operation of the interface. That is a journal action, except for a few steps only the interface has.
pub fn operation_in(op: &Op, simple: bool) -> String {
    let own = ["app.", "repo.", "branch_sync."];
    let name = if own.iter().any(|start| op.name.starts_with(start)) {
        translate(op.name, &[])
    } else {
        action_in(op.name, simple)
    };
    match &op.target {
        Some(target) => format!("{name} · {target}"),
        None => name,
    }
}

/// What became of a branch or repository that was to be moved forward.
pub fn advance(result: Result<&Advance, &GitError>) -> String {
    match result {
        Ok(Advance::UpToDate) => t!("desktop.update.up_to_date"),
        Ok(Advance::Updated { commits, .. }) => t!("desktop.update.updated", count = commits),
        Ok(Advance::Skipped { reason }) => match reason {
            Skip::Bare => t!("desktop.update.bare"),
            Skip::Detached => t!("desktop.update.detached"),
            Skip::NoUpstream => t!("desktop.update.no_upstream"),
            Skip::Ongoing => t!("desktop.update.ongoing"),
            Skip::Diverged => t!("desktop.update.diverged"),
            Skip::ChangesInTheWay => t!("desktop.update.in_the_way"),
            Skip::UpstreamGone => t!("desktop.update.upstream_gone"),
            Skip::InUse => t!("desktop.update.in_use"),
            Skip::OtherWorktree => t!("desktop.update.other_worktree"),
            Skip::WorktreeChanged => t!("desktop.update.worktree_changed"),
            Skip::WorktreeMissing => t!("desktop.update.worktree_missing"),
        },
        Err(error) if error.code == ErrorCode::Cancelled => t!("desktop.update.stopped"),
        Err(error) => t!("desktop.update.failed", reason = error_title(error)),
    }
}

fn local(seconds: i64) -> Option<ZonedDateTime> {
    let time = Timestamp::from_second(seconds).ok()?;
    Some(time.to_zoned_datetime(TimeZone::system()))
}

/// `2026-12-24 14:20`, in local time.
pub fn date_time(seconds: i64) -> String {
    local(seconds).map_or_else(String::new, |time| time.strftime("%Y-%m-%d %H:%M").to_string())
}

fn relative_from(now: i64, seconds: i64) -> String {
    let elapsed = now.saturating_sub(seconds);
    if elapsed < 60 {
        t!("app.time.now")
    } else if elapsed < 3600 {
        t!("app.time.minutes", count = elapsed / 60)
    } else if elapsed < 86_400 {
        t!("app.time.hours", count = elapsed / 3600)
    } else if elapsed < 7 * 86_400 {
        t!("app.time.days", count = elapsed / 86_400)
    } else {
        local(seconds).map_or_else(String::new, |time| time.strftime("%Y-%m-%d").to_string())
    }
}

/// Whether times are shown as such instead of how long ago they were. Kept here, as texts are put together in many
/// places that cannot ask the settings.
static EXACT: AtomicBool = AtomicBool::new(false);

pub fn show_exact_times(exact: bool) {
    EXACT.store(exact, Ordering::Relaxed);
}

/// `12-24 14:20` this year, which fits where `3 min ago` does, and a date for anything older.
fn exact_from(now: i64, seconds: i64) -> String {
    let (Some(time), Some(now)) = (local(seconds), local(now)) else {
        return String::new();
    };
    let format = if time.year() == now.year() {
        "%m-%d %H:%M"
    } else {
        "%Y-%m-%d"
    };
    time.strftime(format).to_string()
}

/// `3 min ago` for recent times, a date otherwise; or the time itself, if the user prefers that.
pub fn relative(seconds: i64) -> String {
    let now = Timestamp::now().as_second();
    if EXACT.load(Ordering::Relaxed) {
        exact_from(now, seconds)
    } else {
        relative_from(now, seconds)
    }
}

/// `38 min` without "ago", for the narrow end of a row.
fn age_from(now: i64, seconds: i64) -> String {
    let elapsed = now.saturating_sub(seconds);
    if elapsed < 60 {
        return t!("app.age.now");
    }
    if elapsed < 3600 {
        return t!("app.age.minutes", count = elapsed / 60);
    }
    if elapsed < 86_400 {
        return t!("app.age.hours", count = elapsed / 3600);
    }
    // By the calendar, as "yesterday" is meant that way
    let days = match (local(seconds), local(now)) {
        (Some(then), Some(now)) => {
            let span = then.date().until(now.date());
            span.map_or(elapsed / 86_400, |span| i64::from(span.get_days()))
        }
        _ => elapsed / 86_400,
    };
    match days {
        ..=1 => t!("app.age.yesterday"),
        2..30 => t!("app.age.days", count = days),
        30..365 => t!("app.age.months", count = days / 30),
        _ => t!("app.age.years", count = days / 365),
    }
}

/// How long ago something was, as short as possible; or the time itself, if the user prefers that.
pub fn age(seconds: i64) -> String {
    let now = Timestamp::now().as_second();
    if EXACT.load(Ordering::Relaxed) {
        exact_from(now, seconds)
    } else {
        age_from(now, seconds)
    }
}

/// Heading for a day in the timeline.
pub fn day(seconds: i64) -> String {
    let (Some(time), Some(now)) = (local(seconds), local(Timestamp::now().as_second())) else {
        return String::new();
    };
    if time.date() == now.date() {
        return t!("app.time.today");
    }
    if now
        .yesterday()
        .is_ok_and(|yesterday| yesterday.date() == time.date())
    {
        return t!("app.time.yesterday");
    }
    time.strftime("%Y-%m-%d").to_string()
}

/// `3.4 MB`, in units of 1000 like the file managers of most systems.
pub fn bytes(count: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if count < 1000 {
        return format!("{count} B");
    }
    // Three digits of precision are plenty, so losing the lowest bits of huge numbers does not matter
    let mut value = count as f64;
    let mut unit = "B";
    for next in UNITS {
        // What would be shown as "1000.0" belongs to the next unit
        if value < 999.95 {
            break;
        }
        value /= 1000.;
        unit = next;
    }
    format!("{value:.1} {unit}")
}

pub fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// `1.5 MB`, in units of 1024.
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024. {
            // One decimal is only useful for small numbers
            let digits = usize::from(unit != "B" && value < 10.);
            return format!("{value:.digits$} {unit}");
        }
        value /= 1024.;
    }
    format!("{value:.0} TB")
}

/// The serialized form of an error code, which the texts are keyed by.
pub fn error_code(code: ErrorCode) -> String {
    match serde_json::to_value(code) {
        Ok(serde_json::Value::String(text)) => text,
        _ => String::new(),
    }
}

pub fn error_title(error: &GitError) -> String {
    gitxium_i18n::error_title(&error_code(error.code))
}

pub fn error_hint(error: &GitError) -> String {
    gitxium_i18n::error_hint(&error_code(error.code))
}

/// Git's own output for the "details" area.
pub fn error_details(error: &GitError) -> String {
    match &error.command {
        Some(command) => format!("git {command}\n\n{}", error.message),
        None => error.message.clone(),
    }
}

/// One-letter status, the same letters Git prints.
pub fn change_letter(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "A",
        ChangeKind::Modified => "M",
        ChangeKind::Deleted => "D",
        ChangeKind::Renamed => "R",
        ChangeKind::Copied => "C",
        ChangeKind::TypeChanged => "T",
        ChangeKind::Untracked => "U",
        ChangeKind::Conflicted => "!",
    }
}

pub fn change_name(kind: ChangeKind) -> String {
    match kind {
        ChangeKind::Added => t!("app.change.added"),
        ChangeKind::Modified => t!("app.change.modified"),
        ChangeKind::Deleted => t!("app.change.deleted"),
        ChangeKind::Renamed => t!("app.change.renamed"),
        ChangeKind::Copied => t!("app.change.copied"),
        ChangeKind::TypeChanged => t!("app.change.type_changed"),
        ChangeKind::Untracked => t!("app.change.untracked"),
        ChangeKind::Conflicted => t!("app.change.conflicted"),
    }
}

/// Columns a name may take in the middle of a sentence, such as an entry of a menu.
const NAME_COLUMNS: usize = 32;

/// Leaves out the middle of a long name: branches often share their beginning, and the end tells them apart.
pub fn shortened(name: &str) -> String {
    // Characters of East Asian scripts are twice as wide
    let columns = |c: char| if c >= '\u{1100}' { 2 } else { 1 };
    if name.chars().map(columns).sum::<usize>() <= NAME_COLUMNS {
        return name.to_owned();
    }
    let half = (NAME_COLUMNS - 1) / 2;
    let fitting = |chars: &mut dyn Iterator<Item = char>| -> String {
        let mut used = 0;
        chars
            .take_while(|c| {
                used += columns(*c);
                used <= half
            })
            .collect()
    };
    let start = fitting(&mut name.chars());
    let end = fitting(&mut name.chars().rev());
    format!("{start}…{}", end.chars().rev().collect::<String>())
}

/// Splits a path into `(folder with trailing slash, file name)`.
pub fn split_path(path: &str) -> (&str, &str) {
    match path.trim_end_matches('/').rfind('/') {
        Some(at) => path.split_at(at + 1),
        None => ("", path),
    }
}

/// What a stash is about. Git puts the branch in front of what the user wrote; what GitXium wrote is translated.
pub fn stash_title(message: &str) -> String {
    if let Some(branch) = left_on(message) {
        return t!("branch_sync.waiting.title", name = branch);
    }
    if let Some(branch) = brought_to(message) {
        return t!("branch_sync.carry.title_brought", name = branch);
    }
    match message.split_once(": ") {
        Some((prefix, rest)) if prefix.starts_with("On ") => rest.to_owned(),
        _ => message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_of_the_interface_have_names() {
        for name in [
            "app.worktree.checking",
            "repo.submodule.checking",
            "branch_sync.carry.checking",
            "submodule.add",
        ] {
            assert!(!operation_in(&Op::quiet(name), false).contains(name), "{name}");
        }
    }

    #[test]
    fn long_names_lose_their_middle() {
        assert_eq!(shortened("main"), "main");
        let limit = "a".repeat(NAME_COLUMNS);
        assert_eq!(shortened(&limit), limit);
        let long = format!("feature/{}-login", "x".repeat(40));
        let short = shortened(&long);
        assert_eq!(short.chars().count(), NAME_COLUMNS - 1);
        assert!(
            short.starts_with("feature/x") && short.ends_with("x-login"),
            "{short}"
        );
        // Wide characters count twice
        assert_eq!(shortened(&"功能".repeat(20)).chars().count(), 15);
    }

    #[test]
    fn splits_paths_including_folders() {
        assert_eq!(split_path("a/b/c.rs"), ("a/b/", "c.rs"));
        assert_eq!(split_path("c.rs"), ("", "c.rs"));
        assert_eq!(split_path("a/sub/"), ("a/", "sub/"));
    }

    #[test]
    fn sizes_use_the_largest_fitting_unit() {
        let cases = [
            (0, "0 B"),
            (999, "999 B"),
            (1000, "1.0 KB"),
            (999_960, "1.0 MB"),
            (3_440_000_000, "3.4 GB"),
        ];
        for (count, text) in cases {
            assert_eq!(bytes(count), text);
        }
        assert!(bytes(u64::MAX).ends_with(" TB"));
    }

    #[test]
    fn old_times_become_dates() {
        let text = relative_from(1_800_000_000, 1_700_000_000);
        assert!(text.starts_with("2023-11-1"), "{text}");
    }

    #[test]
    fn ages_are_short() {
        // Window tests change the language, which must stay the same between both texts that are compared
        let _language = crate::tests::LANGUAGE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = 1_800_000_000;
        let key = |elapsed: i64| age_from(now, now - elapsed);
        assert_eq!(key(-50), t!("app.age.now"));
        assert_eq!(key(38 * 60 + 59), t!("app.age.minutes", count = 38));
        assert_eq!(key(23 * 3600), t!("app.age.hours", count = 23));
        assert_eq!(key(24 * 3600), t!("app.age.yesterday"));
        assert_eq!(key(5 * 86_400), t!("app.age.days", count = 5));
        assert_eq!(key(29 * 86_400), t!("app.age.days", count = 29));
        assert_eq!(key(31 * 86_400), t!("app.age.months", count = 1));
        assert_eq!(key(364 * 86_400), t!("app.age.months", count = 12));
        assert_eq!(key(800 * 86_400), t!("app.age.years", count = 2));
    }

    #[test]
    fn error_codes_match_translation_keys() {
        assert_eq!(error_code(ErrorCode::NonFastForward), "non_fast_forward");
    }
}
