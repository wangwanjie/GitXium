//! Conflicts of every kind, prepared the way users get them: mostly by calling git directly.

use std::fs;

use super::*;
use crate::{integrate::MergeMode, runner::Git, testing::TestRepo};

/// Runs a git command that is expected to stop at a conflict.
fn stops(repo: &TestRepo, args: &[&str]) {
    let output = Git::at(repo.path()).writes().args(args).output().unwrap();
    assert_ne!(output.code, 0, "git {args:?} should have stopped");
}

/// `main` and `topic` both changed the second line.
fn diverged() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("f", "1\n2\n3\n", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("f", "1\ntopic\n3\n", "Topic work");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("f", "1\nmain\n3\n", "Main work");
    repo
}

fn details(repo: &TestRepo, path: &str) -> ConflictDetails {
    repo.repo.conflict_details(path).unwrap()
}

fn subject(source: &ConflictSource) -> &str {
    source
        .commit
        .as_ref()
        .map_or("", |commit| commit.subject.as_str())
}

fn conflict_sides(details: &ConflictDetails) -> (&str, &str, &str) {
    details
        .file
        .parts
        .iter()
        .find_map(|part| match part {
            ConflictPart::Conflict { ours, base, theirs } => {
                Some((ours.as_str(), base.as_deref().unwrap_or(""), theirs.as_str()))
            }
            ConflictPart::Common { .. } => None,
        })
        .unwrap()
}

#[test]
fn the_same_conflict_as_merge_and_as_rebase_names_the_sides_truthfully() {
    let repo = diverged();
    let id = |name: &str| repo.git(&["rev-parse", name]);
    let (main, topic, base) = (id("main"), id("topic"), id("main~1"));

    stops(&repo, &["merge", "topic"]);
    let merge = details(&repo, "f");
    let origin = &merge.origin;
    assert_eq!(origin.cause, ConflictCause::Merge);
    assert_eq!(origin.branch.as_deref(), Some("main"));
    assert_eq!(origin.ours.name.as_deref(), Some("main"));
    assert_eq!(origin.ours.commit.as_ref().unwrap().id, main);
    assert_eq!(origin.theirs.name.as_deref(), Some("topic"));
    assert_eq!(origin.theirs.commit.as_ref().unwrap().id, topic);
    assert_eq!(origin.base.as_ref().unwrap().id, base);
    assert_eq!(conflict_sides(&merge), ("main\n", "2\n", "topic\n"));
    assert_eq!(merge.on_disk, OnDisk::AsGitLeftIt);
    repo.repo.abort_ongoing().unwrap();

    // The same two commits, but now the current branch is the one being replayed
    repo.git(&["switch", "-q", "topic"]);
    stops(&repo, &["rebase", "main"]);
    let rebase = details(&repo, "f");
    let origin = &rebase.origin;
    assert_eq!(origin.cause, ConflictCause::Rebase);
    assert_eq!(origin.branch.as_deref(), Some("topic"));
    assert_eq!(origin.ours.name.as_deref(), Some("main"));
    assert_eq!(origin.ours.commit.as_ref().unwrap().id, main);
    assert_eq!(origin.replayed, 0);
    assert_eq!(origin.theirs.name, None);
    assert_eq!(origin.theirs.commit.as_ref().unwrap().id, topic);
    assert_eq!(origin.base.as_ref().unwrap().id, base);
    assert_eq!(conflict_sides(&rebase), ("main\n", "2\n", "topic\n"));
    let refused = repo.repo.continue_ongoing().unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    repo.repo
        .resolve_conflict_if("f", &Resolution::Theirs, Some(&rebase.version))
        .unwrap();
    repo.repo.continue_ongoing().unwrap();
    assert_eq!(repo.read("f"), "1\ntopic\n3\n");
    assert_eq!(repo.git(&["log", "--format=%s"]), "Topic work\nMain work\nBase");
}

#[test]
fn a_later_step_of_a_rebase_counts_what_is_already_replayed() {
    let repo = diverged();
    repo.git(&["switch", "-q", "topic"]);
    repo.git(&["reset", "-q", "--hard", "main~1"]);
    repo.commit("other", "x\n", "First");
    repo.commit("f", "1\ntopic\n3\n", "Second");
    for backend in ["--merge", "--apply"] {
        stops(&repo, &["rebase", backend, "main"]);
        let origin = details(&repo, "f").origin;
        assert_eq!(
            (origin.cause, origin.replayed),
            (ConflictCause::Rebase, 1),
            "{backend}"
        );
        assert_eq!(subject(&origin.ours), "Main work");
        assert_eq!(subject(&origin.theirs), "Second");
        assert_eq!(origin.branch.as_deref(), Some("topic"));
        repo.repo.abort_ongoing().unwrap();
    }
}

#[test]
fn other_operations_are_recognized() {
    let repo = diverged();
    let origin = || details(&repo, "f").origin;

    stops(&repo, &["cherry-pick", "topic"]);
    let picked = origin();
    assert_eq!(picked.cause, ConflictCause::CherryPick);
    assert_eq!(
        (subject(&picked.ours), subject(&picked.theirs)),
        ("Main work", "Topic work")
    );
    repo.repo.abort_ongoing().unwrap();

    repo.commit("f", "1\nlater\n3\n", "Later");
    stops(&repo, &["revert", "--no-edit", "HEAD~1"]);
    let reverted = origin();
    assert_eq!(reverted.cause, ConflictCause::Revert);
    assert_eq!(subject(&reverted.theirs), "Main work");
    assert_eq!(reverted.base.unwrap().subject, "Main work");
    // This side is the file without that commit
    assert_eq!(conflict_sides(&details(&repo, "f")), ("later\n", "main\n", "2\n"));
    repo.repo.abort_ongoing().unwrap();

    stops(&repo, &["cherry-pick", "--no-commit", "topic"]);
    assert_eq!(origin().cause, ConflictCause::Unknown);
    repo.git(&["reset", "-q", "--hard"]);

    stops(&repo, &["merge", "--squash", "topic"]);
    let squashed = origin();
    assert_eq!(squashed.cause, ConflictCause::Squash);
    assert_eq!(squashed.theirs.name.as_deref(), Some("topic"));
    assert!(details(&repo, "f").file.theirs_label.contains("Topic work"));
    repo.git(&["reset", "-q", "--hard"]);

    repo.write("f", "1\nstashed\n3\n");
    repo.git(&["stash", "push", "-q", "-m", "half done"]);
    repo.commit("f", "1\nnewer\n3\n", "Newer");
    stops(&repo, &["stash", "pop"]);
    let stashed = origin();
    assert_eq!(stashed.cause, ConflictCause::Stash);
    assert!(subject(&stashed.theirs).contains("half done"));
    assert_eq!(stashed.ours.name.as_deref(), Some("main"));
}

#[test]
fn work_done_outside_is_noticed_and_never_overwritten() {
    for style in ["merge", "diff3", "zdiff3"] {
        let repo = diverged();
        repo.git(&["config", "merge.conflictStyle", style]);
        stops(&repo, &["merge", "topic"]);
        let before = details(&repo, "f");
        assert_eq!(before.on_disk, OnDisk::AsGitLeftIt, "{style}");
        repo.write("f", "1\nboth\n3\n");
        let after = details(&repo, "f");
        assert_eq!(after.on_disk, OnDisk::Changed(Some("1\nboth\n3\n".into())));
        assert_eq!(after.file, before.file);
        for resolution in [
            Resolution::Ours,
            Resolution::Content("x".into()),
            Resolution::Worktree,
        ] {
            let error = repo
                .repo
                .resolve_conflict_if("f", &resolution, Some(&before.version))
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::StalePlan);
            assert_eq!(repo.read("f"), "1\nboth\n3\n");
        }
        repo.repo
            .resolve_conflict_if("f", &Resolution::Worktree, Some(&after.version))
            .unwrap();
        assert_eq!(repo.git(&["show", ":f"]), "1\nboth\n3");
        assert_eq!(repo.git(&["ls-files", "-u"]), "");
    }
}

#[test]
fn a_file_removed_outside_can_be_accepted_as_removed() {
    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    fs::remove_file(repo.path().join("f")).unwrap();
    let now = details(&repo, "f");
    assert_eq!(now.on_disk, OnDisk::Deleted);
    repo.repo
        .resolve_conflict_if("f", &Resolution::Worktree, Some(&now.version))
        .unwrap();
    assert_eq!(repo.git(&["ls-files"]), "");
}

#[test]
fn line_endings_and_file_mode_survive() {
    let repo = TestRepo::new();
    repo.commit("f", "1\r\n2\r\n3\r\n", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.write("f", "1\r\ntopic\r\n3\r\n");
    repo.git(&["add", "f"]);
    // The way to set the mode on every platform
    repo.git(&["update-index", "--chmod=+x", "f"]);
    repo.git(&["commit", "-qm", "Topic"]);
    repo.git(&["reset", "-q", "--hard"]);
    repo.git(&["switch", "-q", "main"]);
    repo.commit("f", "1\r\nmain\r\n3\r\n", "Main");
    for (from, onto) in [("main", "topic"), ("topic", "main")] {
        repo.git(&["switch", "-q", from]);
        stops(&repo, &["merge", onto]);
        let now = details(&repo, "f");
        assert_eq!(now.on_disk, OnDisk::AsGitLeftIt);
        let text = keep_line_endings("1\r\nmain\r\ntopic\n3\r\n".into(), &now.file);
        repo.repo
            .resolve_conflict_if("f", &Resolution::Content(text), Some(&now.version))
            .unwrap();
        assert_eq!(
            fs::read(repo.path().join("f")).unwrap(),
            b"1\r\nmain\r\ntopic\r\n3\r\n"
        );
        // Only one side made it executable, so the result is, whichever side that was
        assert!(repo.git(&["ls-files", "-s"]).starts_with("100755 "), "{from}");
        repo.repo.abort_ongoing().unwrap();
    }
}

#[test]
fn a_converted_checkout_is_not_taken_for_an_edit() {
    let repo = diverged();
    repo.git(&["config", "core.autocrlf", "true"]);
    fs::remove_file(repo.path().join("f")).unwrap();
    repo.git(&["checkout", "-q", "--", "f"]);
    assert_eq!(repo.read("f"), "1\r\nmain\r\n3\r\n");
    stops(&repo, &["merge", "topic"]);
    let now = details(&repo, "f");
    assert_eq!(now.on_disk, OnDisk::AsGitLeftIt);
    repo.write("f", "1\r\nboth\r\n3\r\n");
    // Shown the way it is stored
    assert_eq!(
        details(&repo, "f").on_disk,
        OnDisk::Changed(Some("1\nboth\n3\n".into()))
    );
    repo.repo
        .resolve_conflict("f", &Resolution::Content("1\nboth\n3\n".into()))
        .unwrap();
    assert_eq!(repo.read("f"), "1\r\nboth\r\n3\r\n");
    assert_eq!(repo.git(&["cat-file", "-s", ":f"]), "9");
}

#[test]
fn a_deletion_shows_what_the_other_side_changed() {
    let repo = diverged();
    repo.git(&["rm", "-q", "f"]);
    repo.git(&["commit", "-qm", "Remove"]);
    stops(&repo, &["merge", "topic"]);
    let now = details(&repo, "f");
    assert!(now.file.ours_deleted && now.ours.is_none());
    assert_eq!(now.change.as_deref(), Some(" 1\n-2\n+topic\n 3\n"));
    assert_eq!(now.on_disk, OnDisk::AsGitLeftIt);
    repo.write("f", "edited\n");
    assert_eq!(details(&repo, "f").on_disk, OnDisk::Changed(None));
}

/// `a` became `ours` on main and `theirs` on topic. Each side also changed the given line.
fn renamed(our_line: &str, their_line: &str) -> TestRepo {
    let text = |first: &str, last: &str| format!("{first}\n{}{last}\n", "same\n".repeat(20));
    let repo = TestRepo::new();
    repo.commit("a", &text("first", "last"), "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.git(&["mv", "a", "theirs"]);
    repo.commit("theirs", &text("first", their_line), "Theirs");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["mv", "a", "ours"]);
    // Either the same line or another one
    let ours = if our_line == "last" {
        text("changed", "last")
    } else {
        text("first", our_line)
    };
    repo.commit("ours", &ours, "Ours");
    stops(&repo, &["merge", "topic"]);
    repo
}

#[test]
fn a_file_renamed_twice_is_decided_as_one() {
    let decide = |choice: RenameChoice| {
        let repo = renamed("last", "theirs");
        let expected = RenameConflict {
            old: "a".into(),
            ours: "ours".into(),
            theirs: "theirs".into(),
        };
        let versions = ["a", "ours", "theirs"].map(|path| {
            let now = details(&repo, path);
            assert_eq!(now.rename.as_ref(), Some(&expected), "{path}");
            now.version
        });
        assert!(versions.iter().all(|version| *version == versions[0]));
        repo.repo.resolve_rename(&expected, choice, &versions[0]).unwrap();
        assert_eq!(repo.git(&["ls-files", "-u"]), "");
        assert_eq!(repo.git(&["diff"]), "");
        repo
    };
    let repo = decide(RenameChoice::Ours);
    assert_eq!(repo.git(&["ls-files"]), "ours");
    assert!(!repo.path().join("theirs").exists());
    let merged = repo.read("ours");
    assert!(
        merged.starts_with("changed\n") && merged.ends_with("\ntheirs\n"),
        "{merged}"
    );
    repo.repo.undo().unwrap();
    assert_eq!(repo.repo.status().unwrap().conflicts.len(), 3);

    let repo = decide(RenameChoice::Theirs);
    assert_eq!(repo.git(&["ls-files"]), "theirs");
    assert!(repo.read("theirs").starts_with("changed\n"));

    let repo = decide(RenameChoice::Both);
    assert_eq!(repo.git(&["ls-files"]), "ours\ntheirs");
    assert!(repo.read("ours").ends_with("\nlast\n"));
    assert!(repo.read("theirs").starts_with("first\n"));
}

#[test]
fn choosing_a_name_leaves_conflicting_content_as_an_ordinary_conflict() {
    let repo = renamed("ours", "theirs");
    let now = details(&repo, "ours");
    let rename = now.rename.unwrap();
    repo.write("theirs", "edited outside\n");
    let stale = repo
        .repo
        .resolve_rename(&rename, RenameChoice::Ours, &now.version);
    assert_eq!(stale.unwrap_err().code, ErrorCode::StalePlan);
    assert_eq!(repo.read("theirs"), "edited outside\n");
    // Mentioned whichever of the names is looked at
    let ConflictDetails { version, on_disk, .. } = details(&repo, "ours");
    assert_eq!(
        (&now.on_disk, &on_disk),
        (&OnDisk::AsGitLeftIt, &OnDisk::Changed(None))
    );
    repo.repo
        .resolve_rename(&rename, RenameChoice::Theirs, &version)
        .unwrap();
    assert_eq!(repo.git(&["ls-files"]), "theirs\ntheirs\ntheirs");
    let now = details(&repo, "theirs");
    assert_eq!(
        (now.kind, &now.on_disk),
        (ConflictKind::Text, &OnDisk::AsGitLeftIt)
    );
    assert_eq!(conflict_sides(&now), ("ours\n", "last\n", "theirs\n"));
    assert_eq!(now.theirs.unwrap().renamed_from.as_deref(), Some("a"));
}

#[test]
fn a_rename_on_one_side_is_mentioned() {
    let text = |last: &str| format!("{}{last}\n", "same\n".repeat(20));
    let repo = TestRepo::new();
    repo.commit("a", &text("last"), "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("a", &text("theirs"), "Theirs");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["mv", "a", "b"]);
    repo.commit("b", &text("ours"), "Ours");
    stops(&repo, &["merge", "topic"]);
    let now = details(&repo, "b");
    assert_eq!(now.rename, None);
    assert_eq!(now.ours.unwrap().renamed_from.as_deref(), Some("a"));
    assert_eq!(now.theirs.unwrap().renamed_from, None);
}

#[test]
fn links_and_binary_files_are_described() {
    let repo = TestRepo::new();
    repo.git(&["config", "core.symlinks", "true"]);
    let link = |target: &str, message: &str| {
        let oid = Git::at(repo.path())
            .writes()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(target)
            .run()
            .unwrap()
            .line();
        repo.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{oid},link"),
        ]);
        repo.write("image", format!("\0{message}"));
        repo.git(&["add", "image"]);
        repo.git(&["commit", "-qm", message]);
        repo.git(&["reset", "-q", "--hard"]);
    };
    link("base", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    link("to-topic", "Topic");
    repo.git(&["switch", "-q", "main"]);
    link("to-main", "Main work");
    stops(&repo, &["merge", "topic"]);
    let now = details(&repo, "link");
    assert_eq!(now.kind, ConflictKind::Link);
    let targets = [now.base, now.ours, now.theirs].map(|side| side.unwrap().link.unwrap());
    assert_eq!(targets, ["base", "to-main", "to-topic"]);
    assert_eq!(now.on_disk, OnDisk::AsGitLeftIt);
    let now = details(&repo, "image");
    assert_eq!(
        (now.kind, &now.on_disk),
        (ConflictKind::Binary, &OnDisk::AsGitLeftIt)
    );
    assert_eq!((now.ours.unwrap().size, now.theirs.unwrap().size), (10, 6));
    repo.write("image", "\0a third one");
    let now = details(&repo, "image");
    assert_eq!(now.on_disk, OnDisk::Changed(None));
    repo.repo
        .resolve_conflict_if("image", &Resolution::Worktree, Some(&now.version))
        .unwrap();
    assert_eq!(repo.git(&["cat-file", "-s", ":image"]), "12");
}

#[test]
fn a_submodule_names_its_commits() {
    let inner = TestRepo::new();
    let base = inner.commit("x", "1", "Inner base");
    let ours = inner.commit("x", "2", "Inner ours");
    inner.git(&["switch", "-qc", "side", &base]);
    let theirs = inner.commit("x", "3", "Inner theirs");
    let repo = TestRepo::new();
    let url = inner.path().to_string_lossy().into_owned();
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &url,
        "sub",
    ]);
    let sub = Git::at(repo.path().join("sub")).writes();
    let point = |id: &str, message: &str| {
        sub.clone().args(["checkout", "-q", id]).run().unwrap();
        repo.git(&["add", "sub"]);
        repo.git(&["commit", "-qm", message]);
    };
    point(&base, "Base");
    repo.git(&["switch", "-qc", "topic"]);
    point(&theirs, "Topic");
    repo.git(&["switch", "-q", "main"]);
    point(&ours, "Main");
    stops(&repo, &["merge", "topic"]);
    let now = details(&repo, "sub");
    assert_eq!(now.kind, ConflictKind::Submodule);
    let commit = |side: &Option<SideVersion>| side.clone().unwrap().commit.unwrap();
    assert_eq!(
        (commit(&now.ours).id, commit(&now.theirs).id),
        (ours.clone(), theirs.clone())
    );
    assert_eq!(commit(&now.theirs).subject, "Inner theirs");
    assert_eq!(now.on_disk, OnDisk::AsGitLeftIt);
    repo.repo
        .resolve_conflict_if("sub", &Resolution::Theirs, Some(&now.version))
        .unwrap();
    assert!(repo.git(&["ls-files", "-s", "sub"]).contains(&theirs));
    repo.repo.undo().unwrap();
    // Merged inside the submodule, which is the usual way out
    sub.clone()
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "merge",
            "-q",
            "-s",
            "ours",
            "--no-edit",
            &theirs,
        ])
        .run()
        .unwrap();
    let now = details(&repo, "sub");
    let merged = now.checked_out.clone().unwrap();
    assert_eq!(now.on_disk, OnDisk::Changed(None));
    repo.repo
        .resolve_conflict_if("sub", &Resolution::Worktree, Some(&now.version))
        .unwrap();
    assert!(repo.git(&["ls-files", "-s", "sub"]).contains(&merged.id));
}

#[test]
fn a_name_taken_by_git_is_not_misread() {
    // Several branches at the merged commit: the message says which one was meant
    let repo = diverged();
    repo.git(&["branch", "another", "topic"]);
    let _ = repo.repo.merge("topic", MergeMode::Auto).unwrap_err();
    let now = details(&repo, "f");
    assert_eq!(now.origin.theirs.name.as_deref(), Some("topic"));
    assert_eq!(now.file.theirs_label, "topic");
}
