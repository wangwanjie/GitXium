//! Reading the answers. Missing fields become empty values: platforms differ by version, and a list with a gap is
//! more useful than none.

use serde_json::Value;

use super::{
    http::Reply,
    model::{
        Check, CheckState, Issue, Page, Pull, PullCommit, PullFile, PullState, Remark, RemarkKind,
        RemoteRepo, User,
    },
};
use crate::{error::Result, handover::plain, model::ChangeKind};

pub(super) fn text(value: &Value) -> String {
    plain(value.as_str().unwrap_or_default())
}

/// A text that is there and not empty.
pub(super) fn some(value: &Value) -> Option<String> {
    Some(text(value)).filter(|text| !text.is_empty())
}

pub(super) fn line(value: &Value) -> String {
    text(value).lines().next().unwrap_or_default().to_owned()
}

pub(super) fn time(value: &Value) -> i64 {
    value
        .as_str()
        .and_then(|text| text.parse::<jiff::Timestamp>().ok())
        .map_or(0, |time| time.as_second())
}

/// Counts come as numbers, and as text on Gitee.
pub(super) fn count(value: &Value) -> Option<u32> {
    match value {
        Value::Number(number) => number.as_u64().and_then(|number| u32::try_from(number).ok()),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

pub(super) fn oid(value: &Value) -> String {
    let id = value.as_str().unwrap_or_default();
    if super::address::is_commit(id) {
        id.to_owned()
    } else {
        String::new()
    }
}

/// Labels are objects with a name, or just names on GitLab.
fn labels(value: &Value) -> Vec<String> {
    let all = value.as_array().into_iter().flatten();
    all.filter_map(|label| some(&label["name"]).or_else(|| some(label)))
        .collect()
}

pub(super) fn page<T>(reply: &Reply, page: u32, read: impl Fn(&Value) -> Option<T>) -> Result<Page<T>> {
    let value = reply.json()?;
    // Searches wrap the list
    let list = value.as_array().or_else(|| value["items"].as_array());
    Ok(Page {
        items: list.into_iter().flatten().filter_map(read).collect(),
        next: reply.next_page(page),
    })
}

pub(super) fn user(value: &Value) -> User {
    User {
        login: some(&value["login"]).unwrap_or_else(|| text(&value["username"])),
        name: some(&value["name"]).or_else(|| some(&value["full_name"])),
    }
}

pub(super) fn repository(value: &Value) -> Option<RemoteRepo> {
    let private = value["private"].as_bool();
    Some(RemoteRepo {
        path: some(&value["full_name"]).or_else(|| some(&value["path_with_namespace"]))?,
        description: line(&value["description"]),
        private: private.unwrap_or_else(|| {
            value["visibility"]
                .as_str()
                .is_some_and(|level| level != "public")
        }),
        fork: value["fork"].as_bool().unwrap_or(false) || value["forked_from_project"].is_object(),
        archived: value["archived"].as_bool().unwrap_or(false),
        default_branch: some(&value["default_branch"]),
        https_url: some(&value["clone_url"])
            .or_else(|| some(&value["http_url_to_repo"]))
            .or_else(|| some(&value["html_url"])),
        ssh_url: some(&value["ssh_url"]).or_else(|| some(&value["ssh_url_to_repo"])),
        updated: ["pushed_at", "last_activity_at", "updated_at"]
            .iter()
            .map(|name| time(&value[name]))
            .find(|time| *time > 0)
            .unwrap_or(0),
    })
}

/// A pull request as GitHub, Gitee and Gitea describe it. Search results leave the branches out.
pub(super) fn pull(value: &Value) -> Option<Pull> {
    let merged = value["merged"].as_bool().unwrap_or(false)
        || value["merged_at"].is_string()
        || value["pull_request"]["merged_at"].is_string()
        || value["pull_request"]["merged"].as_bool().unwrap_or(false)
        || value["state"] == "merged";
    let title = line(&value["title"]);
    Some(Pull {
        number: value["number"].as_u64()?,
        state: match value["state"].as_str() {
            _ if merged => PullState::Merged,
            Some("open") => PullState::Open,
            _ => PullState::Closed,
        },
        draft: value["draft"].as_bool().unwrap_or(false),
        title,
        author: text(&value["user"]["login"]),
        source_branch: text(&value["head"]["ref"]),
        source_project: some(&value["head"]["repo"]["full_name"]),
        target_branch: text(&value["base"]["ref"]),
        head: oid(&value["head"]["sha"]),
        labels: labels(&value["labels"]),
        created: time(&value["created_at"]),
        updated: time(&value["updated_at"]),
    })
}

pub(super) fn merge_request(value: &Value) -> Option<Pull> {
    Some(Pull {
        number: value["iid"].as_u64()?,
        title: line(&value["title"]),
        state: match value["state"].as_str() {
            Some("merged") => PullState::Merged,
            Some("opened" | "locked") => PullState::Open,
            _ => PullState::Closed,
        },
        draft: value["draft"].as_bool().unwrap_or(false),
        author: text(&value["author"]["username"]),
        source_branch: text(&value["source_branch"]),
        // Only numbers are told; the caller finds out the name of a fork where it matters
        source_project: None,
        target_branch: text(&value["target_branch"]),
        head: oid(&value["sha"]),
        labels: labels(&value["labels"]),
        created: time(&value["created_at"]),
        updated: time(&value["updated_at"]),
    })
}

pub(super) fn commit(value: &Value) -> Option<PullCommit> {
    let id = oid(&value["sha"]);
    // GitLab has everything on one level
    let (id, detail) = if id.is_empty() {
        (oid(&value["id"]), value)
    } else {
        (id, &value["commit"])
    };
    Some(PullCommit {
        id: Some(id).filter(|id| !id.is_empty())?,
        subject: line(&detail["message"]),
        author: some(&detail["author"]["name"]).unwrap_or_else(|| text(&detail["author_name"])),
        time: Some(time(&detail["author"]["date"]))
            .filter(|time| *time > 0)
            .unwrap_or_else(|| time(&detail["authored_date"])),
    })
}

/// A changed file as GitHub and Gitea describe it.
pub(super) fn file(value: &Value) -> Option<PullFile> {
    let kind = match value["status"].as_str() {
        Some("added") => ChangeKind::Added,
        Some("removed" | "deleted") => ChangeKind::Deleted,
        Some("renamed") => ChangeKind::Renamed,
        Some("copied") => ChangeKind::Copied,
        _ => ChangeKind::Modified,
    };
    let mut file = PullFile::new(some(&value["filename"])?, some(&value["previous_filename"]), kind);
    file.change.additions = count(&value["additions"]);
    file.change.deletions = count(&value["deletions"]);
    file.patch = value["patch"].as_str().map(str::to_owned);
    Some(file)
}

/// A changed file as GitLab and, one level deeper, Gitee describe it.
pub(super) fn file_by_flags(value: &Value) -> Option<PullFile> {
    let flag = |name: &str| value[name].as_bool().unwrap_or(false);
    let kind = if flag("new_file") {
        ChangeKind::Added
    } else if flag("deleted_file") {
        ChangeKind::Deleted
    } else if flag("renamed_file") {
        ChangeKind::Renamed
    } else {
        ChangeKind::Modified
    };
    let mut file = PullFile::new(some(&value["new_path"])?, some(&value["old_path"]), kind);
    file.patch = value["diff"]
        .as_str()
        .filter(|patch| !patch.is_empty() && !flag("too_large") && !flag("collapsed"))
        .map(str::to_owned);
    if let Some(patch) = &file.patch {
        let counted = crate::diff::parse_file_patch(file.change.clone(), patch, 1);
        file.change.additions = counted.change.additions;
        file.change.deletions = counted.change.deletions;
    }
    Some(file)
}

pub(super) fn check_state(word: &str) -> CheckState {
    match word {
        "success" | "completed" => CheckState::Passed,
        "failure" | "failed" | "error" | "timed_out" | "startup_failure" | "action_required" | "warning" => {
            CheckState::Failed
        }
        "neutral" | "skipped" | "cancelled" | "canceled" | "stale" | "manual" => CheckState::Skipped,
        _ => CheckState::Pending,
    }
}

pub(super) fn check_run(value: &Value) -> Option<Check> {
    let state = value["conclusion"]
        .as_str()
        .filter(|_| value["status"] == "completed")
        .map_or(CheckState::Pending, check_state);
    Some(Check {
        name: some(&value["name"])?,
        state,
        summary: line(&value["output"]["title"]),
        link: some(&value["details_url"]).or_else(|| some(&value["html_url"])),
    })
}

/// A status set from outside. GitLab calls the fields differently.
pub(super) fn status(value: &Value) -> Option<Check> {
    let word = value["state"]
        .as_str()
        .or(value["status"].as_str())
        .unwrap_or_default();
    let mut state = check_state(word);
    if state == CheckState::Failed && value["allow_failure"] == true {
        state = CheckState::Skipped;
    }
    Some(Check {
        name: some(&value["context"]).or_else(|| some(&value["name"]))?,
        state,
        summary: line(&value["description"]),
        link: some(&value["target_url"]),
    })
}

pub(super) fn remark(value: &Value) -> Option<Remark> {
    let place = &value["position"];
    Some(Remark {
        kind: RemarkKind::Comment,
        author: some(&value["user"]["login"]).unwrap_or_else(|| text(&value["author"]["username"])),
        body: text(&value["body"]),
        time: time(&value["created_at"]),
        path: some(&value["path"])
            .or_else(|| some(&place["new_path"]))
            .or_else(|| some(&place["old_path"])),
        line: ["line", "original_line", "new_line"]
            .iter()
            .find_map(|name| count(&value[name]))
            .or_else(|| count(&place["new_line"]))
            .or_else(|| count(&place["old_line"])),
    })
}

/// A review as GitHub and Gitea describe it. Reviews that only hold comments on lines say nothing themselves.
pub(super) fn review(value: &Value) -> Option<Remark> {
    let kind = match value["state"].as_str()? {
        _ if value["dismissed"] == true => RemarkKind::Dismissed,
        "APPROVED" => RemarkKind::Approved,
        "CHANGES_REQUESTED" | "REQUEST_CHANGES" => RemarkKind::ChangesRequested,
        "DISMISSED" => RemarkKind::Dismissed,
        "COMMENTED" | "COMMENT" => RemarkKind::Comment,
        // Not sent yet
        _ => return None,
    };
    let body = text(&value["body"]);
    if kind == RemarkKind::Comment && body.trim().is_empty() {
        return None;
    }
    Some(Remark {
        kind,
        author: text(&value["user"]["login"]),
        body,
        time: time(&value["submitted_at"]),
        path: None,
        line: None,
    })
}

pub(super) fn issue(value: &Value) -> Option<Issue> {
    // GitHub lists pull requests among the issues
    if value["pull_request"].is_object() {
        return None;
    }
    let id = match (&value["iid"], &value["number"]) {
        (Value::Number(id), _) | (_, Value::Number(id)) => id.to_string(),
        (_, id) => some(id)?,
    };
    // It becomes a part of addresses and branch names
    if !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    Some(Issue {
        id,
        title: line(&value["title"]),
        open: matches!(value["state"].as_str(), Some("open" | "opened" | "progressing")),
        author: some(&value["user"]["login"]).unwrap_or_else(|| text(&value["author"]["username"])),
        labels: labels(&value["labels"]),
        created: time(&value["created_at"]),
        updated: time(&value["updated_at"]),
        body: some(&value["body"]).unwrap_or_else(|| text(&value["description"])),
    })
}
