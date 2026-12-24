//! Commits and message drafts that must not touch anything beyond the chosen files.

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpListener,
    sync::mpsc,
};

use gitxium_core::ai::{AiSettings, Provider};

use super::*;

/// A model on this computer that hands on every request it gets.
struct FakeModel {
    settings: AiSettings,
    requests: mpsc::Receiver<String>,
}

impl FakeModel {
    /// `answer` gets the number of the request. Background work blocks the test itself, so whatever has to happen
    /// while a request is under way happens in there.
    fn start(answer: impl Fn(usize) -> (u16, &'static str) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (sent, requests) = mpsc::channel();
        std::thread::spawn(move || {
            for (number, stream) in listener.incoming().enumerate() {
                let mut reader = BufReader::new(stream.unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if sent.send(String::from_utf8_lossy(&body).into_owned()).is_err() {
                    return;
                }
                let (status, text) = answer(number);
                let reply = serde_json::json!({
                    "choices": [{ "message": { "role": "assistant", "content": text } }]
                })
                .to_string();
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        Self {
            settings: AiSettings {
                enabled: true,
                provider: Some(Provider::OpenAiCompatible),
                base_url: Some(url),
                model: Some("fake".into()),
                ..AiSettings::default()
            },
            requests,
        }
    }
}

/// `a.txt` is staged in part, `b.txt` is new.
fn mixed_repo() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n2\n", "First");
    repo.write("a.txt", "SECRET_A staged\n2\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "SECRET_A staged\n2 later\n");
    repo.write("b.txt", "content of b\n");
    repo
}

/// Everything a draft must leave alone.
fn state(repo: &TestRepo) -> Vec<String> {
    vec![
        repo.git(&["rev-parse", "HEAD"]),
        repo.git(&["ls-files", "-s"]),
        repo.git(&["status", "--porcelain"]),
        repo.git(&["for-each-ref"]),
        repo.read("a.txt"),
        repo.repo.journal(100).unwrap().len().to_string(),
    ]
}

async fn open_with_model(cx: &mut TestAppContext, repo: &TestRepo, model: &FakeModel) -> Ui {
    let ai = model.settings.clone();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], move |settings| {
        settings.simple = true;
        settings.ai = ai;
    })
    .await;
    ui.wait_for(cx, "change:b.txt").await;
    ui.click_in(cx, "change:a.txt", "include");
    ui
}

fn message(ui: &Ui, cx: &mut TestAppContext) -> String {
    ui.act(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
        workspace.commit_message(cx)
    })
}

#[gpui_kit::test]
async fn a_draft_sees_only_the_chosen_files_and_changes_nothing(cx: &mut TestAppContext) {
    let repo = mixed_repo();
    let model = FakeModel::start(|number| if number == 0 { (200, "Add b") } else { (500, "") });
    let before = state(&repo);
    let ui = open_with_model(cx, &repo, &model).await;
    ui.click(cx, "ai-draft");
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
        workspace.commit_message(cx) == "Add b"
    })
    .await;
    let request = model.requests.recv().unwrap();
    assert!(request.contains("content of b"), "{request}");
    assert!(
        !request.contains("SECRET_A") && !request.contains("a.txt"),
        "{request}"
    );
    assert_eq!(state(&repo), before);

    // Failing leaves everything alone as well
    ui.click(cx, "ai-draft");
    ui.wait_for(cx, "close-error").await;
    ui.click(cx, "close-error");
    ui.wait_gone(cx, "close-error").await;
    model.requests.recv().unwrap();
    assert_eq!(message(&ui, cx), "Add b");
    assert_eq!(state(&repo), before);
}

#[gpui_kit::test]
async fn a_stopped_draft_sends_nothing(cx: &mut TestAppContext) {
    let repo = mixed_repo();
    let model = FakeModel::start(|_| (200, "Too late"));
    let before = state(&repo);
    let ui = open_with_model(cx, &repo, &model).await;
    ui.act(cx, |window, cx| {
        window.click("ai-draft", cx);
        window.render_frame(cx);
        window.click("ai-draft", cx);
    });
    cx.run_until_parked();
    assert!(model.requests.try_recv().is_err());
    assert_eq!(message(&ui, cx), "");
    assert_eq!(state(&repo), before);
}

#[gpui_kit::test]
async fn a_draft_never_replaces_what_the_user_wrote(cx: &mut TestAppContext) {
    let repo = mixed_repo();
    let model = FakeModel::start(|_| (200, "Add b"));
    let ui = open_with_model(cx, &repo, &model).await;
    ui.type_message(cx, "My own words");
    for (button, expected) in [("drop-draft", "My own words"), ("use-draft", "Add b")] {
        ui.click(cx, "ai-draft");
        ui.wait_for(cx, "use-draft").await;
        assert_eq!(message(&ui, cx), "My own words");
        ui.click(cx, button);
        ui.wait_gone(cx, "use-draft").await;
        assert_eq!(message(&ui, cx), expected);
    }
}

#[gpui_kit::test]
async fn a_draft_for_content_that_changed_is_only_suggested(cx: &mut TestAppContext) {
    let repo = mixed_repo();
    let changed = repo.path().join("b.txt");
    let model = FakeModel::start(move |_| {
        std::fs::write(&changed, "something else\n").unwrap();
        (200, "Add b")
    });
    let ui = open_with_model(cx, &repo, &model).await;
    ui.click(cx, "ai-draft");
    ui.wait_for(cx, "use-draft").await;
    assert_eq!(message(&ui, cx), "");
}

#[gpui_kit::test]
async fn saving_keeps_what_others_staged_and_is_undone_in_one_step(cx: &mut TestAppContext) {
    let repo = mixed_repo();
    let index = repo.git(&["ls-files", "-s"]);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:b.txt").await;
    ui.click_in(cx, "change:a.txt", "include");
    ui.type_message(cx, "Only b");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Only b").await;
    ui.wait_gone(cx, "change:b.txt").await;
    assert_eq!(repo.git(&["show", "--format=", "--name-only", "HEAD"]), "b.txt");
    assert_eq!(repo.git(&["status", "--porcelain"]), "MM a.txt");
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait_subject(cx, &repo, "First").await;
    ui.wait_for(cx, "change:b.txt").await;
    assert_eq!(repo.git(&["ls-files", "-s"]), index);
}

#[gpui_kit::test]
async fn content_that_changed_behind_a_warning_is_not_committed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    repo.write(".env", "PASSWORD=hunter2hunter2\n");
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:.env").await;
    ui.type_message(cx, "Add settings");
    ui.press(cx, primary!("enter"));
    ui.wait_for(cx, "ok").await;
    repo.write(".env", "PASSWORD=another-one-entirely\n");
    ui.click(cx, "ok");
    ui.wait_for(cx, "error-details").await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "First");
    assert_eq!(message(&ui, cx), "Add settings");
}
