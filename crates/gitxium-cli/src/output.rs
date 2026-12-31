//! The JSON envelope, exit codes and plain-text rendering.

use std::{borrow::Cow, fmt::Write as _};

use gitxium_core::{
    ErrorCode, GitError,
    model::{ChangeKind, FileChange},
};
use serde_json::{Value, json};

use crate::{branches, execute::Failure, ops::Preview};

/// Exit codes are part of the public interface: add only, never renumber. 0 is success.
pub fn exit_code(code: ErrorCode) -> u8 {
    match code {
        ErrorCode::CommandFailed => 1,
        ErrorCode::InvalidArgument => 2,
        ErrorCode::NotARepository => 3,
        ErrorCode::NotFound => 4,
        ErrorCode::AlreadyExists => 5,
        ErrorCode::DirtyWorktree => 6,
        ErrorCode::Conflict => 7,
        ErrorCode::NothingToCommit => 8,
        ErrorCode::IdentityMissing => 9,
        ErrorCode::AuthFailed => 10,
        ErrorCode::Network => 11,
        ErrorCode::NonFastForward => 12,
        ErrorCode::NoUpstream => 13,
        ErrorCode::HookFailed => 14,
        ErrorCode::Locked => 15,
        ErrorCode::Cancelled => 16,
        ErrorCode::ConfirmationRequired => 17,
        ErrorCode::SecretDetected => 18,
        ErrorCode::Io => 19,
        ErrorCode::GitNotFound => 20,
        ErrorCode::StalePlan => 21,
        ErrorCode::OutcomeUnknown => 22,
        ErrorCode::NotPermitted => 23,
        ErrorCode::GitTooOld => 24,
        ErrorCode::NoWorktree => 25,
        ErrorCode::LocalFilesInTheWay => 26,
        ErrorCode::TransportBlocked => 27,
    }
}

pub fn success(data: Value) -> Value {
    json!({ "ok": true, "data": data })
}

pub fn code_name(code: ErrorCode) -> String {
    code_name_of(code)
}

/// The name a value has in JSON.
pub fn code_name_of(value: impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub fn failure(failure: &Failure) -> Value {
    let GitError {
        code, message, hint, ..
    } = &failure.error;
    let mut error = json!({ "code": code, "message": message, "hint": hint });
    if let Some(preview) = &failure.preview {
        error["preview"] = json!(preview);
    }
    for (name, value) in failure.details.as_object().into_iter().flatten() {
        error[name] = value.clone();
    }
    json!({ "ok": false, "error": error })
}

/// The error as people read it, with the localized title.
pub fn failure_text(failure: &Failure) -> String {
    let error = &failure.error;
    let code = code_name(error.code);
    let mut text = format!(
        "error[{code}]: {}\n{}\n",
        gitxium_i18n::error_title(&code),
        error.message
    );
    if let Some(hint) = &error.hint {
        let _ = writeln!(text, "hint: {hint}");
    }
    if let Some(id) = failure.details["journal_id"].as_str() {
        let _ = writeln!(text, "journal entry: {id}");
    }
    if let Some(preview) = &failure.preview {
        text.push_str(&preview_text(preview));
    }
    text
}

fn letter(kind: ChangeKind) -> char {
    match kind {
        ChangeKind::Added => 'A',
        ChangeKind::Modified => 'M',
        ChangeKind::Deleted => 'D',
        ChangeKind::Renamed => 'R',
        ChangeKind::Copied => 'C',
        ChangeKind::TypeChanged => 'T',
        ChangeKind::Untracked => '?',
        ChangeKind::Conflicted => 'U',
    }
}

pub fn files_text(files: &[FileChange]) -> String {
    let mut text = String::new();
    for file in files {
        let _ = write!(text, "  {} ", letter(file.kind));
        if let Some(old) = &file.old_path {
            let _ = write!(text, "{} -> ", one_line(old));
        }
        text.push_str(&one_line(&file.path));
        if let (Some(additions), Some(deletions)) = (file.additions, file.deletions) {
            let _ = write!(text, "  +{additions} -{deletions}");
        }
        text.push('\n');
    }
    text
}

pub fn preview_text(preview: &Preview) -> String {
    let mut text = format!("preview: {} [{:?}]\n", preview.summary, preview.risk);
    text.push_str(&files_text(&preview.files));
    if !preview.pulls.is_empty() {
        let pulls = serde_json::to_value(&preview.pulls).unwrap_or_default();
        let _ = writeln!(text, "{}", branches::pull_text(&pulls).trim_start_matches('\n'));
    }
    for branch in preview.gone.iter().flat_map(|gone| &gone.delete) {
        let _ = writeln!(
            text,
            "  {} {} {}",
            branch.name,
            short(&branch.target),
            one_line(&branch.subject)
        );
    }
    if let Some(plan) = &preview.push {
        for update in plan.updates.iter().take(50) {
            let _ = writeln!(
                text,
                "  {} -> {} {} [{:?}]",
                update.source, plan.remote, update.destination, update.effect
            );
        }
        if plan.updates.len() > 50 {
            let _ = writeln!(text, "  … {} refs in total", plan.updates.len());
        }
    }
    for commit in &preview.commits {
        let _ = writeln!(text, "  {} {}", short(&commit.id), one_line(&commit.subject));
    }
    for finding in &preview.findings {
        let _ = writeln!(text, "  ! {} {}", finding.path, finding.rule);
    }
    for note in &preview.notes {
        let _ = writeln!(text, "  note: {note}");
    }
    if let Some(plan) = &preview.plan {
        let _ = writeln!(text, "  plan: {}", plan.plan_id);
    }
    text
}

/// Text by others without anything that a terminal takes as a command, such as going back to overwrite a line.
pub fn one_line(text: &str) -> String {
    text.chars().filter(|letter| !letter.is_control()).collect()
}

/// Several lines of text without anything that a terminal takes as a command.
pub fn printable(text: &str) -> Cow<'_, str> {
    let is_command = |letter: char| letter.is_control() && !matches!(letter, '\n' | '\t');
    if !text.contains(is_command) {
        return text.into();
    }
    text.chars()
        .filter(|letter| !is_command(*letter))
        .collect::<String>()
        .into()
}

pub fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// `YYYY-MM-DD HH:MM` in UTC, from Unix seconds.
pub fn date(time: i64) -> String {
    let days = time.div_euclid(86_400);
    let seconds = time.rem_euclid(86_400);
    // Civil-from-days over 400-year eras, with years starting in March so leap days come last
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        seconds / 3600,
        seconds % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates() {
        assert_eq!(date(0), "1970-01-01 00:00");
        assert_eq!(date(951_827_696), "2000-02-29 12:34");
        assert_eq!(date(-1), "1969-12-31 23:59");
    }

    #[test]
    fn others_cannot_send_commands_to_the_terminal() {
        assert_eq!(one_line("evil\r\u{1b}[2K ok\nnext"), "evil[2K oknext");
        assert_eq!(
            printable("evil\r\u{1b}[2K ok\n\tnext \u{9b}1m界\u{7}"),
            "evil[2K ok\n\tnext 1m界"
        );
    }
}
