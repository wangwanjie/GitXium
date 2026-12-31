//! Work recaps on the home page, and release notes of a repository.

use gitxium_core::ai::Provider;
use gpui_kit::component::WindowExt as _;

use super::*;
use crate::{actions::registry, settings::RecentRepo};

fn list(settings: &mut Settings, group: &str, repo: &TestRepo) {
    let library = &mut settings.desktop.library;
    library.add_group(group);
    library.place(&[repo.path().to_owned()], Some(group), None);
    library.describe(repo.path(), group, "");
    settings.recent.push(RecentRepo {
        path: repo.path().to_owned(),
        ..RecentRepo::default()
    });
}

fn worked(messages: &[&str]) -> TestRepo {
    let repo = TestRepo::new();
    for (ix, message) in messages.iter().enumerate() {
        repo.commit("a.txt", &format!("{ix}\n"), message);
    }
    repo
}

impl Ui {
    fn command(&self, cx: &mut TestAppContext, command: &'static registry::Command) {
        self.act(cx, |window, cx| {
            crate::actions::perform(command, None, window, cx);
        });
    }

    fn is_there(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.try_find(name).is_some())
    }

    /// Clicks and waits for what is written to the clipboard.
    async fn report_of(&self, cx: &mut TestAppContext, button: &str) -> String {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
        self.click(cx, button);
        self.wait(cx, |_, cx| {
            let item = cx.read_from_clipboard();
            item.and_then(|item| item.text())
                .is_some_and(|text| !text.is_empty())
        })
        .await;
        // On its way in the notice passes over the buttons
        self.act(cx, |window, cx| window.clear_notifications(cx));
        self.wait(cx, |window, cx| window.notifications(cx).is_empty())
            .await;
        let item = cx.read_from_clipboard();
        item.and_then(|item| item.text()).unwrap_or_default()
    }
}

#[gpui_kit::test]
async fn a_report_is_made_of_the_chosen_commits(cx: &mut TestAppContext) {
    let (app, lib) = (worked(&["feat: Add a page", "Tidy up"]), worked(&["fix: Crash"]));
    lib.write("new.txt", "text\n");
    let ui = Ui::open(cx, Vec::new(), |settings| {
        list(settings, "App", &app);
        list(settings, "Lib", &lib);
    })
    .await;
    ui.wait_for(cx, "home-recap").await;
    ui.click(cx, "home-recap");
    for row in [
        "recap-commit:App:feat: Add a page",
        "recap-commit:App:Tidy up",
        "recap-commit:Lib:fix: Crash",
    ] {
        ui.wait_for(cx, row).await;
    }
    ui.wait_gone(cx, "recap-stop").await;
    // Without a model there is nothing to offer
    assert!(!ui.is_there(cx, "recap-summarize"));
    let text = ui.report_of(cx, "recap-copy-markdown").await;
    assert!(text.starts_with("# Work Recap "), "{text}");
    assert!(
        text.contains("## App\n\n### Features\n\n- Add a page\n\n### Other\n\n- Tidy up\n"),
        "{text}"
    );
    assert!(text.contains("- Lib: uncommitted files: 1"), "{text}");

    ui.click_in(cx, "recap-commit:App:Tidy up", "include");
    ui.click_in(cx, "recap-repository:Lib", "include");
    let text = ui.report_of(cx, "recap-copy-text").await;
    assert!(text.contains("- Add a page"), "{text}");
    assert!(!text.contains("Tidy") && !text.contains("Crash"), "{text}");
    // Nothing was opened by that
    assert!(ui.act(cx, |_, cx| ui.shell.read(cx).workspace().is_none()));

    // The choice of repositories is kept in the settings
    ui.click(cx, "recap-repositories");
    ui.wait(cx, |window, _| window.try_find(("recap-group", 0usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("recap-group", 0usize), cx));
    ui.click(cx, "recap-chosen");
    ui.wait_gone(cx, "recap-commit:App:Tidy up").await;
    let left_out = cx.update(|cx| settings(cx).recap.left_out.clone());
    assert_eq!(left_out, [app.path()]);

    ui.click(cx, "recap-back");
    ui.wait_for(cx, "home-list").await;
}

#[gpui_kit::test]
async fn a_click_leads_to_the_commit(cx: &mut TestAppContext) {
    let repo = worked(&["First", "Second"]);
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.simple = false;
        list(settings, "App", &repo);
    })
    .await;
    ui.command(cx, &registry::RECAP);
    ui.wait_for(cx, "recap-commit:App:First").await;
    // Down to the second row; Space leaves it out and takes it in again
    ui.press(cx, "down");
    ui.press(cx, "down");
    ui.press(cx, "space");
    let text = ui.report_of(cx, "recap-copy-text").await;
    assert!(text.contains("Second") && !text.contains("First"), "{text}");
    ui.click(cx, "recap-commit:App:First");
    ui.wait_for(cx, "workspace").await;
    let first = repo.git(&["rev-parse", "HEAD~"]);
    ui.wait(cx, |window, cx| {
        let Some(workspace) = ui.shell.read(cx).workspace() else {
            return false;
        };
        let selected = workspace
            .read(cx)
            .selection(crate::actions::target::Kind::Commit, window, cx);
        matches!(selected, Some(crate::actions::target::Object::Commit(id)) if id == first)
    })
    .await;
    // The page is still there on the way back
    ui.click(cx, "home-tab");
    ui.wait_for(cx, "recap").await;
    ui.command(cx, &registry::SHOW_PROJECTS);
    ui.wait_for(cx, "home-list").await;
}

#[gpui_kit::test]
async fn periods_are_chosen_and_typed(cx: &mut TestAppContext) {
    let repo = worked(&["Now"]);
    let ui = Ui::open(cx, Vec::new(), |settings| list(settings, "App", &repo)).await;
    ui.command(cx, &registry::RECAP);
    ui.wait_for(cx, "recap-commit:App:Now").await;
    ui.click(cx, "recap-last-week");
    ui.wait_for(cx, "recap-emails").await;
    ui.click(cx, "recap-this-week");
    ui.wait_for(cx, "recap-commit:App:Now").await;

    ui.click(cx, "recap-custom");
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.click(("prompt-field", 0usize), cx));
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("someday", cx));
    ui.click(cx, "prompt-submit");
    // Asked again, with the reason
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.click(("prompt-field", 0usize), cx));
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("3d", cx));
    ui.click(cx, "prompt-submit");
    ui.wait_gone(cx, "prompt-submit").await;
    ui.wait_for(cx, "recap-commit:App:Now").await;
}

#[gpui_kit::test]
async fn an_unknown_address_and_missing_folders_are_explained(cx: &mut TestAppContext) {
    let repo = worked(&["Mine"]);
    // Whatever is configured on this computer does not count
    repo.git(&["config", "user.email", "other@example.com"]);
    let gone = TestRepo::new();
    let ui = Ui::open(cx, Vec::new(), |settings| {
        list(settings, "App", &repo);
        list(settings, "Gone", &gone);
    })
    .await;
    std::fs::remove_dir_all(gone.path()).unwrap();
    ui.command(cx, &registry::RECAP);
    ui.wait(cx, |window, _| {
        window.try_find(("recap-skipped", 0usize)).is_some()
    })
    .await;
    ui.wait_for(cx, "recap-emails").await;
    ui.click(cx, "recap-emails");
    ui.wait(cx, |window, _| {
        window.try_find(("prompt-field", 0usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("prompt-field", 0usize), cx));
    ui.act(cx, |window, cx| {
        window.input("a@example.com，Test@example.com", cx)
    });
    ui.click(cx, "prompt-submit");
    ui.wait_for(cx, "recap-commit:App:Mine").await;
    let emails = cx.update(|cx| settings(cx).recap.emails.clone());
    assert_eq!(emails, ["a@example.com", "Test@example.com"]);
}

#[gpui_kit::test]
async fn without_repositories_the_page_says_so(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.command(cx, &registry::RECAP);
    ui.wait_for(cx, "recap-open").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "recap").await;
}

#[gpui_kit::test]
async fn a_summary_is_shown_before_it_is_sent(cx: &mut TestAppContext) {
    let repo = worked(&["feat: Use token=ghp_abcdefghijklmnopqrstuvwxyz0123456789"]);
    let ui = Ui::open(cx, Vec::new(), |settings| {
        list(settings, "App", &repo);
        settings.ai.enabled = true;
        settings.ai.provider = Some(Provider::OpenAiCompatible);
    })
    .await;
    ui.command(cx, &registry::RECAP);
    ui.wait_for(cx, "recap-summarize").await;
    ui.wait_gone(cx, "recap-stop").await;
    ui.click(cx, "recap-summarize");
    // The dialog only asks. Nothing leaves before this button
    ui.wait_for(cx, "explain-send").await;
    assert!(!ui.is_there(cx, "explain-copy"));
}

#[gpui_kit::test]
async fn release_notes_are_copied(cx: &mut TestAppContext) {
    let repo = worked(&["Begin"]);
    repo.git(&["tag", "v1.0"]);
    repo.commit("a.txt", "x\n", "fix: Crash");
    repo.git(&["tag", "v1.1"]);
    repo.commit("a.txt", "y\n", "feat: More");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.command(cx, &registry::RELEASE_NOTES);
    let shown = |window: &mut Window| {
        let found = window.try_find("notes-text")?;
        found.label().map(|text| text.to_string())
    };
    ui.wait(cx, |window, _| shown(window).is_some()).await;
    let text = ui.act(cx, |window, _| shown(window)).unwrap();
    assert!(
        text.contains("### Features\n\n- More") && !text.contains("Crash"),
        "{text}"
    );
    ui.click(cx, "notes-ids");
    let text = ui.report_of(cx, "notes-copy-markdown").await;
    let head = repo.git(&["rev-parse", "HEAD"]);
    assert!(text.contains(&format!("- More ({})", &head[..8])), "{text}");
    ui.act(cx, |window, cx| window.close_dialog(cx));
    ui.wait_gone(cx, "notes-text").await;

    // From a comparison with both ends as they are there
    ui.act(cx, |window, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let (from, to) = (Some("refs/tags/v1.0".into()), Some("refs/tags/v1.1".into()));
        crate::views::release_notes::open(&state, from, to, window, cx);
    });
    ui.wait(cx, |window, _| {
        shown(window).is_some_and(|text| text.starts_with("# v1.1"))
    })
    .await;
    let text = ui.report_of(cx, "notes-copy-text").await;
    assert!(text.contains("Fixes\n- Crash\n"), "{text}");
}

/// Notes of one version must never be copied under the name of another one.
#[gpui_kit::test]
async fn notes_that_are_still_read_are_not_copied(cx: &mut TestAppContext) {
    let repo = worked(&["Begin"]);
    repo.git(&["tag", "v1.0"]);
    repo.commit("a.txt", "x\n", "fix: Crash");
    repo.git(&["tag", "v1.1"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.act(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).state.clone()
    });
    ui.wait(cx, |_, cx| state.read(cx).refs.value.is_some()).await;
    ui.act(cx, |window, cx| {
        crate::views::release_notes::open(&state, None, Some("refs/tags/v1.0".into()), window, cx);
    });
    let begins = |window: &mut Window, text: &str| {
        let found = window.try_find("notes-text");
        found.is_some_and(|found| found.label().is_some_and(|label| label.starts_with(text)))
    };
    ui.wait(cx, |window, _| begins(window, "# v1.0")).await;
    ui.settle(cx).await;

    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
    ui.choose_in(cx, "notes-to", "v1.1").await;
    // Nothing is read to its end before the next wait
    ui.click(cx, "notes-copy-markdown");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("before"));
    ui.click(cx, "notes-ids");
    assert!(ui.act(cx, |window, _| begins(window, "# v1.0")));

    ui.wait(cx, |window, _| begins(window, "# v1.1")).await;
    ui.settle(cx).await;
    let text = ui.report_of(cx, "notes-copy-text").await;
    assert!(text.contains("v1.1") && text.contains("Crash"), "{text}");
}

#[gpui_kit::test]
async fn a_new_day_begins_a_new_report(cx: &mut TestAppContext) {
    use crate::views::home::Clock;
    let (app, lib) = (worked(&["Of today"]), worked(&["Other"]));
    let ui = Ui::open(cx, Vec::new(), |settings| {
        list(settings, "App", &app);
        list(settings, "Lib", &lib);
    })
    .await;
    ui.command(cx, &registry::RECAP);
    ui.wait_for(cx, "recap-commit:App:Of today").await;
    ui.wait_gone(cx, "recap-stop").await;

    let tomorrow = jiff::ZonedDateTime::now().tomorrow().unwrap();
    cx.update(|cx| cx.set_global(Clock(tomorrow)));
    // Opening a repository changes the order, which reads nothing again by itself
    cx.update(|cx| {
        crate::settings::update_settings(cx, |settings| {
            let library = &mut settings.desktop.library;
            library.place(&[app.path().to_owned()], Some("Lib"), None);
        });
    });
    ui.wait_gone(cx, "recap-commit:App:Of today").await;
    ui.wait_gone(cx, "recap-stop").await;
    assert!(!ui.is_there(cx, "recap-commit:App:Of today"));
    assert!(!ui.is_there(cx, "recap-commit:Lib:Other"));
}

#[gpui_kit::test]
async fn new_commits_are_in_the_report_on_the_way_back(cx: &mut TestAppContext) {
    let repo = worked(&["First"]);
    let ui = Ui::open(cx, Vec::new(), |settings| list(settings, "App", &repo)).await;
    ui.command(cx, &registry::RECAP);
    ui.wait_for(cx, "recap-commit:App:First").await;
    ui.wait_gone(cx, "recap-stop").await;
    ui.click(cx, "recap-commit:App:First");
    ui.wait_for(cx, "workspace").await;
    repo.commit("a.txt", "more\n", "Second");
    ui.click(cx, "home-tab");
    // What is known stays while it is read again
    assert!(ui.is_there(cx, "recap-commit:App:First"));
    ui.wait_for(cx, "recap-commit:App:Second").await;
}
