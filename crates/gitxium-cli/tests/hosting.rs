//! Hosting, SSH and explanations through the built binary. The platform is a server on this computer, and the token
//! comes from the environment, so no keychain is involved.

mod common;

use std::{io::Write as _, path::Path, process::Stdio};

use gitxium_core::testing::{Answer, TestRepo, TestServer};
use serde_json::{Value, json};

const HEAD: &str = "1111111111111111111111111111111111111111";
const SECRET: &str = "s3cr3t-T0ken-value";
/// Clears the screen, sets the title of the window, returns to the start of the line and turns the text around.
const ODD: &str = "a\u{1b}[2J\u{1b}]0;x\u{7}b\rc\u{9b}1m\u{202e}\td";

fn server() -> TestServer {
    TestServer::start(|asked| {
        let pull = json!({ "number": 3, "title": "Change", "state": "open", "user": { "login": "ann" }, "body": "Why",
            "head": { "ref": "topic", "sha": HEAD, "repo": { "full_name": "o/app" } }, "base": { "ref": "main" }, "mergeable": true });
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
                format!("diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-1\n+{ODD}\n"),
            ),
            ("GET", "/repos/o/app/pulls/3/commits") => Answer::new(
                200,
                json!([{ "sha": HEAD, "commit": { "message": "Do it\n\nWhy", "author": { "name": "ann", "date": "2026-01-02T03:04:06Z" } } }]),
            ),
            ("GET", "/repos/o/app/issues/8") => Answer::new(
                200,
                json!({ "number": 8, "title": ODD, "state": "open", "user": { "login": ODD }, "body": ODD }),
            ),
            ("GET", "/repos/o/app/issues/8/comments") => Answer::new(
                200,
                json!([{ "id": 1, "user": { "login": "x" }, "body": ODD, "created_at": "2026-01-02T03:04:06Z" }]),
            ),
            ("GET", "/repos/o/app/issues/7") => Answer::new(
                200,
                json!({ "number": 7, "title": "Broken login", "state": "open" }),
            ),
            ("GET", _) => Answer::new(404, json!({ "message": SECRET })),
            _ => Answer::new(201, json!({ "id": 1 })),
        }
    })
}

struct Setup {
    repo: TestRepo,
    server: TestServer,
    config: tempfile::TempDir,
}

fn setup() -> Setup {
    let (repo, server) = (TestRepo::new(), server());
    repo.commit("a.txt", "1\n", "First");
    repo.git(&["remote", "add", "origin", &format!("{}/o/app.git", server.url)]);
    let config = tempfile::tempdir().unwrap();
    let accounts = json!({ "accounts": [{ "platform": "gitea", "base": server.url, "login": "me" }] });
    std::fs::write(config.path().join("accounts.json"), accounts.to_string()).unwrap();
    Setup { repo, server, config }
}

impl Setup {
    fn run(&self, args: &[&str], input: &str) -> (i32, Value) {
        let (code, text, _) = self.output(&[&["--json"], args].concat(), input);
        (code, serde_json::from_str(&text).unwrap())
    }

    fn output(&self, args: &[&str], input: &str) -> (i32, String, String) {
        let mut child = common::command(self.repo.path())
            .args(args)
            .env("GITXIUM_CONFIG_DIR", self.config.path())
            .env("GITXIUM_HOSTING_URL", &self.server.url)
            .env("GITXIUM_HOSTING_TOKEN", SECRET)
            .env("HOME", self.config.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            !text.contains(SECRET) && !errors.contains(SECRET),
            "{text}{errors}"
        );
        (output.status.code().unwrap(), text, errors)
    }

    fn sent(&self) -> usize {
        self.server
            .asked()
            .iter()
            .filter(|asked| asked.method != "GET")
            .count()
    }
}

#[test]
fn a_merge_is_previewed_confirmed_and_bound_to_its_plan() {
    let t = setup();
    let (code, list) = t.run(&["pr", "list"], "");
    assert_eq!(
        (code, &list["data"]["pulls"][0]["number"]),
        (0, &json!(3)),
        "{list}"
    );
    let merge = ["pr", "merge", "3", "--method", "squash"];
    let (code, refused) = t.run(&merge, "");
    assert_eq!(
        (code, &refused["error"]["code"]),
        (17, &json!("confirmation_required"))
    );
    assert_eq!(refused["error"]["write"]["login"], "me");
    let plan = refused["error"]["plan_id"].as_str().unwrap().to_owned();
    let (code, preview) = t.run(&[&["--dry-run"], &merge[..]].concat(), "");
    assert_eq!((code, &preview["data"]["plan_id"]), (0, &json!(plan)));
    // The plan belongs to another way of merging
    let (code, _) = t.run(
        &["--yes", "--plan", &plan, "pr", "merge", "3", "--method", "merge"],
        "",
    );
    assert_eq!(code, 21);
    let (code, _) = t.run(&[&["--yes", "--request-id", "x"], &merge[..]].concat(), "");
    assert_eq!(code, 2);
    assert_eq!(t.sent(), 0);
    let (code, done) = t.run(&[&["--yes", "--plan", &plan], &merge[..]].concat(), "");
    assert_eq!((code, t.sent()), (0, 1), "{done}");
}

#[test]
fn comments_come_from_standard_input_and_errors_hide_the_token() {
    let t = setup();
    let (code, done) = t.run(&["-y", "pr", "comment", "3", "--body", "-"], "From a file\n");
    assert_eq!(code, 0, "{done}");
    assert!(t.server.asked().pop().unwrap().body.contains("From a file"));
    let (code, error) = t.run(&["pr", "show", "99"], "");
    assert_eq!((code, &error["error"]["code"]), (4, &json!("not_found")));
}

#[test]
fn text_from_a_platform_cannot_steer_the_terminal() {
    let t = setup();
    let calm = |text: &str| {
        let bad = |c: char| (c.is_control() && !matches!(c, '\n' | '\t')) || c == '\u{202e}';
        assert!(!text.contains(bad), "{text:?}");
        assert!(text.contains("a[2J]0;xbc1m\td"), "{text:?}");
    };
    // A patch is kept as it came, because every character of it counts
    let (code, shown, _) = t.output(&["pr", "diff", "3"], "");
    assert_eq!(code, 0);
    calm(&shown);
    let (_, shown) = t.run(&["pr", "diff", "3"], "");
    let patch = shown["data"]["files"][0]["patch"].as_str().unwrap();
    assert!(patch.contains(ODD), "{patch:?}");
    let (_, shown, _) = t.output(&["issue", "show", "8"], "");
    calm(&shown);
    // The preview goes to the error output when it was not agreed to
    let (code, _, errors) = t.output(&["issue", "comment", "8", "--body", "x"], "");
    assert_eq!(code, 17);
    calm(&errors);
}

#[test]
fn a_preview_names_the_verdict_and_the_final_title() {
    let t = setup();
    let (_, text, _) = t.output(
        &[
            "--dry-run",
            "pr",
            "review",
            "3",
            "--verdict",
            "request-changes",
            "--body",
            "No",
        ],
        "",
    );
    assert!(text.contains("verdict: request changes\n"), "{text}");
    let create = [
        "--dry-run",
        "pr",
        "create",
        "--title",
        "Add it",
        "--base",
        "main",
        "--head",
        "topic",
    ];
    let (_, text, _) = t.output(&[&create[..], &["--draft"]].concat(), "");
    assert!(
        text.contains("draft: yes\n") && text.contains("| WIP: Add it\n"),
        "{text}"
    );
    let (_, text, _) = t.output(&create, "");
    assert!(
        text.contains("draft: no\n") && text.contains("| Add it\n"),
        "{text}"
    );
    assert_eq!(t.sent(), 0);
}

#[test]
fn an_issue_becomes_a_branch() {
    let t = setup();
    let (_, planned) = t.run(&["--dry-run", "issue", "branch", "7"], "");
    assert_eq!(planned["data"]["branch"], "7-broken-login");
    assert_eq!(t.repo.git(&["branch", "--show-current"]), "main");
    assert_eq!(t.run(&["issue", "branch", "7"], "").0, 0);
    assert_eq!(t.repo.git(&["branch", "--show-current"]), "7-broken-login");
}

#[test]
fn web_addresses_and_proxies() {
    let t = setup();
    let (_, web) = t.run(&["web", "--file", "a.txt", "--line", "1"], "");
    let head = t.repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(
        web["data"]["url"],
        format!("{}/o/app/src/commit/{head}/a.txt#L1", t.server.url)
    );
    assert_eq!(t.run(&["proxy", "origin", "127.0.0.1:7890"], "").0, 0);
    assert_eq!(
        t.run(&["proxy", "origin"], "").1["data"]["proxy"]["url"],
        "http://127.0.0.1:7890"
    );
    assert_eq!(
        t.run(&["proxy", "origin", "inherit"], "").1["data"]["proxy"]["kind"],
        "inherit"
    );
}

#[test]
fn accounts_and_keys_stay_in_their_folders() {
    let t = setup();
    // The server answers 404 to the question who this is, so nothing is stored
    let (code, _) = t.run(&["account", "login", "gitea", "--url", &t.server.url], SECRET);
    assert_eq!(code, 4);
    assert_eq!(
        t.run(&["account", "list"], "").1["data"]["accounts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(t.run(&["account", "login", "bitbucket"], SECRET).0, 2);
    // HOME is a temporary folder here
    let (code, key) = t.run(&["ssh", "generate", "id_test"], "");
    assert_eq!(code, 0, "{key}");
    assert!(t.config.path().join(".ssh/id_test").exists());
    assert_eq!(t.run(&["ssh", "generate", "id_test"], "").0, 5);
    assert_eq!(
        t.run(&["ssh", "list"], "").1["data"]["keys"][0]["name"],
        "id_test"
    );
}

fn ai(config: &Path, url: &str) {
    let settings =
        json!({ "ai": { "enabled": true, "provider": "open_ai_compatible", "base_url": url, "model": "m" } });
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
}

#[test]
fn explanations_say_what_they_send_and_wait_for_a_yes() {
    let t = setup();
    t.repo.write("a.txt", "2\n");
    t.repo.write(".env", "PASSWORD=hunter2hunter2\n");
    assert_eq!(
        t.run(&["--dry-run", "explain", "changes"], "").0,
        2,
        "off until it is turned on"
    );
    ai(t.config.path(), "http://127.0.0.1:9");
    let (code, refused) = t.run(&["explain", "changes"], "");
    assert_eq!(code, 17, "{refused}");
    assert_eq!(
        (&refused["error"]["sent"], &refused["error"]["withheld"]),
        (&json!(["a.txt"]), &json!([".env"]))
    );
    let (code, shown) = t.run(&["--dry-run", "explain", "changes"], "");
    assert_eq!(code, 0);
    let text = shown["data"]["question"]["text"].as_str().unwrap();
    assert!(text.contains("+2") && !text.contains("hunter2"));
    let (code, _) = t.run(
        &["--dry-run", "explain", "error"],
        "fatal: Authentication failed for 'https://u:pw@h'",
    );
    assert_eq!(code, 0);
}

#[test]
fn annotations_are_readable_for_agents() {
    let t = setup();
    assert_eq!(t.run(&["annotations"], "").1["data"]["text"], "");
    t.repo
        .repo
        .annotate(gitxium_core::annotate::Remark {
            source: "unstaged".into(),
            path: "a.txt".into(),
            old: false,
            start: 1,
            end: 1,
            code: vec!["+2".into()],
            text: "Use a name".into(),
            origin: None,
        })
        .unwrap();
    let (_, all) = t.run(&["annotations"], "");
    assert!(all["data"]["text"].as_str().unwrap().contains("a.txt:1"));
}

#[test]
fn commits_are_listed_and_reviews_comment_on_lines() {
    let t = setup();
    let (code, commits) = t.run(&["pr", "commits", "3"], "");
    assert_eq!(
        (code, &commits["data"]["commits"][0]["subject"]),
        (0, &json!("Do it"))
    );
    let review = ["pr", "review", "3", "--verdict", "comment", "--on-line"];
    let (_, preview) = t.run(
        &[&["--dry-run"], &review[..], &["a.txt:-1=Keep = this"]].concat(),
        "",
    );
    assert_eq!(
        preview["data"]["preview"]["lines"][0],
        json!({ "path": "a.txt", "line": 1, "old": true, "body": "Keep = this" })
    );
    assert_eq!(t.run(&[&review[..], &["a.txt=No line"]].concat(), "").0, 2);
    assert_eq!(t.sent(), 0);
}
