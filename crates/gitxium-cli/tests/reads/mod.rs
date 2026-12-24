//! Paged reads and conflict versions: nothing repeated, skipped, mixed or silently dropped.

use std::fmt::Write as _;

use gitxium_core::testing::TestRepo;
use serde_json::{Value, json};

use super::{Client, seeded};
use crate::common::{fails, ok, paths, run};

/// Follows `next_cursor` of one list; `list` is the field holding it, empty for the reply itself.
fn all_items(client: &mut Client, tool: &str, arguments: Value, list: &str) -> Vec<Value> {
    let mut arguments = arguments;
    let mut items = Vec::new();
    let mut total = None;
    loop {
        let reply = client.ok(tool, arguments.clone());
        let page = if list.is_empty() { &reply } else { &reply[list] };
        let got = page["items"].as_array().expect("items");
        assert!(got.len() <= 200, "{tool}: page of {}", got.len());
        items.extend(got.clone());
        assert_eq!(*total.get_or_insert(page["total"].clone()), page["total"]);
        assert_eq!(
            page["omitted"],
            total.as_ref().unwrap().as_u64().unwrap() - items.len() as u64
        );
        if page["next_cursor"].is_null() {
            assert_eq!(page["omitted_reason"], Value::Null);
            return items;
        }
        assert_eq!(page["omitted_reason"], "page_limit");
        arguments["cursor"] = page["next_cursor"].clone();
    }
}

/// Reads every diff page and renders it like the unpaged `gitxium diff`.
fn whole_diff(client: &mut Client, mut arguments: Value) -> (String, Vec<Value>, usize) {
    let (mut text, mut files, mut pages) = (String::new(), Vec::new(), 0);
    loop {
        let page = client.ok("get_diff", arguments.clone());
        assert!(page.to_string().len() < 100_000, "page too large");
        let got = page["files"].as_array().unwrap();
        assert!(got.len() <= 200);
        for file in got {
            if file["from_line"] == 0 {
                let path = file["path"].as_str().unwrap();
                let old = file["old_path"].as_str().unwrap_or(path);
                writeln!(text, "--- a/{old}\n+++ b/{path}").unwrap();
                if file["binary"] == true {
                    text.push_str("Binary file\n");
                }
                files.push(file.clone());
            }
            text.push_str(file["patch"].as_str().unwrap());
        }
        pages += 1;
        assert!(pages < 100, "cursor does not advance");
        if page["next_cursor"].is_null() {
            assert_eq!(page["omitted"], 0);
            return (text, files, pages);
        }
        assert!(page["omitted_reason"].is_string());
        arguments["cursor"] = page["next_cursor"].clone();
    }
}

fn unpaged(t: &TestRepo, args: &[&str]) -> String {
    String::from_utf8(run(t.path(), args).stdout).unwrap()
}

fn many_files(t: &TestRepo, count: usize, text: &str) {
    for number in 0..count {
        t.write(&format!("many/{number:04}.txt"), text);
    }
}

#[test]
fn static_lists_page_without_gaps_or_repeats() {
    let t = seeded();
    many_files(&t, 450, "new\n");
    for number in 0..230 {
        t.git(&["branch", &format!("topic-{number:03}")]);
    }
    let mut client = Client::start(t.path(), &[]);

    let status = client.ok("repo_status", json!({}));
    assert_eq!(status["unstaged"]["total"], 450);
    assert_eq!(status["unstaged"]["omitted"], 250);
    let items = all_items(&mut client, "repo_status", json!({}), "unstaged");
    assert_eq!(items, *ok(t.path(), &["status"])["unstaged"].as_array().unwrap());
    let next = client.ok(
        "repo_status",
        json!({ "cursor": status["unstaged"]["next_cursor"] }),
    );
    assert!(
        next.get("staged").is_none(),
        "only the list the cursor points into"
    );

    let refs = all_items(&mut client, "list_refs", json!({}), "refs");
    assert_eq!(refs, *ok(t.path(), &["branch"])["refs"].as_array().unwrap());

    let stats = all_items(&mut client, "get_diff", json!({ "stat_only": true }), "files");
    assert_eq!(
        stats,
        *ok(t.path(), &["diff", "--stat"])["files"].as_array().unwrap()
    );
    let totals = client.ok("get_diff", json!({ "stat_only": true }))["totals"].clone();
    assert_eq!(
        totals,
        json!({ "additions": 450, "deletions": 0, "uncounted": 0 })
    );

    // The command line pages the same way, but only when asked
    let first = ok(t.path(), &["status", "--limit", "300"]);
    assert_eq!(first["unstaged"]["items"].as_array().unwrap().len(), 200);
    let cursor = first["unstaged"]["next_cursor"].as_str().unwrap();
    let second = ok(t.path(), &["status", "--cursor", cursor]);
    assert_eq!(second["unstaged"]["items"][0]["path"], "many/0200.txt");
    let branches = ok(t.path(), &["branch", "list", "--limit", "5"]);
    assert_eq!(branches["refs"]["total"], 231);

    client.ok("stage_files", json!({ "all": true }));
    client.fails(
        "repo_status",
        json!({ "cursor": first["unstaged"]["next_cursor"] }),
        "stale_plan",
    );

    client.ok("commit_changes", json!({ "message": "many" }));
    let files = all_items(&mut client, "show_commit", json!({ "revision": "HEAD" }), "files");
    assert_eq!(files.len(), 450);
    assert_eq!(files, *ok(t.path(), &["show"])["files"].as_array().unwrap());
    let cursor = client.ok("show_commit", json!({ "revision": "HEAD" }))["files"]["next_cursor"].clone();
    client.fails(
        "show_commit",
        json!({ "revision": "main", "cursor": cursor }),
        "invalid_argument",
    );
    t.commit("a.txt", "moved\n", "moves HEAD");
    client.fails(
        "show_commit",
        json!({ "revision": "HEAD", "cursor": cursor }),
        "stale_plan",
    );
}

#[test]
fn large_and_binary_diffs_add_up_to_the_unpaged_result() {
    let t = seeded();
    many_files(&t, 230, "one\ntwo\n");
    for number in 0..260 {
        t.write(&format!("bin/{number:04}.bin"), [0u8, 1, 2]);
    }
    t.write(
        "a.txt",
        (0..700).map(|line| format!("line {line}\n")).collect::<String>(),
    );
    t.write("minified.js", "é".repeat(400_000));
    let mut client = Client::start(t.path(), &[]);
    let (text, files, pages) = whole_diff(&mut client, json!({ "max_lines": 300 }));
    assert_eq!(text, unpaged(&t, &["diff"]));
    assert_eq!(files.len(), 492);
    assert!(pages >= 3);
    let long = files.iter().find(|file| file["path"] == "minified.js").unwrap();
    assert_eq!(long["cut_lines"], 1);
    assert_eq!(long["state"], "text");
    assert_eq!(files.iter().filter(|file| file["state"] == "binary").count(), 260);

    // Binary files take no patch lines, so the file and byte budgets have to stop the page
    let page = client.ok("get_diff", json!({ "paths": ["bin"] }));
    assert_eq!(page["total_files"], 260);
    assert!(page["files"].as_array().unwrap().len() <= 200);
    assert!(page["next_cursor"].is_string());
    assert!(["file_limit", "byte_budget"].contains(&page["omitted_reason"].as_str().unwrap()));

    let first = ok(t.path(), &["diff", "--max-lines", "50"]);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = ok(t.path(), &["diff", "--cursor", cursor]);
    assert_eq!(second["total_files"], 492);
}

#[test]
fn diff_cursors_refuse_changed_data_and_other_queries() {
    let t = seeded();
    let body: String = (0..100).map(|line| format!("line {line}\n")).collect();
    t.write("m.txt", &body);
    t.write("z.txt", &body);
    let mut client = Client::start(t.path(), &[]);
    let mut first = |arguments: Value| {
        let mut with_size = arguments;
        with_size["max_lines"] = json!(10);
        client.ok("get_diff", with_size)["next_cursor"].clone()
    };
    let before = first(json!({}));

    let mut client = Client::start(t.path(), &[]);
    for other in [
        json!({ "cursor": before, "source": "worktree" }),
        json!({ "cursor": before, "paths": ["m.txt"] }),
        json!({ "cursor": "gx1.diff.junk" }),
        json!({ "cursor": "0:3" }),
    ] {
        client.fails("get_diff", other, "invalid_argument");
    }
    // A file that sorts before the page already read
    t.write("b.txt", "new\n");
    let error = client.fails("get_diff", json!({ "cursor": before }), "stale_plan");
    assert!(error["hint"].as_str().unwrap().contains("without a cursor"));

    // The same names and line counts with other content
    let next = |client: &mut Client, source: &str| {
        client.ok("get_diff", json!({ "source": source, "max_lines": 10 }))["next_cursor"].clone()
    };
    let cursor = next(&mut client, "unstaged");
    t.write("z.txt", body.replace("line 50", "LINE 50"));
    client.fails("get_diff", json!({ "cursor": cursor }), "stale_plan");

    t.git(&["add", "-A"]);
    for source in ["staged", "worktree"] {
        let cursor = next(&mut client, source);
        client.ok("get_diff", json!({ "source": source, "cursor": cursor }));
        t.write("z.txt", format!("{body}{source}\n"));
        t.git(&["add", "-A"]);
        client.fails(
            "get_diff",
            json!({ "source": source, "cursor": cursor }),
            "stale_plan",
        );
    }

    // A range is pinned to commits: the worktree does not matter, a moved branch does
    t.git(&["switch", "-q", "-c", "topic"]);
    t.git(&["commit", "-q", "-m", "topic"]);
    let range = json!({ "source": "range", "range": "main..topic", "max_lines": 10 });
    let cursor = client.ok("get_diff", range.clone())["next_cursor"].clone();
    let mut again = range;
    again["cursor"] = cursor;
    t.write("a.txt", "dirty\n");
    client.ok("get_diff", again.clone());
    t.commit("m.txt", "other\n", "moves topic");
    client.fails("get_diff", again, "stale_plan");
}

#[test]
fn file_states_are_distinguishable() {
    let t = seeded();
    t.write("empty.txt", "");
    t.write("zero.bin", [0u8]);
    t.write("latin1.txt", [b'a', 0xe9, b'\n']);
    t.write("secret.txt", "hidden\n");
    let mut client = Client::start(t.path(), &[]);
    let state = |page: &Value, path: &str| {
        page["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["path"] == path)
            .expect("listed")
            .clone()
    };
    let page = client.ok("get_diff", json!({}));
    assert_eq!(state(&page, "empty.txt")["state"], "empty");
    assert_eq!(state(&page, "zero.bin")["state"], "binary");
    assert_eq!(state(&page, "latin1.txt")["lossy"], true);
    assert_eq!(state(&page, "secret.txt")["state"], "text");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = t.path().join("secret.txt");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        // The administrator can read it anyway, so there is nothing to observe
        if std::fs::File::open(&file).is_err() {
            let page = client.ok("get_diff", json!({}));
            assert_eq!(state(&page, "secret.txt")["state"], "unreadable");
            assert_eq!(
                state(&page, "secret.txt")["unreadable_reason"],
                "permission_denied"
            );
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}

#[test]
fn history_and_journal_continue_or_say_they_cannot() {
    let t = seeded();
    for number in 0..230 {
        t.git(&["commit", "-q", "--allow-empty", "-m", &format!("commit {number}")]);
    }
    let mut client = Client::start(t.path(), &[]);
    let mut arguments = json!({ "limit": 100 });
    let mut subjects = Vec::new();
    loop {
        let page = client.ok("get_history", arguments.clone());
        assert_eq!(page["total"], 231);
        for commit in page["commits"].as_array().unwrap() {
            subjects.push(commit["subject"].clone());
        }
        if page["next_cursor"].is_null() {
            break;
        }
        arguments["cursor"] = page["next_cursor"].clone();
    }
    let all = ok(t.path(), &["log", "-n", "1000"]);
    let expected: Vec<Value> = all["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["subject"].clone())
        .collect();
    assert_eq!(subjects, expected);

    let cursor = ok(t.path(), &["log", "-n", "5"])["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = ok(t.path(), &["log", "-n", "5", "--cursor", &cursor]);
    assert_eq!(second["commits"][0]["subject"], "commit 224");
    fails(
        t.path(),
        &["log", "--all", "--cursor", &cursor],
        "invalid_argument",
        2,
    );
    client.fails(
        "get_history",
        json!({ "cursor": cursor, "skip": 1 }),
        "invalid_argument",
    );
    let all_refs = client.ok("get_history", json!({ "all": true }))["next_cursor"].clone();
    t.git(&["commit", "-q", "--allow-empty", "-m", "newer"]);
    fails(t.path(), &["log", "--cursor", &cursor], "stale_plan", 21);
    client.fails(
        "get_history",
        json!({ "all": true, "cursor": all_refs }),
        "stale_plan",
    );

    for name in ["one", "two", "three"] {
        client.ok("save_checkpoint", json!({ "name": name }));
    }
    let first = client.ok("get_journal", json!({ "limit": 2 }));
    assert_eq!(first["total"], 3);
    let second = client.ok(
        "get_journal",
        json!({ "limit": 2, "cursor": first["next_cursor"] }),
    );
    assert_eq!(second["entries"][0]["target"], "one");
    assert_eq!(second["next_cursor"], Value::Null);
    // Asking for more than a page holds must not repeat entries on the next one
    let cursor = ok(t.path(), &["journal", "-n", "2"])["next_cursor"].clone();
    let rest = ok(t.path(), &["journal", "--cursor", cursor.as_str().unwrap()]);
    assert_eq!(rest["entries"][0]["target"], "one");
    client.ok("save_checkpoint", json!({ "name": "four" }));
    client.fails(
        "get_journal",
        json!({ "cursor": first["next_cursor"] }),
        "stale_plan",
    );
}

/// Two hunks separated and followed by long unchanged text; returns the three versions.
fn conflicted(middle: &str, ours: &str, theirs: &str) -> (TestRepo, [String; 3]) {
    let file = |first: &str, last: &str| format!("{first}\n{middle}{last}\nend\n");
    let base = file("first", "last");
    let our_text = file(ours, "ours last");
    let their_text = file(theirs, "theirs last");
    let t = TestRepo::new();
    t.commit("a.txt", &base, "base");
    t.git(&["switch", "-q", "-c", "other"]);
    t.commit("a.txt", &their_text, "theirs");
    t.git(&["switch", "-q", "main"]);
    t.commit("a.txt", &our_text, "ours");
    fails(t.path(), &["merge", "other"], "conflict", 7);
    (t, [base, our_text, their_text])
}

fn middle() -> String {
    (0..100).map(|line| format!("same {line}\n")).collect()
}

/// Reads all pages of a conflict and returns the text of each side plus the last version.
fn full_read(client: &mut Client, path: &str) -> (String, String, Value) {
    let mut arguments = json!({ "path": path, "full": true });
    let (mut ours, mut theirs) = (String::new(), String::new());
    loop {
        let page = client.ok("get_conflict", arguments.clone());
        assert!(page.to_string().len() < 100_000, "page too large");
        for segment in page["segments"].as_array().unwrap() {
            let text = segment["text"].as_str().unwrap();
            let side = segment["side"].as_str().unwrap();
            if side == "common" || side == "ours" {
                ours.push_str(text);
            }
            if side == "common" || side == "theirs" {
                theirs.push_str(text);
            }
        }
        if page["next_cursor"].is_null() {
            assert_eq!(page["complete"], true);
            return (ours, theirs, page["version"].clone());
        }
        assert_eq!(page["complete"], false);
        arguments["cursor"] = page["next_cursor"].clone();
    }
}

#[test]
fn a_shortened_conflict_is_not_written_back_by_accident() {
    let (t, _) = conflicted(&middle(), "ours first", "theirs first");
    let mut client = Client::start(t.path(), &[]);
    let seen = client.ok("get_conflict", json!({ "path": "a.txt" }));
    assert_eq!(seen["complete"], false);
    assert_eq!(seen["hunks"], 2);
    assert!(seen["shortened_parts"].as_u64().unwrap() > 0);
    let content = |version: &Value| json!({ "path": "a.txt", "resolution": "content", "content": "gone\n", "version": version });
    client.fails("resolve_conflict", content(&Value::Null), "invalid_argument");
    client.fails("resolve_conflict", content(&seen["version"]), "invalid_argument");

    let choices = |choices: Value, version: &Value| json!({ "path": "a.txt", "resolution": "choices", "choices": choices, "version": version });
    client.fails(
        "resolve_conflict",
        choices(json!(["ours", "theirs"]), &Value::Null),
        "invalid_argument",
    );
    client.fails(
        "resolve_conflict",
        choices(json!(["ours"]), &seen["version"]),
        "invalid_argument",
    );
    // Someone edits the file between the read and the answer
    let marked = t.read("a.txt");
    t.write("a.txt", format!("{marked}edited by hand\n"));
    for arguments in [
        choices(json!(["ours", "theirs"]), &seen["version"]),
        content(&seen["version"]),
        json!({ "path": "a.txt", "resolution": "ours", "version": seen["version"] }),
    ] {
        client.fails("resolve_conflict", arguments, "stale_plan");
    }
    assert!(t.read("a.txt").ends_with("edited by hand\n"));

    let again = client.ok("get_conflict", json!({ "path": "a.txt" }));
    client.ok(
        "resolve_conflict",
        choices(json!(["both", "theirs"]), &again["version"]),
    );
    assert_eq!(
        t.read("a.txt"),
        format!("ours first\ntheirs first\n{}theirs last\nend\n", middle())
    );
    assert_eq!(t.git(&["diff", "--name-only", "--diff-filter=U"]), "");
}

#[test]
fn a_full_read_covers_long_lines_and_allows_content() {
    let long_ours = format!("{}\n", "o".repeat(90_000));
    let long_theirs = format!("{}\n", "é".repeat(60_000));
    let (t, [_, ours, theirs]) = conflicted(&middle(), long_ours.trim_end(), long_theirs.trim_end());
    let mut client = Client::start(t.path(), &[]);
    let seen = client.ok("get_conflict", json!({ "path": "a.txt" }));
    assert!(seen["omitted_parts"].as_u64().unwrap() > 0);
    assert_eq!(seen["complete"], false);

    let partial = client.ok("get_conflict", json!({ "path": "a.txt", "full": true }));
    client.fails(
        "resolve_conflict",
        json!({ "path": "a.txt", "resolution": "content", "content": "x\n", "version": partial["version"] }),
        "invalid_argument",
    );
    let (read_ours, read_theirs, version) = full_read(&mut client, "a.txt");
    assert_eq!((read_ours, read_theirs), (ours, theirs));
    client.ok(
        "resolve_conflict",
        json!({ "path": "a.txt", "resolution": "content", "content": "merged\n", "version": version }),
    );
    assert_eq!(t.read("a.txt"), "merged\n");
}

#[test]
fn the_command_line_resolves_by_hunk_and_checks_the_version() {
    let (t, _) = conflicted("same\n", "ours first", "theirs first");
    let shown = ok(t.path(), &["conflicts", "a.txt"]);
    let version = shown["version"].as_str().unwrap();
    fails(
        t.path(),
        &["resolve", "a.txt", "--theirs", "--version", "0000"],
        "stale_plan",
        21,
    );
    ok(
        t.path(),
        &["resolve", "a.txt", "--take", "theirs,base", "--version", version],
    );
    assert_eq!(t.read("a.txt"), "theirs first\nsame\nlast\nend\n");
}

#[test]
fn credentials_stay_out_of_paged_replies() {
    let t = seeded();
    t.git(&[
        "remote",
        "add",
        "origin",
        "https://user:hunter2@example.invalid/x.git",
    ]);
    let mut client = Client::start(t.path(), &[]);
    let refs = client.ok("list_refs", json!({}));
    assert_eq!(refs["remotes"]["total"], 1);
    assert!(!refs.to_string().contains("hunter2"));
    assert_eq!(
        paths(&client.ok("get_diff", json!({ "stat_only": true }))["files"]["items"]).len(),
        0
    );
}
