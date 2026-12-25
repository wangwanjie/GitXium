//! Several windows and tabs: every question, notice and draft stays with its repository, wherever its tab goes.

use gitxium_core::impact::Change;

use super::{preview::label, *};
use crate::{
    actions::registry,
    commands,
    state::RepoState,
    windows::{self, Destination},
};

impl Ui {
    pub(super) fn window_count(&self, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| windows::all(cx).len())
    }

    pub(super) async fn wait_windows(&self, cx: &mut TestAppContext, count: usize) {
        self.wait(cx, |_, cx| windows::all(cx).len() == count).await;
    }

    /// Everything below acts in the window opened as the given one from now on.
    pub(super) fn look_at(&mut self, cx: &mut TestAppContext, ix: usize) {
        (self.handle, self.shell) = cx.update(|cx| {
            let window = &windows::all(cx)[ix];
            (window.handle, windows::shell_of(window.id(), cx).unwrap())
        });
    }

    /// Opens a further window with a repository and looks at it.
    pub(super) async fn open_beside(&mut self, cx: &mut TestAppContext, repo: &TestRepo) {
        let count = self.window_count(cx);
        self.perform(cx, &registry::NEW_WINDOW);
        self.wait_windows(cx, count + 1).await;
        self.look_at(cx, count);
        self.open_tab(cx, repo.path()).await;
    }

    /// Opens a repository as a tab of this window.
    pub(super) async fn open_tab(&self, cx: &mut TestAppContext, path: &std::path::Path) {
        let path = path.to_owned();
        self.act(cx, |window, cx| {
            self.shell
                .update(cx, |shell, cx| shell.open(path.clone(), window, cx))
        });
        self.wait(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace();
            workspace.is_some_and(|workspace| {
                let state = workspace.read(cx).state.read(cx);
                state.path() == path && state.status().is_some()
            })
        })
        .await;
    }

    pub(super) fn tab_paths(&self, cx: &mut TestAppContext) -> Vec<Vec<PathBuf>> {
        cx.update(|cx| {
            windows::all(cx)
                .iter()
                .map(|window| window.tabs.iter().map(|tab| tab.path.clone()).collect())
                .collect()
        })
    }

    pub(super) fn titles(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            windows::all(cx)
                .iter()
                .map(|window| window.title.clone())
                .collect()
        })
    }

    /// Ticked files of simple mode.
    pub(super) fn is_ticked(&self, cx: &mut TestAppContext, row: &str) -> bool {
        let row = id(row.to_owned());
        self.act(cx, |window, _| {
            window.within(row).find("include").checked() == Some(true)
        })
    }
}

/// Asks to go back to a version, which always needs a confirmation.
fn restore_first(state: &Entity<RepoState>, repo: &TestRepo, window: &mut Window, cx: &mut App) {
    let revision = repo.git(&["rev-parse", "HEAD~"]);
    commands::request(state, Change::RestoreVersion { revision }, window, cx);
}

fn subjects(repo: &TestRepo) -> String {
    repo.git(&["log", "--format=%s"])
}

#[gpui_kit::test]
async fn a_confirmation_acts_on_its_own_window_only(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.open_beside(cx, &b).await;
    // Both folders have the same name, so the titles show where they are
    let titles = ui.titles(cx);
    assert_ne!(titles[0], titles[1]);
    for (title, repo) in titles.iter().zip([&a, &b]) {
        let parent = repo.path().parent().unwrap().display().to_string();
        assert!(title.contains("main") && title.contains(&parent), "{title}");
    }

    ui.look_at(cx, 0);
    let state = ui.state(cx);
    ui.act(cx, |window, cx| restore_first(&state, &a, window, cx));
    ui.wait_for(cx, "ok").await;
    // The other window comes to the front and is used while the question is open
    ui.look_at(cx, 1);
    ui.act(cx, |window, _| window.activate_window());
    assert!(!ui.has_dialog(cx));
    ui.press(cx, "enter");
    ui.look_at(cx, 0);
    ui.click(cx, "ok");
    ui.settle(cx).await;
    ui.wait(cx, |_, _| {
        a.git(&["status", "--porcelain"]) != b.git(&["status", "--porcelain"])
    })
    .await;
    assert!(
        a.repo
            .journal(5)
            .unwrap()
            .iter()
            .any(|entry| entry.action == "restore_version")
    );
    assert!(b.repo.journal(5).unwrap().is_empty());
    assert_eq!(b.read("one.txt"), "1\n2 changed\n3\n");
}

#[gpui_kit::test]
async fn a_question_waits_for_its_tab(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let ui = Ui::repo(cx, &a, true).await;
    ui.open_tab(cx, b.path()).await;
    ui.press(cx, "ctrl-tab");
    let state = ui.state(cx);
    // The preview is still being computed when the other tab comes to the front
    ui.act(cx, |window, cx| {
        restore_first(&state, &a, window, cx);
        ui.shell.update(cx, |shell, cx| shell.step_tab(true, window, cx));
    });
    ui.wait_for(cx, "show-waiting").await;
    assert!(!ui.has_dialog(cx), "the question opened over another repository");
    assert_ne!(ui.state(cx), state);
    ui.wait_visible(cx, "show-waiting").await;
    ui.click(cx, "show-waiting");
    ui.wait_for(cx, "ok").await;
    assert_eq!(ui.state(cx), state);
    ui.wait_gone(cx, "show-waiting").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| {
        a.repo
            .journal(5)
            .unwrap()
            .iter()
            .any(|entry| entry.action == "restore_version")
    })
    .await;
    assert!(b.repo.journal(5).unwrap().is_empty());
}

#[gpui_kit::test]
async fn an_upload_question_waits_for_its_tab(cx: &mut TestAppContext) {
    let a = TestRepo::new();
    a.commit("one.txt", "1\n", "First");
    let origin = a.add_origin();
    let before = gitxium_core::runner::Git::at(&origin)
        .args(["rev-parse", "main"])
        .run()
        .unwrap()
        .line();
    a.commit("one.txt", "2\n", "Second");
    let b = changed_repo();
    let ui = Ui::repo(cx, &a, true).await;
    ui.open_tab(cx, b.path()).await;
    ui.press(cx, "ctrl-tab");
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::sync(&state, window, cx);
        ui.shell.update(cx, |shell, cx| shell.step_tab(true, window, cx));
    });
    ui.wait_for(cx, "show-waiting").await;
    assert!(!ui.has_dialog(cx));
    // Going there by any other way asks as well
    ui.press(cx, "ctrl-tab");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.settle(cx).await;
    let now = gitxium_core::runner::Git::at(&origin)
        .args(["rev-parse", "main"])
        .run()
        .unwrap()
        .line();
    assert_eq!(now, before);
}

/// Starts something in `a`, goes to `b` while it is being looked at, and expects the question back at `a`.
async fn waits_for_its_repository(
    cx: &mut TestAppContext,
    a: &TestRepo,
    start: impl FnOnce(&Entity<RepoState>, &mut Window, &mut App),
) {
    let b = changed_repo();
    let ui = Ui::repo(cx, a, false).await;
    ui.open_tab(cx, b.path()).await;
    ui.press(cx, "ctrl-tab");
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| {
        let state = state.read(cx);
        state.remotes.value.is_some() && state.worktrees.value.is_some()
    })
    .await;
    ui.act(cx, |window, cx| {
        start(&state, window, cx);
        ui.shell.update(cx, |shell, cx| shell.step_tab(true, window, cx));
    });
    ui.wait_for(cx, "show-waiting").await;
    assert!(!ui.has_dialog(cx), "the question opened over another repository");
    ui.press(cx, "ctrl-tab");
    ui.wait_for(cx, "ok").await;
    assert_eq!(ui.state(cx), state);
    ui.click(cx, "ok");
    ui.settle(cx).await;
    assert!(b.repo.journal(5).unwrap().is_empty());
}

#[gpui_kit::test]
async fn a_push_question_waits_for_its_repository(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    repo.add_origin();
    repo.repo.create_tag("v1", "HEAD", None).unwrap();
    waits_for_its_repository(cx, &repo, |state, window, cx| {
        commands::push_tag(state, "v1".into(), "origin".into(), window, cx);
    })
    .await;
    assert!(!repo.git(&["ls-remote", "origin", "refs/tags/v1"]).is_empty());
}

#[gpui_kit::test]
async fn a_worktree_removal_waits_for_its_repository(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let beside = repo.sibling("beside");
    repo.git(&["worktree", "add", "-q", "-b", "topic", &beside.to_string_lossy()]);
    waits_for_its_repository(cx, &repo, |state, window, cx| {
        let worktrees = state.read(cx).worktrees.value.clone().unwrap();
        let entry = worktrees.iter().find(|entry| !entry.is_main).unwrap().clone();
        commands::remove_worktree(state, &entry, window, cx);
    })
    .await;
    assert!(!beside.exists());
}

#[gpui_kit::test]
async fn questions_name_their_repository_when_several_are_open(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let ui = Ui::repo(cx, &a, true).await;
    let title = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            windows::question_title("Reset?".into(), window, cx)
        })
    };
    assert_eq!(title(&ui, cx), "Reset?");
    ui.open_tab(cx, b.path()).await;
    // The folder above tells the two repositories of the same name apart
    let folder = b.path().parent().unwrap().file_name().unwrap();
    let expected = format!("仓库 repo — {}: Reset?", folder.to_string_lossy());
    assert_eq!(title(&ui, cx), expected);
}

#[cfg(unix)]
#[gpui_kit::test]
async fn a_worktree_opened_again_is_shown_where_it_is(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let alias = a.sibling("alias");
    std::os::unix::fs::symlink(a.path(), &alias).unwrap();
    a.write("folder/file.txt", "text\n");
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &b).await;
    let before = ui.tab_paths(cx);
    for path in [a.path().to_owned(), alias, a.path().join("folder")] {
        ui.look_at(cx, 1);
        ui.act(cx, |window, cx| {
            window.activate_window();
            ui.shell.update(cx, |shell, cx| shell.open(path, window, cx));
        });
        let first = cx.update(|cx| windows::all(cx)[0].handle);
        ui.wait(cx, |_, cx| cx.active_window() == Some(first)).await;
        assert_eq!(ui.tab_paths(cx), before);
    }
}

#[gpui_kit::test]
async fn a_moved_tab_keeps_its_draft_and_choices(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_tab(cx, b.path()).await;
    ui.wait_for(cx, "change:two.txt").await;
    ui.click_in(cx, "change:two.txt", "include");
    ui.type_message(cx, "Half a thought");
    let state = ui.state(cx);
    ui.perform(cx, &registry::MOVE_TO_NEW_WINDOW);
    ui.wait_windows(cx, 2).await;
    ui.wait(cx, |_, cx| windows::all(cx)[1].tabs.len() == 1).await;
    assert_eq!(
        ui.tab_paths(cx),
        [vec![a.path().to_owned()], vec![b.path().to_owned()]]
    );

    ui.look_at(cx, 1);
    ui.wait_for(cx, "change:two.txt").await;
    assert_eq!(ui.state(cx), state, "the repository was opened again");
    assert_eq!(ui.message(cx), "Half a thought");
    assert!(!ui.is_ticked(cx, "change:two.txt") && ui.is_ticked(cx, "change:one.txt"));
    // The views work in the new window
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &b, "Half a thought").await;
    assert_eq!(b.git(&["show", "--format=", "--name-only"]), "new.txt\none.txt");
    ui.wait_visible(cx, "notice-undo").await;
    ui.look_at(cx, 0);
    assert!(ui.act(cx, |window, _| window.try_find("notice-undo").is_none()));
    assert_eq!(subjects(&a), "Second\nFirst");
}

#[gpui_kit::test]
async fn a_moved_tab_keeps_its_page_and_unsaved_conflict(cx: &mut TestAppContext) {
    let (a, b) = (conflicted_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, false).await;
    ui.wait(cx, |window, _| window.try_find(("use-both", 0usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("use-both", 0usize), cx));
    let head = a.git(&["rev-parse", "HEAD~"]);
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &head).await;
    ui.click(cx, &head);
    ui.open_tab(cx, b.path()).await;
    ui.press(cx, "ctrl-tab");
    ui.perform(cx, &registry::MOVE_TO_NEW_WINDOW);
    ui.wait_windows(cx, 2).await;
    ui.look_at(cx, 1);
    ui.wait_for(cx, &head).await;
    assert_eq!(ui.page(cx), Page::History);
    let selected = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            ui.shell.read(cx).workspace().unwrap().read(cx).view(cx).commit
        })
    };
    assert_eq!(selected(&ui, cx), Some(head));
    ui.press(cx, primary!("1"));
    ui.wait_for(cx, "save-resolution").await;
    ui.click(cx, "save-resolution");
    ui.wait(cx, |_, _| a.read("note.txt") == "ours\ntheirs\n").await;
}

#[gpui_kit::test]
async fn running_work_reports_where_its_tab_is_now(cx: &mut TestAppContext) {
    let (a, b, c) = (changed_repo(), changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &c).await;
    let target = cx.update(|cx| windows::all(cx)[1].id());
    ui.look_at(cx, 0);
    ui.open_tab(cx, b.path()).await;
    let state = ui.state(cx);
    // Both are answered only after the tab has moved, because nothing runs in the background until then
    ui.act(cx, |window, cx| {
        commands::run(&state, crate::state::Op::new("tag.create"), cx, |repo| {
            repo.create_tag("while-moving", "HEAD", None)
        });
        restore_first(&state, &b, window, cx);
        ui.shell.update(cx, |shell, cx| {
            shell.move_path(b.path(), Destination::Window(target, None), window, cx)
        });
    });
    assert_eq!(ui.tab_paths(cx)[1].len(), 2);
    ui.look_at(cx, 1);
    assert_eq!(ui.act(cx, |_, cx| state.read(cx).running.len()), 2);
    ui.wait_for(cx, "ok").await;
    ui.wait_visible(cx, "notice-undo").await;
    assert_eq!(ui.state(cx), state);
    ui.look_at(cx, 0);
    assert!(!ui.has_dialog(cx));
    assert!(ui.act(cx, |window, _| window.try_find("notice-undo").is_none()));
}

#[gpui_kit::test]
async fn a_tab_stays_while_a_version_is_being_saved(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let ui = Ui::repo(cx, &a, true).await;
    ui.open_tab(cx, b.path()).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Being saved");
    ui.press(cx, primary!("enter"));
    ui.act(cx, |window, cx| {
        ui.shell.update(cx, |shell, cx| {
            shell.move_path(b.path(), Destination::New(None), window, cx)
        });
        let reason = &cx.global::<crate::actions::LastRefusal>().0;
        assert!(reason.contains("still saving"), "{reason}");
    });
    ui.wait_subject(cx, &b, "Being saved").await;
    ui.settle(cx).await;
    assert_eq!(ui.window_count(cx), 1);
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.read(cx).commit_message(cx).is_empty()
    })
    .await;
}

#[gpui_kit::test]
async fn the_last_tab_takes_its_window_along(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    // Alone in the only window, there is nothing to separate or to move to
    for command in [&registry::MOVE_TO_NEW_WINDOW, &registry::MOVE_TO_WINDOW] {
        ui.act(cx, |_, cx| {
            let object = crate::actions::target::Object::Project(a.path().to_owned());
            assert!(
                command
                    .check(&ui.shell.read(cx).scene(cx), Some(&object))
                    .is_err()
            );
        });
    }
    ui.open_beside(cx, &b).await;
    ui.perform(cx, &registry::MOVE_TO_WINDOW);
    ui.look_at(cx, 0);
    ui.wait_windows(cx, 1).await;
    assert_eq!(ui.tab_paths(cx), [vec![a.path().to_owned(), b.path().to_owned()]]);
    let state = ui.state(cx);
    assert_eq!(ui.act(cx, |_, cx| state.read(cx).path()), b.path());
}

#[gpui_kit::test]
async fn worktrees_of_one_repository_stand_side_by_side(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let beside = repo.sibling("beside");
    repo.git(&["worktree", "add", "-q", "-b", "topic", &beside.to_string_lossy()]);
    let linked = gitxium_core::Repository::open(&beside).unwrap();
    let mut ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    let main = ui.state(cx);
    ui.perform(cx, &registry::NEW_WINDOW);
    ui.wait_windows(cx, 2).await;
    ui.look_at(cx, 1);
    ui.open_tab(cx, linked.root()).await;
    let topic = ui.state(cx);
    assert!(ui.act(cx, |_, cx| topic.read(cx).status().unwrap().is_clean()));

    // Both windows and an agent write at the same time; the lock puts them in order
    let agent = linked.clone().with_actor(Actor::Agent);
    let writing = std::thread::spawn(move || agent.checkpoint("By an agent").unwrap());
    ui.act(cx, |_, cx| {
        commands::run(&main, crate::state::Op::new("tag.create"), cx, |repo| {
            repo.create_tag("from-main", "HEAD", None)
        });
        commands::run(&topic, crate::state::Op::new("tag.create"), cx, |repo| {
            repo.create_tag("from-topic", "HEAD", None)
        });
    });
    writing.join().unwrap();
    // Shared refs show up in both windows, files only in their own
    for state in [&main, &topic] {
        ui.wait(cx, |_, cx| {
            let refs = state.read(cx).refs.value.clone().unwrap();
            ["from-main", "from-topic"]
                .iter()
                .all(|name| refs.refs.iter().any(|info| info.name == *name))
        })
        .await;
    }
    assert!(ui.act(cx, |_, cx| topic.read(cx).status().unwrap().is_clean()));
    assert_eq!(ui.act(cx, |_, cx| main.read(cx).change_count()), 3);
    // The other window still needs the folder
    ui.look_at(cx, 0);
    let entry = ui.act(cx, |_, cx| {
        let worktrees = main.read(cx).worktrees.value.clone().unwrap();
        worktrees.iter().find(|entry| !entry.is_main).cloned().unwrap()
    });
    ui.act(cx, |window, cx| {
        commands::remove_worktree(&main, &entry, window, cx)
    });
    ui.settle(cx).await;
    assert!(!ui.has_dialog(cx) && beside.exists());
    // Nothing got lost: each worktree has its own list of steps
    assert_eq!(repo.repo.journal(10).unwrap().len(), 1);
    assert_eq!(linked.journal(10).unwrap().len(), 2);
}

#[gpui_kit::test]
async fn the_last_of_several_repositories_is_in_front(cx: &mut TestAppContext) {
    let repos: Vec<_> = (0..4).map(|_| changed_repo()).collect();
    let paths: Vec<_> = repos.iter().map(|repo| repo.path().to_owned()).collect();
    let ui = Ui::open(cx, paths.clone(), |_| {}).await;
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths() == paths).await;
    ui.act(cx, |_, cx| {
        let front = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        assert_eq!(front.read(cx).path(), paths[3]);
    });
}

#[gpui_kit::test]
async fn folders_from_outside_open_in_the_window_used_last(cx: &mut TestAppContext) {
    let (a, b, c, d) = (changed_repo(), changed_repo(), changed_repo(), changed_repo());
    let request = |cx: &mut TestAppContext, repos: &[&TestRepo]| {
        let folders = repos.iter().map(|repo| repo.path().to_owned()).collect();
        cx.update(|cx| windows::open_requested(folders, cx))
    };
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &b).await;
    ui.look_at(cx, 0);
    ui.act(cx, |window, _| window.activate_window());
    request(cx, &[&c, &b]).await;
    // One is new and the other one is open already, so its window comes forward
    let second = cx.update(|cx| windows::all(cx)[1].handle);
    ui.wait(cx, |_, cx| cx.active_window() == Some(second)).await;
    let expected = [
        vec![a.path().to_owned(), c.path().to_owned()],
        vec![b.path().to_owned()],
    ];
    assert_eq!(ui.tab_paths(cx), expected);
    // Started again without anything to open
    request(cx, &[]).await;
    assert_eq!(ui.tab_paths(cx), expected);

    // A question that is open stays the only one in its window
    ui.look_at(cx, 1);
    let state = ui.state(cx);
    ui.act(cx, |window, cx| restore_first(&state, &b, window, cx));
    ui.wait_for(cx, "ok").await;
    request(cx, &[&d]).await;
    ui.wait(cx, |_, cx| {
        windows::all(cx)
            .get(2)
            .is_some_and(|window| window.tabs.len() == 1)
    })
    .await;
    assert!(ui.has_dialog(cx));
    assert_eq!(ui.tab_paths(cx)[2], [d.path().to_owned()]);
}

#[gpui_kit::test]
async fn a_folder_from_outside_brings_the_windows_back_first(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.settle(cx).await;
    // As on macOS, where the application stays without a window
    ui.act(cx, |window, _| window.remove_window());
    cx.update(|cx| windows::open_requested(vec![b.path().to_owned()], cx))
        .await;
    ui.look_at(cx, 0);
    ui.wait_for(cx, "workspace").await;
    assert_eq!(ui.tab_paths(cx), [vec![a.path().to_owned(), b.path().to_owned()]]);
}

impl Ui {
    async fn wait_page_title(&self, cx: &mut TestAppContext, has: &str, lacks: &str) {
        self.wait(cx, |window, _| {
            let title = label(window, "file-page-title");
            title.contains(has) && !title.contains(lacks)
        })
        .await;
    }

    /// Moves the tab in front to a window of its own and looks there.
    async fn detach(&mut self, cx: &mut TestAppContext) {
        let count = self.window_count(cx);
        self.perform(cx, &registry::MOVE_TO_NEW_WINDOW);
        self.wait(cx, |_, cx| {
            windows::all(cx)
                .get(count)
                .is_some_and(|window| window.tabs.len() == 1)
        })
        .await;
        self.look_at(cx, count);
    }
}

#[gpui_kit::test]
async fn a_moved_tab_keeps_its_open_file_and_the_way_back(cx: &mut TestAppContext) {
    let (back, forward) = match cfg!(target_os = "macos") {
        true => ("cmd-[", "cmd-]"),
        false => ("alt-left", "alt-right"),
    };
    let (repo, other) = (TestRepo::new(), changed_repo());
    let tail = "shared\n".repeat(9);
    let one = repo.commit("file", &format!("one\n{tail}"), "One");
    let two = repo.commit("file", &format!("two\n{tail}"), "Two");
    repo.write("file", format!("three\n{tail}"));
    let mut ui = Ui::repo(cx, &other, false).await;
    ui.open_tab(cx, repo.path()).await;
    ui.wait_for(cx, "unstaged:file").await;
    ui.click(cx, "unstaged:file");
    ui.wait_for(cx, "diff-more").await;
    // Changes, the history of the file at its first version, its blame, and the blame of an earlier version
    ui.choose_in(cx, "diff-more", "File history").await;
    ui.wait_for(cx, &one).await;
    ui.click(cx, &one);
    ui.press(cx, primary!("1"));
    ui.wait_for(cx, "diff-more").await;
    ui.choose_in(cx, "diff-more", "Blame").await;
    let line = ("blame-before", 1usize);
    ui.wait(cx, |window, _| window.try_find(line).is_some()).await;
    ui.act(cx, |window, cx| window.click(line, cx));
    ui.wait_page_title(cx, &two[..8], "History").await;

    ui.detach(cx).await;
    ui.wait_page_title(cx, &two[..8], "History").await;
    ui.wait(cx, |window, _| window.try_find(line).is_some()).await;
    ui.press(cx, back);
    ui.wait_page_title(cx, "file", &two[..8]).await;
    ui.press(cx, back);
    ui.wait_for(cx, "unstaged:file").await;
    ui.press(cx, back);
    ui.wait_page_title(cx, "History", &two[..8]).await;
    let selected = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            let shell = ui.shell.read(cx);
            shell.selection(crate::actions::target::Kind::Commit, window, cx)
        })
    };
    assert_eq!(
        selected(&ui, cx),
        Some(crate::actions::target::Object::Commit(one.clone()))
    );
    ui.wait_for(cx, &one).await;
    // Forward again, to the page the tab came with
    for _ in 0..3 {
        ui.press(cx, forward);
    }
    ui.wait_page_title(cx, &two[..8], "History").await;
    assert!(other.repo.journal(5).unwrap().is_empty());
}

#[gpui_kit::test]
async fn a_moved_comparison_keeps_its_direction(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, false).await;
    ui.open_tab(cx, b.path()).await;
    let state = ui.state(cx);
    ui.act(cx, |_, cx| {
        let (from, to) = (
            commands::CompareEnd::commit("HEAD~"),
            commands::CompareEnd::commit("HEAD"),
        );
        commands::compare(&state, from, to, cx);
    });
    ui.wait_for(cx, "compare-swap").await;
    let from = |window: &Window| label(window, "compare-from");
    ui.wait(cx, |window, _| from(window).starts_with("HEAD~")).await;
    ui.click(cx, "compare-swap");
    ui.wait(cx, |window, _| !from(window).starts_with("HEAD~")).await;
    ui.detach(cx).await;
    ui.wait_for(cx, "compare-swap").await;
    ui.wait(cx, |window, _| label(window, "compare-to").starts_with("HEAD~"))
        .await;
    assert!(ui.act(cx, |window, _| !from(window).starts_with("HEAD~")));
}
