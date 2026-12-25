use super::*;
use crate::testing::TestRepo;

/// Names that have to be quoted somewhere. Windows does not allow tabs in them.
const MOVED: &str = if cfg!(windows) {
    "数 moved to"
} else {
    "数 moved\tto"
};
const ODD: &str = if cfg!(windows) {
    "数 a[1] b"
} else {
    "数 a[1]\tb"
};

/// Every changed line of the hunk, or the whole file for `None`.
fn piece(plan: &SplitPlan, path: &str, hunk: Option<usize>) -> SplitPiece {
    let file = position(plan, path);
    let own = &plan.files[file];
    SplitPiece {
        file,
        header: hunk.is_none() && has_header(own),
        lines: if is_divisible(own) {
            changed_lines(own)
                .into_iter()
                .filter(|(ix, _)| hunk.is_none_or(|hunk| *ix == hunk))
                .collect()
        } else {
            vec![]
        },
    }
}

fn position(plan: &SplitPlan, path: &str) -> usize {
    let found = plan.files.iter().position(|file| file.change.path == path);
    found.unwrap_or_else(|| panic!("{path} is not in {:?}", plan.files))
}

fn part(message: &str, pieces: Vec<SplitPiece>) -> SplitPart {
    SplitPart {
        message: message.into(),
        pieces,
    }
}

fn numbered(changes: &[(usize, &str)]) -> String {
    (1..=30)
        .map(|line| {
            let changed = changes.iter().find(|(number, _)| *number == line);
            changed.map_or(format!("line {line}\n"), |(_, text)| format!("{text}\n"))
        })
        .collect()
}

/// Everything the user has in progress, down to the bytes of the index.
fn work_in_progress(repo: &TestRepo) -> (Vec<u8>, String, String, String) {
    (
        std::fs::read(repo.repo.git_dir().join("index")).unwrap(),
        repo.git(&["status", "--porcelain", "-uall"]),
        repo.git(&["diff", "HEAD"]),
        repo.git(&["diff"]),
    )
}

fn tree(repo: &TestRepo, revision: &str) -> String {
    repo.git(&["rev-parse", &format!("{revision}^{{tree}}")])
}

fn subjects(repo: &TestRepo) -> String {
    repo.git(&["log", "--reverse", "--format=%s"]).replace('\n', ",")
}

fn check(repo: &TestRepo) {
    repo.git(&["fsck", "--strict", "--no-dangling"]);
}

/// base, then one commit with everything in it, then two later ones.
fn mixed() -> (TestRepo, String) {
    let repo = TestRepo::new();
    repo.write("text", numbered(&[]));
    repo.write("moved from", numbered(&[(1, "moved")]));
    repo.write("tool.sh", "echo 1\necho 2\n");
    repo.write("gone", "a\nb\n");
    repo.write("bin", b"\0one");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "base"]);
    repo.write("text", numbered(&[(2, "two"), (3, "three"), (25, "late")]));
    repo.git(&["mv", "moved from", MOVED]);
    repo.write(MOVED, numbered(&[(1, "moved"), (28, "edited")]));
    repo.write("tool.sh", "echo 1\necho 3\n");
    repo.write("bin", b"\0two");
    repo.write("-new [1]", "x\ny");
    std::fs::remove_file(repo.path().join("gone")).unwrap();
    repo.git(&["add", "-A", "."]);
    repo.git(&["update-index", "--chmod=+x", "tool.sh"]);
    repo.git(&[
        "commit",
        "-qm",
        "everything\n\nWith a reason.",
        "--author=Author <author@example.com>",
        "--date=2001-02-03T04:05:06+0700",
    ]);
    let commit = repo.git(&["rev-parse", "HEAD"]);
    repo.commit(
        "text",
        &numbered(&[(2, "two"), (3, "three"), (25, "later")]),
        "after",
    );
    repo.commit("other", "x", "last");
    // The worktree of the file system may not know the executable bit that is in the commit
    repo.git(&["reset", "-q", "--hard"]);
    (repo, commit)
}

#[test]
fn files_blocks_and_lines_become_commits_of_their_own() {
    let (repo, commit) = mixed();
    // Work that has nothing to do with it, staged, not staged and untracked
    repo.write("other", "staged");
    repo.git(&["add", "other"]);
    repo.write("other", "not staged");
    repo.write("text", "rewritten");
    repo.write("untracked", "mine");
    let (before, trees) = (work_in_progress(&repo), tree(&repo, "HEAD"));
    let old = repo.git(&["rev-parse", "HEAD"]);
    let objects = repo.git(&["count-objects"]);

    let plan = repo.repo.split_plan(&commit).unwrap();
    assert_eq!(plan.basis.blockers, []);
    assert_eq!(plan.basis.later.len(), 2);
    let text = position(&plan, "text");
    let lines = changed_lines(&plan.files[text]);
    // "line 2" becomes "two", without the change of the next line
    let one_line: Vec<_> = lines
        .iter()
        .copied()
        .filter(|(hunk, line)| {
            let text = &plan.files[text].hunks[*hunk].lines[*line].text;
            text == "line 2" || text == "two"
        })
        .collect();
    let parts = [
        part(
            "one line",
            vec![SplitPiece {
                file: text,
                header: false,
                lines: one_line,
            }],
        ),
        part(
            "a block and a file",
            vec![piece(&plan, "text", Some(1)), piece(&plan, "bin", None)],
        ),
        part(
            "only the names",
            vec![
                SplitPiece {
                    lines: vec![],
                    ..piece(&plan, MOVED, None)
                },
                SplitPiece {
                    lines: vec![],
                    ..piece(&plan, "tool.sh", None)
                },
            ],
        ),
    ];
    let preview = repo
        .repo
        .split_preview(&plan, &parts, "the rest")
        .unwrap()
        .unwrap();
    assert_eq!(preview.len(), 4);
    assert_eq!(repo.git(&["count-objects"]), objects, "a preview writes nothing");
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);

    let result = repo.repo.split_commit(&plan, &parts, "the rest").unwrap();
    assert_eq!(result.after.len(), 4);
    assert_eq!(
        subjects(&repo),
        "base,one line,a block and a file,only the names,the rest,after,last"
    );
    assert_eq!(tree(&repo, "HEAD"), trees);
    assert_eq!(tree(&repo, "HEAD~2"), tree(&repo, &commit));
    assert_eq!(work_in_progress(&repo), before);
    let show = |revision: &str| repo.git(&["show", revision]);
    assert_eq!(show("HEAD~5:text"), numbered(&[(2, "two")]).trim_end());
    assert_eq!(
        show("HEAD~4:text"),
        numbered(&[(2, "two"), (25, "late")]).trim_end()
    );
    let names = |revision: &str| {
        repo.git(&["show", "--format=", "--name-status", "-M", revision])
            .replace('\t', " ")
    };
    assert_eq!(names("HEAD~4"), "M bin\nM text");
    assert!(names("HEAD~3").contains("R100 moved from"));
    let modes = repo.git(&["show", "--format=", "--raw", "HEAD~3", "--", "tool.sh"]);
    assert!(modes.contains(":100644 100755"), "{modes}");
    // Nobody but the committer is new
    let authors = repo.git(&["log", "-4", "--format=%an %ae %ad", "--date=iso", "HEAD~2"]);
    let expected = "Author author@example.com 2001-02-03 04:05:06 +0700";
    assert_eq!(authors.lines().collect::<HashSet<_>>(), HashSet::from([expected]));
    check(&repo);

    let journal = repo.repo.journal(5).unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].action, "commit.split");
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["rev-parse", "main"]), old);
    let after = work_in_progress(&repo);
    assert_eq!((after.1, after.2, after.3), (before.1, before.2, before.3));
}

#[test]
fn every_part_of_a_new_deleted_or_renamed_file_can_come_later() {
    let (repo, commit) = mixed();
    let plan = repo.repo.split_plan(&commit).unwrap();
    let first = |path: &str| SplitPiece {
        header: false,
        lines: changed_lines(&plan.files[position(&plan, path)])[..1].to_vec(),
        file: position(&plan, path),
    };
    let edit = piece(&plan, MOVED, Some(0));
    let parts = [
        part("halves", vec![first("-new [1]"), first("gone")]),
        // The content first, under the old name
        part("edit", vec![edit]),
    ];
    repo.repo
        .split_commit(&plan, &parts, &plan.basis.message)
        .unwrap();
    assert_eq!(repo.git(&["show", "HEAD~4:-new [1]"]), "x");
    assert_eq!(repo.git(&["show", "HEAD~4:gone"]), "b");
    assert!(repo.git(&["show", "HEAD~3:moved from"]).contains("edited"));
    assert_eq!(repo.git(&["show", "HEAD~2:-new [1]"]), "x\ny");
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B", "HEAD~2"]).trim_end(),
        "everything\n\nWith a reason."
    );
    check(&repo);
}

#[test]
fn refuses_what_does_not_add_up() {
    let (repo, commit) = mixed();
    let plan = repo.repo.split_plan(&commit).unwrap();
    let old = repo.git(&["rev-parse", "HEAD"]);
    let blocked = |parts: &[SplitPart], rest: &str| {
        let obstacle = repo.repo.split_preview(&plan, parts, rest).unwrap().unwrap_err();
        assert!(repo.repo.split_commit(&plan, parts, rest).is_err());
        obstacle
    };
    let bin = || piece(&plan, "bin", None);
    assert_eq!(blocked(&[part(" ", vec![bin()])], "r"), Obstacle::NoMessage(0));
    assert_eq!(blocked(&[part("a", vec![bin()])], "\n"), Obstacle::NoMessage(1));
    assert_eq!(
        blocked(&[part("a", vec![bin()]), part("b", vec![])], "r"),
        Obstacle::EmptyPart(1)
    );
    let all = plan
        .files
        .iter()
        .map(|file| piece(&plan, &file.change.path, None));
    assert_eq!(blocked(&[part("a", all.collect())], "r"), Obstacle::EmptyPart(1));
    let invalid = |pieces: Vec<SplitPiece>| {
        let error = repo
            .repo
            .split_preview(&plan, &[part("a", pieces)], "r")
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    };
    invalid(vec![bin(), bin()]);
    invalid(vec![SplitPiece { file: 99, ..bin() }]);
    invalid(vec![SplitPiece {
        lines: vec![(0, 0)],
        ..bin()
    }]);
    // An unchanged line
    invalid(vec![SplitPiece {
        lines: vec![(0, 0)],
        header: false,
        file: position(&plan, "text"),
    }]);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), old);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

#[test]
fn files_that_take_the_place_of_others_stay_together() {
    let repo = TestRepo::new();
    repo.commit("place", "a file", "base");
    repo.write("b", "x");
    std::fs::remove_file(repo.path().join("place")).unwrap();
    repo.write("place/inner", "in a folder now");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "swap"]);
    let plan = repo.repo.split_plan("HEAD").unwrap();
    let alone = [part("a", vec![piece(&plan, "place/inner", None)])];
    let obstacle = repo.repo.split_preview(&plan, &alone, "r").unwrap().unwrap_err();
    assert!(
        matches!(obstacle, Obstacle::Together { part: 0, .. }),
        "{obstacle:?}"
    );
    let both = [part(
        "a",
        vec![piece(&plan, "place/inner", None), piece(&plan, "place", None)],
    )];
    repo.repo.split_commit(&plan, &both, "b").unwrap();
    assert_eq!(
        repo.git(&["ls-tree", "-r", "--name-only", "HEAD~1"]),
        "place/inner"
    );
}

#[test]
fn renames_in_a_chain_are_not_mixed_up() {
    let repo = TestRepo::new();
    let text = |name: &str| (1..20).map(|line| format!("{name} {line}\n")).collect::<String>();
    repo.write("a", text("a"));
    repo.write("b", text("b"));
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "base"]);
    repo.git(&["mv", "b", "c"]);
    repo.git(&["mv", "a", "b"]);
    repo.git(&["commit", "-qm", "move on"]);
    let plan = repo.repo.split_plan("HEAD").unwrap();
    // Whether git sees renames here or a modification is up to git; the result must be right either way
    for file in &plan.files {
        let parts = [part("first", vec![piece(&plan, &file.change.path, None)])];
        if let Ok(preview) = repo.repo.split_preview(&plan, &parts, "second").unwrap() {
            assert_eq!(preview.len(), 2);
        }
    }
    let parts = [part("first", vec![piece(&plan, "c", None)])];
    if repo.repo.split_preview(&plan, &parts, "second").unwrap().is_ok() {
        repo.repo.split_commit(&plan, &parts, "second").unwrap();
        assert_eq!(repo.git(&["show", "HEAD~1:c"]), text("b").trim_end());
        check(&repo);
    }
}

#[test]
fn a_first_commit_and_a_detached_head_can_be_split() {
    let repo = TestRepo::new();
    repo.write("a", "a");
    repo.write("b", "b");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "both"]);
    repo.commit("c", "c", "third");
    repo.git(&["branch", "keeps"]);
    let old = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["checkout", "-q", "--detach"]);
    let plan = repo.repo.split_plan("HEAD~1").unwrap();
    assert_eq!(plan.basis.blockers, []);
    assert_eq!(plan.basis.kept_by, ["keeps", "main"]);
    let parts = [part("a", vec![piece(&plan, "a", None)])];
    repo.repo.split_commit(&plan, &parts, "b").unwrap();
    assert_eq!(subjects(&repo), "a,b,third");
    assert_eq!(repo.git(&["rev-parse", "main", "keeps"]), format!("{old}\n{old}"));
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), old);
}

#[test]
fn a_split_below_merges_keeps_them() {
    let repo = TestRepo::new();
    repo.commit("f", "1\n", "base");
    repo.write("a", "a");
    repo.write("b", "b");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "both"]);
    let both = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-qc", "side"]);
    repo.commit("f", "side\n", "side");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("f", "main\n", "main");
    assert!(
        repo.repo
            .merge("side", crate::integrate::MergeMode::Auto)
            .is_err()
    );
    repo.write("f", "by hand\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "merge"]);
    repo.commit("g", "g", "last");
    let tree_before = tree(&repo, "HEAD");
    let side = repo.git(&["rev-parse", "side"]);
    let plan = repo.repo.split_plan(&both).unwrap();
    assert_eq!(plan.basis.later.len(), 4);
    let parts = [part("a", vec![piece(&plan, "a", None)])];
    repo.repo.split_commit(&plan, &parts, "b").unwrap();
    assert_eq!(tree(&repo, "HEAD"), tree_before);
    assert_eq!(repo.git(&["show", "HEAD~1:f"]), "by hand");
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "7");
    // Another branch never moves along, whatever the settings say
    assert_eq!(repo.git(&["rev-parse", "side"]), side);
    // A merge itself has no single change to divide
    let plan = repo.repo.split_plan("HEAD~1").unwrap();
    assert!(plan.basis.blockers.contains(&EditBlocker::Merge));
}

#[test]
fn an_outdated_or_blocked_plan_changes_nothing() {
    let (repo, commit) = mixed();
    let plan = repo.repo.split_plan(&commit).unwrap();
    let parts = [part("a", vec![piece(&plan, "bin", None)])];
    let stale = |change: &dyn Fn()| {
        change();
        let head = repo.git(&["rev-parse", "HEAD"]);
        let error = repo.repo.split_commit(&plan, &parts, "r").unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    };
    stale(&|| drop(repo.git(&["switch", "-qc", "elsewhere"])));
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["branch", "-D", "elsewhere"]);
    stale(&|| drop(repo.commit("new", "new", "by an agent")));
    repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
    // Somebody pushed in the meantime
    stale(&|| drop(repo.add_origin()));
    let blockers = |commit: &str| repo.repo.split_plan(commit).unwrap().basis.blockers;
    assert_eq!(blockers(&commit), [EditBlocker::Published]);
    let plan = repo.repo.split_plan(&commit).unwrap();
    let error = repo.repo.split_commit(&plan, &parts, "r").unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    repo.commit("one", "one line", "single");
    assert_eq!(blockers("HEAD"), [EditBlocker::NothingToSplit]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "empty"]);
    assert_eq!(blockers("HEAD"), [EditBlocker::NothingToSplit]);
    let other = repo.sibling("other");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "--force",
        &other.to_string_lossy(),
        "main",
    ]);
    assert!(matches!(blockers("HEAD")[..], [EditBlocker::OtherWorktree(_)]));
}

#[test]
fn signatures_go_and_hooks_and_settings_do_nothing() {
    let (repo, commit) = mixed();
    // A signature need not be valid to be one
    let raw = repo.git(&["cat-file", "commit", &commit]);
    let signed = raw.replacen(
        "\n\n",
        "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\nkey value\n\n",
        1,
    );
    let signed = crate::runner::Git::at(repo.path())
        .writes()
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(format!("{signed}\n"))
        .run()
        .unwrap()
        .line();
    repo.git(&["reset", "-q", "--soft", &signed]);
    repo.git(&["reset", "-q", "--hard"]);
    repo.git(&["branch", "along", "HEAD"]);
    repo.git(&["config", "rebase.updateRefs", "true"]);
    repo.git(&["config", "commit.gpgSign", "true"]);
    for hook in [
        "pre-commit",
        "commit-msg",
        "post-commit",
        "post-rewrite",
        "pre-rebase",
    ] {
        repo.write(
            &format!(".git/hooks/{hook}"),
            "#!/bin/sh\necho x >> \"$(git rev-parse --git-dir)/ran\"\nexit 1\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = repo.path().join(".git/hooks").join(hook);
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let plan = repo.repo.split_plan("HEAD").unwrap();
    assert_eq!(plan.basis.signed, 1);
    assert_eq!(plan.basis.kept_by, ["along"]);
    let parts = [part("a", vec![piece(&plan, "bin", None)])];
    repo.repo.split_commit(&plan, &parts, "r").unwrap();
    assert_eq!(repo.git(&["rev-parse", "along"]), signed);
    assert!(!repo.path().join(".git/ran").exists());
    let last = repo.git(&["cat-file", "commit", "HEAD"]);
    assert!(
        last.contains("\nkey value\n") && !last.contains("gpgsig"),
        "{last}"
    );
    assert!(!repo.git(&["cat-file", "commit", "HEAD~1"]).contains("key value"));
}

#[test]
fn an_old_encoding_survives() {
    let repo = TestRepo::new();
    repo.commit("base", "x", "base");
    repo.write("a", "a");
    repo.write("b", "b");
    repo.git(&["add", "."]);
    let tree = repo.git(&["write-tree"]);
    let mut raw = format!("tree {tree}\nparent {}\n", repo.git(&["rev-parse", "HEAD"])).into_bytes();
    raw.extend(b"author J\xfcrgen <j@example.com> 981147906 +0700\n");
    raw.extend(b"committer J\xfcrgen <j@example.com> 981147906 +0700\nencoding ISO-8859-1\n\nf\xfcr\n");
    let id = crate::runner::Git::at(repo.path())
        .writes()
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(raw)
        .run()
        .unwrap()
        .line();
    repo.git(&["reset", "-q", "--hard", &id]);
    let plan = repo.repo.split_plan("HEAD").unwrap();
    assert_eq!(plan.basis.message, "für");
    let parts = [part("häuser", vec![piece(&plan, "a", None)])];
    repo.repo.split_commit(&plan, &parts, "für").unwrap();
    let log = repo.git(&["log", "-2", "--encoding=UTF-8", "--format=%an %s"]);
    assert_eq!(log, "Jürgen für\nJürgen häuser");
}

// ---- Staged changes into an older commit ----

/// Three files with one commit each on top of a base.
fn series() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("text", &numbered(&[]), "base");
    repo.commit("text", &numbered(&[(5, "five")]), "first");
    repo.commit("text", &numbered(&[(5, "five"), (20, "twenty")]), "second");
    repo.commit("other", "x\n", "third");
    repo
}

#[test]
fn staged_changes_join_an_older_commit() {
    let repo = series();
    repo.write("text", numbered(&[(5, "FIVE"), (20, "twenty")]));
    repo.write("added", b"\0binary");
    repo.git(&["add", "."]);
    repo.write(
        "text",
        numbered(&[(5, "FIVE"), (20, "twenty"), (30, "not staged")]),
    );
    repo.write("untracked", "mine");
    let old = repo.git(&["rev-parse", "HEAD"]);
    // Writes to the index as well, so it comes first
    let staged = repo.git(&["write-tree"]);
    let (index, unstaged, status) = (
        std::fs::read(repo.repo.git_dir().join("index")).unwrap(),
        repo.git(&["diff"]),
        repo.git(&["status", "--porcelain"]),
    );
    let plan = repo.repo.amend_plan("HEAD~2").unwrap();
    assert_eq!(plan.basis.blockers, []);
    assert_eq!(plan.files.len(), 2);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    let result = repo.repo.amend_into(&plan).unwrap();
    assert_eq!(result.after[0].subject, "first");
    assert_eq!(subjects(&repo), "base,first,second,third");
    assert_eq!(
        repo.git(&["show", "HEAD~2:text"]),
        numbered(&[(5, "FIVE")]).trim_end()
    );
    assert_eq!(
        repo.git(&["show", "HEAD~2", "--format=", "--name-only"]),
        "added\ntext"
    );
    assert_eq!(repo.git(&["show", "HEAD~1", "--format=", "--name-only"]), "text");
    assert_eq!(tree(&repo, "HEAD"), staged);
    assert_eq!(std::fs::read(repo.repo.git_dir().join("index")).unwrap(), index);
    assert_eq!(repo.git(&["diff"]), unstaged);
    assert_eq!(repo.git(&["status", "--porcelain"]), " M text\n?? untracked");
    check(&repo);
    let journal = repo.repo.journal(5).unwrap();
    assert_eq!(
        (journal.len(), journal[0].action.as_str()),
        (1, "commit.amend_into")
    );
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["rev-parse", "main"]), old);
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
    assert_eq!(repo.git(&["diff"]), unstaged);
}

#[test]
fn a_conflict_is_found_before_anything_changes() {
    let repo = series();
    repo.write("text", numbered(&[(5, "five"), (20, "TWENTY")]));
    repo.git(&["add", "."]);
    let old = repo.git(&["rev-parse", "HEAD"]);
    // The line only became "twenty" in the second commit
    let plan = repo.repo.amend_plan("HEAD~2").unwrap();
    let [EditBlocker::Obstacle(Obstacle::Conflict { files, .. })] = &plan.basis.blockers[..] else {
        panic!("{:?}", plan.basis.blockers);
    };
    assert_eq!(files, &["text"]);
    let error = repo.repo.amend_into(&plan).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    // Into the commit that wrote it, it fits
    let plan = repo.repo.amend_plan("HEAD~1").unwrap();
    assert_eq!(plan.basis.blockers, []);
    // Taking a commit back completely leaves nothing of it
    repo.write("text", numbered(&[(5, "five")]));
    repo.git(&["add", "."]);
    let blockers = |commit: &str| repo.repo.amend_plan(commit).unwrap().basis.blockers;
    assert!(matches!(
        blockers("HEAD~1")[..],
        [EditBlocker::Obstacle(Obstacle::Emptied(_))]
    ));
    // The file only came later, so the older commit has nothing to remove
    repo.git(&["reset", "-q", "--hard"]);
    repo.git(&["rm", "-q", "other"]);
    assert_eq!(
        blockers("HEAD~1"),
        [EditBlocker::Obstacle(Obstacle::OtherResult(vec!["other".into()]))]
    );
    repo.git(&["reset", "-q", "--hard"]);
    assert_eq!(blockers("HEAD~1"), [EditBlocker::NothingStaged]);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), old);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

#[test]
fn an_outdated_amendment_changes_nothing() {
    let repo = series();
    repo.write("new", "1");
    repo.git(&["add", "new"]);
    let plan = repo.repo.amend_plan("HEAD~1").unwrap();
    let stale = |change: &dyn Fn()| {
        change();
        let head = repo.git(&["rev-parse", "HEAD"]);
        let error = repo.repo.amend_into(&plan).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    };
    stale(&|| {
        repo.write("newer", "2");
        repo.git(&["add", "newer"]);
    });
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    repo.git(&["reset", "-q", "--", "newer"]);
    // What is not staged is not part of the plan
    repo.write("text", "edited");
    repo.repo.amend_into(&plan).unwrap();
    assert_eq!(repo.read("text"), "edited");
    stale(&|| ());
    assert_eq!(repo.repo.journal(5).unwrap().len(), 1);
}

#[test]
fn an_amendment_reaches_through_a_merge_and_shows_secrets() {
    let repo = TestRepo::new();
    repo.commit("f", "1\n", "base");
    repo.git(&["switch", "-qc", "side"]);
    let topic = repo.commit("topic", "topic\n", "topic");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("f", "2\n", "main");
    repo.git(&["merge", "-q", "--no-ff", "--no-edit", "side"]);
    let main = repo.git(&["rev-parse", "HEAD~1"]);
    repo.write("topic", "topic, corrected\n");
    repo.write("key", format!("AKIA{}\n", "Q3EGWXYZ12345678"));
    repo.git(&["add", "."]);
    let plan = repo.repo.amend_plan(&topic).unwrap();
    assert_eq!(plan.basis.blockers, []);
    assert!(!plan.findings.is_empty());
    repo.repo.amend_into(&plan).unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(repo.git(&["show", "HEAD^2:topic"]), "topic, corrected");
    // The other side did not change, so it is the same commit as before
    assert_eq!(repo.git(&["rev-parse", "HEAD^1"]), main);
}

#[test]
fn staged_renames_and_modes_join_an_older_commit() {
    let repo = series();
    repo.write("tool", "echo 1\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "tool"]);
    repo.commit("last", "x", "last");
    repo.git(&["mv", "tool", ODD]);
    repo.git(&["update-index", "--chmod=+x", ODD]);
    let status = repo.git(&["diff"]);
    let staged = repo.git(&["write-tree"]);
    let plan = repo.repo.amend_plan("HEAD~1").unwrap();
    assert_eq!(plan.basis.blockers, []);
    repo.repo.amend_into(&plan).unwrap();
    assert_eq!(tree(&repo, "HEAD"), staged);
    assert_eq!(repo.git(&["diff"]), status);
    let files = repo.git(&["show", "--format=", "--raw", "HEAD~1"]);
    assert!(
        files.contains(":000000 100755") && !files.contains("\ttool"),
        "{files}"
    );
    // Before the file existed there is nothing to rename
    repo.git(&["reset", "-q", "--hard"]);
    repo.git(&["mv", "last", "moved"]);
    let plan = repo.repo.amend_plan("HEAD~2").unwrap();
    assert!(matches!(plan.basis.blockers[..], [EditBlocker::Obstacle(_)]));
}

#[test]
fn works_with_longer_object_ids() {
    let repo = TestRepo::new();
    let path = repo.sibling("sha256");
    let git = |args: &[&str]| {
        let git = crate::runner::Git::at(&path).writes().args(args).run();
        git.unwrap_or_else(|error| panic!("{args:?}: {error}")).line()
    };
    let target = path.to_string_lossy().into_owned();
    repo.git(&["init", "-q", "-b", "main", "--object-format=sha256", &target]);
    git(&["config", "user.name", "a"]);
    git(&["config", "user.email", "a@example.com"]);
    git(&["config", "commit.gpgSign", "false"]);
    for (name, message) in [("base", "base"), ("later", "later")] {
        std::fs::write(path.join(name), "x").unwrap();
        std::fs::write(path.join(format!("{name}2")), "x").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", message]);
    }
    let own = Repository::open(&path).unwrap();
    let plan = own.split_plan("HEAD~1").unwrap();
    let parts = [part("a", vec![piece(&plan, "base", None)])];
    own.split_commit(&plan, &parts, "b").unwrap();
    std::fs::remove_file(path.join("base")).unwrap();
    git(&["add", "-A"]);
    let plan = own.amend_plan("HEAD~1").unwrap();
    assert_eq!(plan.basis.blockers, []);
    own.amend_into(&plan).unwrap();
    assert_eq!(git(&["log", "--reverse", "--format=%s"]), "a\nb\nlater");
    assert_eq!(git(&["status", "--porcelain"]), "");
}

#[test]
fn a_shallow_end_is_not_mistaken_for_a_first_commit() {
    let (repo, _) = mixed();
    let path = repo.sibling("shallow");
    let source = format!("file://{}", repo.path().display());
    repo.git(&["clone", "-q", "--depth=3", &source, &path.to_string_lossy()]);
    let shallow = Repository::open(&path).unwrap();
    shallow
        .git()
        .writes()
        .args(["remote", "remove", "origin"])
        .run()
        .unwrap();
    let plan = shallow.split_plan("HEAD~2").unwrap();
    assert_eq!(plan.basis.blockers, [EditBlocker::Shallow]);
}
