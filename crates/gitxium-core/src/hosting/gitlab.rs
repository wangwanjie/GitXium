//! GitLab, where pull requests are called merge requests.

use reqwest::Method;
use serde_json::{Value, json};

use super::{
    address::encode,
    forge::{Call, Forge, joined, query},
    model::{
        Check, Filter, Issue, MergeMethod, Page, Pull, PullCommit, PullDetail, PullFile, PullState, Remark,
        RemarkKind, RemoteRepo,
    },
    shape,
    write::{Verdict, Write},
};
use crate::error::{ErrorCode, GitError, Result};

pub(super) struct GitLab;

fn conditions(filter: &Filter) -> String {
    let mut path = String::new();
    if let Some(author) = &filter.author {
        path.push_str(&query("author_username", author));
    }
    if let Some(text) = &filter.text {
        path.push_str(&query("search", text));
    }
    path
}

/// Notes without those GitLab writes itself, such as "changed the description".
fn note(value: &Value) -> Option<Remark> {
    if value["system"] == true {
        return None;
    }
    shape::remark(value)
}

impl Forge for GitLab {
    fn repositories(&self, call: &Call, page: u32) -> Result<Page<RemoteRepo>> {
        call.list(
            "/projects?membership=true&order_by=last_activity_at",
            page,
            shape::repository,
        )
    }

    fn pulls(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Pull>> {
        let state = match filter.state {
            Some(PullState::Open) => "opened",
            Some(PullState::Merged) => "merged",
            Some(PullState::Closed) => "closed",
            None => "all",
        };
        let path = format!(
            "{}/merge_requests?state={state}&order_by=updated_at&sort=desc{}",
            call.path,
            conditions(filter)
        );
        call.list(&path, page, shape::merge_request)
    }

    fn pull(&self, call: &Call, number: u64) -> Result<PullDetail> {
        let value = call.json(&format!("{}/merge_requests/{number}", call.path))?;
        let mut pull = shape::merge_request(&value).ok_or_else(|| {
            GitError::new(
                ErrorCode::CommandFailed,
                "the platform's answer cannot be understood",
            )
        })?;
        let project = call.json(&call.path)?;
        if value["source_project_id"] == value["target_project_id"] {
            pull.source_project = shape::some(&project["path_with_namespace"]);
        } else if let Some(id) = value["source_project_id"].as_u64() {
            // A private fork stays unknown
            let fork = call.json(&format!("/projects/{id}")).ok();
            pull.source_project = fork.and_then(|fork| shape::some(&fork["path_with_namespace"]));
        }
        let status = value["detailed_merge_status"].as_str().unwrap_or_default();
        let mergeable = match (status, value["merge_status"].as_str()) {
            ("mergeable", _) | ("", Some("can_be_merged")) => Some(true),
            ("checking" | "unchecked" | "preparing" | "approvals_syncing", _) => None,
            ("", Some("cannot_be_merged")) => Some(false),
            ("", _) => None,
            _ => Some(false),
        };
        let methods = match project["squash_option"].as_str() {
            Some("never") => vec![MergeMethod::Merge],
            Some("always") => vec![MergeMethod::Squash],
            _ => vec![MergeMethod::Merge, MergeMethod::Squash],
        };
        Ok(PullDetail {
            pull,
            body: shape::text(&value["description"]),
            mergeable,
            blocked: (mergeable == Some(false) && !status.is_empty()).then(|| status.to_owned()),
            methods,
        })
    }

    fn commits(&self, call: &Call, number: u64, page: u32) -> Result<Page<PullCommit>> {
        let path = format!("{}/merge_requests/{number}/commits", call.path);
        // Newest first, unlike everywhere else. Turning single pages around would mix up long lists
        call.list(&path, page, shape::commit)
    }

    fn files(&self, call: &Call, number: u64, page: u32) -> Result<Page<PullFile>> {
        let path = format!("{}/merge_requests/{number}", call.path);
        match call.list(&format!("{path}/diffs"), page, shape::file_by_flags) {
            // Before 15.7 there was only the list of everything
            Err(error) if error.code == ErrorCode::NotFound && page == 1 => {
                let value = call.json(&format!("{path}/changes"))?;
                let files = value["changes"].as_array().into_iter().flatten();
                Ok(Page {
                    items: files.filter_map(shape::file_by_flags).collect(),
                    next: None,
                })
            }
            found => found,
        }
    }

    fn checks(&self, call: &Call, head: &str) -> Result<Vec<Check>> {
        let path = format!("{}/repository/commits/{head}/statuses", call.path);
        Ok(call.list(&path, 1, shape::status)?.items)
    }

    fn remarks(&self, call: &Call, number: u64, page: u32) -> Result<Page<Remark>> {
        let path = format!("{}/merge_requests/{number}", call.path);
        let notes = call.list(&format!("{path}/notes?sort=asc&order_by=created_at"), page, note)?;
        let mut lists = vec![notes];
        if page == 1 {
            // Not every edition has approvals
            let approvals = match call.json(&format!("{path}/approvals")) {
                Ok(value) => value,
                Err(error) if matches!(error.code, ErrorCode::NotFound | ErrorCode::NotPermitted) => {
                    Value::Null
                }
                Err(error) => return Err(error),
            };
            let given = approvals["approved_by"].as_array().into_iter().flatten();
            lists.push(Page {
                items: given
                    .map(|approval| Remark {
                        kind: RemarkKind::Approved,
                        author: shape::text(&approval["user"]["username"]),
                        body: String::new(),
                        time: shape::time(&approval["approved_at"]),
                        path: None,
                        line: None,
                    })
                    .collect(),
                next: None,
            });
        }
        Ok(joined(lists))
    }

    fn issues(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Issue>> {
        let state = match filter.state {
            Some(PullState::Open) => "&state=opened",
            Some(_) => "&state=closed",
            None => "",
        };
        let path = format!(
            "{}/issues?order_by=updated_at&sort=desc{state}{}",
            call.path,
            conditions(filter)
        );
        call.list(&path, page, shape::issue)
    }

    fn issue_remarks(&self, call: &Call, id: &str, page: u32) -> Result<Page<Remark>> {
        let path = format!(
            "{}/issues/{}/notes?sort=asc&order_by=created_at",
            call.path,
            encode(id, false)
        );
        call.list(&path, page, note)
    }

    fn write(&self, call: &Call, write: &Write) -> Result<Value> {
        let path = &call.path;
        match write {
            Write::CreatePull(new) => {
                let title = if new.draft {
                    format!("Draft: {}", new.title)
                } else {
                    new.title.clone()
                };
                let mut body = json!({
                    "title": title,
                    "description": new.body,
                    "source_branch": new.source_branch,
                    "target_branch": new.target_branch,
                });
                let mut from = path.clone();
                if let Some(fork) = &new.source_project {
                    // It is made in the fork and points to this project
                    body["target_project_id"] = call.json(path)?["id"].clone();
                    from = format!("/projects/{}", encode(fork, false));
                }
                call.write(Method::POST, &format!("{from}/merge_requests"), &body)
            }
            Write::CommentPull { number, body }
            | Write::Review {
                number,
                body,
                verdict: Verdict::Comment,
                ..
            } => call.write(
                Method::POST,
                &format!("{path}/merge_requests/{number}/notes"),
                &json!({ "body": body }),
            ),
            Write::CommentIssue { id, body } => call.write(
                Method::POST,
                &format!("{path}/issues/{}/notes", encode(id, false)),
                &json!({ "body": body }),
            ),
            // Only approving is left, see `Write::check`
            Write::Review { number, head, .. } => call.write(
                Method::POST,
                &format!("{path}/merge_requests/{number}/approve"),
                &json!({ "sha": head }),
            ),
            Write::Merge { number, method, head } => call.write(
                Method::PUT,
                &format!("{path}/merge_requests/{number}/merge"),
                &json!({ "sha": head, "squash": *method == MergeMethod::Squash }),
            ),
        }
    }
}
