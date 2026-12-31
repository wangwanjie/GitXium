//! Folders of tracked files that were replaced by a link. Git lists the files as deleted, while the disk still shows
//! files there: those behind the link, which belong to somebody else.

use std::{fs, os::unix::fs::symlink, path::PathBuf};

use crate::{
    candidate::CommitScope,
    commit::ResetMode,
    conflict::Resolution,
    error::ErrorCode,
    impact::Change,
    integrate::MergeMode,
    model::{DiffOptions, DiffSource, LineSelection},
    remote::PullMode,
    runner::Cancel,
    stash::StashOptions,
    testing::TestRepo,
};

/// `skills` with two files became a link to a folder outside, which has files of the same names.
fn linked(content: &str) -> (TestRepo, PathBuf) {
    let repo = TestRepo::new();
    repo.write("skills/a", "one\n");
    repo.write("skills/sub/b", "one\n");
    repo.write("other", "one\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "first"]);
    let shared = repo.sibling("shared");
    fs::create_dir_all(shared.join("sub")).unwrap();
    fs::write(shared.join("a"), content).unwrap();
    fs::write(shared.join("sub/b"), content).unwrap();
    fs::remove_dir_all(repo.path().join("skills")).unwrap();
    symlink(&shared, repo.path().join("skills")).unwrap();
    (repo, shared)
}

fn paths(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn status(repo: &TestRepo) -> String {
    // Without the prefix `line` would keep, since it only trims the end
    repo.git(&["status", "--porcelain", "-uall"])
}

const LINKED: &str = " D skills/a\n D skills/sub/b\n?? skills";
const CONTENTS: [&str; 2] = ["one\n", "something longer\n"];

/// Runs an operation in every variation, and expects undo to bring the link back and nothing to change behind it.
fn check(operation: impl Fn(&TestRepo), wanted: &str) {
    for content in CONTENTS {
        let (repo, shared) = linked(content);
        repo.write("other", "two\n");
        let before = status(&repo);
        operation(&repo);
        assert_eq!(status(&repo), wanted, "{content:?}");
        repo.repo.undo().unwrap();
        assert_eq!(status(&repo), before, "{content:?}");
        assert!(repo.path().join("skills").is_symlink());
        repo.repo.redo().unwrap();
        assert_eq!(status(&repo), wanted, "{content:?}");
        for name in ["a", "sub/b"] {
            assert_eq!(fs::read_to_string(shared.join(name)).unwrap(), content);
        }
    }
}

#[test]
fn unrelated_files_can_be_staged_and_unstaged() {
    check(
        |repo| repo.repo.stage(&paths(&["other"])).unwrap(),
        "M  other\n D skills/a\n D skills/sub/b\n?? skills",
    );
    let (repo, _) = linked("other content\n");
    repo.write("other", "two\n");
    repo.git(&["add", "other"]);
    repo.repo.unstage(&paths(&["other"])).unwrap();
    assert_eq!(status(&repo), format!(" M other\n{LINKED}"));
}

#[test]
fn removals_are_staged_one_by_one_or_by_folder() {
    check(
        |repo| repo.repo.stage(&paths(&["skills/a", "other"])).unwrap(),
        "M  other\nD  skills/a\n D skills/sub/b\n?? skills",
    );
    check(
        |repo| repo.repo.stage(&paths(&["skills/sub/"])).unwrap(),
        " M other\n D skills/a\nD  skills/sub/b\n?? skills",
    );
    let all = "M  other\nA  skills\nD  skills/a\nD  skills/sub/b";
    check(|repo| repo.repo.stage(&[]).unwrap(), all);
    check(
        |repo| {
            let chosen = ["skills/a", "skills/sub/b", "skills", "other"];
            repo.repo.stage(&paths(&chosen)).unwrap();
        },
        all,
    );
}

#[test]
fn an_unknown_file_behind_a_link_changes_nothing() {
    let (repo, _) = linked("x\n");
    let error = repo.repo.stage(&paths(&["skills/a", "skills/none"])).unwrap_err();
    assert!(error.message.contains("symbolic link"), "{}", error.message);
    assert_eq!(status(&repo), LINKED);
}

#[test]
fn staged_removals_are_taken_back() {
    let (repo, _) = linked("x\n");
    repo.repo.stage(&[]).unwrap();
    repo.repo
        .unstage(&paths(&["skills/a", "skills/sub/b", "skills"]))
        .unwrap();
    assert_eq!(status(&repo), LINKED);
}

#[test]
fn discarding_brings_the_folder_back() {
    let chosen = || paths(&["skills/a", "skills/sub/b", "skills"]);
    check(|repo| repo.repo.discard(&chosen()).unwrap(), " M other");
    check(|repo| repo.repo.discard(&[]).unwrap(), "");
    // As the window does it, with a preview that tells about the link
    check(
        |repo| {
            let change = Change::Discard {
                paths: paths(&["skills/a"]),
                staged: false,
            };
            let impact = repo.repo.inspect(&change).unwrap();
            let named: Vec<&str> = impact.files.iter().map(|file| file.path.as_str()).collect();
            assert_eq!(named, ["skills", "skills/a"]);
            repo.repo.carry_out(&change, &impact.state).unwrap();
        },
        " M other\n D skills/sub/b",
    );
}

#[test]
fn an_ignored_link_is_not_replaced() {
    let (repo, shared) = linked("one\n");
    fs::write(repo.path().join(".git/info/exclude"), "/skills\n").unwrap();
    for error in [
        repo.repo.discard(&paths(&["skills/a"])).unwrap_err(),
        repo.repo.stash_push(None, true).unwrap_err(),
    ] {
        assert_eq!(error.code, ErrorCode::DirtyWorktree);
    }
    // Staging leaves it alone
    repo.repo.stage(&paths(&["skills/a"])).unwrap();
    // The commit still has the files, and nothing has the link
    let error = repo.repo.guard_ignored("HEAD").unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    assert_eq!(fs::read_link(repo.path().join("skills")).unwrap(), shared);
}

#[test]
fn stashes_hold_the_link() {
    for include_untracked in [false, true] {
        for chosen in [vec![], paths(&["skills/a", "skills/sub/b"])] {
            check(
                |repo| {
                    repo.write("other", "one\n");
                    let options = StashOptions {
                        include_untracked,
                        paths: chosen.clone(),
                        ..StashOptions::default()
                    };
                    repo.repo.stash_with(&options).unwrap();
                    assert_eq!(status(repo), "");
                    repo.repo.stash_apply(0, true).unwrap();
                    assert_eq!(status(repo), LINKED);
                    repo.repo.undo().unwrap();
                    repo.repo.undo().unwrap();
                    assert_eq!(status(repo), LINKED);
                    repo.write("other", "two\n");
                    repo.repo.stage(&paths(&["other"])).unwrap();
                },
                "M  other\n D skills/a\n D skills/sub/b\n?? skills",
            );
        }
    }
}

#[test]
fn a_staged_link_is_stashed() {
    let (repo, _) = linked("x\n");
    repo.repo.stage(&[]).unwrap();
    let staged = status(&repo);
    repo.repo
        .stash_with(&StashOptions {
            paths: paths(&["skills"]),
            ..StashOptions::default()
        })
        .unwrap();
    assert_eq!(status(&repo), "");
    repo.repo.stash_apply(0, true).unwrap();
    assert_eq!(status(&repo), staged);
}

#[test]
fn a_new_file_behind_the_link_survives_stashing() {
    let (repo, shared) = linked("x\n");
    // Staged before the folder became a link
    let blob = repo.git(&["rev-parse", "HEAD:other"]);
    let entry = format!("100644,{blob},skills/new");
    repo.git(&["update-index", "--add", "--cacheinfo", &entry]);
    fs::write(shared.join("new"), "precious\n").unwrap();
    repo.repo.stash_push(None, true).unwrap();
    assert_eq!(status(&repo), "");
    assert_eq!(fs::read_to_string(shared.join("new")).unwrap(), "precious\n");
}

#[test]
fn chosen_removals_are_committed() {
    let (repo, _) = linked("x\n");
    let scope = CommitScope::Paths(paths(&["skills/a", "skills/sub/b", "skills"]));
    let candidate = repo
        .repo
        .candidate(&scope, &crate::runner::Cancel::new())
        .unwrap();
    let tree = repo_tree(&candidate);
    assert_eq!(tree, "other\nskills");
}

fn repo_tree(candidate: &crate::candidate::Candidate) -> String {
    candidate
        .repository()
        .git()
        .args(["ls-files"])
        .run()
        .unwrap()
        .text()
        .trim_end()
        .to_owned()
}

#[test]
fn parts_of_a_removed_file_are_never_written_behind_the_link() {
    let (repo, shared) = linked("theirs\n");
    let all = LineSelection::Hunks(vec![0]);
    let error = repo.repo.discard_lines("skills/a", &all).unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    let diff = repo
        .repo
        .file_diff(&DiffSource::Unstaged, "skills/a", DiffOptions::default())
        .unwrap();
    let error = repo
        .repo
        .stash_lines("skills/a", &all, &diff.hunks, None)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    assert!(repo.repo.stashes().unwrap().is_empty());
    assert!(repo.repo.open_for_edit("skills/a", None).is_err());
    assert_eq!(fs::read_to_string(shared.join("a")).unwrap(), "theirs\n");
    // The index can do it
    repo.repo.stage_lines("skills/a", &all).unwrap();
    assert_eq!(status(&repo), "D  skills/a\n D skills/sub/b\n?? skills");
}

#[test]
fn conflicts_are_resolved_without_touching_the_target() {
    let resolutions = [
        (Resolution::Delete, false),
        (Resolution::Worktree, false),
        (Resolution::Ours, true),
        (Resolution::Content("both\n".into()), true),
    ];
    for (resolution, writes) in resolutions {
        let repo = TestRepo::new();
        repo.commit("dir/f", "base\n", "base");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("dir/f", "theirs\n", "theirs");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("dir/f", "ours\n", "ours");
        let _ = repo.repo.merge("topic", MergeMode::Auto);
        let shared = repo.sibling("shared");
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("f"), "precious\n").unwrap();
        fs::remove_dir_all(repo.path().join("dir")).unwrap();
        symlink(&shared, repo.path().join("dir")).unwrap();
        repo.repo.resolve_conflict("dir/f", &resolution).unwrap();
        assert_eq!(repo.git(&["ls-files", "-u"]), "");
        assert_eq!(repo.path().join("dir").is_symlink(), !writes, "{resolution:?}");
        assert_eq!(fs::read_to_string(shared.join("f")).unwrap(), "precious\n");
    }
}

#[test]
fn undo_reaches_back_before_the_link() {
    let (repo, shared) = linked("x\n");
    repo.repo.discard(&[]).unwrap();
    repo.write("skills/a", "mine\n");
    repo.repo.discard(&paths(&["skills/a"])).unwrap();
    // Made outside, after the last operation
    fs::remove_dir_all(repo.path().join("skills")).unwrap();
    symlink(&shared, repo.path().join("skills")).unwrap();
    let _ = repo.repo.undo();
    assert_eq!(fs::read_to_string(shared.join("a")).unwrap(), "x\n");
}

/// Git can store neither pipes nor sockets, so one of them must not keep everything else from working.
#[test]
fn a_pipe_in_place_of_a_file_blocks_nothing_else() {
    let repo = TestRepo::new();
    repo.commit("pipe", "one\n", "first");
    repo.commit("other", "one\n", "second");
    fs::remove_file(repo.path().join("pipe")).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(repo.path().join("pipe"))
        .status()
        .unwrap();
    assert!(made.success());
    repo.write("other", "two\n");
    repo.repo.stage(&paths(&["other"])).unwrap();
    repo.repo.unstage(&paths(&["other"])).unwrap();
    let error = repo.repo.discard(&paths(&["pipe"])).unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
}

const SKILL: &str = ".tools/skills/adapt";

/// The upstream has a link and a file that exist here as well, but ignored. `target` and `text` are what is here.
fn ignored_here(target: &str, text: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("base", "base\n", "base");
    repo.add_origin();
    fs::create_dir_all(repo.path().join(".tools/skills")).unwrap();
    symlink("../../shared/adapt", repo.path().join(SKILL)).unwrap();
    repo.write("local.cfg", "same\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "theirs"]);
    repo.git(&["push", "-q", "origin", "main"]);
    repo.git(&["branch", "theirs"]);
    repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
    fs::create_dir_all(repo.path().join(".tools/skills")).unwrap();
    symlink(target, repo.path().join(SKILL)).unwrap();
    repo.write("local.cfg", text);
    fs::write(
        repo.path().join(".git/info/exclude"),
        format!("/{SKILL}\n/local.cfg\n"),
    )
    .unwrap();
    assert_eq!(status(&repo), "");
    repo
}

const PULLS: [PullMode; 4] = [
    PullMode::FastForward,
    PullMode::Merge,
    PullMode::NoFastForward,
    PullMode::Rebase,
];

#[test]
fn ignored_files_equal_to_the_upstream_do_not_block() {
    for mode in PULLS {
        let repo = ignored_here("../../shared/adapt", "same\n");
        repo.repo.pull(mode, &Cancel::new(), &mut |_| {}).unwrap();
        assert_eq!(repo.git(&["ls-files", SKILL, "local.cfg"]).lines().count(), 2);
        assert_eq!(status(&repo), "");
        assert_eq!(
            fs::read_link(repo.path().join(SKILL)).unwrap(),
            PathBuf::from("../../shared/adapt")
        );
        assert_eq!(repo.read("local.cfg"), "same\n");
    }
    let others: [fn(&TestRepo); 5] = [
        |repo| repo.repo.switch("theirs").unwrap(),
        |repo| repo.repo.checkout_detached("theirs").unwrap(),
        |repo| repo.repo.create_branch("new", Some("theirs"), true).unwrap(),
        |repo| repo.repo.merge("theirs", MergeMode::FastForwardOnly).unwrap(),
        |repo| repo.repo.reset("theirs", ResetMode::Hard).unwrap(),
    ];
    for operation in others {
        let repo = ignored_here("../../shared/adapt", "same\n");
        operation(&repo);
        assert_eq!(status(&repo), "");
        assert_eq!(repo.read("local.cfg"), "same\n");
    }
}

#[test]
fn ignored_files_that_differ_from_the_upstream_still_block() {
    for mode in PULLS {
        for (target, text, named, passed) in [
            ("../../mine/adapt", "same\n", SKILL, "local.cfg"),
            ("../../shared/adapt", "mine\n", "local.cfg", SKILL),
        ] {
            let repo = ignored_here(target, text);
            let error = repo.repo.pull(mode, &Cancel::new(), &mut |_| {}).unwrap_err();
            assert_eq!(error.code, ErrorCode::DirtyWorktree);
            assert!(error.message.contains(named), "{}", error.message);
            assert!(!error.message.contains(passed), "{}", error.message);
            assert_eq!(
                fs::read_link(repo.path().join(SKILL)).unwrap(),
                PathBuf::from(target)
            );
            assert_eq!(repo.read("local.cfg"), text);
        }
    }
}

#[test]
fn an_ignored_file_is_not_equal_to_a_link_with_the_same_text() {
    let repo = ignored_here("../../shared/adapt", "same\n");
    fs::remove_file(repo.path().join(SKILL)).unwrap();
    repo.write(SKILL, "../../shared/adapt");
    let error = repo.repo.guard_ignored("theirs").unwrap_err();
    assert!(error.message.contains(SKILL), "{}", error.message);
}
