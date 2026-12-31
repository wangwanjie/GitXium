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

#[test]
fn missing_commits_and_what_a_merge_leaves_out() {
    let t = sample();
    t.git(&["switch", "-qc", "release"]);
    t.commit("fix.txt", "fixed\n", "Fix");
    t.commit("other.txt", "other\n", "Other fix");
    t.git(&["switch", "-q", "main"]);
    t.commit("main.txt", "main\n", "Main");
    t.git(&["cherry-pick", "release~1"]);
    let data = ok(t.path(), &["missing", "release"]);
    assert_eq!(subjects(&data["commits"]), ["Other fix", "Fix"]);
    assert_eq!(
        (&data["commits"][0]["state"], &data["commits"][1]["state"]),
        (&"missing".into(), &"same_change".into())
    );
    assert_eq!(data["missing"], 1);
    let back = ok(t.path(), &["missing", "main", "--in", "release"]);
    assert_eq!(back["missing"], 1);
    fails(t.path(), &["missing", "nowhere"], "not_found", 4);

    let clean = ok(t.path(), &["merge", "release", "--dry-run"]);
    assert!(clean["preview"]["taken_back"].is_null(), "{clean}");
    t.git(&["merge", "-q", "--no-edit", "release"]);
    t.git(&["revert", "--no-edit", "-m", "1", "HEAD"]);
    let data = ok(t.path(), &["merge", "release", "--dry-run"]);
    let found = &data["preview"]["taken_back"]["reverts"][0];
    assert_eq!(
        (&found["is_merge"], &found["commit_count"]),
        (&true.into(), &1.into())
    );
    assert_eq!(found["commits"][0]["subject"], "Other fix");
    let data = ok(t.path(), &["missing", "release"]);
    assert_eq!(data["commits"][0]["state"], "taken_back");
    assert_eq!(data["commits"][0]["related"]["id"], found["revert"]["id"]);
}
