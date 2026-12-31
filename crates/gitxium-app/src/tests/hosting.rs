//! Hosting, explanations and remarks. The platform and the model are servers on this computer.

use gitxium_core::{
    ErrorCode, GitError,
    ai::{KeyStore as _, Provider},
    model::DiffSource,
    testing::{Answer, TestServer},
};
use gpui_kit::{Modifiers, MouseButton, component::WindowExt as _};
use serde_json::{Value, json};

use super::*;
use crate::{
    actions::registry,
    hosting,
    views::{connections, diff_pane::DiffTarget},
};

const HEAD: &str = "1111111111111111111111111111111111111111";
pub(super) const SECRET: &str = "s3cr3t-T0ken-value";

pub(super) fn platform() -> TestServer {
    TestServer::start(|asked| {
        let pull = |number: u64| {
            json!({ "number": number, "title": format!("Change {number}"), "state": "open", "user": { "login": "ann" }, "body": "Why",
                "head": { "ref": "topic", "sha": HEAD, "repo": { "full_name": "o/app" } }, "base": { "ref": "main" }, "mergeable": true })
        };
        let path = asked
            .path
            .split('?')
            .next()
            .unwrap_or_default()
            .trim_start_matches("/api/v1");
        if asked.headers.get("authorization").map(String::as_str) != Some(&format!("token {SECRET}")) {
            return Answer::new(401, json!({ "message": "bad token" }));
        }
        match (asked.method.as_str(), path) {
            ("GET", "/user") => Answer::new(200, json!({ "login": "me" })),
            ("GET", "/user/repos") => Answer::new(
                200,
                json!([{ "full_name": "o/app", "private": true, "clone_url": "https://h/o/app.git", "ssh_url": "ext::sh -c x" }]),
            ),
            ("GET", "/repos/o/app/pulls") if asked.path.contains("page=2") => {
                Answer::new(200, json!([pull(4)]))
            }
            ("GET", "/repos/o/app/pulls") => {
                Answer::new(200, json!([pull(3)])).header("link", "<x>; rel=\"next\"")
            }
            ("GET", "/repos/o/app/pulls/3") => Answer::new(200, pull(3)),
            ("GET", "/repos/o/app/pulls/3/files") => Answer::new(
                200,
                json!([{ "filename": "a.txt", "status": "modified", "additions": 1, "deletions": 1 }]),
            ),
            ("GET", "/repos/o/app/pulls/3.diff") => Answer::new(
                200,
                "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n same\n-old\n+new\n",
            ),
            ("GET", "/repos/o/app/issues") => Answer::new(
                200,
                json!([{ "number": 7, "title": "Broken login", "state": "open", "user": { "login": "bob" } }]),
            ),
            ("GET", "/repos/o/app/issues/7") => Answer::new(
                200,
                json!({
                    "number": 7,
                    "title": "Broken login",
                    "state": "open",
                    "user": { "login": "bob" },
                    "body": "# Steps\n\n1. Log *in*",
                }),
            ),
            ("GET", "/repos/o/app") => Answer::new(200, json!({})),
            ("GET", path) if path.ends_with("/status") => Answer::new(200, json!({ "statuses": [] })),
            ("GET", _) => Answer::new(200, json!([])),
            _ => Answer::new(201, json!({ "id": 1 })),
        }
    })
}

fn sent(server: &TestServer) -> Vec<Value> {
    let asked = server.asked();
    let writes = asked.iter().filter(|asked| asked.method != "GET");
    writes
        .map(|asked| serde_json::from_str(&asked.body).unwrap())
        .collect()
}

pub(super) fn hosted_repo(server: &TestServer) -> TestRepo {
    let repo = changed_repo();
    repo.git(&["remote", "add", "origin", &format!("{}/o/app.git", server.url)]);
    repo
}

/// Puts an account into the settings folder and its token into the store for tests.
pub(super) fn sign_in(ui: &Ui, server: &TestServer, token: &str) {
    let accounts = json!({ "accounts": [{ "platform": "gitea", "base": server.url, "login": "me" }] });
    std::fs::write(ui.config.path().join("accounts.json"), accounts.to_string()).unwrap();
    hosting::KEYS
        .set(&format!("gitea@{}@me", server.url), token)
        .unwrap();
}

impl Ui {
    fn write_text(&self, cx: &mut TestAppContext, text: &str) {
        self.act(cx, |window, cx| window.input(text, cx));
    }

    fn clipboard(&self, cx: &mut TestAppContext) -> String {
        self.act(cx, |_, cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default()
        })
    }
}

#[gpui_kit::test]
async fn a_review_with_remarks_is_shown_and_then_sent_once(cx: &mut TestAppContext) {
    let server = platform();
    let repo = hosted_repo(&server);
    let ui = Ui::repo(cx, &repo, false).await;
    sign_in(&ui, &server, SECRET);
    ui.perform(cx, &registry::PULLS);
    ui.wait_for(cx, "pull:3").await;
    ui.click(cx, "hosting-more");
    ui.wait_for(cx, "pull:4").await;
    ui.click(cx, "pull:3");
    ui.wait_for(cx, "hosting-title").await;

    let view = ui.act(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).hosting()
    });
    ui.act(cx, |_, cx| view.update(cx, |view, cx| view.show_files(cx)));
    ui.wait_for(cx, "pull-file:a.txt").await;
    ui.click(cx, "pull-file:a.txt");
    ui.wait(cx, |window, _| !window.find_all("source").is_empty())
        .await;
    ui.drag_lines(cx, "new", "old");
    ui.click_line(cx, "new", MouseButton::Right, Modifiers::none(), 1);
    assert!(ui.menu_entry(cx, "Add a remark").1);
    ui.choose(cx, "Copy with line numbers");
    ui.wait_gone(cx, "popup-menu").await;
    assert!(ui.clipboard(cx).contains("+ new\n"));
    ui.wait(cx, |window, cx| {
        let patch = view.read(cx).patch_view();
        crate::views::hosting::PatchView::select(&patch, 2, cx);
        crate::views::hosting::PatchView::add_remark(&patch, window, cx);
        window.has_active_dialog(cx)
    })
    .await;
    ui.write_text(cx, "Use a name");
    ui.click(cx, "compose-submit");
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| state.read(cx).annotations.len() == 1).await;
    ui.act(cx, |_, cx| {
        let remark = &state.read(cx).annotations[0].remark;
        assert_eq!(
            (remark.path.as_str(), remark.start, remark.old),
            ("a.txt", 2, false)
        );
        assert_eq!(remark.code, ["+new"]);
        let origin = remark.origin.as_ref().unwrap();
        assert_eq!(
            (
                origin.base.as_str(),
                origin.project.as_str(),
                origin.head.as_str()
            ),
            (server.url.as_str(), "o/app", HEAD)
        );
        // The same number elsewhere, an older commit, and a remark from before this was written down
        let own = remark.clone();
        for change in 0..4 {
            let mut other = own.clone();
            other.text = "Not for this one".into();
            match (change, &mut other.origin) {
                (0, Some(origin)) => origin.base = "https://elsewhere".into(),
                (1, Some(origin)) => origin.project = "o/other".into(),
                (2, Some(origin)) => origin.head = "2".repeat(40),
                (_, origin) => *origin = None,
            }
            repo.repo.annotate(other).unwrap();
        }
        let all = repo.repo.annotations().unwrap();
        state.update(cx, |state, _| state.annotations = all);
    });

    ui.wait_gone(cx, "dialog").await;
    ui.click(cx, "pull-review");
    ui.wait_for(cx, "compose-submit").await;
    ui.write_text(cx, "Almost");
    ui.act(cx, |window, cx| window.click(("compose-choice", 2usize), cx));
    ui.click(cx, "compose-submit");
    ui.wait_for(cx, "ok").await;
    assert!(sent(&server).is_empty(), "nothing leaves before it is agreed to");
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| !sent(&server).is_empty()).await;
    ui.wait(cx, |_, cx| state.read(cx).hosting_drafts.is_empty())
        .await;
    let writes = sent(&server);
    assert_eq!(writes.len(), 1);
    assert_eq!(
        (&writes[0]["event"], &writes[0]["body"]),
        (&json!("REQUEST_CHANGES"), &json!("Almost"))
    );
    assert_eq!(writes[0]["comments"].as_array().unwrap().len(), 1);
    assert_eq!(writes[0]["comments"][0]["body"], "Use a name");
    // What was sent is gone, so the next review cannot send it again
    ui.wait(cx, |_, _| repo.repo.annotations().unwrap().len() == 4)
        .await;
    ui.act(cx, |_, cx| {
        let left = &state.read(cx).annotations;
        assert!(left.iter().all(|known| known.remark.text == "Not for this one"));
    });
}

#[gpui_kit::test]
async fn nothing_goes_on_with_a_token_after_an_account_changed(cx: &mut TestAppContext) {
    let server = platform();
    let repo = hosted_repo(&server);
    let ui = Ui::repo(cx, &repo, false).await;
    sign_in(&ui, &server, SECRET);
    ui.perform(cx, &registry::PULLS);
    ui.wait_for(cx, "pull:3").await;
    // Another window signs out
    std::fs::write(ui.config.path().join("accounts.json"), r#"{"accounts":[]}"#).unwrap();
    hosting::KEYS.delete(&format!("gitea@{}@me", server.url)).unwrap();
    let before = server.asked().len();
    ui.act(cx, |_, cx| hosting::Connections::changed(cx));
    ui.wait_gone(cx, "pull:3").await;
    let view = ui.act(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).hosting()
    });
    ui.act(cx, |_, cx| {
        assert!(!view.read(cx).is_connected(), "the old connection is gone");
    });
    let later = server.asked().split_off(before);
    assert!(
        later
            .iter()
            .all(|asked| !asked.headers.contains_key("authorization")),
        "the old token was used again"
    );
}

#[gpui_kit::test]
async fn a_cancelled_comment_is_kept_and_counts_when_closing(cx: &mut TestAppContext) {
    let server = platform();
    let repo = hosted_repo(&server);
    let ui = Ui::repo(cx, &repo, true).await;
    sign_in(&ui, &server, SECRET);
    ui.perform(cx, &registry::ISSUES);
    ui.wait_for(cx, "issue:7").await;
    ui.click(cx, "issue:7");
    ui.wait_for(cx, "issue-comment").await;
    ui.click(cx, "issue-comment");
    ui.wait_for(cx, "compose-submit").await;
    ui.write_text(cx, "Half a thought");
    ui.click(cx, "compose-cancel");
    ui.wait_gone(cx, "dialog").await;
    ui.act(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        let work = workspace.read(cx).at_stake(cx);
        assert!(
            work.iter()
                .any(|work| work.text == gitxium_i18n::t!("hosting.unsent"))
        );
    });
    // The text is there again
    ui.click(cx, "issue-comment");
    ui.wait_for(cx, "compose-submit").await;
    ui.click(cx, "compose-submit");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    assert!(sent(&server).is_empty());
}

#[gpui_kit::test]
async fn an_issue_becomes_a_branch(cx: &mut TestAppContext) {
    let server = platform();
    let repo = hosted_repo(&server);
    let ui = Ui::repo(cx, &repo, false).await;
    sign_in(&ui, &server, SECRET);
    ui.perform(cx, &registry::ISSUES);
    ui.wait_for(cx, "issue:7").await;
    ui.click(cx, "issue:7");
    ui.wait_for(cx, "issue-branch").await;
    // The description is formatted, and one click away as it was typed
    ui.wait_for(cx, "issue-body").await;
    let source = "issue-body:source";
    assert!(ui.act(cx, |window, _| window.try_find(source).is_none()));
    ui.click(cx, "hosting-source");
    ui.wait_for(cx, source).await;
    ui.click(cx, "issue-branch");
    ui.wait_for(cx, "prompt-submit").await;
    ui.click(cx, "prompt-submit");
    ui.wait(cx, |_, _| {
        repo.git(&["branch", "--show-current"]) == "7-broken-login"
    })
    .await;
}

#[gpui_kit::test]
async fn a_rejected_token_leads_to_the_accounts(cx: &mut TestAppContext) {
    let server = platform();
    let repo = hosted_repo(&server);
    let ui = Ui::repo(cx, &repo, false).await;
    sign_in(&ui, &server, "wrong");
    ui.perform(cx, &registry::PULLS);
    ui.wait_for(cx, "hosting-accounts-again").await;
    ui.click(cx, "hosting-accounts-again");
    ui.wait_for(cx, "connections").await;
    let account = format!("account:me@{}", server.url.trim_start_matches("http://"));
    ui.wait_for(cx, &account).await;
}

#[gpui_kit::test]
async fn repositories_of_an_account_are_listed_and_odd_addresses_left_out(cx: &mut TestAppContext) {
    let server = platform();
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    sign_in(&ui, &server, SECRET);
    ui.act(cx, |window, cx| {
        connections::open(connections::Section::Accounts, window, cx)
    });
    ui.wait(cx, |window, _| {
        window.try_find(("account-repositories", 0usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| {
        window.click(("account-repositories", 0usize), cx)
    });
    ui.wait_for(cx, "repository:o/app").await;
    ui.act(cx, |window, _| {
        assert!(window.try_find(("clone-https", 0usize)).is_some());
        // `ext::` would run a program
        assert!(window.try_find(("clone-ssh", 0usize)).is_none());
    });
}

#[gpui_kit::test]
async fn without_a_platform_the_page_says_what_to_do(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::PULLS);
    ui.wait_for(cx, "hosting-accounts").await;
    assert_near_the_middle(&ui, cx, "hosting-accounts");
    ui.press(cx, primary!("1"));
    ui.wait_for(cx, "unstaged:one.txt").await;
}

#[gpui_kit::test]
async fn a_platform_without_lists_offers_its_page(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["remote", "add", "origin", "https://bitbucket.org/o/app.git"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::PULLS);
    ui.wait_for(cx, "hosting-web-only").await;
    assert_near_the_middle(&ui, cx, "hosting-web-only");
}

/// The button belongs to the text in the middle of the page, not to its lower edge.
fn assert_near_the_middle(ui: &Ui, cx: &mut TestAppContext, button: &'static str) {
    ui.act(cx, |window, _| {
        let height = f32::from(window.viewport_size().height);
        let middle = f32::from(window.find(button).bounds().center().y) / height;
        assert!((0.4..0.7).contains(&middle), "{button} at {middle}");
    });
}

#[gpui_kit::test]
async fn pages_open_only_for_commits_that_were_pushed(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let first = repo.git(&["rev-parse", "HEAD~"]);
    repo.git(&["remote", "add", "origin", "https://github.com/o/app.git"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &first]);
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.state(cx);
    let open = |cx: &mut TestAppContext, id: &str| {
        let place = hosting::Place::Commit(id.to_owned());
        ui.act(cx, |_, cx| hosting::open_place(&state, place, None, cx));
    };
    let head = repo.git(&["rev-parse", "HEAD"]);
    open(cx, &head);
    open(cx, &first);
    ui.wait(cx, |_, cx| !cx.default_global::<hosting::Opened>().0.is_empty())
        .await;
    let opened = ui.act(cx, |_, cx| cx.default_global::<hosting::Opened>().0.clone());
    assert_eq!(opened, [format!("https://github.com/o/app/commit/{first}")]);
    ui.act(cx, |_, cx| {
        hosting::open("file:///etc/passwd", cx);
        assert_eq!(cx.default_global::<hosting::Opened>().0.len(), 1);
    });
}

/// The name of a private server says nothing, but it tells when it is asked.
#[gpui_kit::test]
async fn pages_open_on_a_server_nobody_signed_in_to(cx: &mut TestAppContext) {
    let server = TestServer::start(|asked| match asked.path.as_str() {
        "/api/v4/version" => Answer::new(401, json!({ "message": "401 Unauthorized" })),
        _ => Answer::new(404, ""),
    });
    let repo = changed_repo();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let url = format!("{}/iOS/app.git", server.url);
    repo.git(&["remote", "add", "origin", &url]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &head]);
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.state(cx);
    let place = hosting::Place::Commit(head.clone());
    ui.act(cx, |_, cx| hosting::open_place(&state, place, None, cx));
    ui.wait(cx, |_, cx| !cx.default_global::<hosting::Opened>().0.is_empty())
        .await;
    let opened = ui.act(cx, |_, cx| cx.default_global::<hosting::Opened>().0.clone());
    assert_eq!(opened, [format!("{}/iOS/app/-/commit/{head}", server.url)]);
}

#[gpui_kit::test]
async fn an_explanation_is_sent_only_after_a_click(cx: &mut TestAppContext) {
    let model = TestServer::start(|_| {
        Answer::new(
            200,
            json!({ "choices": [{ "message": { "content": "It adds a line" } }] }),
        )
    });
    let repo = changed_repo();
    repo.write(".env", "PASSWORD=hunter2hunter2\n");
    let ui = Ui::repo(cx, &repo, true).await;
    let url = model.url.clone();
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.ai.enabled = true;
            settings.ai.provider = Some(Provider::OpenAiCompatible);
            settings.ai.base_url = Some(url);
            settings.ai.model = Some("m".into());
        });
    });
    ui.wait_for(cx, "change:one.txt").await;
    ui.perform(cx, &registry::EXPLAIN_CHANGES);
    ui.wait_for(cx, "explain-send").await;
    assert!(model.asked().is_empty());
    ui.click(cx, "explain-send");
    ui.wait_for(cx, "explain-copy").await;
    let asked = model.asked();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].body.contains("2 changed") && !asked[0].body.contains("hunter2"));
    ui.click(cx, "explain-copy");
    assert_eq!(ui.clipboard(cx), "It adds a line");
}

#[gpui_kit::test]
async fn a_failed_connection_offers_the_matching_setting(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |window, cx| {
        let error = GitError::new(ErrorCode::AuthFailed, "git@h: Permission denied (publickey).");
        crate::dialogs::show_error(error, window, cx);
    });
    ui.wait_for(cx, "fix-connection").await;
    ui.click(cx, "fix-connection");
    ui.wait_for(cx, "ssh-generate").await;
    // Nothing else gets such a button
    let ui_error = GitError::new(ErrorCode::Conflict, "CONFLICT (content)");
    ui.act(cx, |window, cx| {
        window.close_all_dialogs(cx);
        crate::dialogs::show_error(ui_error, window, cx);
        assert!(gitxium_core::diagnose::diagnose(&GitError::new(ErrorCode::Conflict, "timeout")).is_none());
    });
}

#[gpui_kit::test]
async fn remarks_on_a_diff_are_copied_for_an_agent(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.state(cx);
    let target = DiffTarget {
        source: DiffSource::Unstaged,
        path: "one.txt".into(),
    };
    let file = repo
        .repo
        .file_diff(&target.source, &target.path, Default::default())
        .map(gitxium_core::view::FileView::plain)
        .unwrap();
    ui.act(cx, |window, cx| {
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};
        let range = DiffLineRange::new("one.txt", DiffSide::Modified, 2, 2);
        let source = crate::views::annotations::source_name(&target.source);
        crate::views::annotations::add(&state, &file, &range, (source, None), window, cx);
    });
    ui.wait_for(cx, "compose-submit").await;
    ui.write_text(cx, "Keep the old text");
    ui.click(cx, "compose-submit");
    ui.wait(cx, |_, cx| state.read(cx).annotations.len() == 1).await;
    ui.wait_gone(cx, "dialog").await;
    ui.perform(cx, &registry::ANNOTATIONS);
    ui.wait_for(cx, "annotations-copy").await;
    ui.click(cx, "annotations-copy");
    let text = ui.clipboard(cx);
    assert!(
        text.contains("one.txt:2 (unstaged changes)")
            && text.contains("+2 changed")
            && text.contains("Keep the old text"),
        "{text}"
    );
    ui.click(cx, "annotations-clear");
    ui.wait(cx, |_, cx| state.read(cx).annotations.is_empty()).await;
    assert!(repo.repo.annotations().unwrap().is_empty());
}

#[gpui_kit::test]
async fn a_new_account_is_checked_and_its_token_never_reaches_a_file(cx: &mut TestAppContext) {
    let server = platform();
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let dir = ui.config.path().to_owned();
    use gitxium_core::hosting::Platform;
    let refused = hosting::sign_in(&dir, Platform::Gitea, &server.url, "wrong").unwrap_err();
    assert_eq!(refused.code, ErrorCode::AuthFailed);
    assert!(!dir.join("accounts.json").exists());
    let account = hosting::sign_in(&dir, Platform::Gitea, &server.url, SECRET).unwrap();
    assert_eq!(account.login, "me");
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        if let Ok(text) = std::fs::read_to_string(entry.path()) {
            assert!(!text.contains(SECRET), "{}", entry.path().display());
        }
    }
}
