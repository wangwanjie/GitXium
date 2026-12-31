//! Contract of the tools that put mistakes in local commits right.

use serde_json::json;

use super::{Client, seeded};

#[test]
fn commits_move_to_the_branch_they_were_meant_for() {
    let t = seeded();
    t.add_origin();
    let base = t.git(&["rev-parse", "HEAD"]);
    t.commit("b.txt", "b\n", "b");
    t.write("a.txt", "unfinished\n");
    let mut client = Client::start(t.path(), &[]);
    let mut call = json!({ "branch": "topic", "create": true, "dry_run": true });
    let preview = client.ok("move_commits", call.clone());
    assert_eq!(preview["preview"]["commits"][0]["subject"], "b");
    assert_eq!(preview["preview"]["risk"], "caution");
    assert_eq!(t.git(&["branch", "--list", "topic"]), "");
    call["dry_run"] = json!(false);
    call["plan_id"] = preview["plan_id"].clone();
    let done = client.ok("move_commits", call);
    assert_eq!((&done["moved"], &done["undoable"]), (&json!(1), &json!(true)));
    assert_eq!(t.git(&["rev-parse", "main"]), base);
    assert_eq!(t.read("a.txt"), "unfinished\n");
    client.ok("undo_operation", json!({ "action": "undo" }));
    assert_eq!(t.git(&["log", "-1", "--format=%s", "main"]), "b");

    // Others may have them now
    t.git(&["push", "-q", "origin", "main"]);
    let published = json!({ "branch": "topic", "create": true, "commits": ["HEAD"] });
    let error = client.fails("move_commits", published.clone(), "confirmation_required");
    assert!(
        error["preview"].to_string().contains("pushed by force"),
        "{error}"
    );
    let mut guarded = Client::start(t.path(), &["--protect-branch", "topic"]);
    guarded.fails("move_commits", published.clone(), "not_permitted");
    let mut confirmed = published;
    confirmed["confirm"] = json!(true);
    assert_eq!(client.ok("move_commits", confirmed)["undoable"], true);
}

#[test]
fn an_author_is_corrected_and_a_file_taken_out() {
    let t = seeded();
    t.add_origin();
    t.write("key.pem", "secret");
    t.commit("b.txt", "b\n", "b");
    t.commit("key.pem", "secret", "key");
    let mut client = Client::start(t.path(), &[]);
    let listed = client.ok("list_unpushed_files", json!({}));
    assert_eq!(listed["files"]["total"], 2);
    let call = json!({ "path": "key.pem", "ignore": true });
    let done = client.ok("remove_file_from_commits", call.clone());
    assert_eq!(done["dropped"][0]["subject"], "key");
    assert_eq!(t.read("key.pem"), "secret");
    client.fails("remove_file_from_commits", call, "not_found");
    client.fails(
        "remove_file_from_commits",
        json!({ "path": "../x" }),
        "invalid_argument",
    );

    let person = json!({ "name": "Me", "email": "me@example.com" });
    assert_eq!(client.ok("correct_author", person.clone())["corrected"], 1);
    assert_eq!(t.git(&["log", "-1", "--format=%an <%ae>"]), "Me <me@example.com>");
    client.fails("correct_author", person, "nothing_to_commit");
    client.fails(
        "correct_author",
        json!({ "commits": ["HEAD~1"] }),
        "invalid_argument",
    );
}
