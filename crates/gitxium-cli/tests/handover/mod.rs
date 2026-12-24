//! Handing work over through the protocol and the command line.

use gitxium_core::handover::Decision;

use super::{common::ok, *};

fn entries(t: &TestRepo) -> usize {
    t.repo.journal(100).unwrap().len()
}

#[test]
fn an_agent_hands_over_and_reads_the_answer() {
    let t = seeded();
    let folder = t.sibling("task");
    t.repo
        .add_task_worktree(&folder, "task", &t.git(&["rev-parse", "HEAD"]))
        .unwrap();
    t.repo.reply_to_task("task", None, "Rename the helper").unwrap();
    let mut client = Client::start(&folder, &[]);
    let notes = client.ok("get_task_notes", json!({}));
    assert_eq!(notes["notes"][0]["text"], "Rename the helper");
    assert_eq!(notes["notes"][0]["actor"], "user");

    std::fs::write(folder.join("a.txt"), "changed\n").unwrap();
    let mut commit = json!({ "message": "Rename", "paths": ["a.txt"] });
    commit["dry_run"] = json!(true);
    let plan = client.ok("commit_changes", commit.clone())["plan_id"].clone();
    commit["dry_run"] = json!(false);
    commit["plan_id"] = plan.clone();
    commit["request_id"] = json!("rename-1");
    client.ok("commit_changes", commit);
    let call = json!({
        "title": "Rename the helper",
        "checks": [{ "name": "cargo test", "result": "passed" }, { "name": "clippy", "result": "not_run" }],
        "unfinished": ["docs"],
        "request_id": "r1",
    });
    let done = client.ok("hand_over_task", call.clone());
    assert_eq!(
        (&done["undoable"], &done["changed"]),
        (&json!(false), &json!(false))
    );
    let again = client.ok("hand_over_task", call);
    assert_eq!(
        (&again["replayed"], &again["note_id"]),
        (&json!(true), &done["note_id"])
    );

    // The other side: the person, or a script of theirs
    let list = ok(t.path(), &["handover"]);
    assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(list["tasks"][0]["commits"], 1);
    let task = ok(t.path(), &["handover", "show", "task"]);
    assert_eq!(task["statement"]["checks"][1]["result"], "not_run");
    assert_eq!(task["commits"][0]["origin"]["actor"], "agent");
    assert_eq!(task["changed_since"], false);
    let step = &task["steps"][0];
    assert_eq!(
        (&step["plan_id"], &step["request_id"]),
        (&plan, &json!("rename-1"))
    );
    let text = common::run(t.path(), &["handover", "show", "task"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("not checked by GitXium") && text.contains("says passed: cargo test"),
        "{text}"
    );

    t.repo
        .reply_to_task("task", Some(Decision::ChangesWanted), "Update the callers too")
        .unwrap();
    let notes = client.ok("get_task_notes", json!({}));
    let last = notes["notes"].as_array().unwrap().last().unwrap();
    assert_eq!(
        (&last["decision"], &last["text"]),
        (&json!("changes_wanted"), &json!("Update the callers too"))
    );
    assert_eq!(notes["total"], 3);
}

#[test]
fn statements_are_checked_and_follow_the_policy() {
    let t = seeded();
    let before = entries(&t);
    let mut client = Client::start(t.path(), &[]);
    client.fails("hand_over_task", json!({ "title": " " }), "invalid_argument");
    let mut reader = Client::start(t.path(), &["--policy", "read-only"]);
    reader.fails("hand_over_task", json!({ "title": "x" }), "not_permitted");
    reader.ok("get_task_notes", json!({}));
    assert_eq!(entries(&t), before);

    let done = ok(
        t.path(),
        &[
            "handover",
            "submit",
            "By hand",
            "--check",
            "a=b=failed",
            "--unfinished",
            "rest",
        ],
    );
    assert_eq!(done["action"], "handover");
    let notes = ok(t.path(), &["handover", "notes"]);
    assert_eq!(notes["notes"][0]["actor"], "cli");
    assert_eq!(
        notes["notes"][0]["checks"][0],
        json!({ "name": "a=b", "result": "failed" })
    );
    common::fails(t.path(), &["handover", "show", "nothing"], "not_found", 4);
}
