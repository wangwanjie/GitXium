//! The list of repositories, cloning and creating by agents, within the folders they may use.

use std::path::{Path, PathBuf};

use serde_json::json;

use super::{Client, common::ok};

/// `mine` may be used and has `a` and `b`; `other` may not and has `secret`. All are in the group `Work`.
fn folder() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    ok(&root, &["group", "add", "Work"]);
    for path in ["mine/a", "mine/b", "other/secret"] {
        ok(&root, &["init", path, "--group", "Work"]);
    }
    (dir, root)
}

fn start(root: &Path, more: &[&str]) -> Client {
    let mut args = vec!["--allow-dir", "mine"];
    args.extend(more);
    Client::start(root, &args)
}

#[test]
fn agents_see_and_change_only_what_is_theirs() {
    let (_dir, root) = folder();
    let mut client = start(&root, &[]);
    let list = client.ok("list_projects", json!({ "status": true }));
    assert_eq!(
        (&list["total"], &list["outside_allowed_folders"]),
        (&json!(2), &json!(1))
    );
    assert!(!list.to_string().contains("secret"));
    assert_eq!(list["repositories"][0]["status"]["branch"], "main");

    let outside = json!({ "action": "remove", "paths": ["other/secret"], "confirm": true });
    client.fails("manage_projects", outside, "invalid_argument");
    client.ok("manage_groups", json!({ "action": "create", "name": "Mine" }));
    let moved = json!({ "action": "move", "paths": ["mine/a"], "group": "Mine" });
    let list = client.ok("manage_projects", moved);
    assert_eq!(list["groups"][1]["repositories"], 1);
    let nothing = json!({ "action": "describe", "paths": ["mine/a"] });
    client.fails("manage_projects", nothing, "invalid_argument");

    // Others are in that group as well
    let all = json!({ "action": "remove", "name": "Work", "with_repositories": true, "confirm": true });
    client.fails("manage_groups", all, "not_permitted");
    let mut group = json!({ "action": "remove", "name": "Work" });
    let error = client.fails("manage_groups", group.clone(), "confirmation_required");
    assert_eq!(error["preview"]["leave_the_list_outside_allowed_folders"], 1);
    assert!(!error.to_string().contains("secret"));
    group["confirm"] = json!(true);
    client.ok("manage_groups", group);
    let forget = json!({ "action": "remove", "paths": ["mine/a"] });
    client.fails("manage_projects", forget, "confirmation_required");
}

#[test]
fn clones_stay_within_the_allowed_folders_on_both_ends() {
    let (_dir, root) = folder();
    let mut client = start(&root, &[]);
    let (secret, inside) = (root.join("other/secret"), root.join("mine/a"));
    let address = format!("file://{}", secret.display());
    for source in [
        secret.to_str().unwrap(),
        &address,
        "file://host/x",
        "other/secret",
        "FILE:/x",
    ] {
        let clone = json!({ "url": source, "path": "mine/c" });
        client.fails("clone_repository", clone, "invalid_argument");
    }
    let away = json!({ "url": inside, "path": "other/c" });
    client.fails("clone_repository", away, "invalid_argument");
    let clone = json!({ "url": inside, "path": "mine/c", "group": "Work" });
    assert_eq!(client.ok("clone_repository", clone)["listed"], true);
    assert!(root.join("mine/c/.git").exists());

    client.fails(
        "create_repository",
        json!({ "path": "other/d" }),
        "invalid_argument",
    );
    client.ok(
        "create_repository",
        json!({ "path": "mine/d", "add_to_list": true }),
    );
    let found = client.ok("scan_folder", json!({ "folder": "mine" }));
    assert_eq!(found["total"], 4);
    client.fails("scan_folder", json!({ "folder": "." }), "invalid_argument");
    let updated = client.ok("update_projects", json!({ "group": "Work" }));
    assert_eq!(updated["repositories"].as_array().unwrap().len(), 3);
}

#[test]
fn the_session_limits_apply_to_the_list_as_well() {
    let (_dir, root) = folder();
    let mut client = start(&root, &["--policy", "read-only"]);
    let mut create = json!({ "action": "create", "name": "New" });
    client.fails("manage_groups", create.clone(), "not_permitted");
    create["dry_run"] = json!(true);
    let preview = client.ok("manage_groups", create);
    assert_eq!(preview["result"]["groups"][1]["name"], "New");
    client.fails("create_repository", json!({ "path": "mine/d" }), "not_permitted");
    client.fails("update_projects", json!({}), "not_permitted");

    let mut client = start(
        &root,
        &["--allow-tool", "update_projects", "--protect-branch", "main"],
    );
    let clone = json!({ "url": root.join("mine/a"), "path": "mine/c" });
    client.fails("clone_repository", clone, "not_permitted");
    let updated = client.ok("update_projects", json!({}));
    assert_eq!(updated["failed"], 2);
    assert_eq!(updated["repositories"][0]["code"], "not_permitted");

    let mut client = start(&root, &["--read-only-dir", "mine/a"]);
    let within = json!({ "path": "mine/a/x" });
    client.fails("create_repository", within, "not_permitted");
}
