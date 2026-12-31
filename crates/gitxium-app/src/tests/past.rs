//! Which commits are listed, how the list looks, and the pages about lines, reflogs and archives.

use gpui_kit::test::TestQueryExt as _;

use super::{preview::label, *};
use crate::{
    actions::registry,
    state::{ScopeRefs, history_layout::Column},
    views::simple::timeline::TimelineView,
};

impl Ui {
    pub(super) async fn history(&self, cx: &mut TestAppContext, first: &str) {
        self.press(cx, primary!("2"));
        self.wait_for(cx, first).await;
    }

    pub(super) fn type_search(&self, cx: &mut TestAppContext, text: &str) {
        self.act(cx, |window, cx| {
            window.click("history-search", cx);
            window.press(primary!("a"), cx);
            window.press("backspace", cx);
            window.input(text, cx);
        });
    }

    async fn search_says(&self, cx: &mut TestAppContext, text: &str) {
        self.wait(cx, |window, _| label(window, "search-status") == text)
            .await;
    }

    async fn page_title(&self, cx: &mut TestAppContext, title: &str) {
        self.wait(cx, |window, _| label(window, "file-page-title") == title)
            .await;
    }

    fn scope(&self, cx: &mut TestAppContext) -> ScopeRefs {
        self.act(cx, |_, cx| {
            let state = self.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            state.read(cx).scope().refs.clone()
        })
    }

    pub(super) fn bounds(&self, cx: &mut TestAppContext, name: &str) -> gpui_kit::Bounds<gpui_kit::Pixels> {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.find(name).bounds())
    }
}

/// `main` with two commits, and `topic` and the tag `old` with one each that `main` lacks.
fn branched() -> (TestRepo, [String; 4]) {
    let repo = TestRepo::new();
    let base = repo.commit("a.rs", "fn one() {\n    1\n}\n", "Base");
    repo.git(&["checkout", "-qb", "topic"]);
    let topic = repo.commit("topic", "t\n", "On topic");
    repo.git(&["checkout", "-q", "--detach", "main"]);
    let tagged = repo.commit("tagged", "x\n", "Tagged only");
    repo.git(&["tag", "old"]);
    repo.git(&["checkout", "-q", "main"]);
    let main = repo.commit("a.rs", "fn one() {\n    2\n}\n", "On main");
    (repo, [base, topic, tagged, main])
}

#[gpui_kit::test]
async fn branches_are_chosen_and_the_others_stand_back(cx: &mut TestAppContext) {
    let (repo, [base, topic, tagged, main]) = branched();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &topic).await;
    ui.wait_for(cx, &tagged).await;
    let outside = "not in the current branch";
    assert!(ui.act(cx, |window, _| label(window, &topic).ends_with(outside)));
    assert!(!ui.act(cx, |window, _| label(window, &base).ends_with(outside)));

    ui.click(cx, "scope-current");
    ui.wait_gone(cx, &topic).await;
    ui.wait_for(cx, &main).await;
    assert_eq!(ui.scope(cx), ScopeRefs::Current);

    // A commit that is not listed brings back the branches it is on
    ui.act(cx, |window, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().clone();
        workspace.update(cx, |workspace, cx| workspace.reveal(&topic, window, cx));
    });
    ui.wait_for(cx, &topic).await;
    assert_eq!(ui.scope(cx), ScopeRefs::All);

    ui.choose_in(cx, "history-scope", "Choose branches and tags…")
        .await;
    ui.wait_for(cx, "scope:refs/tags/old").await;
    ui.click_in(cx, "scope:refs/tags/old", "tick");
    ui.act(cx, |window, cx| {
        window.click("scope-filter", cx);
        window.input("TOP", cx);
    });
    ui.wait_gone(cx, "scope:refs/heads/main").await;
    ui.click_in(cx, "scope:refs/heads/topic", "tick");
    ui.wait_visible(cx, "scope-apply").await;
    ui.click(cx, "scope-apply");
    ui.wait_gone(cx, &main).await;
    for commit in [&topic, &tagged, &base] {
        ui.wait_for(cx, commit).await;
    }
    let chosen = vec!["refs/heads/topic".to_owned(), "refs/tags/old".to_owned()];
    assert_eq!(ui.scope(cx), ScopeRefs::Chosen(chosen));

    // What is left of the choice stays; without anything left, everything is listed
    repo.git(&["tag", "-d", "old"]);
    ui.press(cx, primary!("r"));
    ui.wait_gone(cx, &tagged).await;
    ui.wait_for(cx, &topic).await;
    repo.git(&["branch", "-qD", "topic"]);
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, &main).await;

    // Simple mode knows nothing of this and lists everything
    ui.perform(cx, &registry::CURRENT_BRANCH);
    ui.click(cx, "mode");
    ui.wait_gone(cx, "sidebar").await;
}

#[gpui_kit::test]
async fn conditions_can_be_typed_kept_and_copied(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let one = repo.commit("a", "call(1)\n", "First words");
    repo.write("b", "call(2)\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Second", "--author=Bob <bob@example.com>"]);
    let two = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &two).await;

    // What the list knows is answered while typing
    ui.type_search(cx, "author:me \"first words\"");
    ui.search_says(cx, "Found: 1").await;
    ui.wait_gone(cx, &two).await;
    ui.type_search(cx, "after:tomorrow-ish");
    ui.search_says(cx, "“tomorrow-ish” is not a date. Write it like 2026-12-24.")
        .await;
    // What Git has to look up waits for Enter
    ui.type_search(cx, "path:b");
    ui.search_says(cx, "Press Enter to search files, branches and changes")
        .await;
    ui.press(cx, "enter");
    ui.search_says(cx, "Found: 1").await;
    ui.wait_for(cx, &two).await;
    ui.wait_gone(cx, &one).await;
    ui.type_search(cx, r"regex:call\([12]\) author:me");
    ui.press(cx, "enter");
    ui.wait_for(cx, &one).await;
    ui.wait_gone(cx, &two).await;

    ui.forget_copy(cx);
    ui.perform(cx, &registry::COPY_SEARCH);
    ui.wait(cx, |_, cx| {
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        copied.starts_with("git log ")
            && copied.contains(r"'-Gcall\([12]\)'")
            && copied.contains("--author=test@")
    })
    .await;

    // Kept with its text, and found again from the palette
    ui.choose_in(cx, "filter", "Save filter").await;
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.input("My calls", cx));
    ui.click(cx, "prompt-submit");
    ui.wait_gone(cx, "prompt-submit").await;
    ui.type_search(cx, "second");
    ui.wait_for(cx, &two).await;
    ui.press(cx, primary!("1"));
    ui.palette(cx, "my calls");
    ui.wait(cx, |window, _| {
        let row = window.try_find(gpui_kit::component::IndexPath::new(0).section(0));
        row.is_some_and(|row| row.label().is_some_and(|label| label.starts_with("My calls")))
    })
    .await;
    ui.press(cx, "enter");
    ui.wait_for(cx, "history-view").await;
    ui.wait_for(cx, &one).await;
    ui.search_says(cx, "Found: 1").await;
    ui.wait_gone(cx, &two).await;
}

#[gpui_kit::test]
async fn columns_rows_and_details_are_arranged_and_stored(cx: &mut TestAppContext) {
    let (repo, [base, _, _, main]) = branched();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &main).await;
    let before = ui.bounds(cx, "column:author");
    let row = ui.bounds(cx, &main).size.height;
    ui.act(cx, |window, cx| {
        use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
        let start = window.find("column-edge:author").bounds().center();
        let at = |x: f32| point(start.x + px(x), start.y);
        let mut send = |event: PlatformInput| {
            window.dispatch_event(event, cx);
            window.render_frame(cx);
        };
        send(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: start,
            modifiers: Modifiers::none(),
            click_count: 1,
            ..MouseDownEvent::default()
        }));
        for x in [-10., -30., -60.] {
            send(PlatformInput::MouseMove(MouseMoveEvent {
                position: at(x),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::none(),
            }));
        }
        send(PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at(-60.),
            modifiers: Modifiers::none(),
            click_count: 1,
        }));
    });
    let after = ui.bounds(cx, "column:author");
    assert!(
        after.size.width > before.size.width + px(50.),
        "{before:?} {after:?}"
    );
    assert_eq!(after.right(), before.right());

    // A header dropped on another one takes its place
    ui.act(cx, |window, cx| {
        window.drag_to("column:date", "column:subject", cx)
    });
    assert!(ui.bounds(cx, "column:date").left() < ui.bounds(cx, "column:subject").left());
    ui.choose_in(cx, "history-layout", "ID").await;
    ui.wait_for(cx, "column:id").await;
    ui.choose_in(cx, "history-layout", "Compact").await;
    assert!(ui.bounds(cx, &main).size.height < row);

    let detail = ui.bounds(cx, "commit-files-list");
    ui.choose_in(cx, "history-layout", "On the right").await;
    ui.wait_for(cx, "commit-files-list").await;
    assert!(ui.bounds(cx, "commit-files-list").left() > detail.left());
    ui.choose_in(cx, "history-layout", "Hidden").await;
    ui.wait_gone(cx, "commit-files-list").await;
    // Files still open from the keyboard
    ui.click(cx, &base);
    ui.press(cx, "enter");
    ui.wait_for(cx, "diff-body").await;
    ui.press(cx, "escape");
    ui.perform(cx, &registry::DETAIL_PLACE);
    ui.wait_for(cx, "commit-files-list").await;

    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let columns: Vec<Column> = saved.history.shown().iter().map(|column| column.column).collect();
        saved.history.compact
            && columns
                == [
                    Column::Graph,
                    Column::Date,
                    Column::Subject,
                    Column::Author,
                    Column::Id,
                ]
    })
    .await;
}

#[gpui_kit::test]
async fn uncommitted_changes_come_first_and_lead_to_their_page(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let latest = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &latest).await;
    ui.wait_for(cx, "uncommitted").await;
    assert_eq!(
        ui.act(cx, |window, _| label(window, "uncommitted")),
        "Uncommitted changes (3)"
    );
    ui.click(cx, &latest);
    ui.press(cx, "up");
    let selected = |ui: &Ui, cx: &mut TestAppContext, row: &str| {
        let row = id(row.to_owned());
        ui.act(cx, |window, _| window.find(row).selected()) == Some(true)
    };
    assert!(selected(&ui, cx, "uncommitted") && !selected(&ui, cx, &latest));
    ui.press(cx, "down");
    assert!(selected(&ui, cx, &latest) && !selected(&ui, cx, "uncommitted"));
    ui.press(cx, "up");
    ui.press(cx, "enter");
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.press(cx, primary!("2"));
    // A search is about commits, and so is a clean folder
    ui.type_search(cx, "second");
    ui.wait_gone(cx, "uncommitted").await;
    ui.type_search(cx, "");
    ui.wait_for(cx, "uncommitted").await;
    ui.click(cx, "uncommitted");
    assert_eq!(ui.page(cx), Page::Changes);
    repo.git(&["stash", "-qu"]);
    ui.press(cx, primary!("2"));
    ui.press(cx, primary!("r"));
    ui.wait_gone(cx, "uncommitted").await;
}

#[gpui_kit::test]
async fn a_commit_tells_which_branches_and_tags_contain_it(cx: &mut TestAppContext) {
    let (repo, [base, topic, ..]) = branched();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &base).await;
    for (commit, answer) in [
        (&base, "In 3 branches and tags main topic old"),
        (&topic, "In 1 branches and tags topic"),
    ] {
        ui.click(cx, commit);
        // The answer for another commit must not stay
        ui.wait_for(cx, "containing").await;
        ui.click(cx, "containing");
        ui.wait(cx, |window, _| {
            let mut words: Vec<_> = label(window, "containing-refs")
                .split(' ')
                .map(str::to_owned)
                .collect();
            let mut wanted: Vec<_> = answer.split(' ').map(str::to_owned).collect();
            words.sort();
            wanted.sort();
            words == wanted
        })
        .await;
    }
}

#[gpui_kit::test]
async fn lines_are_followed_from_the_browser_and_a_file_history(cx: &mut TestAppContext) {
    let (repo, [base, _, _, main]) = branched();
    repo.commit("a.rs", "// head\nfn one() {\n    2\n}\n", "Above");
    let latest = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &latest).await;
    ui.menu_on(cx, &latest, "Browse files").await;
    ui.wait_for(cx, "browse:a.rs").await;
    ui.click(cx, "browse:a.rs");
    ui.wait(cx, |window, _| {
        window.try_find(("content-line", 2usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| {
        window.click(("content-line", 1usize), cx);
        let shift = gpui_kit::Modifiers::shift();
        window.click_with_modifiers(("content-line", 2usize), shift, cx);
    });
    ui.click(cx, "browse-lines");
    ui.page_title(cx, "History of lines 2–3 in a.rs").await;
    ui.wait(cx, |window, _| {
        label(window, "line-history-count") == "Changed in 2 commits"
    })
    .await;
    let rows = [format!("line:{main}"), format!("line:{base}")];
    for row in &rows {
        ui.wait_for(cx, row).await;
    }
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait_for(cx, "history-list").await;
    ui.wait_for(cx, &base).await;

    // The same for a function, with what was typed kept while it is wrong
    ui.wait(cx, |window, _| {
        window.try_find(("commit-file-row", 0usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| {
        window.right_click(("commit-file-row", 0usize), cx)
    });
    ui.choose_entry(cx, "File history").await;
    ui.page_title(cx, "History of a.rs").await;
    ui.click(cx, "line-history");
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.input("9-2", cx));
    ui.click(cx, "prompt-submit");
    ui.wait(cx, |window, _| {
        !window.find_all_by_label("Lines").is_empty() && window.try_find("prompt-submit").is_some()
    })
    .await;
    ui.act(cx, |window, cx| {
        window.click(("prompt-field", 0usize), cx);
        window.press(primary!("a"), cx);
        window.press("backspace", cx);
        window.click(("prompt-field", 1usize), cx);
        window.input("one", cx);
    });
    ui.click(cx, "prompt-submit");
    ui.page_title(cx, "History of one in a.rs").await;
    ui.wait(cx, |window, _| {
        label(window, "line-history-count") == "Changed in 2 commits"
    })
    .await;
}

#[gpui_kit::test]
async fn the_reflog_shows_lost_commits_and_starts_branches_there(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let one = repo.commit("a", "1\n", "One");
    let lost = repo.commit("a", "2\n", "Lost");
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    repo.git(&["branch", "other"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &one).await;
    ui.perform(cx, &registry::REFLOG);
    ui.page_title(cx, "Reference log of HEAD").await;
    ui.wait_for(cx, "reflog:1").await;
    assert_eq!(
        ui.act(cx, |window, _| label(window, "reflog:1")),
        "HEAD@{1} commit: Lost Lost"
    );
    ui.click_in(cx, "reflog:1", "reflog-branch");
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| {
        window.input("found", cx);
        window.click(("prompt-toggle", 0usize), cx);
    });
    ui.click(cx, "prompt-submit");
    ui.wait(cx, |_, _| {
        repo.git(&["for-each-ref", "--format=%(objectname)", "refs/heads/found"]) == lost
    })
    .await;
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");

    ui.click(cx, "reflog-ref");
    ui.wait_for(cx, "popup-menu").await;
    ui.act(cx, |window, cx| {
        let item = window
            .within("popup-menu")
            .find_all_by_label("other")
            .pop()
            .unwrap();
        let item = item.path().last().unwrap().clone();
        window.within("popup-menu").click(item, cx);
    });
    ui.page_title(cx, "Reference log of other").await;
    ui.wait_gone(cx, "reflog:1").await;
    ui.wait_for(cx, "reflog:0").await;
    ui.click(cx, "reflog:0");
    ui.press(cx, "enter");
    ui.wait_for(cx, "history-list").await;
    ui.press(cx, "escape");
    ui.perform(cx, &registry::GO_BACK);
    ui.page_title(cx, "Reference log of other").await;
}

#[gpui_kit::test]
async fn new_entries_do_not_move_the_selection_of_the_reflog(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "One");
    repo.commit("a", "2\n", "Two");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::REFLOG);
    ui.wait_for(cx, "reflog:1").await;
    let selected = |window: &mut Window, row: &'static str, text: &str| {
        let row = window.try_find(row);
        row.is_some_and(|row| {
            row.selected() == Some(true) && row.label().is_some_and(|label| label.ends_with(text))
        })
    };
    ui.wait(cx, |window, _| selected(window, "reflog:0", "Two")).await;
    repo.commit("a", "3\n", "Three");
    ui.perform(cx, &registry::REFRESH);
    ui.wait(cx, |window, _| selected(window, "reflog:1", "Two")).await;
    // Without the entry nothing is selected, and the keys begin at the top
    repo.git(&["reflog", "delete", "HEAD@{1}"]);
    repo.commit("a", "4\n", "Four");
    ui.perform(cx, &registry::REFRESH);
    ui.wait(cx, |window, _| {
        (window.try_find("reflog:0")).is_some_and(|row| row.label().is_some_and(|l| l.ends_with("Four")))
            && ["reflog:0", "reflog:1", "reflog:2"]
                .iter()
                .all(|row| window.find(*row).selected() != Some(true))
    })
    .await;
    ui.click(cx, "reflog:2");
    ui.wait(cx, |window, _| selected(window, "reflog:2", "One")).await;
}

#[gpui_kit::test]
async fn a_version_is_saved_as_an_archive(cx: &mut TestAppContext) {
    let (repo, [base, ..]) = branched();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &base).await;
    let folder = tempfile::tempdir().unwrap();
    for (choice, name, saved) in [(0usize, "one.zip", "one.zip"), (2, "two", "two.tar")] {
        ui.click(cx, &base);
        ui.perform(cx, &registry::ARCHIVE_COMMIT);
        ui.wait(cx, |window, _| window.try_find(("choice", choice)).is_some())
            .await;
        ui.act(cx, |window, cx| window.click(("choice", choice), cx));
        ui.wait_gone(cx, "choice-cancel").await;
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        let target = folder.path().join(name);
        cx.simulate_new_path_selection(|_| Some(target));
        let saved = folder.path().join(saved);
        ui.wait(cx, |_, _| saved.exists()).await;
        assert!(std::fs::metadata(&saved).unwrap().len() > 0);
    }
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// Each pass goes through the whole history, so a long one must not start another for every batch that arrives.
#[gpui_kit::test]
async fn a_growing_timeline_is_put_together_one_pass_at_a_time(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let versions = repo.git(&["rev-list", "--count", "HEAD"]).parse().unwrap();
    let ui = Ui::repo(cx, &repo, true).await;
    let timeline = ui.act(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        cx.new(|cx| TimelineView::new(state, cx))
    });
    ui.wait(cx, |_, cx| timeline.read(cx).is_settled(versions)).await;
    assert!(ui.act(cx, |_, cx| timeline.update(cx, |timeline, cx| timeline.crowd(cx))));
    ui.wait(cx, |_, cx| timeline.read(cx).is_settled(versions)).await;
}

/// A program that notes what it is asked to open.
#[cfg(unix)]
fn noting(folder: &std::path::Path) -> (gitxium_core::tools::Tool, PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;
    let (script, out) = (folder.join("editor"), folder.join("out"));
    let text = format!(
        "#!/bin/sh\nprintf '%s' \"$1\" > '{0}.new'\nmv '{0}.new' '{0}'\n",
        out.display()
    );
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tool = gitxium_core::tools::Tool {
        name: "Mine".into(),
        program: script.display().to_string(),
        args: vec!["{path}".into()],
    };
    (tool, out)
}

#[cfg(unix)]
#[gpui_kit::test]
async fn an_old_version_opens_from_the_history_of_a_file(cx: &mut TestAppContext) {
    let text = "first\nsecond\nthird\nfourth\n";
    let repo = TestRepo::new();
    let written = repo.commit("old.txt", text, "Write");
    repo.git(&["mv", "old.txt", "new.txt"]);
    repo.git(&["commit", "-qm", "Rename"]);
    repo.commit("new.txt", &format!("{text}fifth\n"), "Change");
    repo.write("new.txt", "not saved\n");
    let folder = tempfile::tempdir().unwrap();
    let (editor, out) = noting(folder.path());
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.desktop.tools.editor = Some(editor);
    })
    .await;
    ui.wait_for(cx, "unstaged:new.txt").await;
    ui.click(cx, "unstaged:new.txt");
    ui.perform(cx, &registry::FILE_HISTORY);
    ui.wait_for(cx, &written).await;
    // The first entry of the menu
    ui.right_click_at(cx, &written, 200., 8.);
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait(cx, |_, _| out.exists()).await;
    let copy = PathBuf::from(std::fs::read_to_string(&out).unwrap());
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), text);
    let name = copy.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name, format!("old ({}).txt", &written[..7]));
    assert_eq!(repo.read("new.txt"), "not saved\n");
}

#[cfg(unix)]
#[gpui_kit::test]
async fn a_double_click_opens_a_file_as_the_settings_say(cx: &mut TestAppContext) {
    use crate::desktop::OpenFiles;
    let repo = TestRepo::new();
    repo.commit("docs/a.txt", "one\n", "Write");
    repo.commit("gone.txt", "one\n", "Another");
    repo.write("docs/a.txt", "two\n");
    repo.write("run.command", "#!/bin/sh\n");
    std::fs::remove_file(repo.path().join("gone.txt")).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let (editor, out) = noting(folder.path());
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.desktop.tools.editor = Some(editor);
    })
    .await;
    let double_click = |cx: &mut TestAppContext, name: &str| {
        let name = id(name.to_owned());
        ui.act(cx, |window, cx| window.double_click(name, cx));
    };
    let noted = || std::fs::read_to_string(&out).unwrap_or_default();
    let path = |name: &str| repo.path().join(name);
    ui.wait_for(cx, "unstaged:docs/a.txt").await;
    ui.click(cx, "unstaged:docs/a.txt");
    cx.run_until_parked();
    assert_eq!(cx.opened_path(), None, "one click only shows the changes");
    double_click(cx, "unstaged:docs/a.txt");
    // Only the test context knows what the system was asked to open, so this cannot wait for the window
    let started = std::time::Instant::now();
    while cx.opened_path().is_none() && started.elapsed() < std::time::Duration::from_secs(20) {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(cx.opened_path(), Some(path("docs/a.txt")));
    // The system would run a script
    double_click(cx, "unstaged:run.command");
    ui.wait(cx, |_, _| noted() == path("run.command").display().to_string())
        .await;
    assert_eq!(cx.opened_path(), Some(path("docs/a.txt")));
    // Nothing is left to open
    double_click(cx, "unstaged:gone.txt");
    ui.wait(cx, |_, cx| cx.has_global::<crate::actions::LastRefusal>())
        .await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.open_files = OpenFiles::Editor);
    });
    double_click(cx, "unstaged:docs/a.txt");
    ui.wait(cx, |_, _| noted() == path("docs/a.txt").display().to_string())
        .await;
    // The simple mode has a list of its own
    std::fs::remove_file(&out).unwrap();
    ui.act(cx, |_, cx| update_settings(cx, |settings| settings.simple = true));
    ui.wait_for(cx, "change:docs/a.txt").await;
    double_click(cx, "change:docs/a.txt");
    ui.wait(cx, |_, _| noted() == path("docs/a.txt").display().to_string())
        .await;
}
