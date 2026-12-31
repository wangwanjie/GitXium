//! One command, many entries: menus, palette, buttons and keys agree on the target, the reason and the effect.

use gitxium_core::model::DiffSource;

use super::*;
use crate::{
    actions::{self, registry},
    views::diff_pane::DiffTarget,
};

impl Ui {
    pub(super) fn copied(&self, cx: &mut TestAppContext) -> Option<String> {
        self.act(cx, |_, cx| cx.read_from_clipboard()?.text())
    }

    pub(super) fn forget_copy(&self, cx: &mut TestAppContext) {
        self.act(cx, |_, cx| {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
        });
    }

    /// Labels of the open menu, top to bottom, with whether each entry can be chosen.
    pub(super) fn menu(&self, cx: &mut TestAppContext) -> Vec<(String, bool)> {
        self.act(cx, |window, _| {
            let menu = window.within("popup-menu");
            (0..64usize)
                .filter_map(|ix| {
                    let item = menu.try_find(ix)?;
                    Some((item.label()?.to_owned(), item.disabled() != Some(true)))
                })
                .collect()
        })
    }

    pub(super) fn menu_entry(&self, cx: &mut TestAppContext, text: &str) -> (String, bool) {
        let entries = self.menu(cx);
        let found = entries.iter().find(|(label, _)| label.starts_with(text));
        found
            .unwrap_or_else(|| panic!("no {text:?} in {entries:?}"))
            .clone()
    }

    pub(super) fn open_menu(&self, cx: &mut TestAppContext, row: &str) {
        let row = id(row.to_owned());
        self.act(cx, |window, cx| window.right_click(row, cx));
        assert!(!self.menu(cx).is_empty());
    }

    pub(super) fn choose(&self, cx: &mut TestAppContext, text: &str) {
        self.act(cx, |window, cx| {
            let ix = (0..64usize).find(|ix| {
                let item = window.within("popup-menu").try_find(*ix);
                item.is_some_and(|item| item.label().is_some_and(|label| label.starts_with(text)))
            });
            window
                .within("popup-menu")
                .click(ix.unwrap_or_else(|| panic!("no {text:?} in the menu")), cx);
        });
    }

    pub(super) fn palette(&self, cx: &mut TestAppContext, text: &str) {
        self.press(cx, primary!("k"));
        self.act(cx, |window, cx| window.input(text, cx));
    }

    /// Why the latest command was refused; empty when none was.
    pub(super) fn refusal(&self, cx: &mut TestAppContext) -> String {
        self.act(cx, |_, cx| {
            std::mem::take(&mut cx.default_global::<actions::LastRefusal>().0)
        })
    }

    pub(super) fn perform(&self, cx: &mut TestAppContext, command: &'static registry::Command) {
        self.act(cx, |window, cx| window.dispatch_action(command.action(), cx));
    }
}

#[gpui_kit::test]
async fn every_entry_copies_the_same_commit(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let first = repo.git(&["rev-parse", "HEAD~"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &first).await;
    ui.click(cx, &first);
    ui.wait(cx, |window, _| window.try_find("copy-id").is_some())
        .await;

    ui.open_menu(cx, &first);
    ui.choose(cx, "Copy commit ID");
    assert_eq!(ui.copied(cx).as_deref(), Some(&*first), "row menu");

    ui.forget_copy(cx);
    ui.press(cx, primary!("shift-y"));
    assert_eq!(ui.copied(cx).as_deref(), Some(&*first), "key");

    ui.forget_copy(cx);
    ui.palette(cx, "copy hash");
    ui.press(cx, "enter");
    assert_eq!(ui.copied(cx).as_deref(), Some(&*first), "palette");

    ui.forget_copy(cx);
    // What the system menu dispatches
    ui.perform(cx, &registry::COPY_COMMIT);
    assert_eq!(ui.copied(cx).as_deref(), Some(&*first), "menu bar");

    ui.forget_copy(cx);
    let latest = repo.git(&["rev-parse", "HEAD"]);
    ui.click(cx, &latest);
    ui.wait(cx, |window, cx| {
        window.click("copy-id", cx);
        cx.read_from_clipboard().and_then(|item| item.text()).as_deref() == Some(&*latest)
    })
    .await;
}

#[gpui_kit::test]
async fn messages_are_copied_whole(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let older = repo.commit("a.txt", "a\n", "First\n\nWith a reason");
    repo.git(&["tag", "-a", "v1", "-m", "Version 1"]);
    repo.git(&["tag", "light"]);
    let newer = repo.commit("a.txt", "b\n", "Second");
    repo.git(&["commit", "-q", "--allow-empty", "--allow-empty-message", "-m", ""]);
    let silent = repo.git(&["rev-parse", "HEAD"]);
    repo.write("a.txt", "c\n");
    repo.git(&["stash", "push", "-q", "-m", "Half: done"]);
    let stash = format!("stash:{}", repo.git(&["rev-parse", "stash@{0}"]));
    let ui = Ui::repo(cx, &repo, false).await;
    let copied = async |cx: &mut TestAppContext, text: &str| {
        ui.wait(cx, |_, cx| {
            cx.read_from_clipboard().and_then(|item| item.text()).as_deref() == Some(text)
        })
        .await;
    };

    ui.wait_for(cx, &stash).await;
    ui.open_menu(cx, &stash);
    ui.choose(cx, "Copy stash message");
    copied(cx, "Half: done").await;
    ui.click(cx, "section:Tags");
    ui.wait_for(cx, "refs/tags/v1").await;
    ui.open_menu(cx, "refs/tags/v1");
    ui.choose(cx, "Copy tag message");
    copied(cx, "Version 1").await;
    ui.open_menu(cx, "refs/tags/light");
    ui.choose(cx, "Copy tag message");
    ui.wait(cx, |_, cx| {
        cx.default_global::<actions::LastRefusal>().0 == "This tag has no message"
    })
    .await;
    assert_eq!(ui.copied(cx).as_deref(), Some("Version 1"), "nothing to copy");

    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &older).await;
    ui.open_menu(cx, &older);
    ui.choose(cx, "Copy commit message");
    copied(cx, "First\n\nWith a reason").await;
    ui.open_menu(cx, &silent);
    ui.choose(cx, "Copy commit message");
    ui.wait(cx, |_, cx| {
        cx.default_global::<actions::LastRefusal>().0 == "There is no message to copy"
    })
    .await;
    assert_eq!(ui.copied(cx).as_deref(), Some("First\n\nWith a reason"));

    ui.click(cx, &newer);
    ui.wait(cx, |window, cx| {
        if window.try_find("copy-message").is_some() {
            window.click("copy-message", cx);
        }
        cx.read_from_clipboard().and_then(|item| item.text()).as_deref() == Some("Second")
    })
    .await;
    ui.press(cx, "shift-down");
    ui.wait_for(cx, "history-selection").await;
    ui.open_menu(cx, &newer);
    ui.choose(cx, "Copy commit messages");
    copied(cx, "Second\n\nFirst\n\nWith a reason").await;

    // A copy that is still being read gives way to a later one
    ui.act(cx, |window, cx| {
        let state = crate::windows::shell_of(window.window_handle().window_id(), cx).unwrap();
        let state = state.read(cx).workspace().unwrap().read(cx).state.clone();
        crate::commands::copy_commit_messages(&state, vec![older.clone()], window, cx);
        crate::commands::copy("later".into(), window, cx);
    });
    ui.settle(cx).await;
    assert_eq!(ui.copied(cx).as_deref(), Some("later"));
}

#[gpui_kit::test]
async fn a_menu_fetches_the_remote_it_was_opened_on(cx: &mut TestAppContext) {
    let repo = repo_with_two_remotes();
    let old = repo.git(&["rev-parse", "HEAD"]);
    let new = repo.git(&["ls-remote", "origin", "refs/heads/main"])[..old.len()].to_owned();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "remote:backup").await;
    ui.open_menu(cx, "remote:backup");
    ui.choose(cx, "Fetch backup");
    ui.wait(cx, |_, _| repo.git(&["rev-parse", "backup/main"]) == new)
        .await;
    assert_eq!(repo.git(&["rev-parse", "origin/main"]), old);
}

#[gpui_kit::test]
async fn a_target_that_disappeared_is_refused_instead_of_replaced(cx: &mut TestAppContext) {
    let repo = repo_with_two_remotes();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "remote:backup").await;
    ui.open_menu(cx, "remote:backup");
    repo.git(&["remote", "remove", "backup"]);
    ui.perform(cx, &registry::REFRESH);
    ui.wait_gone(cx, "remote:backup").await;
    let before = repo.git(&["rev-parse", "origin/main"]);
    ui.act(cx, |window, cx| {
        let shell = ui.shell.read(cx);
        let state = shell.workspace().unwrap().read(cx).state.clone();
        let remote = gitxium_core::model::Remote {
            name: "backup".into(),
            fetch_url: "gone".into(),
            push_url: "gone".into(),
        };
        let target = actions::target::Target::new(&state, actions::target::Object::Remote(remote));
        actions::perform(&registry::FETCH_REMOTE, Some(target), window, cx);
    });
    let refusal = ui.refusal(cx);
    assert!(refusal.contains("changed"), "{refusal:?}");
    assert_eq!(repo.git(&["rev-parse", "origin/main"]), before);
}

#[gpui_kit::test]
async fn a_menu_left_open_never_acts_on_a_branch_that_moved(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["branch", "topic", "HEAD~"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    let head = repo.git(&["rev-parse", "HEAD"]);
    ui.open_menu(cx, "refs/heads/topic");
    // Someone else moves the branch; the interface has not noticed yet
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    ui.choose(cx, "Delete topic");
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state.read(cx).running.is_empty()
    })
    .await;
    assert_eq!(repo.git(&["rev-parse", "topic"]), head);
}

#[gpui_kit::test]
async fn an_open_menu_keeps_its_repository_when_the_tab_changes(cx: &mut TestAppContext) {
    let (one, two) = (changed_repo(), changed_repo());
    for repo in [&one, &two] {
        repo.git(&["branch", "topic"]);
    }
    let ui = Ui::repo(cx, &one, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    let target = ui.act(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let refs = state.read(cx).refs.value.clone().unwrap();
        let info = refs.refs.iter().find(|info| info.name == "topic").unwrap();
        actions::target::Target::new(&state, actions::target::Object::of_ref(info))
    });
    let path = two.path().to_owned();
    ui.act(cx, |window, cx| {
        ui.shell
            .update(cx, |shell, cx| shell.open(path.clone(), window, cx));
    });
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace();
        workspace.is_some_and(|workspace| {
            workspace
                .read(cx)
                .state
                .read(cx)
                .path()
                .ends_with(path.file_name().unwrap())
        })
    })
    .await;
    ui.act(cx, |window, cx| {
        actions::perform(&registry::DELETE_REF, Some(target), window, cx);
    });
    ui.wait(cx, |_, _| one.git(&["branch", "--list", "topic"]).is_empty())
        .await;
    assert!(!two.git(&["branch", "--list", "topic"]).is_empty());
}

#[gpui_kit::test]
async fn conflicts_give_the_same_reason_everywhere(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/other").await;
    ui.wait_for(cx, "ongoing").await;
    let reason = "Resolve conflicts first: 1";
    ui.open_menu(cx, "refs/heads/other");
    let (label, enabled) = ui.menu_entry(cx, "Merge other into main");
    assert!(label.ends_with(reason) && !enabled, "{label}");
    ui.press(cx, "escape");
    ui.perform(cx, &registry::PULL);
    assert_eq!(ui.refusal(cx), reason);
}

#[gpui_kit::test]
async fn a_hard_reset_asks_first(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let (head, first) = (
        repo.git(&["rev-parse", "HEAD"]),
        repo.git(&["rev-parse", "HEAD~"]),
    );
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &first).await;
    ui.click(cx, &first);
    ui.palette(cx, "reset hard");
    ui.press(cx, "enter");
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| repo.git(&["rev-parse", "HEAD"]) == first)
        .await;
}

#[gpui_kit::test]
async fn a_deleted_file_in_an_old_commit_does_not_open_a_new_one_of_the_same_name(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let first = repo.commit("note.txt", "old\n", "First");
    repo.git(&["rm", "-q", "note.txt"]);
    repo.git(&["commit", "-q", "-m", "Remove"]);
    repo.write("note.txt", "unrelated\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:note.txt").await;
    let pane = ui.act(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        cx.new(|cx| crate::views::diff_pane::DiffPane::new(state, cx))
    });
    ui.act(cx, |_, cx| {
        let source = DiffSource::Commit { id: first };
        let path = "note.txt".to_owned();
        pane.update(cx, |pane, cx| pane.show(Some(DiffTarget { source, path }), cx));
    });
    ui.wait(cx, |_, cx| pane.read(cx).file_target().is_some()).await;
    ui.act(cx, |_, cx| {
        let target = pane.read(cx).file_target().unwrap();
        let state = target.repo.as_ref().unwrap().upgrade().unwrap();
        let scene = actions::scene::Scene::of(Some(state.read(cx)), cx);
        let refused = registry::OPEN_FILE.check(&scene, Some(&target.object));
        assert_eq!(refused, Err("The file has been deleted".into()));
    });
}
