//! Key flows driven through a headless window against real temporary repositories.

use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use gitxium_core::{model::Actor, testing::TestRepo};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, ScrollDelta, SharedString, TestAppContext, Window, point,
    px,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use tempfile::TempDir;

use crate::{
    settings::{Appearance, Settings, settings, update_settings},
    shell::Shell,
    themes,
    views::sidebar::Page,
};

/// Test time, which advances by itself between frames: this many seconds are 100 frames each.
const TIMEOUT: Duration = Duration::from_secs(1);

/// The language is global to the process, so only one window test may run at a time.
pub(crate) static LANGUAGE: Mutex<()> = Mutex::new(());

macro_rules! primary {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

// Below the macro, which they use
mod actions;
mod batches;
mod branch_sync;
mod browse;
mod closing;
mod commit_files;
mod commits;
mod compare;
mod conflicts;
mod custom;
mod desktop;
mod diffs;
mod ends;
mod find_branch;
mod first_use;
mod fixes;
mod guide;
mod halves;
mod handover;
mod history_bar;
mod history_columns;
mod history_page;
mod home;
mod home_worktrees;
mod hosting;
mod keys;
mod large;
mod layout;
mod lines;
mod local_files;
mod many_branches;
mod menus;
mod merge_traps;
mod merge_window;
mod merging;
mod motion;
mod navigation;
mod object_menus;
mod objects;
mod past;
mod preview;
mod recap;
mod recovery;
mod reopen;
mod repo_tools;
mod rescue;
mod rewrite;
mod scenarios;
mod scrolling;
mod session;
mod sidebar;
mod speed;
mod split;
mod submodules;
mod sync;
mod tabs;
mod terminal;
mod terminals;
mod tidy;
mod trouble;
mod updates;
mod waiting;
mod windows;

struct Ui {
    handle: AnyWindowHandle,
    shell: Entity<Shell>,
    config: TempDir,
    _serial: MutexGuard<'static, ()>,
}

impl Drop for Ui {
    fn drop(&mut self) {
        let mut watchers = crate::state::TEST_WATCHERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        watchers.clear();
    }
}

fn id(text: impl Into<SharedString>) -> SharedString {
    text.into()
}

impl Ui {
    async fn open(cx: &mut TestAppContext, paths: Vec<PathBuf>, edit: impl FnOnce(&mut Settings)) -> Self {
        let mut initial = Settings {
            language: Some("en".into()),
            appearance: Appearance::Light,
            ..Settings::default()
        };
        edit(&mut initial);
        Self::start(cx, paths, Some(initial)).await
    }

    /// The very first start, without any settings.
    async fn fresh(cx: &mut TestAppContext) -> Self {
        let ui = Self::start(cx, Vec::new(), None).await;
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.language = Some("en".into()));
        });
        ui
    }

    #[expect(
        clippy::await_holding_lock,
        reason = "each test drives its own executor, so waiting for another test cannot deadlock"
    )]
    async fn start(cx: &mut TestAppContext, paths: Vec<PathBuf>, initial: Option<Settings>) -> Self {
        let serial = LANGUAGE.lock().unwrap_or_else(PoisonError::into_inner);
        // Git and the file watcher answer from real threads
        cx.executor().allow_parking();
        let config = tempfile::tempdir().unwrap();
        if let Some(initial) = initial {
            std::fs::write(
                config.path().join("settings.json"),
                serde_json::to_vec(&initial).unwrap(),
            )
            .unwrap();
        }
        cx.update(|cx| crate::init(config.path().to_owned(), cx));
        cx.update(|cx| crate::windows::restore(paths, cx)).await;
        let (handle, shell) = cx.update(|cx| {
            let front = crate::windows::all(cx).last().unwrap();
            let shell = crate::windows::shell_of(front.id(), cx).unwrap();
            (front.handle, shell)
        });
        // Tall enough for whole pages, as clicks only reach what is in view
        cx.simulate_window_resize(handle, gpui_kit::size(px(1536.), px(1000.)));
        Self {
            handle,
            shell,
            config,
            _serial: serial,
        }
    }

    async fn repo(cx: &mut TestAppContext, repo: &TestRepo, simple: bool) -> Self {
        let ui = Self::open(cx, vec![repo.path().to_owned()], |settings| {
            settings.simple = simple
        })
        .await;
        ui.wait(cx, |window, _| window.try_find("workspace").is_some())
            .await;
        ui
    }

    async fn wait(&self, cx: &mut TestAppContext, ready: impl FnMut(&mut Window, &mut App) -> bool) {
        cx.wait_for(self.handle, TIMEOUT, ready).await;
    }

    async fn wait_for(&self, cx: &mut TestAppContext, name: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| window.try_find(name.clone()).is_some())
            .await;
    }

    async fn wait_gone(&self, cx: &mut TestAppContext, name: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| window.try_find(name.clone()).is_none())
            .await;
    }

    fn act<R>(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        cx.update_window(self.handle, |_, window, cx| {
            window.render_frame(cx);
            let result = act(window, cx);
            window.render_frame(cx);
            result
        })
        .unwrap()
    }

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        let name = id(name.to_owned());
        self.act(cx, |window, cx| window.click(name, cx));
    }

    fn click_in(&self, cx: &mut TestAppContext, row: &str, button: &'static str) {
        let row = id(row.to_owned());
        self.act(cx, |window, cx| window.within(row).click(button, cx));
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.act(cx, |window, cx| window.press(key, cx));
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        self.act(cx, |_, cx| self.shell.read(cx).workspace().unwrap().read(cx).page)
    }

    /// Types a commit message; an empty form moves the focus into it.
    fn type_message(&self, cx: &mut TestAppContext, text: &str) {
        self.press(cx, primary!("enter"));
        self.act(cx, |window, cx| window.input(text, cx));
    }

    async fn wait_subject(&self, cx: &mut TestAppContext, repo: &TestRepo, subject: &str) {
        self.wait(cx, |_, _| repo.git(&["log", "-1", "--format=%s"]) == subject)
            .await;
    }
}

fn changed_repo() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n2\n3\n", "First");
    repo.commit("two.txt", "a\nb\n", "Second");
    repo.write("one.txt", "1\n2 changed\n3\n");
    repo.write("two.txt", "a\nb\nc\n");
    repo.write("new.txt", "new\n");
    repo
}

fn conflicted_repo() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("note.txt", "base\n", "Base");
    repo.git(&["checkout", "-q", "-b", "other"]);
    repo.commit("note.txt", "theirs\n", "Theirs");
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("note.txt", "ours\n", "Ours");
    assert!(repo.repo.merge("other", Default::default()).is_err());
    repo
}

#[gpui_kit::test]
async fn home_is_shown_without_a_repository(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-open").await;
    assert!(ui.act(cx, |_, cx| ui.shell.read(cx).workspace().is_none()));
}

#[gpui_kit::test]
async fn a_missing_folder_is_reported(cx: &mut TestAppContext) {
    let missing = tempfile::tempdir().unwrap().path().join("gone");
    let ui = Ui::open(cx, vec![missing], |_| {}).await;
    ui.wait_for(cx, "close-error").await;
}

#[gpui_kit::test]
async fn opening_a_repository_lists_changes_and_remembers_it(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    for name in ["change:one.txt", "change:two.txt", "change:new.txt"] {
        ui.wait_for(cx, name).await;
    }
    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        saved.recent.len() == 1
    })
    .await;
    let file = ui.config.path().join("session.json");
    ui.wait(cx, |_, _| {
        let Ok(bytes) = std::fs::read(&file) else {
            return false;
        };
        let saved: crate::session::Session = serde_json::from_slice(&bytes).unwrap();
        saved.windows.len() == 1 && saved.windows[0].tabs.len() == 1
    })
    .await;
}

#[gpui_kit::test]
async fn simple_mode_saves_the_chosen_files_and_undoes(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:two.txt").await;
    ui.click_in(cx, "change:two.txt", "include");
    ui.type_message(cx, "Save two files");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Save two files").await;
    ui.wait_gone(cx, "change:one.txt").await;
    ui.wait_for(cx, "change:two.txt").await;
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD"]),
        "new.txt\none.txt"
    );

    ui.wait_for(cx, "notice-undo").await;
    ui.click(cx, "undo");
    ui.wait_subject(cx, &repo, "Second").await;
    ui.wait_for(cx, "change:one.txt").await;
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");

    ui.click(cx, "redo");
    ui.wait_subject(cx, &repo, "Save two files").await;
}

#[gpui_kit::test]
async fn professional_mode_stages_files_and_commits_only_them(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click_in(cx, "unstaged:one.txt", "toggle-stage");
    ui.wait_for(cx, "staged:one.txt").await;
    ui.click(cx, "stage-all");
    ui.wait_for(cx, "staged:new.txt").await;
    ui.click_in(cx, "staged:new.txt", "toggle-stage");
    ui.wait_for(cx, "unstaged:new.txt").await;
    ui.type_message(cx, "Commit the index");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Commit the index").await;
    ui.wait_gone(cx, "staged:one.txt").await;
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? new.txt");
}

#[gpui_kit::test]
async fn one_hunk_can_be_staged_from_the_diff(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let lines = |first: &str, last: &str| format!("{first}\n{}{last}\n", "same\n".repeat(20));
    repo.commit("file.txt", &lines("a", "z"), "Base");
    repo.write("file.txt", lines("A", "Z"));
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:file.txt").await;
    ui.click(cx, "unstaged:file.txt");
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 1usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("hunk-actions", 1usize), cx));
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait_for(cx, "staged:file.txt").await;
    let staged = repo.git(&["diff", "--cached"]);
    assert!(staged.contains("+Z") && !staged.contains("+A"), "{staged}");
}

#[gpui_kit::test]
async fn modes_switch_in_place_and_are_saved(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    // Everyday words instead of Git jargon, in notices and the journal alike
    ui.act(cx, |_, cx| {
        assert_eq!(
            crate::format::action("commit", cx),
            gitxium_i18n::t!("app.simple.save")
        );
    });
    ui.click(cx, "mode");
    ui.wait_for(cx, "sidebar").await;
    ui.act(cx, |_, cx| {
        assert_eq!(
            crate::format::action("commit", cx),
            gitxium_i18n::action_name("commit")
        );
    });
    ui.wait_for(cx, "unstaged:one.txt").await;
    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        !saved.simple
    })
    .await;
    ui.click(cx, "mode");
    ui.wait_for(cx, "change:one.txt").await;
    ui.wait_gone(cx, "sidebar").await;
}

#[gpui_kit::test]
async fn language_and_theme_change_without_a_restart(cx: &mut TestAppContext) {
    use gpui_kit::component::ActiveTheme as _;
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    for (language, title) in [("zh-Hans", "改动"), ("ja", "変更"), ("en", "Changes")] {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.language = Some(language.into()));
        });
        ui.act(cx, |_, _| {
            assert_eq!(gitxium_i18n::current_language().code(), language);
            assert_eq!(gitxium_i18n::t!("app.nav.changes"), title);
        });
    }
    let light = ui.act(cx, |_, cx| cx.theme().background);
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.appearance = Appearance::Dark);
    });
    let dark = ui.act(cx, |_, cx| cx.theme().background);
    assert!(light.l > 0.8 && dark.l < 0.3, "{light:?} {dark:?}");
    assert_eq!(
        ui.act(cx, |_, cx| settings(cx).dark_theme.clone()),
        themes::DEFAULT_DARK
    );
}

#[gpui_kit::test]
async fn pages_open_from_the_keyboard_and_the_palette(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let latest = repo.git(&["rev-parse", "HEAD"]);
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &latest).await;
    assert_eq!(ui.page(cx), Page::History);
    ui.press(cx, primary!("k"));
    ui.act(cx, |window, cx| window.input("journal", cx));
    ui.wait(cx, |window, cx| {
        window.press("enter", cx);
        window.try_find("journal-view").is_some()
    })
    .await;
    assert_eq!(ui.page(cx), Page::Journal);
}

#[gpui_kit::test]
async fn history_search_filters_and_clears(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let (latest, first) = (
        repo.git(&["rev-parse", "HEAD"]),
        repo.git(&["rev-parse", "HEAD~"]),
    );
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &latest).await;
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("First", cx));
    ui.wait_gone(cx, &latest).await;
    ui.wait_for(cx, &first).await;
    ui.press(cx, "escape");
    ui.wait_for(cx, &latest).await;
}

#[gpui_kit::test]
async fn changes_made_by_an_agent_appear_with_their_actor(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "journal-view").await;
    let agent = repo.repo.clone().with_actor(Actor::Agent);
    let entry = agent.checkpoint("Before the refactoring").unwrap();
    assert_eq!(entry.actor, Actor::Agent);
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, &format!("journal:{}", entry.id)).await;
}

#[gpui_kit::test]
async fn suspicious_content_asks_before_committing(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    repo.write(".env", "PASSWORD=hunter2hunter2\n");
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:.env").await;
    ui.type_message(cx, "Add settings");
    ui.press(cx, primary!("enter"));
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "First");
    ui.click(cx, "ok");
    ui.wait_subject(cx, &repo, "Add settings").await;
}

#[gpui_kit::test]
async fn a_failed_check_stops_the_commit(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    repo.write("one.txt", "2\n");
    repo.repo.stage(&[]).unwrap();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state
            .read(cx)
            .status()
            .is_some_and(|status| status.staged.len() == 1)
    })
    .await;
    ui.type_message(cx, "Unchecked");
    // Makes every diff fail, and with it the check
    repo.git(&["config", "diff.orderFile", "missing-order-file"]);
    ui.press(cx, primary!("enter"));
    ui.wait_for(cx, "close-error").await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "First");
    repo.git(&["config", "--unset", "diff.orderFile"]);
    ui.click(cx, "close-error");
    ui.wait_gone(cx, "close-error").await;
    // The message is still there
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Unchecked").await;
}

#[gpui_kit::test]
async fn tags_are_pushed_without_the_branch(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let published = repo.commit("one.txt", "1\n", "First");
    repo.add_origin();
    repo.repo.create_tag("v1", "HEAD", None).unwrap();
    repo.commit("one.txt", "2\n", "Not published");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    ui.act(cx, |window, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        crate::commands::push_tags(&state, window, cx);
    });
    // The list of what is sent comes first
    ui.wait_for(cx, "ok").await;
    assert!(repo.git(&["ls-remote", "origin", "refs/tags/v1"]).is_empty());
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| {
        !repo.git(&["ls-remote", "origin", "refs/tags/v1"]).is_empty()
    })
    .await;
    assert!(
        repo.git(&["ls-remote", "origin", "refs/heads/main"])
            .starts_with(&published)
    );
}

/// `origin` and `backup`, each one commit ahead of what this repository has seen.
fn repo_with_two_remotes() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    let origin = repo.add_origin();
    let backup = repo.sibling("backup.git");
    let (from, to) = (origin.to_string_lossy(), backup.to_string_lossy());
    repo.git(&["clone", "-q", "--bare", &from, &to]);
    repo.git(&["remote", "add", "backup", &to]);
    repo.git(&["fetch", "-q", "backup"]);
    repo.commit("one.txt", "2\n", "Elsewhere");
    // The remotes fetch the commit themselves: newer git moves the tracking branch even on a push by path
    let local = repo.path().to_string_lossy();
    for remote in [&from, &to] {
        repo.git(&["-C", remote, "fetch", "-q", &local, "main:refs/heads/main"]);
    }
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    repo
}

#[gpui_kit::test]
async fn fetching_one_remote_leaves_the_other_alone(cx: &mut TestAppContext) {
    let repo = repo_with_two_remotes();
    let old = repo.git(&["rev-parse", "HEAD"]);
    let new = repo.git(&["ls-remote", "origin", "refs/heads/main"])[..old.len()].to_owned();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "remote:backup").await;
    ui.act(cx, |window, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        crate::commands::fetch(&state, Some("backup".into()), window, cx);
    });
    ui.wait(cx, |_, _| repo.git(&["rev-parse", "backup/main"]) == new)
        .await;
    assert_eq!(repo.git(&["rev-parse", "origin/main"]), old);
}

#[gpui_kit::test]
async fn one_tag_goes_to_the_chosen_remote_only(cx: &mut TestAppContext) {
    let repo = repo_with_two_remotes();
    repo.repo.create_tag("v1", "HEAD", None).unwrap();
    repo.repo.create_tag("v2", "HEAD", None).unwrap();
    let main = repo.git(&["ls-remote", "backup", "refs/heads/main"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "remote:backup").await;
    let push = |cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            crate::commands::push_tag(&state, "v1".into(), "backup".into(), window, cx);
        });
    };
    push(cx);
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    assert!(repo.git(&["ls-remote", "--tags", "backup"]).is_empty());
    push(cx);
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| {
        !repo.git(&["ls-remote", "--tags", "backup"]).is_empty()
    })
    .await;
    let tags = repo.git(&["ls-remote", "--tags", "backup"]);
    assert!(
        tags.contains("refs/tags/v1") && !tags.contains("refs/tags/v2"),
        "{tags}"
    );
    assert!(repo.git(&["ls-remote", "--tags", "origin"]).is_empty());
    assert_eq!(repo.git(&["ls-remote", "backup", "refs/heads/main"]), main);
}

#[gpui_kit::test]
async fn a_first_push_asks_which_of_several_remotes(cx: &mut TestAppContext) {
    let repo = repo_with_two_remotes();
    repo.git(&["checkout", "-q", "-b", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "remote:backup").await;
    ui.click(cx, "sync");
    ui.wait(cx, |window, _| window.try_find(("choice", 0usize)).is_some())
        .await;
    // Remotes are listed by name
    ui.act(cx, |window, cx| window.click(("choice", 0usize), cx));
    ui.wait_for(cx, "ok").await;
    assert!(repo.git(&["ls-remote", "backup", "refs/heads/topic"]).is_empty());
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| {
        !repo.git(&["ls-remote", "backup", "refs/heads/topic"]).is_empty()
    })
    .await;
    assert!(repo.git(&["ls-remote", "origin", "refs/heads/topic"]).is_empty());
}

#[gpui_kit::test]
async fn a_missing_identity_is_asked_for_and_the_commit_continues(cx: &mut TestAppContext) {
    let repo = changed_repo();
    // Empty values also hide an identity from the global configuration
    repo.git(&["config", "user.name", ""]);
    repo.git(&["config", "user.email", ""]);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Signed work");
    ui.press(cx, primary!("enter"));
    ui.wait_for(cx, "prompt-submit").await;
    assert!(ui.act(cx, |window, _| window.try_find("notice-undo").is_none()));
    ui.act(cx, |window, cx| {
        window.input("Lin Chen", cx);
        window.press("tab", cx);
        window.input("lin@example.com", cx);
        // Everything beyond this project is the user's explicit choice
        assert_eq!(window.find(("prompt-toggle", 0usize)).checked(), Some(false));
        window.click("prompt-submit", cx);
    });
    ui.wait_subject(cx, &repo, "Signed work").await;
    assert_eq!(
        repo.git(&["log", "-1", "--format=%an <%ae>"]),
        "Lin Chen <lin@example.com>"
    );
}

#[gpui_kit::test]
async fn a_conflict_is_resolved_and_the_merge_continues(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "ongoing").await;
    ui.wait_for(cx, "conflict-view").await;
    ui.wait(cx, |window, _| window.try_find(("use-both", 0usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("use-both", 0usize), cx));
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict-view").await;
    assert_eq!(repo.read("note.txt"), "ours\ntheirs\n");
    ui.click(cx, "ongoing-continue");
    ui.wait_gone(cx, "ongoing").await;
    assert_eq!(repo.git(&["log", "-1", "--format=%P"]).split(' ').count(), 2);
}

#[gpui_kit::test]
async fn blame_opens_from_the_diff_and_escape_returns(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.wait_for(cx, "diff-body").await;
    ui.click(cx, "diff-more");
    // Wrap lines, ignore whitespace, blame
    for key in ["down", "down", "down", "enter"] {
        ui.press(cx, key);
    }
    ui.wait_for(cx, "blame").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "blame").await;
    ui.wait_for(cx, "unstaged:one.txt").await;
}

#[gpui_kit::test]
async fn a_branch_is_created_from_the_sidebar(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "section:Branches").await;
    ui.click_in(cx, "section:Branches", "add");
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.input("topic", cx));
    ui.click(cx, "prompt-submit");
    ui.wait(cx, |_, _| !repo.git(&["branch", "--list", "topic"]).is_empty())
        .await;
}

#[gpui_kit::test]
async fn changes_are_stashed_and_undo_brings_them_back(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "stash");
    ui.wait_for(cx, "prompt-submit").await;
    ui.click(cx, "prompt-submit");
    ui.wait_gone(cx, "unstaged:one.txt").await;
    assert_eq!(repo.git(&["stash", "list"]).lines().count(), 1);
    ui.click(cx, "undo");
    ui.wait_for(cx, "unstaged:one.txt").await;
    assert_eq!(repo.git(&["stash", "list"]), "");
}

/// Frame times on a large repository, for example 100,000 commits and a 50,000 line change:
/// `GITXIUM_BENCH_REPO=/path cargo test --release -p gitxium-app -- --ignored --nocapture frame_times`
#[gpui_kit::test]
#[ignore = "needs a prepared repository in GITXIUM_BENCH_REPO"]
async fn frame_times_on_a_large_repository(cx: &mut TestAppContext) {
    let path = PathBuf::from(std::env::var_os("GITXIUM_BENCH_REPO").expect("set GITXIUM_BENCH_REPO"));
    let started = Instant::now();
    let ui = Ui::open(cx, vec![path], |settings| settings.simple = false).await;
    ui.wait_for(cx, "diff-body").await;
    println!("diff shown after {:?}", started.elapsed());
    measure(&ui, cx, "diff scroll", "diff-body");
    ui.press(cx, primary!("2"));
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let history = &state.read(cx).history;
        !history.is_loading() && history.value.is_some()
    })
    .await;
    println!("whole history loaded after {:?}", started.elapsed());
    measure(&ui, cx, "history scroll", "history-list");
}

/// Scrolls through the whole list and reports how long input plus one frame take.
fn measure(ui: &Ui, cx: &mut TestAppContext, name: &str, list: &'static str) {
    let mut times: Vec<Duration> = (0..200)
        .map(|_| {
            ui.act(cx, |window, cx| {
                let started = Instant::now();
                let delta = ScrollDelta::Pixels(point(px(0.), px(-4000.)));
                window.scroll(list, delta, cx);
                started.elapsed()
            })
        })
        .collect();
    times.sort();
    println!(
        "{name}: median {:?}, 99% {:?}, worst {:?}",
        times[100], times[197], times[199]
    );
}
