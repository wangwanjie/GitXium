//! Taking work over from a task on the command line, always previewed first and never more than was asked for.

use std::path::{Path, PathBuf};

use gitxium_core::{Repository, model::Actor, testing::TestRepo};
use serde_json::Value;

use super::common::{fails, ok, run};

fn lines(first: &str, last: &str) -> String {
    format!("{first}\n{}{last}\n", "same\n".repeat(20))
}

fn write(work: &Repository, path: &str, text: &str) {
    std::fs::write(work.root().join(path), text).unwrap();
}

fn commit(work: &Repository, path: &str, text: &str, message: &str) -> String {
    write(work, path, text);
    work.stage(&[path.into()]).unwrap();
    work.commit(message, &Default::default()).unwrap()
}

/// A person with a draft, and an agent with two commits and an uncommitted file in a folder of its own.
fn scene() -> (TestRepo, Repository, [String; 2]) {
    let t = TestRepo::new();
    t.commit("shared", &lines("a", "z"), "Base");
    t.commit("mine", "1\n", "Mine");
    let folder: PathBuf = t.sibling("task");
    let head = t.git(&["rev-parse", "HEAD"]);
    t.repo.add_task_worktree(&folder, "task", &head).unwrap();
    let work = Repository::open(folder).unwrap().with_actor(Actor::Agent);
    let first = commit(&work, "shared", &lines("A", "z"), "Top");
    let second = commit(&work, "shared", &lines("A", "Z"), "Bottom");
    write(&work, "loose", "new\nmore\n");
    t.write("mine", "draft\n");
    (t, work, [first, second])
}

/// Adds the global options after the command.
fn with<'a>(args: &[&'a str], more: &[&'a str]) -> Vec<&'a str> {
    args.iter().chain(more).copied().collect()
}

fn preview(dir: &Path, args: &[&str]) -> (String, Value) {
    let data = ok(dir, &with(args, &["--dry-run"]));
    (
        data["plan_id"].as_str().unwrap().to_owned(),
        data["preview"].clone(),
    )
}

fn untouched(t: &TestRepo) -> (String, String, String, usize) {
    (
        t.git(&["for-each-ref", "--exclude=refs/gitxium"]),
        t.git(&["status", "--porcelain"]),
        t.git(&["diff"]),
        t.repo.journal(100).unwrap().len(),
    )
}

#[test]
fn a_whole_task_is_previewed_and_taken() {
    let (t, work, _) = scene();
    let args = ["handover", "accept", "task"];
    let before = untouched(&t);
    let (plan, shown) = preview(t.path(), &args);
    assert_eq!(untouched(&t), before);
    assert_eq!(shown["commits"].as_array().unwrap().len(), 2);
    assert_eq!(shown["files"][0]["path"], "shared");
    let notes = shown["notes"].to_string();
    assert!(notes.contains("1 file(s) with uncommitted changes"), "{notes}");

    let done = ok(t.path(), &with(&args, &["--plan", &plan]));
    assert_eq!(
        (&done["action"], &done["undoable"]),
        (&"merge".into(), &true.into())
    );
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "Bottom");
    // The draft stays, and so does the task with what was not committed
    assert_eq!(t.git(&["status", "--porcelain"]), " M mine");
    assert_eq!(work.status().unwrap().unstaged.len(), 1);
    let entry = &t.repo.journal(1).unwrap()[0];
    assert_eq!(
        (entry.actor, entry.plan_id.as_deref()),
        (Actor::Cli, Some(&*plan))
    );
    // Taking it is not an answer in the name of the person
    let task = ok(t.path(), &["handover", "show", "task"]);
    assert_eq!(task["reply"], Value::Null);
    ok(t.path(), &["undo"]);
    assert_eq!(t.git(&["log", "-1", "--format=%s"]), "Mine");
    assert_eq!(t.read("mine"), "draft\n");
}

#[test]
fn a_plan_does_not_outlive_the_task_it_was_made_for() {
    let (t, work, [first, _]) = scene();
    let whole = ["handover", "accept", "task"];
    let one = ["handover", "accept", "task", "--commit", &first];
    let file = ["handover", "accept", "task", "--file", "shared"];
    let loose = ["handover", "accept", "task", "--uncommitted", "--file", "loose"];
    let plans: Vec<String> = [&whole[..], &one, &file, &loose]
        .iter()
        .map(|args| preview(t.path(), args).0)
        .collect();
    // The agent goes on
    commit(&work, "shared", &lines("A", "ZZ"), "Later");
    write(&work, "loose", "other\n");
    let before = untouched(&t);
    for (args, plan) in [(&whole[..], &plans[0]), (&file, &plans[2]), (&loose, &plans[3])] {
        fails(t.path(), &with(args, &["--plan", plan]), "stale_plan", 21);
    }
    assert_eq!(untouched(&t), before);
    // A single commit is what it was
    ok(t.path(), &with(&one, &["--plan", &plans[1]]));
    assert_eq!(t.read("shared"), lines("A", "z"));
    // Other arguments are another call
    fails(
        t.path(),
        &with(&whole, &["--plan", &plans[1]]),
        "invalid_argument",
        2,
    );

    // The person changes the file a plan is about
    let (plan, _) = preview(t.path(), &loose);
    t.write("loose", "mine\n");
    fails(t.path(), &with(&loose, &["--plan", &plan]), "stale_plan", 21);
    assert_eq!(t.read("loose"), "mine\n");
}

#[test]
fn commits_come_in_their_order_and_only_from_the_task() {
    let (t, _, [first, second]) = scene();
    let args = [
        "handover", "accept", "task", "--commit", &second, "--commit", &first,
    ];
    let (plan, shown) = preview(t.path(), &args);
    let subjects: Vec<_> = shown["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["subject"].as_str().unwrap())
        .collect();
    assert_eq!(subjects, ["Top", "Bottom"]);
    let base = t.git(&["rev-parse", "HEAD~"]);
    fails(
        t.path(),
        &["handover", "accept", "task", "--commit", &base],
        "not_found",
        4,
    );
    ok(t.path(), &with(&args, &["--plan", &plan]));
    assert_eq!(t.git(&["log", "-3", "--format=%s"]), "Bottom\nTop\nMine");
    assert_eq!(t.git(&["status", "--porcelain"]), " M mine");
}

#[test]
fn blocks_and_lines_are_chosen_from_a_listing() {
    let (t, work, _) = scene();
    let shown = ok(t.path(), &["handover", "blocks", "task", "shared"]);
    assert_eq!(shown["total_blocks"], 2);
    let version = shown["version"].as_str().unwrap();
    let changed: Vec<u64> = shown["blocks"][1]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|line| line["sign"] != " ")
        .map(|line| line["line"].as_u64().unwrap())
        .collect();
    let part = [
        "handover",
        "accept",
        "task",
        "--part-of",
        "shared",
        "--version",
        version,
    ];

    let block = with(&part, &["--blocks", "1"]);
    let (plan, preview_of) = preview(t.path(), &block);
    assert_eq!(preview_of["taken"][0]["path"], "shared");
    ok(t.path(), &with(&block, &["--plan", &plan]));
    assert_eq!(t.read("shared"), lines("a", "Z"));
    assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "");
    ok(t.path(), &["undo"]);

    // Only the new line, next to the old one
    let chosen = format!("1:{}", changed[1]);
    ok(t.path(), &with(&part, &["--lines", &chosen]));
    assert_eq!(t.read("shared"), format!("{}Z\n", lines("a", "z")));
    ok(t.path(), &["undo"]);

    let before = untouched(&t);
    for wrong in [
        &["--blocks", "2"][..],
        &["--lines", "1:0"],
        &["--lines", "0:99"],
        &[],
    ] {
        fails(t.path(), &with(&part, wrong), "invalid_argument", 2);
    }
    fails(
        t.path(),
        &[
            "handover",
            "accept",
            "task",
            "--file",
            "shared",
            "--version",
            version,
        ],
        "invalid_argument",
        2,
    );
    assert_eq!(untouched(&t), before);
    commit(&work, "shared", &lines("AA", "Z"), "Later");
    fails(t.path(), &block, "stale_plan", 21);
    assert_eq!(t.read("shared"), lines("a", "z"));

    // The same for work that is not committed
    let shown = ok(
        t.path(),
        &["handover", "blocks", "task", "loose", "--uncommitted"],
    );
    let version = shown["version"].as_str().unwrap();
    let args = [
        "handover",
        "accept",
        "task",
        "--uncommitted",
        "--part-of",
        "loose",
    ];
    ok(t.path(), &with(&args, &["--version", version, "--lines", "0:1"]));
    assert_eq!(t.read("loose"), "more\n");
    let text = run(
        t.path(),
        &["handover", "blocks", "task", "loose", "--uncommitted"],
    );
    assert!(String::from_utf8_lossy(&text.stdout).contains("0:1    +more"));
}

#[test]
fn what_does_not_fit_is_explained_and_changes_nothing() {
    let (t, _, [first, _]) = scene();
    t.write("shared", lines("draft", "z"));
    let before = untouched(&t);
    let file = ["handover", "accept", "task", "--file", "shared"];
    for args in [with(&file, &["--dry-run"]), file.to_vec()] {
        fails(t.path(), &args, "conflict", 7);
    }
    let commit = ["handover", "accept", "task", "--commit", &first];
    fails(t.path(), &commit, "dirty_worktree", 6);
    fails(
        t.path(),
        &["handover", "accept", "task", "--uncommitted"],
        "invalid_argument",
        2,
    );
    fails(
        t.path(),
        &["handover", "accept", "task", "--file", "loose"],
        "not_found",
        4,
    );
    fails(t.path(), &["handover", "accept", "nothing"], "not_found", 4);
    assert_eq!(untouched(&t), before);

    // Work in the folder itself belongs to nobody in particular
    let same = Repository::open(t.path()).unwrap().with_actor(Actor::Agent);
    commit_here(&same);
    fails(t.path(), &["handover", "accept", "main"], "invalid_argument", 2);
}

fn commit_here(work: &Repository) {
    write(work, "agent", "1\n");
    work.stage(&["agent".into()]).unwrap();
    work.commit("By the agent", &Default::default()).unwrap();
}
