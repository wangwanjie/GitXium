//! Commands that look into the past.

mod common;

use common::{fails, ok, run};
use gitxium_core::testing::TestRepo;

fn sample() -> TestRepo {
    let t = TestRepo::new();
    t.commit("a.txt", "one\ntwo\n", "Start: words");
    t.commit("a.txt", "one\nTWO\n", "Shout");
    t.commit("b.txt", "b\n", "Other file");
    t
}

fn subjects(commits: &serde_json::Value) -> Vec<&str> {
    let commits = commits.as_array().unwrap();
    commits
        .iter()
        .map(|commit| commit["subject"].as_str().unwrap())
        .collect()
}

#[test]
fn search_understands_conditions_and_prints_the_git_command() {
    let t = sample();
    let data = ok(t.path(), &["search", "path:a.txt"]);
    assert_eq!(subjects(&data["commits"]), ["Shout", "Start: words"]);
    let data = ok(t.path(), &["search", "", "-n", "2"]);
    assert_eq!(
        (data["commits"].as_array().unwrap().len(), &data["has_more"]),
        (2, &true.into())
    );
    let data = ok(t.path(), &["search", "start: author:me", "-n", "1"]);
    assert_eq!(
        (subjects(&data["commits"]).len(), &data["has_more"]),
        (1, &false.into())
    );
    let data = ok(t.path(), &["search", r"regex:^T", "--print-command"]);
    assert!(data["command"].as_str().unwrap().contains("'-G^T'"), "{data}");
    fails(t.path(), &["search", "after:never"], "invalid_argument", 2);
}

#[test]
fn lines_functions_reflog_and_containing_refs() {
    let t = sample();
    let data = ok(t.path(), &["lines", "a.txt", "-L", "2,2"]);
    assert_eq!(data["changes"][0]["commit"]["subject"], "Shout");
    assert_eq!(data["changes"].as_array().unwrap().len(), 2);
    fails(
        t.path(),
        &["lines", "a.txt", "--function", "nothing"],
        "not_found",
        4,
    );
    assert_eq!(run(t.path(), &["lines", "a.txt"]).status.code(), Some(2));

    let data = ok(t.path(), &["reflog", "-n", "1"]);
    assert_eq!(
        (data["entries"].as_array().unwrap().len(), &data["truncated"]),
        (1, &true.into())
    );
    assert_eq!(data["entries"][0]["message"], "commit: Other file");
    fails(t.path(), &["reflog", "main"], "invalid_argument", 2);

    t.git(&["tag", "v1", "HEAD~"]);
    let data = ok(t.path(), &["contains", "HEAD~2"]);
    let names: Vec<_> = data["refs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|found| &found["name"])
        .collect();
    assert_eq!(names, ["main", "v1"]);
}

#[test]
fn a_version_is_archived_only_outside_the_repository() {
    let t = sample();
    let target = t.sibling("old.tar.gz");
    let file = target.to_string_lossy().into_owned();
    let data = ok(t.path(), &["archive", "HEAD~", &file, "--dry-run"]);
    assert_eq!(
        (&data["format"], &data["dry_run"]),
        (&"tar_gz".into(), &true.into())
    );
    assert!(!target.exists());
    ok(t.path(), &["archive", "HEAD~", &file, "--folder", "old"]);
    assert!(target.exists());
    fails(
        t.path(),
        &["archive", "HEAD", "inside.zip"],
        "invalid_argument",
        2,
    );
}
