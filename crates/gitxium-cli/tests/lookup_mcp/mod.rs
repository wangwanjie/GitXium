//! Tools that look things up without changing anything, and saving a version.

use super::*;

#[test]
fn commits_are_searched_in_pages() {
    let t = seeded();
    for number in 1..=3 {
        t.commit("a.txt", &format!("{number}\n"), &format!("Fix {number}"));
    }
    let mut client = Client::start(t.path(), &[]);
    let page = client.ok("search_commits", json!({ "query": "fix", "limit": 2 }));
    assert_eq!(page["commits"][0]["subject"], "Fix 3");
    assert_eq!((&page["has_more"], &page["next_skip"]), (&json!(true), &json!(2)));
    let rest = client.ok("search_commits", json!({ "query": "fix", "skip": 2, "limit": 2 }));
    assert_eq!(rest["commits"].as_array().unwrap().len(), 1);
    assert_eq!(rest["next_skip"], Value::Null);
    client.fails(
        "search_commits",
        json!({ "query": "after:nonsense" }),
        "invalid_argument",
    );
}

#[test]
fn the_past_of_lines_and_refs() {
    let t = seeded();
    t.commit("a.txt", "one\nTWO\nthree\n", "second");
    t.commit("a.txt", "one\nTWO\nTHREE\n", "third");
    t.git(&["tag", "v1", "HEAD~1"]);
    let mut client = Client::start(t.path(), &[]);
    let lines = json!({ "path": "a.txt", "start_line": 2, "end_line": 2 });
    let history = client.ok("get_line_history", lines);
    assert_eq!(history["changes"][0]["commit"]["subject"], "second");
    assert!(history["changes"][0]["patch"].as_str().unwrap().contains("+TWO"));
    let page = json!({ "path": "a.txt", "start_line": 2, "end_line": 2, "limit": 1 });
    let page = client.ok("get_line_history", page);
    assert_eq!((&page["has_more"], &page["next_skip"]), (&json!(true), &json!(1)));
    client.fails("get_line_history", json!({ "path": "a.txt" }), "invalid_argument");
    client.fails(
        "get_line_history",
        json!({ "path": "../a.txt", "start_line": 1, "end_line": 1 }),
        "invalid_argument",
    );

    let refs = client.ok("find_containing_refs", json!({ "revision": "HEAD~1" }));
    assert_eq!(refs["refs"]["total"], 2);
    client.fails(
        "find_containing_refs",
        json!({ "revision": "--all" }),
        "invalid_argument",
    );

    let log = client.ok("get_reflog", json!({}));
    assert_eq!(
        (&log["name"], &log["entries"]["total"]),
        (&json!("HEAD"), &json!(3))
    );
    client.fails("get_reflog", json!({ "name": "../config" }), "invalid_argument");

    let missing = client.ok(
        "get_missing_commits",
        json!({ "source": "HEAD", "target": "HEAD~1" }),
    );
    assert_eq!(
        (&missing["missing"], &missing["commits"]["total"]),
        (&json!(1), &json!(1))
    );
    client.fails(
        "get_missing_commits",
        json!({ "source": "--all" }),
        "invalid_argument",
    );
}

#[test]
fn merged_branches_checks_and_remarks() {
    let t = seeded();
    t.git(&["branch", "done"]);
    t.commit("b.txt", "b\n", "second");
    t.write("key.txt", format!("key = {}\n", fake_key()));
    t.git(&["add", "-A"]);
    let mut client = Client::start(t.path(), &["--policy", "read-only"]);
    let merged = client.ok("list_merged_branches", json!({}));
    let names = merged["branches"]["items"].as_array().unwrap();
    assert!(names.iter().any(|branch| branch["name"] == "done"), "{merged}");
    let checked = client.ok("check_changes", json!({}));
    assert_eq!(checked["blocks_commit"], true);
    assert!(!checked.to_string().contains(&fake_key()), "{checked}");
    assert_eq!(client.ok("get_annotations", json!({}))["annotations"]["total"], 0);
    t.repo
        .annotate(gitxium_core::annotate::Remark {
            source: "unstaged changes".into(),
            path: "a.txt".into(),
            old: false,
            start: 1,
            end: 1,
            code: vec!["+one".into()],
            text: "Use a name".into(),
            origin: None,
        })
        .unwrap();
    let remarks = client.ok("get_annotations", json!({}));
    assert_eq!(remarks["annotations"]["items"][0]["text"], "Use a name");
}

#[test]
fn versions_of_files_come_in_pages() {
    let t = seeded();
    let long: String = (1..=30).map(|line| format!("line {line}\n")).collect();
    t.commit("dir/long.txt", &long, "second");
    t.write("dir/long.txt", "staged\n");
    t.git(&["add", "-A"]);
    let mut client = Client::start(t.path(), &[]);
    let call = json!({ "path": "dir/long.txt", "max_lines": 20 });
    let page = client.ok("read_file_version", call);
    assert_eq!(
        (&page["first_line"], &page["total_lines"]),
        (&json!(1), &json!(30))
    );
    let next = json!({ "path": "dir/long.txt", "max_lines": 20, "cursor": page["next_cursor"] });
    let rest = client.ok("read_file_version", next);
    assert_eq!(rest["first_line"], 21);
    assert!(rest["body"]["text"].as_str().unwrap().ends_with("line 30\n"));
    assert_eq!(rest["next_cursor"], Value::Null);
    let staged = client.ok(
        "read_file_version",
        json!({ "path": "dir/long.txt", "staged": true }),
    );
    assert_eq!(staged["body"]["text"], "staged\n");
    client.fails("read_file_version", json!({ "path": "none" }), "not_found");
    let both = json!({ "path": "a.txt", "staged": true, "revision": "HEAD" });
    client.fails("read_file_version", both, "invalid_argument");

    let files = client.ok("list_files", json!({ "path": "dir" }));
    assert_eq!(files["files"]["items"][0]["path"], "dir/long.txt");
    assert_eq!(
        client.ok("list_files", json!({ "revision": "HEAD~1" }))["files"]["total"],
        1
    );
}

#[test]
fn files_are_compared_only_where_it_is_allowed() {
    let t = seeded();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("a.txt"), "secret\n").unwrap();
    t.write("x/same", "same\n");
    t.write("y/same", "same\n");
    t.write("x/f.txt", "old\n");
    t.write("y/f.txt", "new\n");
    let mut client = Client::start(t.path(), &[]);
    let one = client.ok("compare_files", json!({ "old": "x/f.txt", "new": "y/f.txt" }));
    assert!(one["patch"].as_str().unwrap().contains("-old\n+new"), "{one}");
    let same = client.ok("compare_files", json!({ "old": "x/same", "new": "y/same" }));
    assert_eq!(same["same"], true);
    let folders = client.ok("compare_files", json!({ "old": "x", "new": "y" }));
    assert_eq!(
        (&folders["files"]["total"], &folders["same"]),
        (&json!(1), &json!(1))
    );
    let part = json!({ "old": "x", "new": "y", "path": "f.txt" });
    assert!(
        client.ok("compare_files", part)["patch"]
            .as_str()
            .unwrap()
            .contains("+new")
    );
    let away = outside.path().join("a.txt");
    client.fails(
        "compare_files",
        json!({ "old": "a.txt", "new": away }),
        "invalid_argument",
    );
    // A link inside a folder does not lead out either
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&away, t.path().join("y/link")).unwrap();
        t.write("x/link", "plain\n");
        let part = json!({ "old": "x", "new": "y", "path": "link" });
        let error = client.fails("compare_files", part, "invalid_argument");
        assert!(!error.to_string().contains("secret"));
    }
}

#[test]
fn web_addresses_need_no_account() {
    let t = seeded();
    t.git(&["remote", "add", "origin", "https://github.com/o/app.git"]);
    let mut client = Client::start(t.path(), &[]);
    assert_eq!(
        client.ok("get_web_address", json!({ "branch": "main" }))["url"],
        "https://github.com/o/app/tree/main"
    );
    let both = json!({ "branch": "main", "commit": "HEAD" });
    client.fails("get_web_address", both, "invalid_argument");
    client.fails("get_web_address", json!({ "line": 3 }), "invalid_argument");
}

#[test]
fn an_archive_never_replaces_or_escapes() {
    let t = seeded();
    let folder = tempfile::tempdir().unwrap();
    let (repo, place) = (t.path().to_str().unwrap(), folder.path().to_str().unwrap());
    let file = folder.path().join("v.zip");
    let call = json!({ "revision": "HEAD", "file": file });
    // Only the repository is allowed here
    Client::start(t.path(), &[]).fails("archive_version", call.clone(), "invalid_argument");
    let allow = ["--allow-dir", repo, "--allow-dir", place];
    let with = |more: &[&str]| Client::start(t.path(), &[&allow, more].concat());
    with(&["--policy", "read-only"]).fails("archive_version", call.clone(), "not_permitted");
    with(&["--read-only-dir", place]).fails("archive_version", call.clone(), "not_permitted");
    with(&["--allow-tool", "stage_files"]).fails("archive_version", call.clone(), "not_permitted");
    let mut client = with(&[]);
    let mut dry = call.clone();
    dry["dry_run"] = json!(true);
    let plan = client.ok("archive_version", dry)["plan_id"].clone();
    assert!(!file.exists());
    let mut planned = call.clone();
    planned["plan_id"] = plan;
    assert_eq!(client.ok("archive_version", planned)["format"], "zip");
    assert!(file.exists());
    client.fails("archive_version", call, "already_exists");
    let inside = json!({ "revision": "HEAD", "file": t.path().join("v.zip") });
    client.fails("archive_version", inside, "invalid_argument");
    let odd = json!({ "revision": "HEAD", "file": folder.path().join("v.rar") });
    client.fails("archive_version", odd, "invalid_argument");
}
