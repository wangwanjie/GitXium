//! Menus of commits, branches, tags and files: what they are called, what they offer and what the new entries do.

use gitxium_core::{
    compare::CompareSide,
    error::ErrorCode,
    tools::{Tool, ToolKind},
};

use super::*;
use crate::{
    actions::{
        registry::{self, Command},
        scene::Scene,
        target::{Kind, Object},
    },
    state::RepoState,
    views::shortcuts,
};

impl Ui {
    /// The name of a command for an object as every menu shows it, or why it cannot run.
    fn named(
        &self,
        cx: &mut TestAppContext,
        command: &'static Command,
        object: Option<Object>,
    ) -> (String, Result<(), String>) {
        let state = self.state(cx);
        self.act(cx, |_, cx| {
            let scene = Scene::of(Some(state.read(cx)), cx);
            (
                command.label_for(object.as_ref(), &scene),
                command.check(&scene, object.as_ref()),
            )
        })
    }

    fn reference(&self, cx: &mut TestAppContext, full_name: &str) -> Object {
        let state = self.state(cx);
        self.act(cx, |_, cx| {
            let refs = state.read(cx).refs.value.clone().unwrap();
            Object::of_ref(refs.find(full_name).unwrap_or_else(|| panic!("no {full_name}")))
        })
    }

    fn labels(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.menu(cx).into_iter().map(|(label, _)| label).collect()
    }

    /// Reads everything again and waits until what was changed outside has arrived.
    async fn refreshed(&self, cx: &mut TestAppContext, arrived: impl Fn(&RepoState) -> bool) {
        self.settle(cx).await;
        self.perform(cx, &registry::REFRESH);
        let state = self.state(cx);
        self.wait(cx, |_, cx| arrived(state.read(cx))).await;
    }

    async fn history_with(&self, cx: &mut TestAppContext, id: &str) {
        self.press(cx, primary!("2"));
        self.wait_for(cx, id).await;
        self.settle(cx).await;
    }
}

fn has_ref(state: &RepoState, full_name: &str) -> bool {
    let refs = state.refs.value.as_ref();
    refs.is_some_and(|refs| refs.find(full_name).is_some())
}

/// Fails unless the entries are there in this order. Others may be in between.
#[track_caller]
fn in_order(labels: &[String], wanted: &[&str]) {
    let mut rest = labels.iter();
    for text in wanted {
        assert!(
            rest.any(|label| label.starts_with(text)),
            "{text:?} is missing or too early in {labels:#?}"
        );
    }
}

/// `main` and `topic` have one commit each since they parted.
fn parted() -> (TestRepo, String, String) {
    let repo = TestRepo::new();
    repo.commit("base.txt", "base\n", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    let topic = repo.commit("topic.txt", "topic\n", "Topic work");
    repo.git(&["switch", "-q", "main"]);
    let main = repo.commit("main.txt", "main\n", "Main work");
    (repo, main, topic)
}

#[gpui_kit::test]
async fn entries_for_web_pages_name_the_host(cx: &mut TestAppContext) {
    let (repo, main, _) = parted();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history_with(cx, &main).await;
    let commit = Object::Commit(main.clone());
    let (label, check) = ui.named(cx, &registry::WEB_COMMIT, Some(commit.clone()));
    assert_eq!(label, "Open commit web page");
    assert_eq!(check.unwrap_err(), "No remote has a web address");
    ui.open_menu(cx, &main);
    let (label, enabled) = ui.menu_entry(cx, "Open commit web page");
    assert!(
        !enabled && label.contains("No remote has a web address"),
        "{label}"
    );
    ui.press(cx, "escape");

    repo.git(&["remote", "add", "origin", "/srv/git/app.git"]);
    for (url, host) in [
        ("/srv/git/app.git", None),
        ("git@github.com:o/app.git", Some("github.com")),
        ("https://gitlab.com/group/app.git", Some("gitlab.com")),
        (
            "https://git.corp.example:8443/o/app.git",
            Some("git.corp.example:8443"),
        ),
        (
            "ssh://git@git.corp.example:2222/o/app.git",
            Some("git.corp.example"),
        ),
    ] {
        repo.git(&["remote", "set-url", "origin", url]);
        let shown = gitxium_core::error::redact(url);
        ui.refreshed(cx, |state| {
            let remotes = state.remotes.value.as_ref();
            remotes.is_some_and(|remotes| remotes.iter().any(|remote| remote.fetch_url == shown))
        })
        .await;
        for (command, object) in [
            (&registry::WEB_PROJECT, None),
            (&registry::WEB_COMMIT, Some(commit.clone())),
            (&registry::WEB_REF, Some(ui.reference(cx, "refs/heads/topic"))),
        ] {
            let (label, check) = ui.named(cx, command, object);
            match host {
                Some(host) => assert_eq!((label, check), (format!("Open on {host}"), Ok(()))),
                None => assert!(check.is_err(), "{label}"),
            }
        }
    }
    ui.open_menu(cx, &main);
    assert!(ui.menu_entry(cx, "Open on git.corp.example").1);
    ui.press(cx, "escape");

    // The page of a branch is where that branch is
    repo.git(&["remote", "add", "team/fork", "https://github.com/me/app.git"]);
    repo.git(&["update-ref", "refs/remotes/team/fork/topic", "topic"]);
    ui.refreshed(cx, |state| {
        let remotes = state.remotes.value.as_ref();
        remotes.is_some_and(|remotes| remotes.len() == 2) && has_ref(state, "refs/remotes/team/fork/topic")
    })
    .await;
    let there = ui.reference(cx, "refs/remotes/team/fork/topic");
    assert_eq!(
        ui.named(cx, &registry::WEB_REF, Some(there)).0,
        "Open on github.com"
    );
    // Settings speak of the command, whatever repository is open
    assert_eq!(shortcuts::name(&registry::WEB_COMMIT), "Open commit web page");
    let (label, enabled) = ui.state_of(cx, &registry::WEB_PROJECT);
    assert!(enabled && label == "Open on git.corp.example", "{label}");
}

#[gpui_kit::test]
async fn a_branch_page_opens_on_the_remote_it_belongs_to(cx: &mut TestAppContext) {
    let (repo, _, _) = parted();
    repo.git(&["remote", "add", "origin", "https://gitlab.com/o/app.git"]);
    repo.git(&["remote", "add", "team/fork", "https://github.com/me/app.git"]);
    repo.git(&["update-ref", "refs/remotes/team/fork/fix/login", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.settle(cx).await;
    let there = ui.reference(cx, "refs/remotes/team/fork/fix/login");
    let state = ui.state(cx);
    ui.act(cx, |_, cx| crate::hosting::open_page_of(&state, Some(&there), cx));
    ui.wait(cx, |_, cx| {
        !cx.default_global::<crate::hosting::Opened>().0.is_empty()
    })
    .await;
    let opened = ui.act(cx, |_, cx| {
        cx.default_global::<crate::hosting::Opened>().0.clone()
    });
    assert_eq!(opened, ["https://github.com/me/app/tree/fix/login"]);
}

#[gpui_kit::test]
async fn the_palette_tells_pages_on_the_same_host_apart(cx: &mut TestAppContext) {
    let (repo, _, _) = parted();
    repo.git(&["remote", "add", "origin", "https://github.com/o/app.git"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.settle(cx).await;
    let offers = ui.act(cx, |window, cx| {
        let shell = ui.shell.read(cx);
        crate::views::palette::offers(&shell.scene(cx), &|kind| shell.selection(kind, window, cx))
            .iter()
            .map(|offer| offer.label().to_owned())
            .filter(|label| label.starts_with("Open on "))
            .collect::<Vec<_>>()
    });
    assert!(
        offers.contains(&"Open on github.com · project".to_owned()),
        "{offers:?}"
    );
    let mut different = offers.clone();
    different.sort();
    different.dedup();
    assert_eq!(different.len(), offers.len(), "{offers:?}");
}

#[gpui_kit::test]
async fn entries_say_which_branch_moves(cx: &mut TestAppContext) {
    let (repo, _, topic) = parted();
    let long = "feature/2026/a-rather-long-name-that-nobody-reads-to-the-end-login";
    repo.git(&["branch", long, "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.settle(cx).await;
    let commit = || Some(Object::Commit(topic.clone()));
    let branch = Some(ui.reference(cx, "refs/heads/topic"));
    for (command, object, wanted) in [
        (
            &registry::COMPARE_COMMIT_HEAD,
            commit(),
            "Compare with current branch main",
        ),
        (
            &registry::INTEGRATE_COMMIT,
            commit(),
            "Merge this commit into main…",
        ),
        (
            &registry::REBASE_ONTO_COMMIT,
            commit(),
            "Rebase main onto this commit…",
        ),
        (
            &registry::CHERRY_PICK,
            commit(),
            "Cherry-pick this commit to main…",
        ),
        (&registry::INTEGRATE, branch.clone(), "Merge topic into main…"),
        (&registry::REBASE_ONTO, branch.clone(), "Rebase main onto topic…"),
        (
            &registry::SWITCH_AND_REBASE,
            branch.clone(),
            "Check out topic and rebase it onto main…",
        ),
    ] {
        assert_eq!(ui.named(cx, command, object), (wanted.to_owned(), Ok(())));
    }
    let several = Object::Commits(vec![topic.clone(), repo.git(&["rev-parse", "main~"])]);
    assert_eq!(
        ui.named(cx, &registry::CHERRY_PICK, Some(several)).0,
        "Cherry-pick 2 commits to main…"
    );
    // Both ends of a long name stay
    let object = ui.reference(cx, &format!("refs/heads/{long}"));
    let (label, _) = ui.named(cx, &registry::INTEGRATE, Some(object));
    assert_eq!(label, "Merge feature/2026/a-…o-the-end-login into main…");

    repo.git(&["switch", "-q", "--detach"]);
    ui.refreshed(cx, |state| {
        state.status().is_some_and(|status| status.branch.is_none())
    })
    .await;
    for (command, object, wanted) in [
        (
            &registry::COMPARE_COMMIT_HEAD,
            commit(),
            "Compare with current commit (detached HEAD)",
        ),
        (
            &registry::INTEGRATE,
            branch.clone(),
            "Merge topic into detached HEAD…",
        ),
        (
            &registry::REBASE_ONTO,
            branch.clone(),
            "Rebase detached HEAD onto topic…",
        ),
    ] {
        assert_eq!(ui.named(cx, command, object), (wanted.to_owned(), Ok(())));
    }
    let (_, check) = ui.named(cx, &registry::SWITCH_AND_REBASE, branch);
    assert_eq!(check.unwrap_err(), "No branch is checked out");
    ui.history_with(cx, &topic).await;
    ui.open_menu(cx, &topic);
    ui.menu_entry(cx, "Reset detached HEAD to this commit");
}

#[gpui_kit::test]
async fn menus_go_from_looking_to_rewriting(cx: &mut TestAppContext) {
    let (repo, _, topic) = parted();
    repo.git(&["tag", "v1", "topic"]);
    repo.git(&["remote", "add", "origin", "https://github.com/o/app.git"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history_with(cx, &topic).await;
    ui.open_menu(cx, &topic);
    in_order(
        &ui.labels(cx),
        &[
            "Check out this commit",
            "New branch here",
            "New tag here",
            "New worktree here",
            "Browse files",
            "Compare with current branch main",
            "Compare with working folder",
            "Compare with another version",
            "Show branches with this commit",
            "Explain commit with AI",
            "Find a later commit that broke",
            "Merge this commit into main",
            "Rebase main onto this commit",
            "Interactive rebase from here",
            "Cherry-pick this commit to main",
            "Revert this commit",
            "Reset main to this commit",
            "Rewrite commits",
            "Move commits to another branch",
            "Restore files to this version",
            "Copy",
            "Open on github.com",
            "Export",
        ],
    );
    ui.press(cx, "escape");
    ui.open_menu(cx, "refs/heads/topic");
    in_order(
        &ui.labels(cx),
        &[
            "Switch to this branch",
            "Check out topic in a new worktree",
            "New branch from topic",
            "New tag at topic",
            "Browse files",
            "Compare with current branch main",
            "Compare with working folder",
            "Merge topic into main",
            "Rebase main onto topic",
            "Check out topic and rebase it onto main",
            "Pull topic",
            "Push topic",
            "Set upstream",
            "Rename",
            "Copy",
            "Open on github.com",
            "Delete topic",
        ],
    );
    ui.press(cx, "escape");
    ui.open_menu(cx, "refs/heads/main");
    let labels = ui.labels(cx);
    in_order(
        &labels,
        &[
            "New branch from main",
            "Merge a branch into",
            "Rebase the current branch onto",
        ],
    );
    assert!(
        !labels.iter().any(|label| label.starts_with("Switch to")),
        "{labels:?}"
    );
    ui.press(cx, "escape");
    ui.click(cx, "section:Tags");
    ui.wait_for(cx, "refs/tags/v1").await;
    ui.open_menu(cx, "refs/tags/v1");
    in_order(
        &ui.labels(cx),
        &[
            "Check out this tag",
            "Compare with current branch main",
            "Merge v1 into main",
            "Copy",
            "Delete v1",
        ],
    );
}

#[gpui_kit::test]
async fn files_of_a_commit_open_in_the_editor_by_its_name(cx: &mut TestAppContext) {
    let (repo, main, _) = parted();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history_with(cx, &main).await;
    ui.click(cx, &main);
    let row = ("commit-file-row", 0usize);
    ui.wait(cx, |window, _| window.try_find(row).is_some()).await;
    ui.settle(cx).await;
    ui.act(cx, |window, cx| window.right_click(row, cx));
    assert!(ui.menu_entry(cx, "Open file in editor").1, "no editor is known");
    ui.press(cx, "escape");
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            let tool = Tool {
                name: "Visual Studio Code".into(),
                program: "/usr/bin/true".into(),
                args: vec!["{path}".into()],
            };
            settings.desktop.tools.choose(ToolKind::Editor, Some(tool));
        });
    });
    ui.act(cx, |window, cx| window.right_click(row, cx));
    in_order(
        &ui.labels(cx),
        &[
            "Quick preview",
            "Open in Visual Studio Code",
            "File history",
            "Restore this file",
            "Copy path",
            "Copy absolute path",
        ],
    );
    ui.choose(cx, "Copy absolute path");
    let state = ui.state(cx);
    let root = ui.act(cx, |_, cx| state.read(cx).path());
    assert_eq!(ui.copied(cx), Some(root.join("main.txt").display().to_string()));
}

#[gpui_kit::test]
async fn a_commit_is_compared_with_the_current_branch(cx: &mut TestAppContext) {
    let (repo, main, topic) = parted();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history_with(cx, &topic).await;
    ui.open_menu(cx, &topic);
    ui.choose(cx, "Compare with current branch main");
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
        workspace.compared_ends(cx).is_some_and(|(from, to)| {
            let revision = |name: &str| CompareSide::Revision { name: name.into() };
            from.side == revision(&topic) && to.side == revision("refs/heads/main") && to.label == "main"
        })
    })
    .await;
    // It cannot be compared with itself
    ui.history_with(cx, &main).await;
    ui.open_menu(cx, &main);
    let (label, enabled) = ui.menu_entry(cx, "Compare with current branch main");
    assert!(!enabled, "{label}");
}

#[gpui_kit::test]
async fn branches_with_a_commit_are_listed_and_lead_there(cx: &mut TestAppContext) {
    let (repo, main, topic) = parted();
    let base = repo.git(&["rev-parse", "main~"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history_with(cx, &main).await;
    ui.open_menu(cx, &base);
    ui.choose(cx, "Show branches with this commit");
    ui.wait(cx, |window, _| window.try_find(("choice", 1usize)).is_some())
        .await;
    let names: Vec<String> = ui.act(cx, |window, _| {
        (0..2usize)
            .map(|ix| window.find(("choice", ix)).label().unwrap_or_default().to_owned())
            .collect()
    });
    let at = names.iter().position(|name| name == "topic");
    let at = at.unwrap_or_else(|| panic!("{names:?}"));
    ui.act(cx, |window, cx| window.click(("choice", at), cx));
    ui.wait(cx, |window, cx| {
        let selected = ui.shell.read(cx).selection(Kind::Commit, window, cx);
        selected == Some(Object::Commit(topic.clone()))
    })
    .await;
}

#[gpui_kit::test]
async fn worktrees_start_at_the_commit_or_branch_of_the_menu(cx: &mut TestAppContext) {
    let (repo, _, topic) = parted();
    repo.git(&["remote", "add", "origin", "https://github.com/o/app.git"]);
    repo.git(&["update-ref", "refs/remotes/origin/far", &topic]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history_with(cx, &topic).await;
    let folders = tempfile::tempdir().unwrap();
    let head = |folder: &std::path::Path, args: &[&str]| {
        let folder = folder.display().to_string();
        repo.git(&[&["-C", &folder], args].concat())
    };
    // Which of the text fields asks for the folder depends on what else is asked
    for (row, entry, name, field) in [
        (topic.as_str(), "New worktree here", "commit", 3usize),
        (
            "refs/heads/topic",
            "Check out topic in a new worktree",
            "topic",
            1,
        ),
        (
            "refs/remotes/origin/far",
            "Check out origin/far in a new worktree",
            "far",
            1,
        ),
    ] {
        ui.wait_for(cx, row).await;
        ui.open_menu(cx, row);
        ui.choose(cx, entry);
        ui.wait_for(cx, "sheet").await;
        let folder = folders.path().join(name);
        ui.act(cx, |window, cx| {
            window.click(("sheet-text", field), cx);
            window.input(&folder.display().to_string(), cx);
        });
        ui.click(cx, "sheet-submit");
        // It fades out, and must not be taken for the next one
        ui.wait_gone(cx, "sheet").await;
        ui.wait(cx, |_, _| folder.join("topic.txt").exists()).await;
        ui.settle(cx).await;
        assert_eq!(head(&folder, &["rev-parse", "HEAD"]), topic, "{name}");
        let branch = head(&folder, &["branch", "--show-current"]);
        assert_eq!(branch, if name == "commit" { "" } else { name });
    }
    assert_eq!(repo.git(&["config", "branch.far.remote"]), "origin");
    // It is checked out over there now
    ui.refreshed(cx, |state| {
        let refs = state.refs.value.as_ref();
        refs.and_then(|refs| refs.find("refs/heads/topic"))
            .is_some_and(|info| info.worktree.is_some())
    })
    .await;
    let object = ui.reference(cx, "refs/heads/topic");
    let (_, check) = ui.named(cx, &registry::REF_WORKTREE, Some(object));
    assert!(check.unwrap_err().starts_with("Checked out in another worktree"));
    // The branch goes away again together with the folder
    repo.repo.undo().unwrap();
    assert!(!folders.path().join("far").join("topic.txt").exists());
}

#[gpui_kit::test]
async fn a_rebase_is_chosen_right_away(cx: &mut TestAppContext) {
    let (repo, main, _) = parted();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    ui.settle(cx).await;
    ui.open_menu(cx, "refs/heads/topic");
    ui.choose(cx, "Rebase main onto topic");
    ui.wait_for(cx, "integration-view").await;
    ui.click(cx, "integrate-apply");
    ui.wait(cx, |_, _| {
        repo.git(&["log", "--format=%s", "main"]) == "Main work\nTopic work\nBase"
    })
    .await;
    ui.settle(cx).await;
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["rev-parse", "main"]), main);
}

#[gpui_kit::test]
async fn another_branch_is_rebased_onto_the_current_one(cx: &mut TestAppContext) {
    let (repo, main, topic) = parted();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    ui.settle(cx).await;
    let start = |ui: &Ui, cx: &mut TestAppContext| {
        ui.open_menu(cx, "refs/heads/topic");
        ui.choose(cx, "Check out topic and rebase it onto main");
    };
    start(&ui, cx);
    ui.wait_for(cx, "integration-view").await;
    // There is nothing to choose between
    ui.act(cx, |window, _| {
        assert!(window.try_find(("strategy", 0usize)).is_none())
    });
    // A click while the dialog still moves misses
    ui.wait_visible(cx, "integrate-apply").await;
    ui.click(cx, "integrate-apply");
    // Git can be done before the dialog has faded out, and until then it moves the focus to the notice
    ui.wait_gone(cx, "integration-view").await;
    ui.wait(cx, |_, _| {
        repo.git(&["log", "--format=%s", "topic"]) == "Topic work\nMain work\nBase"
    })
    .await;
    ui.settle(cx).await;
    assert_eq!(repo.git(&["branch", "--show-current"]), "topic");
    assert_eq!(repo.git(&["rev-parse", "main"]), main);
    ui.perform(cx, &registry::UNDO);
    ui.wait(cx, |_, _| repo.git(&["branch", "--show-current"]) == "main")
        .await;
    ui.settle(cx).await;
    assert_eq!(repo.git(&["rev-parse", "topic"]), topic);

    let ahead = repo.commit("topic.txt", "in the way\n", "Same file");
    ui.refreshed(cx, |state| {
        state.status().and_then(|status| status.head.as_ref()) == Some(&ahead)
    })
    .await;
    start(&ui, cx);
    ui.wait_for(cx, "integration-view").await;
    // A click while the dialog still moves misses
    ui.wait_visible(cx, "integrate-apply").await;
    ui.click(cx, "integrate-apply");
    ui.wait_gone(cx, "integration-view").await;
    ui.wait_for(cx, "ongoing").await;
    ui.settle(cx).await;
    assert_eq!(
        repo.repo.continue_ongoing().unwrap_err().code,
        ErrorCode::Conflict
    );
    ui.perform(cx, &registry::ABORT);
    ui.wait_gone(cx, "ongoing").await;
    ui.settle(cx).await;
    assert_eq!(repo.git(&["rev-parse", "topic"]), topic);
}
