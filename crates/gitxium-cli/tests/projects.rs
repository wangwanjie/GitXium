//! The list of repositories, cloning and creating from the command line.

mod common;

use std::path::{Path, PathBuf};

use common::{CONFIG, fails, ok, run};
use gitxium_core::{library::Shelf, testing::TestRepo};
use serde_json::Value;

/// A folder with two repositories in it, `a` and `b`.
fn folder() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    for name in ["a", "b"] {
        ok(&root, &["init", name]);
    }
    (dir, root)
}

fn names(data: &Value, group: Option<&str>) -> Vec<String> {
    let repositories = data["repositories"].as_array().unwrap().iter();
    repositories
        .filter(|repository| repository["group"].as_str() == group)
        .map(|repository| repository["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn groups_and_repositories_come_and_go() {
    let (_dir, root) = folder();
    assert_eq!(
        ok(&root, &["project"])["repositories"].as_array().unwrap().len(),
        0
    );
    ok(&root, &["group", "add", "Work"]);
    ok(&root, &["group", "add", "Home", "--before", "Work"]);
    fails(&root, &["group", "add", " Work "], "already_exists", 5);
    fails(&root, &["project", "add", "a", "--group", "Gone"], "not_found", 4);
    fails(&root, &["project", "add", "."], "not_a_repository", 3);

    // A folder within a repository stands for all of it
    std::fs::create_dir(root.join("a/within")).unwrap();
    let data = ok(&root, &["project", "add", "a/within", "b", "--group", "Work"]);
    assert_eq!(names(&data, Some("Work")), ["a", "b"]);
    assert_eq!(data["groups"][0]["name"], "Home");
    assert_eq!(data["changed"], true);
    let again = ok(&root, &["project", "add", "a", "--group", "Work"]);
    assert_eq!(again["changed"], false);

    ok(
        &root,
        &["project", "move", "b", "--group", "Work", "--before", "a"],
    );
    ok(
        &root,
        &["project", "describe", "a", "--name", "Alpha", "--note", "mine"],
    );
    let data = ok(&root, &["project", "list", "--group", "Work", "--status"]);
    assert_eq!(names(&data, Some("Work")), ["b", "Alpha"]);
    assert_eq!(data["repositories"][1]["status"]["branch"], "main");
    let text = String::from_utf8(run(&root, &["projects"]).stdout).unwrap();
    assert!(text.contains("Work\n    b"), "{text}");

    ok(&root, &["group", "rename", "Work", "Job"]);
    // What cannot be brought back needs a word, and says what goes
    let error = fails(&root, &["group", "remove", "Job"], "confirmation_required", 17);
    assert_eq!(error["preview"]["loses_arrangement_of"], 2);
    let preview = ok(
        &root,
        &["--dry-run", "group", "remove", "Job", "--with-repositories"],
    );
    assert_eq!(preview["preview"]["leave_the_list"].as_array().unwrap().len(), 2);
    assert_eq!(ok(&root, &["project"])["groups"].as_array().unwrap().len(), 2);
    let data = ok(&root, &["--yes", "group", "remove", "Job"]);
    // The name keeps it there
    assert_eq!(names(&data, None), ["Alpha"]);
    ok(&root, &["group", "remove", "Home"]);
    ok(&root, &["--yes", "project", "remove", "a"]);
    fails(&root, &["project", "remove", "a"], "not_found", 4);
    assert!(root.join("a/.git").exists());
    assert_eq!(Shelf::read(&root.join(CONFIG)).unwrap(), Shelf::default());
}

#[test]
fn a_repository_whose_folder_is_gone_can_be_removed() {
    let (_dir, root) = folder();
    ok(&root, &["project", "add", "a"]);
    std::fs::remove_dir_all(root.join("a")).unwrap();
    assert_eq!(ok(&root, &["project"])["repositories"][0]["missing"], true);
    // A recent one has nothing to lose
    ok(&root, &["project", "remove", "a"]);
    assert_eq!(
        ok(&root, &["project"])["repositories"].as_array().unwrap().len(),
        0
    );
}

#[test]
fn repositories_are_found_below_a_folder() {
    let (_dir, root) = folder();
    let found = ok(&root, &["project", "scan", "."]);
    assert_eq!(found["repositories"].as_array().unwrap().len(), 2);
    assert_eq!(found["repositories"][0]["listed"], false);
    ok(&root, &["group", "add", "All"]);
    let data = ok(&root, &["project", "scan", ".", "--group", "All"]);
    assert_eq!(names(&data, Some("All")), ["a", "b"]);
    fails(&root, &["project", "scan", "gone"], "not_found", 4);
}

fn commit(repo: &TestRepo, name: &str) {
    repo.commit(name, name, name);
}

#[test]
fn a_clone_is_listed_and_moves_forward_with_the_others() {
    let source = TestRepo::new();
    commit(&source, "one");
    commit(&source, "two");
    let (_dir, root) = folder();
    let url = source.path().to_str().unwrap();
    ok(&root, &["group", "add", "Work"]);
    fails(&root, &["clone", url, "copy", "--group", "Gone"], "not_found", 4);
    assert!(!root.join("copy").exists());
    let preview = ok(&root, &["--dry-run", "clone", url, "copy"]);
    assert_eq!(preview["preview"]["folder_is_free"], true);
    let data = ok(&root, &["clone", url, "copy", "--group", "Work"]);
    assert_eq!(
        (&data["listed"], Path::new(data["root"].as_str().unwrap())),
        (&true.into(), root.join("copy").as_path())
    );
    fails(&root, &["clone", url, "copy"], "already_exists", 5);
    fails(
        &root,
        &["clone", "--", "--upload-pack=x", "other"],
        "invalid_argument",
        2,
    );
    ok(&root, &["project", "add", "a", "--favorite"]);

    commit(&source, "three");
    let looked = ok(&root, &["--dry-run", "project", "update"]);
    assert_eq!(looked["repositories"][0]["result"], "previewed");
    let done = ok(&root, &["project", "update"]);
    assert_eq!(
        (&done["updated"], &done["skipped"]),
        (&1.into(), &1.into()),
        "{done}"
    );
    assert_eq!(done["repositories"][0]["commits"], 1);
    assert_eq!(done["repositories"][1]["reason"], "no_upstream");
    let done = ok(&root, &["project", "update", "copy", "gone"]);
    assert_eq!((&done["up_to_date"], &done["failed"]), (&1.into(), &1.into()));
}

#[test]
fn a_repository_is_created_once_and_never_within_another() {
    let (_dir, root) = folder();
    fails(&root, &["init", "a"], "already_exists", 5);
    std::fs::create_dir(root.join("a/within")).unwrap();
    fails(&root, &["init", "a/within"], "already_exists", 5);
    assert_eq!(ok(&root, &["--dry-run", "init", "c"])["dry_run"], true);
    assert!(!root.join("c").exists());
    let data = ok(&root, &["init", "c", "--add"]);
    assert_eq!(data["listed"], true);
    fails(&root, &["--request-id", "1", "init", "d"], "invalid_argument", 2);
}
