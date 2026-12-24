//! Gitea and Forgejo.

use reqwest::Method;
use serde_json::{Value, json};

use super::{
    address::encode,
    forge::{Call, Forge, detail, joined, methods, query},
    model::{
        Check, Filter, Issue, MergeMethod, Page, Pull, PullCommit, PullDetail, PullFile, PullState, Remark,
        RemoteRepo,
    },
    shape,
    write::{Verdict, Write},
};
use crate::error::Result;

pub(super) struct Gitea;

fn listed(call: &Call, kind: &str, filter: &Filter) -> String {
    let state = match filter.state {
        Some(PullState::Open) => "open",
        Some(_) => "closed",
        None => "all",
    };
    let mut path = format!("{}/issues?type={kind}&state={state}", call.path);
    if let Some(text) = &filter.text {
        path.push_str(&query("q", text));
    }
    if let Some(author) = &filter.author {
        path.push_str(&query("created_by", author));
    }
    path
}

/// The patch of each file in the diff of a whole pull request, by the new name.
fn split_diff(diff: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = vec![];
    let mut inside = false;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            all.push((String::new(), String::new()));
            inside = false;
        }
        let Some((name, patch)) = all.last_mut() else {
            continue;
        };
        if inside {
            patch.push_str(line);
        } else if line.starts_with("@@ ") {
            inside = true;
            patch.push_str(line);
        } else {
            // The names in the first line are ambiguous when they contain spaces
            let path = line.trim_end_matches(['\n', '\r', '\t']);
            let old = path.strip_prefix("--- ").and_then(unquote);
            let new = path.strip_prefix("+++ ").and_then(unquote);
            if let Some(path) = new.or(old) {
                *name = path;
            }
        }
    }
    all
}

/// Takes a name such as `b/src/x` or `"b/\346\227\245"` apart. `None` for `/dev/null`.
fn unquote(name: &str) -> Option<String> {
    let Some(inner) = name.strip_prefix('"').and_then(|name| name.strip_suffix('"')) else {
        return name
            .strip_prefix("a/")
            .or_else(|| name.strip_prefix("b/"))
            .map(str::to_owned);
    };
    let mut bytes = vec![];
    let mut rest = inner.bytes().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match rest.next()? {
            b'n' => bytes.push(b'\n'),
            b't' => bytes.push(b'\t'),
            digit @ b'0'..=b'3' => {
                let mut value = digit - b'0';
                for _ in 0..2 {
                    value = value
                        .wrapping_mul(8)
                        .wrapping_add(rest.next()?.wrapping_sub(b'0'));
                }
                bytes.push(value);
            }
            other => bytes.push(other),
        }
    }
    let name = String::from_utf8_lossy(&bytes).into_owned();
    name.get(2..).map(str::to_owned)
}

impl Forge for Gitea {
    fn repositories(&self, call: &Call, page: u32) -> Result<Page<RemoteRepo>> {
        call.list("/user/repos", page, shape::repository)
    }

    fn pulls(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Pull>> {
        let path = if filter.text.is_some() || filter.author.is_some() {
            listed(call, "pulls", filter)
        } else {
            let state = match filter.state {
                Some(PullState::Open) => "open",
                Some(_) => "closed",
                None => "all",
            };
            format!("{}/pulls?state={state}&sort=recentupdate", call.path)
        };
        let mut found = call.list(&path, page, shape::pull)?;
        found
            .items
            .retain(|pull| filter.state.is_none_or(|state| pull.state == state));
        Ok(found)
    }

    fn pull(&self, call: &Call, number: u64) -> Result<PullDetail> {
        let value = call.json(&format!("{}/pulls/{number}", call.path))?;
        let project = call.json(&call.path)?;
        detail(
            &value,
            None,
            methods(
                &project,
                ["allow_merge_commits", "allow_squash_merge", "allow_rebase"],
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

    /// The list has no patches, so they are taken from the diff of the whole pull request.
    fn files(&self, call: &Call, number: u64, page: u32) -> Result<Page<PullFile>> {
        let mut found = call.list(&format!("{}/pulls/{number}/files", call.path), page, shape::file)?;
        let diff = call.get(&format!("{}/pulls/{number}.diff", call.path))?;
        let mut patches: std::collections::HashMap<String, String> =
            split_diff(&String::from_utf8_lossy(&diff.body))
                .into_iter()
                .collect();
        for file in &mut found.items {
            file.patch = patches
                .remove(&file.change.path)
                .filter(|patch| !patch.is_empty());
        }
        Ok(found)
    }

    fn checks(&self, call: &Call, head: &str) -> Result<Vec<Check>> {
        let value = call.json(&format!("{}/commits/{head}/status?limit=50", call.path))?;
        Ok(value["statuses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(shape::status)
            .collect())
    }

    fn remarks(&self, call: &Call, number: u64, page: u32) -> Result<Page<Remark>> {
        Ok(joined(vec![
            // This list has no pages: everything comes at once
            if page == 1 {
                call.list(
                    &format!("{}/issues/{number}/comments", call.path),
                    page,
                    shape::remark,
                )?
            } else {
                Page {
                    items: vec![],
                    next: None,
                }
            },
            call.list(
                &format!("{}/pulls/{number}/reviews", call.path),
                page,
                shape::review,
            )?,
        ]))
    }

    fn issues(&self, call: &Call, filter: &Filter, page: u32) -> Result<Page<Issue>> {
        call.list(&listed(call, "issues", filter), page, shape::issue)
    }

    fn issue_remarks(&self, call: &Call, id: &str, page: u32) -> Result<Page<Remark>> {
        if page > 1 {
            return Ok(Page {
                items: vec![],
                next: None,
            });
        }
        call.list(
            &format!("{}/issues/{}/comments", call.path, encode(id, false)),
            page,
            shape::remark,
        )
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
                // There is no field for drafts; the title says it
                let title = if new.draft {
                    format!("WIP: {}", new.title)
                } else {
                    new.title.clone()
                };
                let body =
                    json!({ "title": title, "body": new.body, "head": head, "base": new.target_branch });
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
                    Verdict::Approve => "APPROVED",
                    Verdict::RequestChanges => "REQUEST_CHANGES",
                    Verdict::Comment => "COMMENT",
                };
                let comments: Vec<Value> = lines
                    .iter()
                    .map(|line| {
                        let (old, new) = if line.old { (line.line, 0) } else { (0, line.line) };
                        json!({ "path": line.path, "old_position": old, "new_position": new, "body": line.body })
                    })
                    .collect();
                call.write(
                    Method::POST,
                    &format!("{path}/pulls/{number}/reviews"),
                    &json!({ "event": event, "body": body, "commit_id": head, "comments": comments }),
                )
            }
            Write::Merge { number, method, head } => {
                let name = match method {
                    MergeMethod::Merge => "merge",
                    MergeMethod::Squash => "squash",
                    MergeMethod::Rebase => "rebase",
                };
                call.write(
                    Method::POST,
                    &format!("{path}/pulls/{number}/merge"),
                    &json!({ "Do": name, "head_commit_id": head }),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_is_split_by_file() {
        let diff = "diff --git a/a b.txt b/a b.txt\n--- a/a b.txt\t\n+++ b/a b.txt\t\n@@ -1 +1 @@\n--- x\n+++ y\n\
diff --git \"a/\\346\\227\\245\" \"b/\\346\\227\\245\"\ndeleted file mode 100644\n--- \"a/\\346\\227\\245\"\n+++ /dev/null\n@@ -1 +0,0 @@\n-1\n\
diff --git a/x.png b/x.png\nBinary files differ\n";
        let parts = split_diff(diff);
        // Lines of the content that look like a header do not count
        assert_eq!(parts[0], ("a b.txt".into(), "@@ -1 +1 @@\n--- x\n+++ y\n".into()));
        assert_eq!(parts[1].0, "日");
        assert_eq!(parts[2], (String::new(), String::new()));
    }
}
