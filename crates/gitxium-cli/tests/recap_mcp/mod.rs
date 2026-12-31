//! Reports by agents, within the folders they may read.

use gitxium_core::testing::TestRepo;
use serde_json::json;

use super::{Client, common::ok};

#[test]
fn a_recap_only_covers_allowed_folders() {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    for path in ["mine/a", "other/secret"] {
        ok(&root, &["init", path]);
        let folder = root.join(path);
        for (key, value) in [
            ("user.name", "Me"),
            ("user.email", "me@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            gitxium_core::runner::Git::at(&folder)
                .writes()
                .args(["config", key, value])
                .run()
                .unwrap();
        }
        std::fs::write(folder.join("a.txt"), "1\n").unwrap();
        let folder = folder.to_str().unwrap();
        ok(
            &root,
            &[
                "-C",
                folder,
                "commit",
                "a.txt",
                "-m",
                &format!("fix: Work on {path}"),
            ],
        );
        ok(&root, &["project", "add", folder]);
    }
    let mut client = Client::start(&root, &["--allow-dir", "mine", "--policy", "read-only"]);
    let recap = client.ok("get_work_recap", json!({ "period": "this_week" }));
    assert_eq!(
        (&recap["total"], &recap["outside_allowed_folders"]),
        (&json!(1), &json!(1))
    );
    assert!(!recap.to_string().contains("secret"), "{recap}");
    let text = client.ok("get_work_recap", json!({ "as_text": true }));
    assert!(
        text["text"].as_str().unwrap().contains("- Work on mine/a"),
        "{text}"
    );
    assert!(text["repositories"].is_null());
    let named = client.ok(
        "get_work_recap",
        json!({ "paths": ["mine/a"], "since": "7d", "skip": 1 }),
    );
    assert_eq!((&named["total"], &named["next_skip"]), (&json!(1), &json!(null)));
    assert_eq!(named["repositories"][0]["days"], json!([]));

    client.fails(
        "get_work_recap",
        json!({ "paths": ["other/secret"] }),
        "invalid_argument",
    );
    client.fails("get_work_recap", json!({ "since": "never" }), "invalid_argument");
    let both = json!({ "period": "today", "since": "7d" });
    client.fails("get_work_recap", both, "invalid_argument");
    client.fails("get_work_recap", json!({ "until": "today" }), "invalid_argument");
}

#[test]
fn release_notes_are_read_by_tag() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "Begin");
    repo.git(&["tag", "v1.0"]);
    repo.commit("a.txt", "2\n", "feat: More");
    let mut client = Client::start(repo.path(), &[]);
    let notes = client.ok("get_release_notes", json!({}));
    assert_eq!(
        (&notes["from"]["name"], &notes["total"]),
        (&json!("v1.0"), &json!(1))
    );
    let text = client.ok(
        "get_release_notes",
        json!({ "to": "HEAD", "all": true, "as_text": true }),
    );
    assert!(
        text["text"].as_str().unwrap().contains("### Features\n\n- More"),
        "{text}"
    );
    assert!(text["commits"].is_null());
    client.fails(
        "get_release_notes",
        json!({ "from": "v1.0", "all": true }),
        "invalid_argument",
    );
    client.fails("get_release_notes", json!({ "to": "--all" }), "invalid_argument");
}
