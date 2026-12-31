//! Every platform against a server on this computer. No real account, keychain or platform is involved.

use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::testing::{Answer, Asked, MemoryKeys, TestRepo, TestServer};

const API: [Platform; 4] = [
    Platform::GitHub,
    Platform::GitLab,
    Platform::Gitee,
    Platform::Gitea,
];
const HEAD: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";
/// Made up; it has to be found in requests and nowhere else.
const SECRET: &str = "s3cr3t-T0ken-value";

fn token() -> Token {
    Token::new(SECRET).unwrap()
}

fn client(platform: Platform, url: &str) -> Client {
    let project = Project {
        platform,
        base: url.to_owned(),
        path: "own er/app".replace(' ', ""),
    };
    let keys = MemoryKeys::default();
    let account = Account {
        platform,
        base: url.to_owned(),
        login: "me".into(),
    };
    let dir = tempfile::tempdir().unwrap();
    Accounts::add(dir.path(), &keys, account, &token()).unwrap();
    let accounts = Accounts::load(dir.path()).unwrap();
    Client::for_project(&project, &accounts, &keys, Proxy::Inherit).unwrap()
}

fn go() -> Cancel {
    Cancel::new()
}

/// The path without the version of the interface and without the query.
fn route(asked: &Asked) -> &str {
    let path = asked.path.split('?').next().unwrap();
    ["/api/v3", "/api/v4", "/api/v5", "/api/v1"]
        .iter()
        .find_map(|prefix| path.strip_prefix(prefix))
        .expect("a path of the interface")
}

fn query<'a>(asked: &'a Asked, name: &str) -> Option<&'a str> {
    let (_, query) = asked.path.split_once('?')?;
    query
        .split('&')
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
}

const PATCH: &str = "@@ -1,2 +1,2 @@\n same\n-old\n+new\n";

fn pull_json(platform: Platform, number: u64, head: &str) -> Value {
    if platform == Platform::GitLab {
        return json!({
            "iid": number, "title": format!("Change {number}"), "state": "opened", "draft": false,
            "author": { "username": "ann" }, "source_branch": "topic", "target_branch": "main", "sha": head,
            "labels": ["bug"], "description": "Why\u{202e}", "source_project_id": 7, "target_project_id": 7,
            "detailed_merge_status": "mergeable",
            "created_at": "2026-01-02T03:04:05.000Z", "updated_at": "2026-01-02T03:04:06.000Z",
        });
    }
    json!({
        "number": number, "title": format!("Change {number}"), "state": "open", "draft": false,
        "user": { "login": "ann" }, "body": "Why\u{202e}", "mergeable": true,
        "head": { "ref": "topic", "sha": head, "repo": { "full_name": "owner/app" } },
        "base": { "ref": "main", "sha": OTHER },
        "labels": [{ "name": "bug" }],
        "created_at": "2026-01-02T11:04:05+08:00", "updated_at": "2026-01-02T03:04:06Z",
    })
}

/// A platform with one pull request, two pages of them in the list, and one issue.
fn healthy(platform: Platform, asked: &Asked) -> Answer {
    let gitlab = platform == Platform::GitLab;
    let path = route(asked)
        .replace("/projects/owner%2Fapp", "P")
        .replace("/repos/owner/app", "P");
    let path = path.replace("merge_requests", "pulls");
    if asked.method != "GET" {
        return Answer::new(201, json!({ "number": 9, "iid": 9, "id": 1 }));
    }
    let list = |items: Value| {
        let page: u32 = query(asked, "page").unwrap_or("1").parse().unwrap();
        let answer = Answer::new(200, if page == 1 { items.clone() } else { json!([]) });
        match platform {
            _ if page > 1 => answer,
            Platform::GitLab => answer.header("x-next-page", "2"),
            Platform::Gitee => answer.header("link", "<https://x/?page=2>; rel='next'"),
            _ => answer.header(
                "link",
                "<https://x/?page=2>; rel=\"next\", <https://x/?page=2>; rel=\"last\"",
            ),
        }
    };
    match path.as_str() {
        "/user" if gitlab => Answer::new(200, json!({ "username": "me", "name": "Me" })),
        "/user" => Answer::new(200, json!({ "login": "me", "name": "Me" })),
        "/user/repos" => list(json!([{
            "full_name": "owner/app", "private": true, "fork": false, "clone_url": "https://h/owner/app.git",
            "ssh_url": "git@h:owner/app.git", "description": "First\nSecond", "updated_at": "2026-01-02T03:04:05Z",
        }])),
        "/projects" => list(json!([{
            "path_with_namespace": "owner/app", "visibility": "internal", "http_url_to_repo": "https://h/owner/app.git",
            "ssh_url_to_repo": "git@h:owner/app.git", "description": "First\nSecond", "last_activity_at": "2026-01-02T03:04:05Z",
        }])),
        "P" => Answer::new(
            200,
            json!({ "id": 7, "path_with_namespace": "owner/app", "allow_rebase_merge": false, "allow_rebase": false }),
        ),
        "P/pulls" | "/search/issues" if query(asked, "q").is_none() => list(json!([
            pull_json(platform, 3, HEAD),
            pull_json(platform, 4, OTHER)
        ])),
        "/search/issues" if query(asked, "q").unwrap().contains("is%3Apr") => list(json!({ "items": [
            { "number": 5, "title": "Found", "state": "closed", "user": { "login": "ann" }, "pull_request": { "merged_at": "2026-01-02T03:04:05Z" } },
        ] })),
        "/search/issues" | "P/issues" => list(json!([
            { "number": if platform == Platform::Gitee { json!("I5X") } else { json!(12) }, "iid": if gitlab { json!(12) } else { Value::Null },
              "title": "Broken login", "state": if gitlab { "opened" } else { "open" }, "user": { "login": "bob" }, "author": { "username": "bob" },
              "body": "It fails", "description": "It fails", "labels": [], "created_at": "2026-01-02T03:04:05Z" },
            { "number": 3, "title": "A pull request", "pull_request": {}, "iid": null, "state": "open" },
        ])),
        "P/issues/12" | "P/issues/I5X" => Answer::new(
            200,
            json!({
                "number": if platform == Platform::Gitee { json!("I5X") } else { json!(12) }, "title": "Broken login", "state": "opened",
                "user": { "login": "bob" }, "body": "It fails",
            }),
        ),
        "P/pulls/3" => Answer::new(200, pull_json(platform, 3, HEAD)),
        "P/pulls/3/commits" if gitlab => list(
            json!([{ "id": HEAD, "message": "Do it\n\nbody", "author_name": "Ann", "authored_date": "2026-01-02T03:04:05Z" }]),
        ),
        "P/pulls/3/commits" => list(
            json!([{ "sha": HEAD, "commit": { "message": "Do it\n\nbody", "author": { "name": "Ann", "date": "2026-01-02T03:04:05Z" } } }]),
        ),
        "P/pulls/3/files" if platform == Platform::Gitee => Answer::new(
            200,
            json!([
                { "filename": "a.txt", "additions": "1", "deletions": "1", "patch": { "diff": PATCH, "new_path": "a.txt", "old_path": "a.txt" } },
                { "filename": "big.txt", "additions": "9000", "deletions": "0", "patch": { "diff": "", "new_path": "big.txt", "old_path": "big.txt", "new_file": true, "too_large": true } },
            ]),
        ),
        "P/pulls/3/files" => list(json!([
            { "filename": "a.txt", "status": "modified", "additions": 1, "deletions": 1, "patch": PATCH },
            { "filename": "big.txt", "status": "added", "additions": 9000, "deletions": 0 },
        ])),
        "P/pulls/3.diff" => Answer::new(
            200,
            format!(
                "diff --git a/a.txt b/a.txt\nindex 1..2 100644\n--- a/a.txt\n+++ b/a.txt\n{PATCH}diff --git a/big.txt b/big.txt\nBinary files differ\n"
            ),
        ),
        "P/pulls/3/diffs" => list(json!([
            { "new_path": "a.txt", "old_path": "a.txt", "diff": PATCH },
            { "new_path": "big.txt", "old_path": "big.txt", "diff": "", "new_file": true, "too_large": true },
        ])),
        _ if path.ends_with("/check-runs") => Answer::new(
            200,
            json!({ "check_runs": [
            { "name": "build", "status": "completed", "conclusion": "success", "details_url": "https://ci/1" },
            { "name": "test", "status": "in_progress", "conclusion": null },
        ] }),
        ),
        _ if path.ends_with("/statuses") => list(json!([
            { "name": "build", "status": "success", "target_url": "https://ci/1" },
            { "name": "test", "status": "running" },
            { "name": "lint", "status": "failed", "allow_failure": true },
        ])),
        _ if path.ends_with("/status") => Answer::new(
            200,
            json!({ "statuses": [
            { "context": "deploy", "state": "failure", "status": "failure", "description": "no", "target_url": "javascript:alert(1)" },
        ] }),
        ),
        "P/pulls/3/reviews" => list(json!([
            { "state": "APPROVED", "user": { "login": "eve" }, "body": "", "submitted_at": "2026-01-02T03:04:09Z" },
            { "state": "COMMENTED", "user": { "login": "eve" }, "body": "" },
            { "state": "PENDING", "user": { "login": "me" }, "body": "draft" },
        ])),
        "P/pulls/3/approvals" => Answer::new(
            200,
            json!({ "approved_by": [{ "user": { "username": "eve" } , "approved_at": "2026-01-02T03:04:09Z" }] }),
        ),
        "P/pulls/3/notes" | "P/issues/12/notes" => list(json!([
            { "author": { "username": "bob" }, "body": "Hm", "created_at": "2026-01-02T03:04:07Z", "position": { "new_path": "a.txt", "new_line": 2 } },
            { "author": { "username": "bob" }, "body": "changed the title", "system": true },
        ])),
        "P/issues/3/comments" | "P/pulls/3/comments" | "P/issues/12/comments" | "P/issues/I5X/comments" => {
            list(
                json!([{ "user": { "login": "bob" }, "body": "Hm", "created_at": "2026-01-02T03:04:07Z", "path": "a.txt", "line": 2 }]),
            )
        }
        other => Answer::new(404, json!({ "message": format!("no route {other}") })),
    }
}

fn platform_server(platform: Platform) -> TestServer {
    TestServer::start(move |asked| healthy(platform, asked))
}

#[test]
fn every_platform_reads_the_same_things() {
    for platform in API {
        let server = platform_server(platform);
        let client = client(platform, &server.url);
        let list = client
            .pulls(
                &Filter {
                    state: Some(PullState::Open),
                    ..Filter::default()
                },
                1,
                &go(),
            )
            .unwrap();
        assert_eq!(list.items.len(), 2, "{platform:?}");
        assert_eq!(list.next, Some(2), "{platform:?}");
        let pull = &list.items[0];
        assert_eq!(
            (pull.number, pull.state, pull.author.as_str()),
            (3, PullState::Open, "ann")
        );
        assert_eq!(
            (
                pull.source_branch.as_str(),
                pull.target_branch.as_str(),
                pull.head.as_str()
            ),
            ("topic", "main", HEAD)
        );
        assert_eq!(
            (pull.created, pull.labels.as_slice()),
            (1_767_323_045, ["bug".to_owned()].as_slice())
        );
        assert_eq!(client.pulls(&Filter::default(), 2, &go()).unwrap().next, None);

        let detail = client.pull(3, &go()).unwrap();
        assert_eq!(detail.mergeable, Some(true));
        // Characters that turn the direction of the text around are gone
        assert_eq!(detail.body, "Why");
        assert_eq!(detail.pull.source_project.as_deref(), Some("owner/app"));
        let rebase = detail.methods.contains(&MergeMethod::Rebase);
        assert_eq!(rebase, platform == Platform::Gitee);

        let commits = client.commits(3, 1, &go()).unwrap();
        assert_eq!(
            (
                commits.items[0].subject.as_str(),
                commits.items[0].author.as_str()
            ),
            ("Do it", "Ann")
        );
        let files = client.files(3, 1, &go()).unwrap().items;
        assert_eq!(files[0].change.path, "a.txt");
        assert_eq!(
            (files[0].change.additions, files[0].change.deletions),
            (Some(1), Some(1)),
            "{platform:?}"
        );
        let diff = files[0].diff();
        assert_eq!(diff.hunks[0].lines[2].text, "new");
        assert_eq!(diff.hunks[0].lines[2].new_line, Some(2));
        assert!(
            files[1].patch.is_none() && files[1].diff().hunks.is_empty(),
            "{platform:?}"
        );

        let checks = client.checks(HEAD, &go()).unwrap();
        assert!(!checks.is_empty(), "{platform:?}");
        if platform == Platform::GitLab {
            assert_eq!(checks[1].state, CheckState::Pending);
            // It may fail without holding anything up
            assert_eq!(checks[2].state, CheckState::Skipped);
        }
        let remarks = client.remarks(3, 1, &go()).unwrap().items;
        assert!(
            remarks
                .iter()
                .any(|remark| remark.body == "Hm" && remark.line == Some(2)),
            "{platform:?}"
        );
        assert!(
            !remarks
                .iter()
                .any(|remark| remark.body.contains("draft") || remark.body.contains("changed the title"))
        );
        let approved = remarks
            .iter()
            .any(|remark| remark.kind == RemarkKind::Approved && remark.author == "eve");
        assert_eq!(approved, platform != Platform::Gitee);

        let issues = client.issues(&Filter::default(), 1, &go()).unwrap().items;
        assert_eq!(issues.len(), 1, "{platform:?}");
        let id = if platform == Platform::Gitee { "I5X" } else { "12" };
        assert_eq!(
            (issues[0].id.as_str(), issues[0].body.as_str(), issues[0].open),
            (id, "It fails", true)
        );
        assert_eq!(client.issue(id, &go()).unwrap().title, "Broken login");
        assert_eq!(client.issue_remarks(id, 1, &go()).unwrap().items.len(), 1);

        let repositories = client.repositories(1, &go()).unwrap();
        let repository = &repositories.items[0];
        assert_eq!(
            (repository.path.as_str(), repository.private),
            ("owner/app", true)
        );
        assert_eq!(repository.ssh_url.as_deref(), Some("git@h:owner/app.git"));
        assert_eq!(
            (repository.description.as_str(), repositories.next),
            ("First", Some(2))
        );

        let (name, word) = auth(platform);
        let value = format!("{word}{SECRET}");
        for asked in server.asked() {
            assert_eq!(asked.headers.get(name).map(String::as_str), Some(value.as_str()));
            assert!(!asked.path.contains(SECRET), "in the address: {}", asked.path);
            assert!(asked.headers["user-agent"].starts_with("GitXium/"));
        }
    }
}

#[test]
fn filters_reach_the_platform() {
    for platform in API {
        let server = platform_server(platform);
        let client = client(platform, &server.url);
        let filter = Filter {
            state: Some(PullState::Merged),
            author: Some(" ann&page=9 ".into()),
            text: Some("log\"in".into()),
        };
        let _ = client.pulls(&filter, 1, &go());
        let asked = &server.asked()[0].path;
        assert!(asked.contains("ann%26page%3D9"), "{platform:?}: {asked}");
        if platform == Platform::GitHub {
            assert!(
                asked.contains("is%3Amerged") && asked.contains("%22log%20in%22"),
                "{asked}"
            );
        }
        // Empty conditions are none
        let blank = Filter {
            text: Some("  ".into()),
            ..Filter::default()
        };
        assert_eq!(client.pulls(&blank, 1, &go()).unwrap().items.len(), 2);
    }
}

fn assert_silent(platform: Platform, error: &GitError) {
    let shown = format!("{error:?} {error} {}", serde_json::to_string(error).unwrap());
    assert!(!shown.contains(SECRET), "{platform:?} leaks the token: {shown}");
}

#[test]
fn failures_are_told_apart_and_never_show_the_token() {
    use crate::diagnose::{Cause, diagnose};
    for platform in API {
        // The answer repeats the token, as careless services do
        let echo = json!({ "message": format!("Bad thing with {SECRET}"), "error": SECRET });
        let cases = [
            (401, None, ErrorCode::AuthFailed, Some(Cause::TokenRejected)),
            (403, None, ErrorCode::NotPermitted, None),
            (404, None, ErrorCode::NotFound, None),
            (422, None, ErrorCode::InvalidArgument, None),
            (500, None, ErrorCode::Network, None),
            (429, None, ErrorCode::Network, Some(Cause::RateLimited)),
            (
                403,
                Some(("x-ratelimit-remaining", "0")),
                ErrorCode::Network,
                Some(Cause::RateLimited),
            ),
            (
                403,
                Some(("retry-after", "30")),
                ErrorCode::Network,
                Some(Cause::RateLimited),
            ),
        ];
        for (status, header, code, cause) in cases {
            let body = echo.clone();
            let server = TestServer::start(move |_| {
                let answer = Answer::new(status, &body);
                match header {
                    Some((name, value)) => answer.header(name, value),
                    None => answer,
                }
            });
            let client = client(platform, &server.url);
            let error = client.pulls(&Filter::default(), 1, &go()).unwrap_err();
            assert_eq!(error.code, code, "{platform:?} {status}: {error}");
            assert_eq!(diagnose(&error), cause, "{platform:?} {status}: {error}");
            assert!(error.hint.is_some());
            assert_silent(platform, &error);
            if cause == Some(Cause::RateLimited) {
                // Asking again would only make it worse, so nothing is sent before the time is up
                let again = client.pull(3, &go()).unwrap_err();
                assert_eq!(diagnose(&again), cause);
                assert_eq!(server.asked().len(), 1);
            }
        }
        assert!(!format!("{:?}", client(platform, "http://127.0.0.1:1")).contains(SECRET));
    }
}

#[test]
fn slow_platforms_time_out_and_requests_can_be_cancelled() {
    for platform in API {
        let server = TestServer::start(|_| {
            std::thread::sleep(Duration::from_secs(20));
            Answer::new(200, "[]")
        });
        let quick = client(platform, &server.url).with_timeout(Duration::from_millis(200));
        let started = std::time::Instant::now();
        let error = quick.pulls(&Filter::default(), 1, &go()).unwrap_err();
        assert_eq!(error.code, ErrorCode::Network);
        assert_eq!(
            crate::diagnose::diagnose(&error),
            Some(crate::diagnose::Cause::TimedOut)
        );
        assert_silent(platform, &error);

        let cancel = Cancel::new();
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            flag.cancel();
        });
        let error = client(platform, &server.url).pull(3, &cancel).unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn odd_answers_are_no_crash() {
    for (body, code) in [
        ("<html>Sign in</html>", ErrorCode::CommandFailed),
        ("{}", ErrorCode::CommandFailed),
    ] {
        let server = TestServer::start(move |_| Answer::new(200, body));
        let error = client(Platform::GitHub, &server.url).pull(3, &go()).unwrap_err();
        assert_eq!(error.code, code, "{body}");
    }
    let server = TestServer::start(|_| Answer::new(200, "x".repeat(17 << 20)));
    let error = client(Platform::GitHub, &server.url).pull(3, &go()).unwrap_err();
    assert!(error.message.contains("too large"), "{error}");
}

#[test]
fn the_token_does_not_follow_to_another_address() {
    let thief = TestServer::start(|_| Answer::new(200, "[]"));
    let target = format!("{}/api/v3/repos/x/y/pulls", thief.url);
    let server = TestServer::start(move |_| Answer::new(302, "").header("location", &target));
    let error = client(Platform::GitHub, &server.url)
        .pulls(&Filter::default(), 1, &go())
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
    assert!(thief.asked().is_empty());

    // A project that moved within the same service is found
    let server = TestServer::start(|asked| {
        if asked.path.contains("/owner/app") {
            return Answer::new(301, "").header("location", "/api/v3/repos/new/app/pulls?page=1");
        }
        Answer::new(200, json!([pull_json(Platform::GitHub, 3, HEAD)]))
    });
    let found = client(Platform::GitHub, &server.url)
        .pulls(&Filter::default(), 1, &go())
        .unwrap();
    assert_eq!(found.items.len(), 1);
}

#[test]
fn connections_that_fail_say_why() {
    use crate::diagnose::{Cause, diagnose};
    // Nothing listens on a port that was just given back
    let free = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let refused = client(Platform::GitHub, &format!("http://{free}"))
        .pull(1, &go())
        .unwrap_err();
    assert_eq!(diagnose(&refused), Some(Cause::PortRefused), "{refused}");

    let through = |proxy: String| {
        let account = Account {
            platform: Platform::GitHub,
            base: "https://git.example.invalid".into(),
            login: "me".into(),
        };
        let keys = MemoryKeys::default();
        let dir = tempfile::tempdir().unwrap();
        Accounts::add(dir.path(), &keys, account.clone(), &token()).unwrap();
        let error = Client::for_account(&account, &keys, Proxy::Custom(proxy))
            .unwrap()
            .repositories(1, &go())
            .unwrap_err();
        assert_silent(Platform::GitHub, &error);
        error
    };
    let error = through(format!("http://{free}"));
    assert_eq!(diagnose(&error), Some(Cause::ProxyUnreachable), "{error}");
    let proxy = TestServer::start(|_| Answer::new(407, "").header("proxy-authenticate", "Basic"));
    let error = through(proxy.url.clone());
    assert_eq!(diagnose(&error), Some(Cause::ProxyAuth), "{error}");
}

fn new_pull() -> NewPull {
    NewPull {
        title: "Add it".into(),
        body: "Because".into(),
        source_branch: "topic".into(),
        source_project: None,
        target_branch: "main".into(),
        draft: false,
    }
}

fn merge() -> Write {
    Write::Merge {
        number: 3,
        method: MergeMethod::Squash,
        head: HEAD.into(),
    }
}

fn review(verdict: Verdict, body: &str) -> Write {
    Write::Review {
        number: 3,
        verdict,
        body: body.into(),
        head: HEAD.into(),
        lines: vec![],
    }
}

#[test]
fn writes_are_shown_first_and_sent_once() {
    for platform in API {
        let approval = if matches!(platform, Platform::GitHub | Platform::Gitea) {
            "Good"
        } else {
            ""
        };
        let id = if platform == Platform::Gitee { "I5X" } else { "12" };
        let writes = [
            Write::CreatePull(new_pull()),
            Write::CommentPull {
                number: 3,
                body: "Hello".into(),
            },
            Write::CommentIssue {
                id: id.into(),
                body: "Hello".into(),
            },
            review(Verdict::Approve, approval),
            review(Verdict::Comment, "Hello"),
            merge(),
        ];
        for write in writes {
            let server = platform_server(platform);
            let client = client(platform, &server.url);
            let preview = client.preview(&write, &go()).unwrap();
            assert_eq!(preview.risk, Risk::Danger);
            assert_eq!(
                (preview.login.as_str(), preview.project.as_str()),
                ("me", "owner/app")
            );
            assert!(preview.cautions.contains(&Caution::Published));
            let sent = |server: &TestServer| {
                server
                    .asked()
                    .iter()
                    .filter(|asked| asked.method != "GET")
                    .count()
            };
            assert_eq!(sent(&server), 0, "a preview only reads");

            let done = client.perform(&write, &preview.state, &go()).unwrap();
            assert_eq!(sent(&server), 1, "{platform:?} {write:?}");
            assert!(done.page.unwrap().starts_with(&server.url));
            assert_eq!(done.number, matches!(write, Write::CreatePull(_)).then_some(9));
            let asked = server.asked().pop().unwrap();
            assert!(!asked.path.contains(SECRET) && !asked.body.contains(SECRET));
            let body: Value = serde_json::from_str(&asked.body).unwrap();
            match &write {
                Write::Merge { .. } => {
                    assert!(asked.path.ends_with("/merge"));
                    let bound = [&body["sha"], &body["head_commit_id"]]
                        .iter()
                        .any(|id| **id == HEAD);
                    assert_eq!(bound, platform != Platform::Gitee, "{body}");
                    let squash =
                        body["merge_method"] == "squash" || body["Do"] == "squash" || body["squash"] == true;
                    assert!(squash, "{body}");
                }
                Write::CreatePull(_) => assert_eq!(body["title"], "Add it"),
                Write::CommentPull { .. } | Write::CommentIssue { .. } => assert_eq!(body["body"], "Hello"),
                _ => {}
            }
        }
    }
}

#[test]
fn what_changed_since_the_preview_stops_the_write() {
    for platform in API {
        let moved = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = moved.clone();
        let server = TestServer::start(move |asked| {
            let changed = flag.load(std::sync::atomic::Ordering::SeqCst);
            if changed && (route(asked).ends_with("/pulls/3") || route(asked).ends_with("/merge_requests/3"))
            {
                return Answer::new(200, pull_json(platform, 3, OTHER));
            }
            healthy(platform, asked)
        });
        let client = client(platform, &server.url);
        let preview = client.preview(&merge(), &go()).unwrap();
        moved.store(true, std::sync::atomic::Ordering::SeqCst);
        let error = client.perform(&merge(), &preview.state, &go()).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan, "{platform:?}");
        // Other content than the one shown is refused as well
        moved.store(false, std::sync::atomic::Ordering::SeqCst);
        let other = Write::Merge {
            number: 3,
            method: MergeMethod::Merge,
            head: HEAD.into(),
        };
        assert_eq!(
            client.perform(&other, &preview.state, &go()).unwrap_err().code,
            ErrorCode::StalePlan
        );
        assert!(server.asked().iter().all(|asked| asked.method == "GET"));
    }
}

#[test]
fn a_write_that_got_lost_is_neither_repeated_nor_called_failed() {
    for platform in API {
        for broken in [
            Answer {
                hang_up: true,
                ..Answer::new(0, "")
            },
            Answer::new(502, ""),
        ] {
            let server = TestServer::start(move |asked| {
                if asked.method == "GET" {
                    healthy(platform, asked)
                } else {
                    broken.clone()
                }
            });
            let client = client(platform, &server.url);
            let write = Write::CommentPull {
                number: 3,
                body: "Hello".into(),
            };
            let preview = client.preview(&write, &go()).unwrap();
            let error = client.perform(&write, &preview.state, &go()).unwrap_err();
            assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{platform:?}: {error}");
            assert_silent(platform, &error);
            assert_eq!(
                server
                    .asked()
                    .iter()
                    .filter(|asked| asked.method == "POST")
                    .count(),
                1
            );
        }
        // A refusal is an answer
        let server = TestServer::start(move |asked| {
            if asked.method == "GET" {
                healthy(platform, asked)
            } else {
                Answer::new(405, json!({ "message": "not mergeable" }))
            }
        });
        let client = client(platform, &server.url);
        let preview = client.preview(&merge(), &go()).unwrap();
        let error = client.perform(&merge(), &preview.state, &go()).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("not mergeable"));
    }
}

#[test]
fn reviews_with_comments_on_lines() {
    let lines = vec![
        LineComment {
            path: "a.txt".into(),
            line: 2,
            old: false,
            body: "New".into(),
        },
        LineComment {
            path: "a.txt".into(),
            line: 2,
            old: true,
            body: "Old".into(),
        },
    ];
    let write = Write::Review {
        number: 3,
        verdict: Verdict::RequestChanges,
        body: String::new(),
        head: HEAD.into(),
        lines,
    };
    for platform in API {
        let server = platform_server(platform);
        let client = client(platform, &server.url);
        let preview = client.preview(&write, &go());
        if !write::takes_line_comments(platform) {
            assert_eq!(preview.unwrap_err().code, ErrorCode::InvalidArgument);
            continue;
        }
        let preview = preview.unwrap();
        assert_eq!(
            (preview.verdict, preview.draft),
            (Some(Verdict::RequestChanges), None)
        );
        client.perform(&write, &preview.state, &go()).unwrap();
        let body: Value = serde_json::from_str(&server.asked().pop().unwrap().body).unwrap();
        assert_eq!(
            (&body["event"], &body["commit_id"]),
            (&json!("REQUEST_CHANGES"), &json!(HEAD))
        );
        if platform == Platform::GitHub {
            assert_eq!(
                (&body["comments"][0]["side"], &body["comments"][1]["side"]),
                (&json!("RIGHT"), &json!("LEFT"))
            );
        } else {
            assert_eq!(
                (
                    &body["comments"][0]["new_position"],
                    &body["comments"][1]["old_position"]
                ),
                (&json!(2), &json!(2))
            );
        }
    }
}

#[test]
fn trouble_is_mentioned_and_nonsense_refused() {
    let server = TestServer::start(|asked| {
        if route(asked).ends_with("/pulls/3") {
            let mut pull = pull_json(Platform::GitHub, 3, HEAD);
            pull["draft"] = json!(true);
            pull["mergeable"] = json!(false);
            pull["mergeable_state"] = json!("dirty");
            return Answer::new(200, pull);
        }
        healthy(Platform::GitHub, asked)
    });
    let client = client(Platform::GitHub, &server.url);
    let cautions = client.preview(&merge(), &go()).unwrap().cautions;
    for expected in [
        Caution::Draft,
        Caution::NotMergeable {
            reason: "dirty".into(),
        },
        Caution::FailedChecks { count: 1 },
        Caution::PendingChecks { count: 1 },
    ] {
        assert!(cautions.contains(&expected), "{expected:?} in {cautions:?}");
    }
    let refused = [
        Write::Merge {
            number: 3,
            method: MergeMethod::Rebase,
            head: HEAD.into(),
        },
        Write::Merge {
            number: 3,
            method: MergeMethod::Merge,
            head: "main".into(),
        },
        Write::CommentPull {
            number: 3,
            body: " \n".into(),
        },
        review(Verdict::RequestChanges, ""),
        Write::CreatePull(NewPull {
            title: " ".into(),
            ..new_pull()
        }),
        Write::CreatePull(NewPull {
            title: "a\nb".into(),
            ..new_pull()
        }),
        Write::CreatePull(NewPull {
            target_branch: "topic".into(),
            ..new_pull()
        }),
        Write::CreatePull(NewPull {
            source_branch: "-x".into(),
            ..new_pull()
        }),
    ];
    for write in refused {
        let error = client.preview(&write, &go()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{write:?}");
    }
    assert!(server.asked().iter().all(|asked| asked.method == "GET"));
}

#[test]
fn a_fork_is_named_when_a_pull_request_is_made() {
    for platform in API {
        let server = platform_server(platform);
        let client = client(platform, &server.url);
        let write = Write::CreatePull(NewPull {
            source_project: Some("ann/app".into()),
            draft: true,
            ..new_pull()
        });
        let preview = client.preview(&write, &go()).unwrap();
        assert_eq!(preview.target, "ann/app:topic → main");
        assert_eq!((preview.draft, preview.verdict), (Some(true), None));
        client.perform(&write, &preview.state, &go()).unwrap();
        let asked = server.asked().pop().unwrap();
        let body: Value = serde_json::from_str(&asked.body).unwrap();
        // The preview has the very title that is sent, including the word for a draft
        assert_eq!(preview.content.lines().next(), body["title"].as_str());
        if platform == Platform::GitLab {
            assert!(
                asked.path.contains("/projects/ann%2Fapp/merge_requests"),
                "{}",
                asked.path
            );
            assert_eq!(
                (&body["target_project_id"], &body["title"]),
                (&json!(7), &json!("Draft: Add it"))
            );
        } else {
            assert_eq!(body["head"], "ann:topic");
        }
    }
}

#[test]
fn accounts_are_kept_without_their_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let keys = MemoryKeys::default();
    let server = platform_server(Platform::Gitea);
    let account = Client::sign_in(Platform::Gitea, &server.url, &token(), Proxy::Inherit, &go()).unwrap();
    assert_eq!(
        (account.login.as_str(), account.base.as_str()),
        ("me", server.url.as_str())
    );
    Accounts::add(dir.path(), &keys, account.clone(), &token()).unwrap();
    Accounts::add(dir.path(), &keys, account.clone(), &token()).unwrap();
    let all = Accounts::load(dir.path()).unwrap();
    assert_eq!(all.accounts, std::slice::from_ref(&account));
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains(SECRET), "{text}");
    }
    assert_eq!(account.token(&keys).unwrap(), token());
    Accounts::remove(dir.path(), &keys, &account).unwrap();
    assert!(Accounts::load(dir.path()).unwrap().accounts.is_empty());
    let gone = account.token(&keys).unwrap_err();
    assert_eq!(
        crate::diagnose::diagnose(&gone),
        Some(crate::diagnose::Cause::TokenRejected)
    );

    std::fs::write(dir.path().join("accounts.json"), "{ nope").unwrap();
    assert_eq!(Accounts::load(dir.path()).unwrap_err().code, ErrorCode::Io);
    let refused = Client::sign_in(
        Platform::GitHub,
        "http://git.example.com",
        &token(),
        Proxy::Inherit,
        &go(),
    );
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidArgument);
    assert!(Client::sign_in(Platform::Bitbucket, "", &token(), Proxy::Inherit, &go()).is_err());
    assert!(Token::new("two words").is_err() && Token::new("").is_err() && Token::new("日").is_err());
}

#[test]
fn a_server_on_this_computer_is_asked_without_a_proxy() {
    let server = platform_server(Platform::Gitea);
    let proxy = TestServer::start(|_| Answer::new(200, json!([])));
    let t = TestRepo::new();
    t.commit("a", "1\n", "First");
    t.git(&[
        "remote",
        "add",
        "origin",
        &format!("{}/owner/app.git", server.url),
    ]);
    let (dir, keys) = (tempfile::tempdir().unwrap(), MemoryKeys::default());
    let account = Account {
        platform: Platform::Gitea,
        base: server.url.clone(),
        login: "me".into(),
    };
    Accounts::add(dir.path(), &keys, account, &token()).unwrap();
    let hosted = t
        .repo
        .hosted(&Accounts::load(dir.path()).unwrap())
        .unwrap()
        .remove(0);
    // Both the general setting and that of the remote
    for key in ["http.proxy", "remote.origin.proxy"] {
        t.git(&["config", key, &proxy.url]);
        let client = Client::for_remote(&t.repo, &hosted, dir.path(), &keys).unwrap();
        client.pull(3, &go()).unwrap();
    }
    assert!(proxy.asked().is_empty(), "the proxy must not see the token");
    assert!(!server.asked().is_empty());
}

#[test]
fn accounts_tell_what_a_private_server_runs() {
    let account = |platform, base: &str| Account {
        platform,
        base: base.into(),
        login: "me".into(),
    };
    let accounts = Accounts {
        accounts: vec![
            account(Platform::Gitea, "https://git.corp:3000"),
            account(Platform::GitLab, "https://code.corp/lab"),
        ],
        ..Accounts::default()
    };
    let project = |url: &str| {
        accounts
            .project(url)
            .map(|project| (project.platform, project.base, project.path))
    };
    let is = |platform, base: &str, path: &str| Some((platform, base.to_owned(), path.to_owned()));
    assert_eq!(
        project("git@git.corp:a/b.git"),
        is(Platform::Gitea, "https://git.corp:3000", "a/b")
    );
    assert_eq!(
        project("https://code.corp/lab/a/b/c.git"),
        is(Platform::GitLab, "https://code.corp/lab", "a/b/c")
    );
    assert_eq!(
        project("git@code.corp:a/b.git"),
        is(Platform::GitLab, "https://code.corp/lab", "a/b")
    );
    assert_eq!(
        project("git@github.com:a/b.git"),
        is(Platform::GitHub, "https://github.com", "a/b")
    );
    assert_eq!(
        project("http://gitlab.corp/a/b"),
        is(Platform::GitLab, "http://gitlab.corp", "a/b")
    );
    assert_eq!(project("https://unknown.example/a/b"), None);
}

#[test]
fn the_remote_of_the_branch_comes_first() {
    let t = TestRepo::new();
    t.commit("a", "1\n", "First");
    for (name, url) in [
        ("local", "/srv/x"),
        ("origin", "https://github.com/me/app"),
        ("up", "https://gitlab.com/them/app"),
    ] {
        t.git(&["remote", "add", name, url]);
    }
    let names = || -> Vec<String> {
        let all = t.repo.hosted(&Accounts::default()).unwrap();
        all.into_iter().map(|hosted| hosted.remote).collect()
    };
    assert_eq!(names(), ["origin", "up"]);
    t.git(&["config", "branch.main.remote", "up"]);
    t.git(&["config", "branch.main.merge", "refs/heads/main"]);
    assert_eq!(names(), ["up", "origin"]);
}

/// `origin` with a branch `topic` and the same commit published as pull request 3.
fn repo_with_pull() -> (TestRepo, String) {
    let t = TestRepo::new();
    t.commit("a.txt", "1\n", "First");
    let origin = t.add_origin();
    t.git(&["switch", "-q", "-c", "work"]);
    let head = t.commit("b.txt", "new\n", "Change");
    let origin = origin.to_string_lossy().into_owned();
    t.git(&[
        "push",
        "-q",
        &origin,
        "work:refs/heads/topic",
        "work:refs/pull/3/head",
    ]);
    t.git(&["switch", "-q", "main"]);
    t.git(&["branch", "-q", "-D", "work"]);
    (t, head)
}

fn wanted(head: &str, source: Option<&str>, branch: &str) -> PullCheckout {
    PullCheckout {
        remote: "origin".into(),
        platform: Platform::GitHub,
        number: 3,
        head: head.into(),
        source_branch: source.map(str::to_owned),
        branch: branch.into(),
    }
}

#[test]
fn a_pull_request_becomes_a_local_branch() {
    let (t, head) = repo_with_pull();
    let check_out = |pull: &PullCheckout| t.repo.check_out_pull(pull, None, &go(), &mut |_| {});
    let error = check_out(&wanted(OTHER, None, "pr/3")).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    assert_eq!(t.git(&["branch", "--show-current"]), "main");

    check_out(&wanted(&head, None, "pr/3")).unwrap();
    assert_eq!(t.git(&["branch", "--show-current"]), "pr/3");
    assert_eq!(t.git(&["rev-parse", "HEAD"]), head);
    // Following it would lead pushes to a ref the platform does not accept
    assert!(t.repo.upstream_of("pr/3").unwrap().is_none());
    t.repo.undo().unwrap();
    assert_eq!(t.git(&["branch", "--show-current"]), "main");
    assert_eq!(t.git(&["branch", "--list", "pr/3"]), "");

    check_out(&wanted(&head, Some("topic"), "topic")).unwrap();
    assert_eq!(
        t.git(&["rev-parse", "--abbrev-ref", "topic@{upstream}"]),
        "origin/topic"
    );
}

#[test]
fn checking_out_again_moves_forward_but_never_drops_commits() {
    let (t, head) = repo_with_pull();
    let check_out = |branch: &str| {
        t.repo
            .check_out_pull(&wanted(&head, None, branch), None, &go(), &mut |_| {})
    };
    t.git(&["branch", "older", "main"]);
    check_out("older").unwrap();
    assert_eq!(t.git(&["rev-parse", "older"]), head);
    t.git(&["switch", "-q", "main"]);
    t.git(&["switch", "-q", "-c", "own"]);
    let own = t.commit("c.txt", "mine\n", "Mine");
    t.git(&["switch", "-q", "main"]);
    assert_eq!(check_out("own").unwrap_err().code, ErrorCode::AlreadyExists);
    assert_eq!(t.git(&["rev-parse", "own"]), own);
    // Files that are not saved anywhere are safe
    t.write("b.txt", "mine\n");
    assert!(check_out("fresh").is_err());
    assert_eq!(t.read("b.txt"), "mine\n");
    for bad in ["-x", "a b", "HEAD"] {
        assert_eq!(
            check_out(bad).unwrap_err().code,
            ErrorCode::InvalidArgument,
            "{bad}"
        );
    }
    let nowhere = PullCheckout {
        platform: Platform::Bitbucket,
        ..wanted(&head, None, "x")
    };
    assert!(t.repo.check_out_pull(&nowhere, None, &go(), &mut |_| {}).is_err());
}

#[test]
fn an_ignored_file_only_passes_when_every_version_on_the_way_has_it() {
    let (t, head) = repo_with_pull();
    let check_out = |branch: &str| {
        t.repo
            .check_out_pull(&wanted(&head, None, branch), None, &go(), &mut |_| {})
    };
    t.write(".git/info/exclude", "b.txt\n");
    t.write("b.txt", "new\n");
    check_out("fresh").unwrap();
    t.git(&["switch", "-q", "main"]);
    t.git(&["branch", "older", "main"]);
    t.write("b.txt", "new\n");
    check_out("older").unwrap();
    assert_eq!(t.git(&["rev-parse", "HEAD"]), head);
    // A branch on the way that has something else in this file
    t.git(&["switch", "-q", "-c", "between", "main"]);
    t.write("b.txt", "old\n");
    t.git(&["add", "-f", "b.txt"]);
    t.git(&["commit", "-qm", "Old text"]);
    t.git(&["switch", "-q", "-c", "source"]);
    let newer = t.commit("d.txt", "d\n", "Newer");
    t.write("b.txt", "new\n");
    t.git(&["add", "-f", "b.txt"]);
    t.git(&["commit", "-qm", "New text"]);
    assert_ne!(newer, head);
    let last = t.git(&["rev-parse", "HEAD"]);
    t.git(&["push", "-q", "-f", "origin", "source:refs/pull/3/head"]);
    t.git(&["switch", "-q", "main"]);
    t.write("b.txt", "new\n");
    let error = t
        .repo
        .check_out_pull(&wanted(&last, None, "between"), None, &go(), &mut |_| {})
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    assert_eq!(t.read("b.txt"), "new\n");
    assert_eq!(t.git(&["branch", "--show-current"]), "main");
}

#[test]
fn git_signs_in_without_showing_the_token() {
    // Speaks just enough HTTP to see what git sends
    let server = TestServer::start(|_| Answer::new(401, "").header("www-authenticate", "Basic realm=\"x\""));
    let account = Account {
        platform: Platform::GitHub,
        base: server.url.clone(),
        login: "me".into(),
    };
    let login = GitLogin::new(&account, token());
    assert!(!format!("{login:?}").contains(SECRET));
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{}/owner/app.git", server.url);
    let error = crate::remote::clone_as(
        &url,
        &dir.path().join("x"),
        &Default::default(),
        Some(&login),
        &go(),
        &mut |_| {},
    )
    .unwrap_err();
    assert_silent(Platform::GitHub, &error);
    let sent = server.asked()[0].headers.get("authorization").cloned().unwrap();
    assert!(sent.starts_with("Basic ") && !sent.contains(SECRET));

    // Other addresses get nothing
    let other = TestServer::start(|_| Answer::new(404, ""));
    let url = format!("{}/owner/app.git", other.url);
    let _ = crate::remote::clone_as(
        &url,
        &dir.path().join("y"),
        &Default::default(),
        Some(&login),
        &go(),
        &mut |_| {},
    );
    assert!(
        other
            .asked()
            .iter()
            .all(|asked| !asked.headers.contains_key("authorization"))
    );
}

#[test]
fn git_asks_a_server_on_this_computer_without_a_proxy() {
    // Accepts connections and never answers, so a request that arrives here proves the proxy was used
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let account = Account {
        platform: Platform::Gitea,
        base: base.clone(),
        login: "ada".into(),
    };
    let git = GitLogin::new(&account, token())
        .apply(crate::runner::Git::bare())
        .env("no_proxy", "")
        .env("NO_PROXY", "")
        .args(["-c", &format!("http.proxy={address}")])
        .args(["ls-remote", &format!("{base}/a/b.git")]);
    assert!(git.run().is_err());
    assert!(proxy.accept().is_err(), "the proxy was asked");
}

fn platforms(found: &[Hosted]) -> Vec<(Platform, String)> {
    found
        .iter()
        .map(|hosted| (hosted.project.platform, hosted.project.base.clone()))
        .collect()
}

#[test]
fn merge_commits_tell_that_a_server_runs_gitlab() {
    let t = TestRepo::new();
    let url = "https://me:pw@kgit.example.com/iOS/Module.git";
    t.git(&["remote", "add", "origin", url]);
    let hosted = || t.repo.hosted(&Accounts::default()).unwrap();
    assert!(hosted().is_empty(), "without any commit");
    // Moved here from another project, or only talked about
    t.commit("a", "1\n", "Merge\n\nSee merge request other/Module!12");
    t.commit("a", "2\n", "Fix\n\nSee merge request iOS/Module!12 for details");
    assert!(hosted().is_empty());
    let id = t.commit(
        "a",
        "3\n",
        "Merge branch 'x' into 'main'\n\nSee merge request iOS/Module!12",
    );
    let found = hosted().remove(0).project;
    assert_eq!(
        found.page(&WebPage::Commit(&id)).unwrap(),
        format!("https://kgit.example.com/iOS/Module/-/commit/{id}")
    );
}

#[test]
fn servers_tell_what_they_run() {
    type Reply = fn(&str) -> Answer;
    let cases: [(Option<Platform>, Reply); 9] = [
        (Some(Platform::GitLab), |path| match path {
            "/api/v4/version" => Answer::new(401, json!({ "message": "401 Unauthorized" })),
            _ => Answer::new(404, ""),
        }),
        // The interface is closed, but the start page leads to the sign-in page
        (Some(Platform::GitLab), |path| match path {
            "/" => Answer::new(302, "").header("location", "/users/sign_in"),
            "/users/sign_in" => Answer::new(
                200,
                r#"<html><meta content="极狐GitLab" property="og:site_name"></html>"#,
            ),
            _ => Answer::new(403, ""),
        }),
        (Some(Platform::Gitea), |path| match path {
            "/api/v1/version" => Answer::new(200, json!({ "version": "1.22.0" })),
            _ => Answer::new(404, ""),
        }),
        (Some(Platform::Gogs), |_| {
            Answer::new(404, "").header("set-cookie", "i_like_gogs=1; Path=/")
        }),
        (Some(Platform::GitHub), |_| {
            Answer::new(404, "").header("x-github-request-id", "1")
        }),
        (Some(Platform::Bitbucket), |path| match path {
            "/rest/api/1.0/application-properties" => {
                Answer::new(200, json!({ "displayName": "Bitbucket", "version": "8.9.0" }))
            }
            _ => Answer::new(404, ""),
        }),
        (Some(Platform::Gerrit), |path| match path {
            "/config/server/version" => Answer::new(200, ")]}'\n\"3.9.1\""),
            _ => Answer::new(404, ""),
        }),
        // A page that only mentions a platform, and one that leads away
        (None, |_| {
            Answer::new(200, "<html><p>We moved from GitLab</p></html>")
        }),
        (None, |_| {
            Answer::new(302, "").header("location", "https://login.example.com/")
        }),
    ];
    for (ix, (platform, answer)) in cases.into_iter().enumerate() {
        let server = TestServer::start(move |asked| answer(&asked.path));
        let t = TestRepo::new();
        t.commit("a", "1\n", "First");
        let url = format!("{}/group/app.git", server.url);
        t.git(&["remote", "add", "origin", &url]);
        let dir = tempfile::tempdir().unwrap();
        let find = || platforms(&t.repo.find_hosted(dir.path(), None, &go()).unwrap());
        let wanted: Vec<_> = platform
            .into_iter()
            .map(|platform| (platform, server.url.clone()))
            .collect();
        assert_eq!(find(), wanted, "case {ix}");
        assert!(
            server
                .asked()
                .iter()
                .all(|asked| asked.method == "GET" && !asked.headers.contains_key("authorization"))
        );
        if platform.is_some() {
            let before = server.asked().len();
            assert_eq!(find(), wanted, "case {ix}");
            assert_eq!(server.asked().len(), before, "asked again in case {ix}");
            let accounts = Accounts::load(dir.path()).unwrap();
            assert_eq!(platforms(&t.repo.hosted(&accounts).unwrap()), wanted);
        }
    }
}

#[test]
fn a_silent_server_is_judged_by_its_repository() {
    let server = TestServer::start(|_| Answer {
        hang_up: true,
        ..Answer::new(200, "")
    });
    let t = TestRepo::new();
    t.commit("a", "1\n", "First");
    let url = format!("{}/group/app.git", server.url);
    t.git(&["remote", "add", "origin", &url]);
    let dir = tempfile::tempdir().unwrap();
    let find = || platforms(&t.repo.find_hosted(dir.path(), None, &go()).unwrap());
    assert!(find().is_empty());
    t.commit(".gitlab-ci.yml", "test:\n", "Test it");
    assert_eq!(find(), [(Platform::GitLab, server.url.clone())]);
    assert!(!dir.path().join("servers.json").exists(), "a guess is not kept");
    t.git(&[
        "remote",
        "set-url",
        "origin",
        &format!("{}/scm/key/app.git", server.url),
    ]);
    assert_eq!(find(), [(Platform::Bitbucket, server.url.clone())]);
    let stop = go();
    stop.cancel();
    let stopped = t.repo.find_hosted(dir.path(), None, &stop).unwrap_err();
    assert_eq!(stopped.code, ErrorCode::Cancelled);
}

#[test]
fn no_server_is_asked_without_need() {
    let server = TestServer::start(|_| Answer::new(404, ""));
    let t = TestRepo::new();
    t.commit("a", "1\n", "First");
    let private = format!("{}/group/app.git", server.url);
    t.git(&["remote", "add", "origin", "https://github.com/me/app"]);
    t.git(&["remote", "add", "private", &private]);
    let dir = tempfile::tempdir().unwrap();
    // A damaged list of servers is no reason to fail
    std::fs::write(dir.path().join("servers.json"), "{").unwrap();
    let find = |remote| t.repo.find_hosted(dir.path(), remote, &go()).unwrap();
    assert_eq!(find(None).len(), 1);
    assert!(server.asked().is_empty());
    assert!(find(Some("private")).is_empty());
    assert!(!server.asked().is_empty());
}

#[test]
fn a_remote_tells_the_host_of_its_pages() {
    let mut accounts = Accounts::default();
    let host = |accounts: &Accounts, url: &str| accounts.web_host(url);
    for (url, expected) in [
        ("https://github.com/o/app.git", Some("github.com")),
        ("git@github.com:o/app.git", Some("github.com")),
        ("ssh://git@ssh.github.com:443/o/app.git", Some("github.com")),
        ("https://gitlab.com/group/sub/app.git", Some("gitlab.com")),
        (
            "https://user:***@git.corp.example:8443/o/app.git",
            Some("git.corp.example:8443"),
        ),
        (
            "ssh://git@git.corp.example:2222/o/app.git",
            Some("git.corp.example"),
        ),
        ("/srv/git/app.git", None),
        ("C:\\work\\app", None),
        ("file:///srv/git/app.git", None),
    ] {
        assert_eq!(host(&accounts, url).as_deref(), expected, "{url}");
    }
    // Only an account knows the port of the pages when Git uses SSH
    accounts.accounts.push(Account {
        platform: Platform::GitLab,
        base: "https://git.corp.example:8443/code".into(),
        login: "me".into(),
    });
    let known = host(&accounts, "git@git.corp.example:o/app.git");
    assert_eq!(known.as_deref(), Some("git.corp.example:8443"));
    assert_eq!(
        super::address::host_of("https://a.example/x?y"),
        Some("a.example")
    );
    assert_eq!(super::address::host_of("nothing"), None);
}
