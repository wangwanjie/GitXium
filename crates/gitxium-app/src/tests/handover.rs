//! Looking at the work of an agent and taking parts of it, through the window.

use gitxium_core::{
    Repository,
    handover::{Check, CheckResult, Content, Decision, Statement},
};

use super::*;
use crate::{
    actions::{perform, registry},
    commands,
};

fn lines(first: &str, last: &str) -> String {
    format!("{first}\n{}{last}\n", "same\n".repeat(20))
}

pub(super) struct Scene {
    pub(super) repo: TestRepo,
    one: Repository,
    two: Repository,
    /// The commits of the first task, oldest first.
    commits: Vec<String>,
}

/// Two agents changed the same file in folders of their own while the person has a draft.
pub(super) fn scene() -> Scene {
    let repo = TestRepo::new();
    repo.commit("shared.txt", &lines("a", "z"), "Base");
    repo.commit("mine.txt", "1\n", "Mine");
    let head = repo.git(&["rev-parse", "HEAD"]);
    let open = |name: &str| {
        let folder = repo.sibling(name);
        repo.repo.add_task_worktree(&folder, name, &head).unwrap();
        Repository::open(folder).unwrap().with_actor(Actor::Agent)
    };
    let (one, two) = (open("one"), open("two"));
    let commits = [("A", "z", "Top"), ("A", "Z", "Bottom")]
        .map(|(first, last, message)| commit(&one, &lines(first, last), message))
        .to_vec();
    commit(&two, &lines("B", "z"), "Other");
    one.hand_over(&Statement {
        title: "Change both ends".into(),
        summary: String::new(),
        checks: vec![Check {
            name: "cargo test".into(),
            result: CheckResult::Passed,
        }],
        unfinished: vec!["docs".into()],
    })
    .unwrap();
    repo.write("mine.txt", "draft\n");
    Scene {
        repo,
        one,
        two,
        commits,
    }
}

fn commit(work: &Repository, text: &str, message: &str) -> String {
    std::fs::write(work.root().join("shared.txt"), text).unwrap();
    work.stage(&["shared.txt".into()]).unwrap();
    work.commit(message, &Default::default()).unwrap()
}

pub(super) async fn show_tasks(ui: &Ui, cx: &mut TestAppContext) {
    ui.act(cx, |window, cx| perform(&registry::HANDOVER, None, window, cx));
    ui.wait_for(cx, "handover-view").await;
}

#[gpui_kit::test]
async fn one_commit_is_taken_and_the_rest_stays(cx: &mut TestAppContext) {
    let scene = scene();
    let repo = &scene.repo;
    let ui = Ui::repo(cx, repo, false).await;
    show_tasks(&ui, cx).await;
    let row = format!("task-commit:{}", scene.commits[0]);
    ui.wait_for(cx, &row).await;
    // The words of the agent are marked as such
    let note = scene.one.own_notes().unwrap().notes.remove(0);
    ui.act(cx, |window, _| {
        let note = window.find(id(format!("task-note:{}", note.id)));
        let label = note.label().unwrap_or_default().to_owned();
        assert!(label.contains("GitXium has not checked this"), "{label}");
        assert!(label.contains("Says it passed: cargo test") && label.contains("Unfinished: docs"));
    });
    ui.click_in(cx, &row, "pick");
    ui.wait_for(cx, "task-take-commits").await;
    ui.click(cx, "task-take-commits");
    ui.wait_for(cx, "replay-apply").await;
    ui.click(cx, "replay-apply");
    ui.wait_subject(cx, repo, "Top").await;
    assert_eq!(repo.read("shared.txt"), lines("A", "z"));
    assert_eq!(repo.git(&["status", "--porcelain"]), " M mine.txt");
    let two = std::fs::read_to_string(scene.two.root().join("shared.txt")).unwrap();
    assert_eq!(two, lines("B", "z"));
    assert_eq!(repo.repo.task("one").unwrap().commit_count, 2);
}

#[gpui_kit::test]
async fn a_conflict_while_taking_a_commit_goes_to_the_conflict_view(cx: &mut TestAppContext) {
    let scene = scene();
    scene.repo.commit("shared.txt", &lines("C", "z"), "Clash");
    let ui = Ui::repo(cx, &scene.repo, false).await;
    show_tasks(&ui, cx).await;
    let row = format!("task-commit:{}", scene.commits[0]);
    ui.wait_for(cx, &row).await;
    ui.click_in(cx, &row, "pick");
    ui.wait_for(cx, "task-take-commits").await;
    ui.click(cx, "task-take-commits");
    ui.wait_for(cx, "replay-apply").await;
    ui.click(cx, "replay-apply");
    ui.wait_for(cx, "ongoing").await;
    assert_eq!(scene.repo.repo.status().unwrap().conflicts.len(), 1);
    assert_eq!(scene.repo.read("mine.txt"), "draft\n");
}

#[gpui_kit::test]
async fn one_block_or_file_is_taken_after_a_question(cx: &mut TestAppContext) {
    let scene = scene();
    let repo = &scene.repo;
    std::fs::write(scene.one.root().join("extra.txt"), "new\n").unwrap();
    let ui = Ui::repo(cx, repo, false).await;
    show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task-file:c:shared.txt").await;
    ui.click(cx, "task-file:c:shared.txt");
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 1usize)).is_some()
    })
    .await;
    let entries = repo.repo.journal(100).unwrap().len();
    for confirm in ["cancel", "ok"] {
        ui.act(cx, |window, cx| window.click(("hunk-actions", 1usize), cx));
        ui.press(cx, "down");
        ui.press(cx, "enter");
        ui.wait_for(cx, confirm).await;
        assert_eq!(repo.repo.journal(100).unwrap().len(), entries);
        ui.click(cx, confirm);
        ui.wait_gone(cx, confirm).await;
    }
    ui.wait(cx, |_, _| repo.read("shared.txt") == lines("a", "Z"))
        .await;
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");

    ui.click(cx, "task-diff-close");
    ui.wait_gone(cx, "task-diff-close").await;
    let extra = "task-file:u:extra.txt";
    ui.wait_for(cx, extra).await;
    ui.click_in(cx, extra, "pick");
    ui.wait(cx, |window, _| {
        window.try_find(("task-take-files", 1usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("task-take-files", 1usize), cx));
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| repo.path().join("extra.txt").exists()).await;
    assert_eq!(repo.read("mine.txt"), "draft\n");
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Mine");
}

#[gpui_kit::test]
async fn one_line_is_taken_from_the_menu_or_the_bar(cx: &mut TestAppContext) {
    let scene = scene();
    let repo = &scene.repo;
    let ui = Ui::repo(cx, repo, false).await;
    show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task-file:c:shared.txt").await;
    ui.click(cx, "task-file:c:shared.txt");
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 1usize)).is_some()
    })
    .await;
    // Without selected lines there is nothing to take
    ui.act(cx, |window, _| assert!(window.try_find("take-lines").is_none()));
    let mut found = None;
    for step in 1..30u8 {
        let y = f32::from(step) * 8.;
        ui.right_click_at(cx, "diff-lines", 200., y);
        let entries = ui.menu(cx);
        assert!(!entries.iter().any(|(label, _)| label.contains("tage")));
        if entries
            .iter()
            .any(|(label, _)| label.starts_with("Take these lines"))
        {
            found = Some(y);
            break;
        }
        ui.close_menu(cx).await;
    }
    let y = found.expect("no changed line found");
    // The first one is the old line, without the new one that replaces it
    ui.choose(cx, "Take these lines");
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "cancel").await;
    assert_eq!(repo.read("shared.txt"), lines("a", "z"));
    // The bar offers the same while the line is selected
    ui.right_click_at(cx, "diff-lines", 200., y);
    ui.close_menu(cx).await;
    ui.click(cx, "take-lines");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    let expected = lines("a", "z")[2..].to_owned();
    ui.wait(cx, |_, _| repo.read("shared.txt") == expected).await;
    assert_eq!(repo.git(&["status", "--porcelain"]), " M mine.txt\n M shared.txt");
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("shared.txt"), lines("a", "z"));
}

#[gpui_kit::test]
async fn parts_that_do_not_fit_are_only_explained(cx: &mut TestAppContext) {
    let scene = scene();
    scene.repo.write("shared.txt", lines("draft", "z"));
    let ui = Ui::repo(cx, &scene.repo, true).await;
    show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task-file:c:shared.txt").await;
    // Everyday mode has no single commits
    ui.act(cx, |window, _| {
        assert!(window.try_find("task-take-commits").is_none());
    });
    let entries = scene.repo.repo.journal(100).unwrap().len();
    ui.click_in(cx, "task-file:c:shared.txt", "pick");
    ui.wait(cx, |window, _| {
        window.try_find(("task-take-files", 0usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("task-take-files", 0usize), cx));
    ui.wait_for(cx, "ok").await;
    ui.act(cx, |window, _| assert!(window.try_find("cancel").is_none()));
    ui.click(cx, "ok");
    ui.wait_gone(cx, "ok").await;
    assert_eq!(scene.repo.read("shared.txt"), lines("draft", "z"));
    assert_eq!(scene.repo.repo.journal(100).unwrap().len(), entries);
}

#[gpui_kit::test]
async fn an_answer_reaches_the_agent_and_removes_nothing(cx: &mut TestAppContext) {
    let scene = scene();
    let ui = Ui::repo(cx, &scene.repo, false).await;
    show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task-decline").await;
    ui.click(cx, "task-decline");
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.input("Not needed", cx));
    ui.click(cx, "prompt-submit");
    ui.wait(cx, |_, _| scene.one.own_notes().unwrap().notes.len() == 2)
        .await;
    let last = scene.one.own_notes().unwrap().notes.pop().unwrap();
    let expected = Content::Reply {
        decision: Some(Decision::Declined),
        text: "Not needed".into(),
    };
    assert_eq!((last.actor, last.body), (Actor::User, expected));
    assert!(scene.one.root().join("shared.txt").exists());
    ui.wait_for(cx, &format!("task-note:{}", last.id)).await;
}

#[gpui_kit::test]
async fn mixed_work_offers_nothing_to_take(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("shared.txt", "1\n", "Base");
    let agent = Repository::open(repo.path()).unwrap().with_actor(Actor::Agent);
    let made = commit(&agent, "2\n", "By the agent");
    repo.write("other.txt", "whose?\n");
    let ui = Ui::repo(cx, &repo, false).await;
    show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task-mixed").await;
    ui.act(cx, |window, _| {
        let row = window.find(id(format!("task-commit:{made}")));
        assert!(
            row.label()
                .is_some_and(|label| label.ends_with("Agent, on record"))
        );
        assert!(window.try_find("task-take-all").is_none());
        assert!(window.try_find("task-file:u:other.txt").is_some());
    });
    // Back to the list of operations
    ui.press(cx, primary!("1"));
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "handover-view").await;
}

#[gpui_kit::test]
async fn a_new_task_starts_at_the_commit_that_was_shown(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let shown = repo.commit("a", "1\n", "Shown");
    let ui = Ui::repo(cx, &repo, false).await;
    show_tasks(&ui, cx).await;
    ui.act(cx, |window, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        commands::new_task(&state, window, cx);
    });
    ui.wait_for(cx, "prompt-submit").await;
    repo.commit("a", "2\n", "Later");
    ui.act(cx, |window, cx| window.input("task/x", cx));
    ui.click(cx, "prompt-submit");
    ui.wait_for(cx, "task:task/x").await;
    assert_eq!(repo.git(&["rev-parse", "task/x"]), shown);
    assert!(repo.sibling("仓库 repo-task-x").join("a").exists());
}

#[gpui_kit::test]
async fn operations_are_filtered_by_who_did_them(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("shared.txt", "1\n", "Base");
    let agent = Repository::open(repo.path()).unwrap().with_actor(Actor::Agent);
    commit(&agent, "2\n", "By the agent");
    repo.repo.create_branch("mine", None, false).unwrap();
    let entries = repo.repo.journal(10).unwrap();
    let row = |ix: usize| format!("journal:{}", entries[ix].id);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, &row(1)).await;
    ui.act(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.update(cx, |workspace, cx| workspace.show_operations_of(Actor::Agent, cx));
    });
    ui.wait_gone(cx, &row(0)).await;
    ui.wait_for(cx, &row(1)).await;
    // The person's own step comes first, so the agent's is not offered for undo out of order
    ui.act(cx, |window, _| {
        assert!(window.try_find("journal-undo").is_none());
    });
    // Find counts the rows that are listed: "mine" is a step of the person
    ui.press(cx, primary!("f"));
    ui.wait_for(cx, "find-count").await;
    for (text, found) in [("agent", "1"), ("mine", "No")] {
        ui.press(cx, primary!("a"));
        ui.act(cx, |window, cx| window.input(text, cx));
        ui.wait(cx, |window, _| {
            let count = window.find("find-count");
            count.label().is_some_and(|label| label.contains(found))
        })
        .await;
    }
}

#[gpui_kit::test]
async fn a_task_is_compared_with_its_base_and_returned_to(cx: &mut TestAppContext) {
    let scene = scene();
    // What the user did meanwhile is no part of the task
    scene.repo.commit("later.txt", "1\n", "Later");
    let ui = Ui::repo(cx, &scene.repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, "history-view").await;
    show_tasks(&ui, cx).await;
    // Not the task that is selected at first
    ui.wait_for(cx, "task:two").await;
    ui.click(cx, "task:two");
    let row = format!("task-commit:{}", scene.repo.git(&["rev-parse", "two"]));
    ui.wait_for(cx, &row).await;
    ui.click(cx, "task-compare");
    ui.wait_for(cx, "compare-swap").await;
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.read(cx).compared_lines(cx) == ["a", "B"]
    })
    .await;
    let (back, forward) = match cfg!(target_os = "macos") {
        true => ("cmd-[", "cmd-]"),
        false => ("alt-left", "alt-right"),
    };
    ui.press(cx, "escape");
    ui.wait_for(cx, &row).await;
    ui.press(cx, back);
    ui.wait_for(cx, "history-view").await;
    ui.press(cx, forward);
    ui.wait_for(cx, &row).await;
}

#[gpui_kit::test]
async fn the_tabs_are_places_to_go_back_to(cx: &mut TestAppContext) {
    let scene = scene();
    let ui = Ui::repo(cx, &scene.repo, false).await;
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "journal-list").await;
    show_tasks(&ui, cx).await;
    ui.press(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-["
        } else {
            "alt-left"
        },
    );
    ui.wait_for(cx, "journal-list").await;
    ui.wait_gone(cx, "handover-view").await;
}

#[gpui_kit::test]
async fn find_searches_an_open_diff_and_otherwise_says_so(cx: &mut TestAppContext) {
    let scene = scene();
    let ui = Ui::repo(cx, &scene.repo, false).await;
    show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task-file:c:shared.txt").await;
    ui.press(cx, primary!("f"));
    ui.wait(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        !window.notifications(cx).is_empty()
    })
    .await;
    ui.act(cx, |window, _| assert!(window.try_find("find-bar").is_none()));
    ui.click(cx, "task-file:c:shared.txt");
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 1usize)).is_some()
    })
    .await;
    ui.press(cx, primary!("f"));
    ui.wait_for(cx, "find-count").await;
    ui.act(cx, |window, cx| window.input("z", cx));
    // Once in the removed line and once in the added one
    ui.wait(cx, |window, _| {
        let count = window.find("find-count");
        count.label().is_some_and(|label| label.contains('2'))
    })
    .await;
}

/// Rewrites when the operations of one folder happened, and when its HEAD moved.
fn age(repo: &TestRepo, work: &Repository) {
    let key = work.worktree_id().unwrap();
    let path = repo.path().join(".git/gitxium/journal.jsonl");
    let mut text = String::new();
    for line in std::fs::read_to_string(&path).unwrap().lines() {
        let mut entry: serde_json::Value = serde_json::from_str(line).unwrap();
        if entry["worktree"] == key.as_str() {
            entry["time"] = 1_000.into();
        }
        text.push_str(&format!("{entry}\n"));
    }
    std::fs::write(&path, text).unwrap();
    let path = work.git_dir().join("logs/HEAD");
    let mut text = String::new();
    for line in std::fs::read_to_string(&path).unwrap().lines() {
        let (who, rest) = line.split_once("> ").unwrap();
        let (_, rest) = rest.split_once(' ').unwrap();
        text.push_str(&format!("{who}> 1000 {rest}\n"));
    }
    std::fs::write(&path, text).unwrap();
}

#[gpui_kit::test]
async fn tasks_are_filtered_by_their_latest_activity(cx: &mut TestAppContext) {
    let scene = scene();
    age(&scene.repo, &scene.two);
    let ui = Ui::repo(cx, &scene.repo, false).await;
    show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task:two").await;
    ui.click(cx, "task:two");
    ui.choose_in(cx, "tasks-period", "Last 7 days").await;
    ui.wait_gone(cx, "task:two").await;
    // The details follow to a task that is listed, and the rest is not kept secret
    ui.wait_for(cx, &format!("task-commit:{}", scene.commits[0]))
        .await;
    ui.wait_for(cx, "tasks-older").await;
    ui.choose_in(cx, "tasks-period", "Any time").await;
    ui.wait_for(cx, "task:two").await;
    ui.act(cx, |window, _| assert!(window.try_find("tasks-older").is_none()));
}

#[gpui_kit::test]
async fn operations_are_filtered_by_time_and_name_their_plan(cx: &mut TestAppContext) {
    use gitxium_core::fingerprint::Execution;
    let repo = TestRepo::new();
    repo.commit("shared.txt", "1\n", "Base");
    repo.repo.create_branch("old", None, false).unwrap();
    age(&repo, &repo.repo);
    let agent = Repository::open(repo.path()).unwrap().with_actor(Actor::Agent);
    let execution = Execution::new(None).from_call(Some("gxp1.123.abc".into()), Some("task-7".into()));
    let agent = agent.with_execution(std::sync::Arc::new(execution));
    agent.create_branch("new", None, false).unwrap();
    let entries = repo.repo.journal(10).unwrap();
    let row = |ix: usize| format!("journal:{}", entries[ix].id);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, &row(1)).await;
    let planned = format!("planned:{}", entries[0].id);
    ui.act(cx, |window, _| {
        let label = window.find(id(planned)).label().unwrap_or_default().to_owned();
        assert!(
            label.contains("As previewed") && label.contains("gxp1.123.abc") && label.contains("task-7"),
            "{label}"
        );
        let other = id(format!("planned:{}", entries[1].id));
        assert!(window.try_find(other).is_none());
    });
    ui.choose_in(cx, "journal-period", "Last 24 hours").await;
    ui.wait_gone(cx, &row(1)).await;
    ui.wait_for(cx, &row(0)).await;
    ui.choose_in(cx, "journal-period", "Any time").await;
    ui.wait_for(cx, &row(1)).await;
}
