//! Gitee.

use reqwest::Method;
use serde_json::{Value, json};

use super::{
    address::encode,
    forge::{Call, Forge, detail, query},
    model::{
        Check, Filter, Issue, MergeMethod, Page, Pull, PullCommit, PullDetail, PullFile, PullState, Remark,
        RemoteRepo,
    },
    shape,
    write::Write,
};
use crate::error::Result;

pub(super) struct Gitee;

impl Forge for Gitee {
    fn repositories(&self, call: &Call, page: u32) -> Result<Page<RemoteRepo>> {
        call.list("/user/repos?sort=pushed&direction=desc", page, shape::repository)
    }

    fn pulls(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Pull>> {
        let state = match filter.state {
            Some(PullState::Open) => "open",
            Some(PullState::Merged) => "merged",
            Some(PullState::Closed) => "closed",
            None => "all",
        };
        let mut path = format!("{}/pulls?state={state}&sort=updated&direction=desc", call.path);
        if let Some(author) = &filter.author {
            path.push_str(&query("author", author));
        }
        let mut found = call.list(&path, page, shape::pull)?;
        // The platform cannot look for text, so every page is searched here
        if let Some(text) = &filter.text {
            let text = text.to_lowercase();
            found
                .items
                .retain(|pull| pull.title.to_lowercase().contains(&text) || pull.number.to_string() == text);
        }
        Ok(found)
    }

    fn pull(&self, call: &Call, number: u64) -> Result<PullDetail> {
        let value = call.json(&format!("{}/pulls/{number}", call.path))?;
        detail(&value, None, MergeMethod::ALL.to_vec())
    }

    /// Commits and files come all at once.
    fn commits(&self, call: &Call, number: u64, _: u32) -> Result<Page<PullCommit>> {
        shape::page(
            &call.get(&format!("{}/pulls/{number}/commits", call.path))?,
            1,
            shape::commit,
        )
        .map(|page| Page { next: None, ..page })
    }

    fn files(&self, call: &Call, number: u64, _: u32) -> Result<Page<PullFile>> {
        let read = |value: &Value| {
            let mut file = shape::file_by_flags(&value["patch"]).or_else(|| shape::file(value))?;
            file.change.additions = shape::count(&value["additions"]);
            file.change.deletions = shape::count(&value["deletions"]);
            Some(file)
        };
        shape::page(
            &call.get(&format!("{}/pulls/{number}/files", call.path))?,
            1,
            read,
        )
        .map(|page| Page { next: None, ..page })
    }

    fn checks(&self, call: &Call, head: &str) -> Result<Vec<Check>> {
        let value = call.json(&format!("{}/commits/{head}/check-runs?per_page=100", call.path))?;
        let runs = value["check_runs"].as_array().or_else(|| value.as_array());
        Ok(runs.into_iter().flatten().filter_map(shape::check_run).collect())
    }

    fn remarks(&self, call: &Call, number: u64, page: u32) -> Result<Page<Remark>> {
        call.list(
            &format!("{}/pulls/{number}/comments", call.path),
            page,
            shape::remark,
        )
    }

    fn issues(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Issue>> {
        let state = match filter.state {
            Some(PullState::Open) => "open",
            Some(_) => "closed",
            None => "all",
        };
        let mut path = format!("{}/issues?state={state}&sort=updated&direction=desc", call.path);
        if let Some(author) = &filter.author {
            path.push_str(&query("creator", author));
        }
        if let Some(text) = &filter.text {
            path.push_str(&query("q", text));
        }
        call.list(&path, page, shape::issue)
    }

    fn write(&self, call: &Call, write: &Write) -> Result<Value> {
        let path = &call.path;
        match write {
            Write::CreatePull(new) => {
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
                &format!("{path}/pulls/{number}/comments"),
                &json!({ "body": body }),
            ),
            Write::CommentIssue { id, body } => call.write(
                Method::POST,
                &format!("{path}/issues/{}/comments", encode(id, false)),
                &json!({ "body": body }),
            ),
            // Only approving exists, see `Write::check`
            Write::Review { number, .. } => call.write(
                Method::POST,
                &format!("{path}/pulls/{number}/review"),
                &json!({ "force": false }),
            ),
            Write::Merge { number, method, .. } => call.write(
                Method::PUT,
                &format!("{path}/pulls/{number}/merge"),
                &json!({ "merge_method": method.id() }),
            ),
        }
    }
}
