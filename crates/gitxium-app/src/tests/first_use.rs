//! From an ordinary folder to the first published version, without a command line.

use gitxium_core::runner::Git;

use super::*;

impl Ui {
    pub(super) fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.act(cx, |window, cx| window.input(text, cx));
    }

    pub(super) async fn wait_choice(&self, cx: &mut TestAppContext, ix: usize) {
        self.wait(cx, |window, _| window.try_find(("choice", ix)).is_some())
            .await;
    }
}

#[gpui_kit::test]
async fn a_folder_becomes_a_published_project_without_the_private_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("diary");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("day.txt"), "sunny\n").unwrap();
    std::fs::write(folder.join("private.txt"), "secret\n").unwrap();
    let git = |args: &[&str]| Git::at(&folder).writes().args(args).run().unwrap().line();
    let origin = dir.path().join("origin.git");
    Git::bare()
        .writes()
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .run()
        .unwrap();

    let ui = Ui::open(cx, vec![folder.clone()], |settings| settings.simple = true).await;
    ui.wait_for(cx, "ok").await;
    // The machine running the test may have an author of its own; an empty value hides it
    ui.click(cx, "ok");
    ui.wait_for(cx, "change:private.txt").await;
    for (key, value) in [("user.name", ""), ("user.email", ""), ("commit.gpgSign", "false")] {
        git(&["config", key, value]);
    }
    ui.click_in(cx, "change:private.txt", "include");
    ui.type_message(cx, "First day");
    ui.press(cx, primary!("enter"));

    // Asked once, for this project only
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.click(("prompt-field", 0usize), cx));
    ui.type_text(cx, "Ann");
    ui.act(cx, |window, cx| window.click(("prompt-field", 1usize), cx));
    ui.type_text(cx, "ann@example.com");
    ui.click(cx, "prompt-submit");
    ui.wait_for(cx, "saved").await;
    assert_eq!(
        git(&["show", "--format=%an <%ae>", "--name-only", "HEAD"]),
        "Ann <ann@example.com>\n\nday.txt"
    );
    assert_eq!(git(&["config", "--local", "user.email"]), "ann@example.com");

    // The file that stayed out can be left out for good
    ui.wait_for(cx, "change:private.txt").await;
    ui.click(cx, "change:private.txt");
    ui.click(cx, "ignore-file");
    ui.wait_choice(cx, 0).await;
    ui.act(cx, |window, cx| window.click(("choice", 0usize), cx));
    ui.wait_gone(cx, "change:private.txt").await;
    assert_eq!(
        std::fs::read_to_string(folder.join(".gitignore")).unwrap(),
        "/private.txt\n"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("private.txt")).unwrap(),
        "secret\n"
    );

    ui.click(cx, "saved-publish");
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.click(("prompt-field", 0usize), cx));
    ui.type_text(cx, &origin.to_string_lossy());
    ui.click(cx, "prompt-submit");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    let published = || {
        Git::at(&origin)
            .args(["ls-tree", "--name-only", "main"])
            .output()
            .unwrap()
            .line()
    };
    ui.wait(cx, |_, _| published() == "day.txt").await;
}

#[gpui_kit::test]
async fn files_that_appear_later_wait_to_be_included(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:two.txt").await;
    ui.click_in(cx, "change:two.txt", "include");
    repo.write("later.txt", "written by another program\n");
    ui.wait_for(cx, "include-arrived").await;

    // Looking at the other mode neither saves anything nor loses the choice
    ui.click(cx, "mode");
    ui.wait_for(cx, "unstaged:later.txt").await;
    ui.click(cx, "mode");
    ui.wait_for(cx, "include-arrived").await;
    ui.type_message(cx, "What I chose");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "What I chose").await;
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD"]),
        "new.txt\none.txt"
    );
    assert_eq!(repo.git(&["log", "--format=%s"]), "What I chose\nSecond\nFirst");
    // The next version starts afresh: what waited is ticked, what was left out stays out
    ui.wait_gone(cx, "include-arrived").await;
    ui.type_message(cx, "The rest");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "The rest").await;
    assert_eq!(repo.git(&["status", "--porcelain"]), " M two.txt");
}

#[gpui_kit::test]
async fn long_lists_are_grouped_and_filtered(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("start.txt", "x", "First");
    for number in 0..6 {
        repo.write(&format!("docs/{number}.md"), "x");
        repo.write(&format!("photos/{number}.raw"), "x");
    }
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "folder:photos").await;
    ui.click_in(cx, "folder:photos", "include-folder");
    ui.click(cx, "folder:docs");
    ui.wait_gone(cx, "change:docs/1.md").await;
    ui.type_message(cx, "Only documents");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Only documents").await;
    let saved = repo.git(&["show", "--format=", "--name-only", "HEAD"]);
    assert!(
        saved.lines().count() == 6 && saved.lines().all(|path| path.starts_with("docs/")),
        "{saved}"
    );
}

#[gpui_kit::test]
async fn the_author_changes_for_this_project_only(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.identities = vec![crate::settings::KnownIdentity {
            name: "Work".into(),
            email: "me@work.example".into(),
        }];
    })
    .await;
    let email = || {
        let config = ["config", "--local", "user.email"];
        Git::at(repo.path()).args(config).output().unwrap().line()
    };
    ui.wait_for(cx, "author").await;
    ui.click(cx, "author");
    ui.choose(cx, "Work <me@work.example>");
    ui.wait(cx, |_, _| email() != "test@example.com").await;
    assert_eq!(email(), "me@work.example");
    ui.click(cx, "undo");
    ui.settle(cx).await;
    ui.wait(cx, |_, _| email() == "test@example.com").await;
}
