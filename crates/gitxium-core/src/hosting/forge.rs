//! What every platform with an interface can do here.

use reqwest::Method;
use serde_json::{Value, json};

use super::{
    address::{Platform, encode},
    http::{Http, Reply},
    model::{
        Check, Filter, Issue, MergeMethod, Page, Pull, PullCommit, PullDetail, PullFile, PullState, Remark,
        RemoteRepo, User,
    },
    shape,
    write::{Verdict, Write},
};
use crate::{error::Result, runner::Cancel};

/// Entries per page.
pub(super) const PER_PAGE: u32 = 50;

/// One conversation with a platform about one project.
pub(super) struct Call<'a> {
    pub http: &'a Http,
    /// The project as it is written in addresses.
    pub path: String,
    pub cancel: &'a Cancel,
}

impl Call<'_> {
    pub fn get(&self, path: &str) -> Result<Reply> {
        self.http.get(path, self.cancel)
    }

    pub fn json(&self, path: &str) -> Result<Value> {
        self.get(path)?.json()
    }

    pub fn list<T>(&self, path: &str, page: u32, read: impl Fn(&Value) -> Option<T>) -> Result<Page<T>> {
        let joint = if path.contains('?') { '&' } else { '?' };
        // Gitea calls the size of a page differently, and ignores the other name
        let path = format!("{path}{joint}page={page}&per_page={PER_PAGE}&limit={PER_PAGE}");
        shape::page(&self.get(&path)?, page, read)
    }

    pub fn write(&self, method: Method, path: &str, body: &Value) -> Result<Value> {
        let reply = self.http.write(method, path, body, self.cancel)?;
        // Some confirmations are empty
        Ok(serde_json::from_slice(&reply.body).unwrap_or(Value::Null))
    }
}

pub(super) trait Forge: Sync {
    fn user(&self, call: &Call) -> Result<User> {
        Ok(shape::user(&call.json("/user")?))
    }

    fn repositories(&self, call: &Call, page: u32) -> Result<Page<RemoteRepo>>;
    fn pulls(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Pull>>;
    fn pull(&self, call: &Call, number: u64) -> Result<PullDetail>;
    fn commits(&self, call: &Call, number: u64, page: u32) -> Result<Page<PullCommit>>;
    fn files(&self, call: &Call, number: u64, page: u32) -> Result<Page<PullFile>>;
    fn checks(&self, call: &Call, head: &str) -> Result<Vec<Check>>;
    fn remarks(&self, call: &Call, number: u64, page: u32) -> Result<Page<Remark>>;
    fn issues(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Issue>>;

    fn issue(&self, call: &Call, id: &str) -> Result<Issue> {
        let value = call.json(&format!("{}/issues/{}", call.path, encode(id, false)))?;
        shape::issue(&value).ok_or_else(|| {
            crate::error::GitError::new(crate::error::ErrorCode::NotFound, "this is not an issue")
        })
    }

    fn issue_remarks(&self, call: &Call, id: &str, page: u32) -> Result<Page<Remark>> {
        let path = format!("{}/issues/{}/comments", call.path, encode(id, false));
        call.list(&path, page, shape::remark)
    }

    /// Carries out what was agreed to; it has been checked before.
    fn write(&self, call: &Call, write: &Write) -> Result<Value>;
}

pub(super) fn forge(platform: Platform) -> Option<&'static dyn Forge> {
    match platform {
        Platform::GitHub => Some(&GitHub),
        Platform::GitLab => Some(&super::gitlab::GitLab),
        Platform::Gitee => Some(&super::gitee::Gitee),
        Platform::Gitea => Some(&super::gitea::Gitea),
        Platform::Bitbucket | Platform::AzureDevops => None,
    }
}

pub(super) fn query(name: &str, value: &str) -> String {
    format!("&{name}={}", encode(value, false))
}

/// The methods a project allows, by the names of its settings. All of them when it does not tell.
pub(super) fn methods(project: &Value, names: [&str; 3]) -> Vec<MergeMethod> {
    MergeMethod::ALL
        .into_iter()
        .zip(names)
        .filter(|(_, name)| project[name] != false)
        .map(|(method, _)| method)
        .collect()
}

/// Joins comments, reviews and the like, each of which has pages of its own.
pub(super) fn joined(lists: Vec<Page<Remark>>) -> Page<Remark> {
    let next = lists.iter().filter_map(|list| list.next).max();
    let mut items: Vec<Remark> = lists.into_iter().flat_map(|list| list.items).collect();
    items.sort_by_key(|remark| remark.time);
    Page { items, next }
}

struct GitHub;

impl GitHub {
    /// The plain lists can neither look for text nor for authors.
    fn search(call: &Call, kind: &str, filter: &Filter) -> String {
        let project = call.path.trim_start_matches("/repos/");
        let state = match filter.state {
            Some(PullState::Open) => " is:open",
            Some(PullState::Merged) => " is:merged",
            Some(PullState::Closed) if kind == "pr" => " is:closed is:unmerged",
            Some(PullState::Closed) => " is:closed",
            None => "",
        };
        // Quotes keep the text from adding conditions of its own
        let text = filter.text.as_ref().map_or_else(String::new, |text| {
            format!(" \"{}\"", text.replace(['"', '\\'], " ").trim())
        });
        let author = filter.author.as_ref().map_or_else(String::new, |author| {
            format!(" author:\"{}\"", author.replace(['"', '\\'], ""))
        });
        format!(
            "/search/issues?sort=updated&order=desc&q={}",
            encode(&format!("repo:{project} is:{kind}{state}{author}{text}"), false)
        )
    }
}

impl Forge for GitHub {
    fn repositories(&self, call: &Call, page: u32) -> Result<Page<RemoteRepo>> {
        call.list("/user/repos?sort=pushed", page, shape::repository)
    }

    fn pulls(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Pull>> {
        if filter.text.is_some() || filter.author.is_some() {
            return call.list(&Self::search(call, "pr", filter), page, shape::pull);
        }
        let state = match filter.state {
            Some(PullState::Open) => "open",
            Some(_) => "closed",
            None => "all",
        };
        let path = format!("{}/pulls?state={state}&sort=updated&direction=desc", call.path);
        let mut found = call.list(&path, page, shape::pull)?;
        // "closed" includes what was merged
        found
            .items
            .retain(|pull| filter.state.is_none_or(|state| pull.state == state));
        Ok(found)
    }

    fn pull(&self, call: &Call, number: u64) -> Result<PullDetail> {
        let value = call.json(&format!("{}/pulls/{number}", call.path))?;
        let project = call.json(&call.path)?;
        let blocked = value["mergeable_state"]
            .as_str()
            .filter(|state| matches!(*state, "dirty" | "blocked" | "behind" | "draft"));
        detail(
            &value,
            blocked,
            methods(
                &project,
                ["allow_merge_commit", "allow_squash_merge", "allow_rebase_merge"],
            ),
        )
    }

    fn commits(&self, call: &Call, number: u64, page: u32) -> Result<Page<PullCommit>> {
        call.list(
            &format!("{}/pulls/{number}/commits", call.path),
            page,
            shape::commit,
        )
    }

    fn files(&self, call: &Call, number: u64, page: u32) -> Result<Page<PullFile>> {
        call.list(&format!("{}/pulls/{number}/files", call.path), page, shape::file)
    }

    fn checks(&self, call: &Call, head: &str) -> Result<Vec<Check>> {
        let runs = call.json(&format!("{}/commits/{head}/check-runs?per_page=100", call.path))?;
        let statuses = call.json(&format!("{}/commits/{head}/status?per_page=100", call.path))?;
        let runs = runs["check_runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(shape::check_run);
        let statuses = statuses["statuses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(shape::status);
        Ok(runs.chain(statuses).collect())
    }

    fn remarks(&self, call: &Call, number: u64, page: u32) -> Result<Page<Remark>> {
        Ok(joined(vec![
            call.list(
                &format!("{}/issues/{number}/comments", call.path),
                page,
                shape::remark,
            )?,
            call.list(
                &format!("{}/pulls/{number}/reviews", call.path),
                page,
                shape::review,
            )?,
            call.list(
                &format!("{}/pulls/{number}/comments", call.path),
                page,
                shape::remark,
            )?,
        ]))
    }

    fn issues(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Issue>> {
        // The plain list mixes in pull requests, which could leave a page empty
        let search = Self::search(call, "issue", filter);
        call.list(&search, page, shape::issue)
    }

    fn write(&self, call: &Call, write: &Write) -> Result<Value> {
        let path = &call.path;
        match write {
            Write::CreatePull(new) => {
                // A branch of a fork is written with the owner of the fork
                let head = match new
                    .source_project
                    .as_deref()
                    .and_then(|project| project.split_once('/'))
                {
                    Some((owner, _)) => format!("{owner}:{}", new.source_branch),
                    None => new.source_branch.clone(),
                };
                let body = json!({ "title": new.title, "body": new.body, "head": head, "base": new.target_branch, "draft": new.draft });
                call.write(Method::POST, &format!("{path}/pulls"), &body)
            }
            Write::CommentPull { number, body } => call.write(
                Method::POST,
                &format!("{path}/issues/{number}/comments"),
                &json!({ "body": body }),
            ),
            Write::CommentIssue { id, body } => call.write(
                Method::POST,
                &format!("{path}/issues/{}/comments", encode(id, false)),
                &json!({ "body": body }),
            ),
            Write::Review {
                number,
                verdict,
                body,
                head,
                lines,
            } => {
                let event = match verdict {
                    Verdict::Approve => "APPROVE",
                    Verdict::RequestChanges => "REQUEST_CHANGES",
                    Verdict::Comment => "COMMENT",
                };
                let comments: Vec<Value> = lines
                    .iter()
                    .map(|line| {
                        json!({ "path": line.path, "line": line.line, "side": if line.old { "LEFT" } else { "RIGHT" }, "body": line.body })
                    })
                    .collect();
                call.write(
                    Method::POST,
                    &format!("{path}/pulls/{number}/reviews"),
                    &json!({ "event": event, "body": body, "commit_id": head, "comments": comments }),
                )
            }
            Write::Merge { number, method, head } => call.write(
                Method::PUT,
                &format!("{path}/pulls/{number}/merge"),
                &json!({ "merge_method": method.id(), "sha": head }),
            ),
        }
    }
}

/// The details of a pull request as GitHub, Gitee and Gitea describe them.
pub(super) fn detail(value: &Value, blocked: Option<&str>, methods: Vec<MergeMethod>) -> Result<PullDetail> {
    let pull = shape::pull(value).ok_or_else(|| {
        crate::error::GitError::new(
            crate::error::ErrorCode::CommandFailed,
            "the platform's answer cannot be understood",
        )
    })?;
    Ok(PullDetail {
        pull,
        body: shape::text(&value["body"]),
        mergeable: value["mergeable"].as_bool(),
        blocked: blocked.map(str::to_owned),
        methods,
    })
}
