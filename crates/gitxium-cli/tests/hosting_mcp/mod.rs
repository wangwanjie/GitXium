//! Pull requests and issues for agents. The platform is a server on this computer.

use gitxium_core::testing::{Answer, TestServer};

use super::*;

const SECRET: &str = "s3cr3t-T0ken-value";

struct Setup {
    repo: TestRepo,
    server: TestServer,
    config: tempfile::TempDir,
    head: String,
}

/// `status` is what the platform answers to anything that writes.
fn setup(status: u16) -> Setup {
    let repo = seeded();
    // Stands in for the repository on the platform
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.commit("a.txt", "changed\n", "Topic");
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["checkout", "-q", "main"]);
    let sha = head.clone();
    let server = TestServer::start(move |asked| {
        let pull = json!({ "number": 3, "title": "Change", "state": "open", "user": { "login": "ann" }, "body": "Why",
            "head": { "ref": "topic", "sha": sha, "repo": { "full_name": "o/app" } }, "base": { "ref": "main" }, "mergeable": true });
        let issue = json!({ "number": 7, "title": "Broken login", "state": "open", "user": { "login": "bob" }, "body": "x".repeat(9000) });
        let path = asked.path.split('?').next().unwrap_or_default();
        match (asked.method.as_str(), path.trim_start_matches("/api/v1")) {
            ("GET", "/repos/o/app/pulls") => Answer::new(200, json!([pull])),
            ("GET", "/repos/o/app/pulls/3") => Answer::new(200, pull),
            ("GET", "/repos/o/app") => Answer::new(200, json!({})),
            ("GET", _) if path.ends_with("/status") => Answer::new(200, json!({ "statuses": [] })),
            ("GET", "/repos/o/app/pulls/3/files") => {
                Answer::new(200, json!([{ "filename": "a.txt", "status": "modified" }]))
            }
            ("GET", "/repos/o/app/pulls/3.diff") => Answer::new(
                200,
                "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-1\n+2\n".to_owned(),
            ),
            ("GET", "/repos/o/app/issues") => Answer::new(200, json!([issue])),
            ("GET", "/repos/o/app/issues/7") => Answer::new(200, issue),
            ("GET", _) if path.ends_with("/comments") || path.ends_with("/reviews") => {
                Answer::new(200, json!([]))
            }
            ("GET", _) => Answer::new(404, json!({ "message": SECRET })),
            _ => Answer::new(status, json!({ "id": 1 })),
        }
    });
    repo.git(&["remote", "add", "origin", &format!("{}/o/app.git", server.url)]);
    let config = tempfile::tempdir().unwrap();
    let accounts = json!({ "accounts": [{ "platform": "gitea", "base": server.url, "login": "me" }] });
    std::fs::write(config.path().join("accounts.json"), accounts.to_string()).unwrap();
    Setup {
        repo,
        server,
        config,
        head,
    }
}

impl Setup {
    fn client(&self, args: &[&str], capabilities: Value) -> Client {
        let mut command = command(self.repo.path());
        command
            .env("GITXIUM_CONFIG_DIR", self.config.path())
            .env("GITXIUM_HOSTING_URL", &self.server.url)
            .env("GITXIUM_HOSTING_TOKEN", SECRET)
            .env("HOME", self.config.path());
        Client::spawn_in(command, args).greet(capabilities)
    }

    fn sent(&self) -> usize {
        let asked = self.server.asked();
        asked.iter().filter(|asked| asked.method != "GET").count()
    }
}

fn with(call: &Value, more: Value) -> Value {
    let mut call = call.clone();
    let fields = more.as_object().unwrap().clone();
    call.as_object_mut().unwrap().extend(fields);
    call
}

fn comment() -> Value {
    json!({ "action": "comment", "number": 3, "body": "Looks good" })
}

#[test]
fn pull_requests_and_issues_are_read() {
    let t = setup(201);
    let mut client = t.client(&["--policy", "read-only"], json!({}));
    let list = client.ok("list_pull_requests", json!({}));
    assert_eq!(list["pulls"][0]["number"], 3);
    let one = client.ok("get_pull_request", json!({ "number": 3 }));
    assert_eq!(one["pull"]["body"], "Why");
    let files = client.ok("get_pull_request", json!({ "number": 3, "part": "files" }));
    assert_eq!(files["files"][0]["path"], "a.txt");
    assert!(files["files"][0].get("patch").is_none());
    let part = json!({ "number": 3, "part": "files", "path": "a.txt" });
    let patch = client.ok("get_pull_request", part);
    assert!(patch["patch"].as_str().unwrap().contains("+2"), "{patch}");
    let gone = json!({ "number": 3, "part": "files", "path": "b.txt" });
    client.fails("get_pull_request", gone, "not_found");
    client.fails(
        "get_pull_request",
        json!({ "number": 3, "page": 0 }),
        "invalid_argument",
    );
    let issues = client.ok("list_issues", json!({}));
    assert!(issues["issues"][0]["body"].as_str().unwrap().len() < 400);
    let issue = client.ok("get_issue", json!({ "id": "7" }));
    assert!(issue["issue"]["body"].as_str().unwrap().len() < 5000);
    let error = client.fails("get_pull_request", json!({ "number": 99 }), "not_found");
    assert!(!error.to_string().contains(SECRET));
    assert_eq!(t.sent(), 0);
}

#[test]
fn publishing_waits_for_a_confirmation_of_what_was_shown() {
    let t = setup(201);
    let mut client = t.client(&[], json!({}));
    let error = client.fails("manage_pull_request", comment(), "confirmation_required");
    assert_eq!(error["write"]["content"], "Looks good");
    let plan = error["plan_id"].clone();
    let dry = with(&comment(), json!({ "dry_run": true }));
    assert_eq!(client.ok("manage_pull_request", dry)["plan_id"], plan);
    // The plan belongs to another text
    let other = json!({ "action": "comment", "number": 3, "body": "Else", "confirm": true, "plan_id": plan });
    client.fails("manage_pull_request", other, "stale_plan");
    let twice = with(&comment(), json!({ "confirm": true, "request_id": "r1" }));
    client.fails("manage_pull_request", twice, "invalid_argument");
    for incomplete in [
        json!({ "action": "merge", "number": 3, "confirm": true }),
        json!({ "action": "review", "number": 3, "confirm": true }),
        json!({ "action": "comment", "body": "x", "confirm": true }),
        json!({ "action": "create", "title": "x", "confirm": true }),
        json!({ "action": "comment", "number": 3, "confirm": true }),
    ] {
        client.fails("manage_pull_request", incomplete, "invalid_argument");
    }
    assert_eq!(t.sent(), 0);
    let agreed = with(&comment(), json!({ "confirm": true, "plan_id": plan }));
    assert_eq!(client.ok("manage_pull_request", agreed)["action"], "pull.comment");
    assert_eq!(t.sent(), 1);
    let review = json!({ "action": "review", "number": 3, "verdict": "request_changes", "body": "No",
        "line_comments": [{ "path": "a.txt", "line": 1, "body": "Here" }], "confirm": true });
    client.ok("manage_pull_request", review);
    assert!(t.server.asked().iter().any(|asked| asked.body.contains("Here")));
    let issue = json!({ "action": "comment", "id": "7", "body": "Seen" });
    client.fails("manage_issue", issue.clone(), "confirmation_required");
    client.ok("manage_issue", with(&issue, json!({ "confirm": true })));
    assert_eq!(t.sent(), 3);
}

#[test]
fn the_session_decides_what_may_be_published() {
    let t = setup(201);
    let agreed = with(&comment(), json!({ "confirm": true }));
    for args in [
        &["--policy", "read-only"][..],
        &["--policy", "local-writes"],
        &["--allow-tool", "manage_issue"],
        // Nobody can be asked
        &["--strict"],
    ] {
        let mut client = t.client(args, json!({}));
        client.fails("manage_pull_request", agreed.clone(), "not_permitted");
    }
    let merge = json!({ "action": "merge", "number": 3, "method": "merge", "confirm": true });
    let mut client = t.client(&["--protect-branch", "Main"], json!({}));
    client.fails("manage_pull_request", merge.clone(), "not_permitted");
    assert_eq!(t.sent(), 0);
    t.client(&[], json!({})).ok("manage_pull_request", merge);
    assert_eq!(t.sent(), 1);
}

#[test]
fn a_person_approves_in_strict_sessions() {
    let t = setup(201);
    let agreed = with(&comment(), json!({ "confirm": true }));
    let mut client = t.client(&["--strict"], json!({ "elicitation": {} }));
    client.answer = json!({ "action": "decline" });
    client.fails("manage_pull_request", agreed.clone(), "not_permitted");
    assert_eq!(t.sent(), 0);
    client.answer = json!({ "action": "accept", "content": { "approve": true } });
    client.ok("manage_pull_request", agreed);
    assert_eq!(t.sent(), 1);
    let question = client.asked.pop().unwrap();
    assert!(
        question.contains("| Looks good") && question.contains("pull.comment"),
        "{question}"
    );
}

#[test]
fn an_unclear_answer_is_not_sent_again() {
    let t = setup(502);
    let mut client = t.client(&[], json!({}));
    let agreed = with(&comment(), json!({ "confirm": true }));
    client.fails("manage_pull_request", agreed, "outcome_unknown");
    assert_eq!(t.sent(), 1);
}

#[test]
fn checkouts_and_branches_are_ordinary_operations() {
    let t = setup(201);
    let mut client = t.client(&["--protect-branch", "topic"], json!({}));
    let call = json!({ "action": "checkout", "number": 3 });
    client.fails("manage_pull_request", call.clone(), "not_permitted");
    let dry = with(&call, json!({ "dry_run": true, "branch": "review" }));
    let preview = client.ok("manage_pull_request", dry);
    assert_eq!(preview["preview"]["target"], "#3 review");
    assert!(preview.to_string().contains(&t.head));
    // The platform here has no git behind it, so the download fails and nothing moves
    let (failed, reply) = client.call("manage_pull_request", with(&call, json!({ "branch": "review" })));
    assert!(failed && !reply.to_string().contains(SECRET), "{reply}");
    assert_eq!(t.repo.git(&["branch", "--show-current"]), "main");
    assert_eq!(t.repo.git(&["branch", "--list", "review"]), "");

    let branch = json!({ "action": "branch", "id": "7" });
    client.ok("manage_issue", branch);
    assert_eq!(t.repo.git(&["branch", "--show-current"]), "7-broken-login");
    client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(t.repo.git(&["branch", "--show-current"]), "main");
    assert_eq!(t.sent(), 0);
}
