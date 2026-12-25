//! Every operation is run, undone and redone; the state is compared through git and the disk, not through snapshots.

mod reuse;
mod tips;

use std::{collections::BTreeMap, fs, path::Path};

use crate::{
    commit::{CommitOptions, ResetMode},
    conflict::Resolution,
    error::ErrorCode,
    impact::Change,
    integrate::{MergeMode, RebaseAction, RebaseStep},
    model::Actor,
    remote::{PullMode, PushOptions},
    repo::Repository,
    runner::{Cancel, Git},
    testing::TestRepo,
};

/// Everything a user could notice, except reflogs and timestamps.
type Fingerprint = BTreeMap<String, Vec<u8>>;

fn files(root: &Path, dir: &Path, found: &mut Fingerprint) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            files(root, &path, found);
        } else if metadata.is_symlink() {
            let target = fs::read_link(&path).unwrap();
            found.insert(
                format!("link {name}"),
                target.to_string_lossy().into_owned().into_bytes(),
            );
        } else {
            #[cfg(unix)]
            let executable = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o100 != 0;
            #[cfg(not(unix))]
            let executable = false;
            found.insert(
                format!("file {name} {executable}"),
                fs::read(&path).unwrap_or_default(),
            );
        }
    }
}

fn fingerprint(repo: &Repository) -> Fingerprint {
    let mut found = Fingerprint::new();
    if !repo.is_bare() {
        files(repo.root(), repo.root(), &mut found);
    }
    let mut ask = |name: &str, args: &[&str]| {
        let output = repo.git().args(args).output().unwrap();
        found.insert(format!("git {name}"), output.stdout);
    };
    if !repo.is_bare() {
        ask("index", &["ls-files", "-s", "-v", "-z"]);
        ask(
            "status",
            &["status", "--porcelain=v2", "-z", "--untracked-files=all"],
        );
        ask("worktrees", &["worktree", "list", "--porcelain"]);
    }
    ask("head", &["symbolic-ref", "-q", "HEAD"]);
    ask("commit", &["rev-parse", "HEAD"]);
    ask(
        "refs",
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname) %(symref)",
            // Naming what counts: `--exclude` loses other refs with reftable before Git 2.48
            "refs/heads",
            "refs/remotes",
            "refs/tags",
            "refs/stash",
            "refs/notes",
        ],
    );
    ask("stash", &["stash", "list", "--format=%H %gs"]);
    found.insert(
        "config".into(),
        fs::read(repo.common_dir().join("config")).unwrap(),
    );
    for name in [
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "SQUASH_MSG",
        "rebase-merge/git-rebase-todo",
        "rebase-merge/done",
        "rebase-merge/orig-head",
        "sequencer/todo",
    ] {
        if let Ok(data) = fs::read(repo.git_dir().join(name)) {
            found.insert(format!("ongoing {name}"), data);
        }
    }
    found
}

#[track_caller]
fn assert_same(actual: &Fingerprint, expected: &Fingerprint, what: &str) {
    for key in actual.keys().chain(expected.keys()) {
        let show = |value: Option<&Vec<u8>>| value.map(|value| String::from_utf8_lossy(value).into_owned());
        assert_eq!(show(actual.get(key)), show(expected.get(key)), "{what}: {key}");
    }
}

/// Runs, undoes, redoes and undoes again, comparing every step; ends in the state after the operation.
#[track_caller]
fn cycle_repo(repo: &Repository, what: &str, run: impl FnOnce(&Repository)) {
    let before = fingerprint(repo);
    run(repo);
    let after = fingerprint(repo);
    assert_ne!(before, after, "{what} changed nothing");
    let step = |name: &str, result: crate::Result<crate::model::JournalEntry>| {
        result.unwrap_or_else(|error| panic!("{name} {what}: {error:?}"));
    };
    step("undo", repo.undo());
    assert_same(&fingerprint(repo), &before, &format!("undo {what}"));
    step("redo", repo.redo());
    assert_same(&fingerprint(repo), &after, &format!("redo {what}"));
    step("undo", repo.undo());
    assert_same(&fingerprint(repo), &before, &format!("second undo {what}"));
    step("redo", repo.redo());
    assert_same(&fingerprint(repo), &after, &format!("second redo {what}"));
}

#[track_caller]
fn cycle(repo: &TestRepo, what: &str, run: impl FnOnce(&Repository)) {
    cycle_repo(&repo.repo, what, run);
}

/// Staged, unstaged, untracked, deleted, ignored, executable and linked files all at once.
fn busy() -> TestRepo {
    let repo = TestRepo::new();
    repo.write(".gitignore", "*.log\nbuild/\n");
    repo.write("目录/文件 a.txt", "一\n二\n三\n");
    repo.write("b.txt", "1\n2\n3\n");
    repo.write("gone.txt", "bye\n");
    repo.write("run.sh", "#!/bin/sh\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "first"]);
    repo.commit("c.txt", "c\n", "second");
    repo.write("目录/文件 a.txt", "一\n贰\n三\n");
    repo.git(&["add", "-A"]);
    repo.write("目录/文件 a.txt", "一\n贰\n叁");
    repo.write("b.txt", b"1\r\n2\n\xff\xfe");
    fs::remove_file(repo.path().join("gone.txt")).unwrap();
    repo.write("new/deep/untracked.txt", "untracked\n");
    repo.write("empty", "");
    repo.write("debug.log", "ignored\n");
    repo.write("build/out.o", "ignored\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::os::unix::fs::symlink("b.txt", repo.path().join("link")).unwrap();
        fs::set_permissions(repo.path().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    repo
}

fn paths(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

fn commit(repo: &Repository, message: &str) {
    repo.commit(message, &CommitOptions::default()).unwrap();
}

#[test]
fn undoes_staging_and_discarding() {
    let repo = busy();
    cycle(&repo, "stage one", |repo| repo.stage(&paths(&["b.txt"])).unwrap());
    cycle(&repo, "stage all", |repo| repo.stage(&[]).unwrap());
    cycle(&repo, "unstage one", |repo| {
        repo.unstage(&paths(&["目录/文件 a.txt"])).unwrap();
    });
    cycle(&repo, "unstage all", |repo| repo.unstage(&[]).unwrap());
    cycle(&repo, "discard one", |repo| {
        repo.discard(&paths(&["b.txt"])).unwrap()
    });
    cycle(&repo, "discard folder", |repo| {
        repo.discard(&paths(&["new"])).unwrap()
    });
    cycle(&repo, "discard all", |repo| repo.discard(&[]).unwrap());
    assert_eq!(repo.read("debug.log"), "ignored\n");
    assert_eq!(repo.read("build/out.o"), "ignored\n");
}

#[test]
fn undoes_commits_and_resets() {
    let repo = busy();
    cycle(&repo, "commit", |repo| commit(repo, "message"));
    cycle(&repo, "amend", |repo| {
        let options = CommitOptions {
            amend: true,
            ..CommitOptions::default()
        };
        repo.commit("other", &options).unwrap();
    });
    cycle(&repo, "soft reset", |repo| {
        repo.reset("HEAD~1", ResetMode::Soft).unwrap()
    });
    cycle(&repo, "mixed reset", |repo| {
        repo.reset("HEAD~1", ResetMode::Mixed).unwrap();
    });
    cycle(&repo, "hard reset", |repo| {
        repo.reset("HEAD", ResetMode::Hard).unwrap()
    });
    cycle(&repo, "identity", |repo| {
        repo.set_identity("新名字", "new@example.com", false).unwrap();
    });
}

#[test]
fn undoes_restoring_a_version() {
    let repo = busy();
    cycle(&repo, "restore version", |repo| {
        repo.restore_version("HEAD~1").unwrap();
    });
    assert!(!repo.path().join("c.txt").exists());
}

#[test]
fn undoes_branch_and_tag_changes() {
    let repo = busy();
    cycle(&repo, "create", |repo| {
        repo.create_branch("topic", None, false).unwrap()
    });
    cycle(&repo, "create and switch", |repo| {
        repo.create_branch("feature/一", None, true).unwrap();
    });
    // A folder of branches takes the place of a branch
    cycle(&repo, "rename", |repo| {
        repo.rename_branch("topic", "topic/deep").unwrap()
    });
    cycle(&repo, "switch", |repo| repo.switch("main").unwrap());
    cycle(&repo, "upstream", |repo| {
        repo.set_upstream("topic/deep", Some("main")).unwrap();
    });
    cycle(&repo, "unset upstream", |repo| {
        repo.set_upstream("topic/deep", None).unwrap()
    });
    cycle(&repo, "delete", |repo| {
        repo.delete_branch("topic/deep", true).unwrap()
    });
    cycle(&repo, "light tag", |repo| {
        repo.create_tag("v1", "HEAD", None).unwrap()
    });
    cycle(&repo, "tag", |repo| {
        repo.create_tag("v2", "HEAD~1", Some("说明\n\n正文")).unwrap()
    });
    cycle(&repo, "delete tag", |repo| repo.delete_tag("v2").unwrap());
    cycle(&repo, "delete light tag", |repo| repo.delete_tag("v1").unwrap());
    repo.repo.stage(&[]).unwrap();
    commit(&repo.repo, "all");
    cycle(&repo, "detach", |repo| repo.checkout_detached("HEAD~1").unwrap());
    repo.write("d.txt", "d");
    repo.repo.stage(&[]).unwrap();
    cycle(&repo, "commit while detached", |repo| commit(repo, "detached"));
}

#[test]
fn restores_collected_tag_objects() {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    repo.git(&["tag", "-a", "-m", "inner", "inner"]);
    repo.git(&["tag", "-a", "-m", "outer", "outer", "inner"]);
    let before = fingerprint(&repo.repo);
    repo.repo.delete_tag("inner").unwrap();
    repo.repo.delete_tag("outer").unwrap();
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "-q", "--prune=now"]);
    repo.repo.undo().unwrap();
    repo.repo.undo().unwrap();
    assert_same(&fingerprint(&repo.repo), &before, "tags after gc");
    repo.git(&["fsck", "--strict"]);
}

#[test]
fn snapshots_survive_garbage_collection() {
    let repo = busy();
    repo.git(&["tag", "blob-tag", "HEAD:b.txt"]);
    let side = repo.git(&["commit-tree", "-p", "HEAD", "-m", "only here", "HEAD~1^{tree}"]);
    repo.git(&["branch", "side", &side]);
    let before = fingerprint(&repo.repo);
    repo.repo.delete_branch("side", true).unwrap();
    repo.repo.discard(&[]).unwrap();
    repo.repo.reset("HEAD~1", ResetMode::Hard).unwrap();
    repo.git(&["update-ref", "-d", "ORIG_HEAD"]);
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "-q", "--prune=now"]);
    for _ in 0..3 {
        repo.repo.undo().unwrap();
    }
    assert_same(&fingerprint(&repo.repo), &before, "after gc");
}

#[test]
fn undoes_stash_operations() {
    let repo = busy();
    cycle(&repo, "stash", |repo| {
        repo.stash_push(Some("第一个"), true).unwrap()
    });
    repo.write("b.txt", "more\n");
    cycle(&repo, "second stash", |repo| {
        repo.stash_push(None, false).unwrap()
    });
    cycle(&repo, "drop older", |repo| repo.stash_drop(1).unwrap());
    repo.repo.undo().unwrap();
    cycle(&repo, "drop newest", |repo| repo.stash_drop(0).unwrap());
    cycle(&repo, "apply", |repo| repo.stash_apply(0, false).unwrap());
    repo.repo.undo().unwrap();
    cycle(&repo, "pop", |repo| repo.stash_apply(0, true).unwrap());
}

/// Two branches that conflict in `a.txt`; `main` is checked out.
fn diverged() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n2\n3\n", "base");
    repo.commit("other.txt", "x\n", "more");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("a.txt", "1\ntopic\n3\n", "topic change");
    repo.commit("t.txt", "t\n", "topic file");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("a.txt", "1\nmain\n3\n", "main change");
    repo.write("untracked 文件.txt", "keep me");
    repo
}

#[test]
fn undoes_a_conflicted_merge_at_every_step() {
    let repo = diverged();
    cycle(&repo, "merge", |repo| {
        let error = repo.merge("topic", MergeMode::Auto).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
    });
    cycle(&repo, "resolve", |repo| {
        repo.resolve_conflict("a.txt", &Resolution::Content("1\nboth\n3\n".into()))
            .unwrap();
    });
    cycle(&repo, "continue", |repo| repo.continue_ongoing().unwrap());
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
    for _ in 0..2 {
        repo.repo.undo().unwrap();
    }
    cycle(&repo, "abort", |repo| repo.abort_ongoing().unwrap());
}

#[test]
fn undoes_rebase_cherry_pick_and_revert() {
    let repo = diverged();
    cycle(&repo, "rebase", |repo| {
        assert_eq!(repo.rebase("topic").unwrap_err().code, ErrorCode::Conflict);
    });
    cycle(&repo, "resolve", |repo| {
        repo.resolve_conflict("a.txt", &Resolution::Theirs).unwrap();
    });
    cycle(&repo, "continue", |repo| repo.continue_ongoing().unwrap());
    for _ in 0..3 {
        repo.repo.undo().unwrap();
    }
    cycle(&repo, "clean pick", |repo| {
        repo.cherry_pick(&["topic".into()]).unwrap();
    });
    cycle(&repo, "conflicting picks", |repo| {
        let commits = ["topic~1".to_owned(), "topic".to_owned()];
        assert_eq!(repo.cherry_pick(&commits).unwrap_err().code, ErrorCode::Conflict);
    });
    cycle(&repo, "skip", |repo| {
        repo.skip_ongoing().map(drop).unwrap_or_default()
    });
    repo.repo.undo().unwrap();
    cycle(&repo, "abort", |repo| repo.abort_ongoing().unwrap());
    cycle(&repo, "squash", |repo| {
        let steps = [
            RebaseStep {
                action: RebaseAction::Pick,
                commit: repo.resolve("HEAD~1").unwrap(),
                message: None,
            },
            RebaseStep {
                action: RebaseAction::Squash,
                commit: repo.resolve("HEAD").unwrap(),
                message: Some("合并后的说明".into()),
            },
        ];
        repo.rebase_interactive("HEAD~2", &steps).unwrap();
    });
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "合并后的说明");
    cycle(&repo, "revert", |repo| repo.revert(&["HEAD".into()]).unwrap());
}

fn quiet(_: crate::remote::Progress) {}

#[test]
fn undoes_remote_operations_locally() {
    let repo = busy();
    let origin = repo.add_origin();
    let url = origin.to_string_lossy().into_owned();
    cycle(&repo, "add remote", |repo| {
        repo.add_remote("backup", &url).unwrap()
    });
    cycle(&repo, "change url", |repo| {
        repo.set_remote_url("backup", "https://example.com/x.git")
            .unwrap();
    });
    cycle(&repo, "remove remote", |repo| {
        repo.remove_remote("backup").unwrap()
    });
    cycle(&repo, "remove origin", |repo| {
        repo.remove_remote("origin").unwrap()
    });
    repo.repo.undo().unwrap();

    let other = repo.sibling("other");
    Git::bare()
        .writes()
        .arg("clone")
        .args([&origin, &other])
        .run()
        .unwrap();
    let colleague = |args: &[&str]| {
        Git::at(&other)
            .writes()
            .args(["-c", "user.name=o", "-c", "user.email=o@example.com"])
            .args(args)
            .run()
            .unwrap();
    };
    fs::write(other.join("remote.txt"), "remote\n").unwrap();
    colleague(&["add", "-A"]);
    colleague(&["commit", "-qm", "remote work"]);
    colleague(&["push", "-q"]);
    cycle(&repo, "pull", |repo| {
        repo.pull(PullMode::FastForward, &Cancel::new(), &mut quiet)
            .unwrap();
    });
}

#[test]
fn undo_skips_remote_operations_and_reverts_local_ones() {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    repo.add_origin();
    repo.write("a", "b");
    repo.repo.stage(&[]).unwrap();
    commit(&repo.repo, "two");
    let pushed = repo.git(&["rev-parse", "HEAD"]);
    repo.repo
        .push(&PushOptions::default(), &Cancel::new(), &mut quiet)
        .unwrap();
    repo.repo.fetch(None, &Cancel::new(), &mut quiet).unwrap();
    let journal = repo.repo.journal(10).unwrap();
    assert_eq!(journal[0].action, "fetch");
    assert!(!journal[1].undoable, "a push cannot be taken back");
    assert_eq!(repo.repo.undo().unwrap().target, "commit");
    assert_ne!(repo.git(&["rev-parse", "HEAD"]), pushed);
    assert_eq!(repo.git(&["rev-parse", "origin/main"]), pushed);
}

#[test]
fn a_later_fetch_does_not_stop_undo() {
    let repo = TestRepo::new();
    let base = repo.commit("a", "a", "one");
    let origin = repo.add_origin();
    let elsewhere = |branch: &str, name: &str| {
        let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
        let id = repo.git(&["commit-tree", "-p", &base, "-m", name, &tree]);
        repo.git(&[
            "push",
            "-qf",
            &origin.to_string_lossy(),
            &format!("{id}:refs/heads/{branch}"),
        ]);
        id
    };
    let fetch = || repo.repo.fetch(None, &Cancel::new(), &mut quiet).unwrap();
    let at = |name: &str| repo.git(&["rev-parse", name]);
    // Pushing to a path leaves the remote-tracking branches alone
    let second = elsewhere("main", "two");
    repo.repo
        .pull(PullMode::FastForward, &Cancel::new(), &mut quiet)
        .unwrap();
    assert_eq!(at("main"), second);
    let third = elsewhere("main", "three");
    fetch();
    assert_eq!(at("origin/main"), third);

    let entries = repo.repo.journal(10).unwrap();
    let undo = Change::Undo {
        id: super::next_undo(&entries).unwrap().id.clone(),
    };
    let impact = repo.repo.inspect(&undo).unwrap();
    assert_eq!(impact.refs.len(), 1, "only the local branch goes back");
    repo.repo.carry_out(&undo, &impact.state).unwrap();
    assert_eq!((at("main"), at("origin/main")), (base.clone(), third));

    let fourth = elsewhere("main", "four");
    fetch();
    repo.repo.redo().unwrap();
    assert_eq!((at("main"), at("origin/main")), (second, fourth));

    // Everything else is still protected
    repo.git(&["update-ref", "refs/heads/main", &base]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "terminal"]);
    assert_eq!(
        repo.repo.undo().unwrap_err().code,
        ErrorCode::ConfirmationRequired
    );
}

#[test]
fn a_remote_branch_that_cannot_come_back_does_not_break_undo() {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    repo.repo.create_branch("local", None, false).unwrap();
    repo.git(&["update-ref", "refs/remotes/o/x", "HEAD"]);
    repo.repo
        .mutate("test", "", |git| {
            git.args(["update-ref", "-d", "refs/remotes/o/x"]).run()?;
            repo.repo.git().writes().args(["branch", "-D", "local"]).run()
        })
        .unwrap();
    repo.git(&["update-ref", "refs/remotes/o/x/y", "HEAD"]);
    repo.repo.undo().unwrap();
    repo.git(&["rev-parse", "refs/heads/local"]);
    assert_eq!(
        repo.git(&["for-each-ref", "--format=%(refname)", "refs/remotes"]),
        "refs/remotes/o/x/y"
    );
}

#[test]
fn undoes_worktree_changes_including_ignored_files() {
    let repo = busy();
    let path = repo.sibling("agent 工作树");
    cycle(&repo, "add worktree", |repo| {
        repo.add_worktree(&path, "agent", true).unwrap();
    });
    fs::write(path.join("draft.txt"), "draft").unwrap();
    fs::write(path.join("secret.log"), "ignored").unwrap();
    cycle(&repo, "remove worktree", |repo| {
        assert_eq!(
            repo.remove_worktree(&path, false).unwrap_err().code,
            ErrorCode::DirtyWorktree
        );
        repo.remove_worktree(&path, true).unwrap();
    });
    repo.repo.undo().unwrap();
    assert_eq!(fs::read_to_string(path.join("secret.log")).unwrap(), "ignored");
    assert_eq!(fs::read_to_string(path.join("draft.txt")).unwrap(), "draft");
}

#[test]
fn undo_keeps_later_edits() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a\n", "one");
    repo.write("a.txt", "b\n");
    repo.repo.stage(&[]).unwrap();
    commit(&repo.repo, "two");
    repo.write("a.txt", "an hour of work\n");
    repo.write("new.txt", "new\n");
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("a.txt"), "an hour of work\n");
    assert_eq!(repo.read("new.txt"), "new\n");
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "one");
}

#[test]
fn undo_refuses_to_overwrite_newer_work() {
    let repo = busy();
    repo.repo.discard(&paths(&["b.txt"])).unwrap();
    repo.write("b.txt", "typed later\n");
    let before = fingerprint(&repo.repo);
    let entries = repo.repo.journal(100).unwrap().len();
    let error = repo.repo.undo().unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
    assert!(error.message.contains("b.txt"), "{error}");
    assert_same(&fingerprint(&repo.repo), &before, "refused undo");
    assert_eq!(repo.repo.journal(100).unwrap().len(), entries);

    // Restoring explicitly works, and can be taken back
    let id = repo.repo.journal(1).unwrap()[0].id.clone();
    repo.repo.restore_snapshot(&id).unwrap();
    assert!(
        fs::read(repo.path().join("b.txt"))
            .unwrap()
            .ends_with(b"\xff\xfe")
    );
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("b.txt"), "typed later\n");

    // The same goes for commits made in a terminal
    repo.repo.create_branch("x", None, true).unwrap();
    commit(&repo.repo, "ours");
    repo.git(&["commit", "-q", "--allow-empty", "-m", "terminal"]);
    assert_eq!(
        repo.repo.undo().unwrap_err().code,
        ErrorCode::ConfirmationRequired
    );
}

#[test]
fn checkpoints_restore_everything() {
    let repo = busy();
    let start = fingerprint(&repo.repo);
    let entry = repo.repo.checkpoint("存档点").unwrap();
    assert_same(&fingerprint(&repo.repo), &start, "a checkpoint changes nothing");
    assert_eq!(
        (entry.action.as_str(), entry.target.as_str()),
        ("checkpoint", "存档点")
    );
    repo.repo.stage(&[]).unwrap();
    commit(&repo.repo, "x");
    repo.repo.create_branch("later", None, true).unwrap();
    repo.repo.reset("HEAD~2", ResetMode::Hard).unwrap();
    repo.write("later.txt", "later");
    let end = fingerprint(&repo.repo);
    repo.repo.restore_snapshot(&entry.id).unwrap();
    assert_same(&fingerprint(&repo.repo), &start, "restore checkpoint");
    repo.repo.undo().unwrap();
    assert_same(&fingerprint(&repo.repo), &end, "undo restore");
    repo.repo.redo().unwrap();
    assert_same(&fingerprint(&repo.repo), &start, "redo restore");
    assert_eq!(repo.read("debug.log"), "ignored\n");
}

#[test]
fn never_touches_ignored_files() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a", "no rules yet");
    repo.write(".gitignore", "node_modules/\n.env\n");
    repo.repo.stage(&[]).unwrap();
    commit(&repo.repo, "rules");
    repo.write("node_modules/x/index.js", "module");
    repo.write(".env", "KEY=1");
    let checkpoint = repo.repo.checkpoint("with rules").unwrap();
    // Without the rules both files look like ordinary untracked files, and undo must not treat them as leftovers
    repo.repo.reset("HEAD~1", ResetMode::Hard).unwrap();
    assert!(!repo.path().join(".gitignore").exists());
    repo.repo.undo().unwrap();
    assert_eq!(repo.read(".env"), "KEY=1");
    assert_eq!(repo.read("node_modules/x/index.js"), "module");
    repo.repo.redo().unwrap();
    assert_eq!(repo.read(".env"), "KEY=1");
    repo.repo.restore_snapshot(&checkpoint.id).unwrap();
    assert_eq!(repo.read(".env"), "KEY=1");
    assert_eq!(repo.read("node_modules/x/index.js"), "module");
    assert!(repo.path().join(".gitignore").exists());
}

#[test]
fn refuses_when_an_ignored_file_is_in_the_way() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a", "one");
    repo.write("data.bin", "precious");
    repo.repo.discard(&paths(&["data.bin"])).unwrap();
    repo.write(".git/info/exclude", "data.bin\n");
    repo.write("data.bin", "newer and ignored");
    let error = repo.repo.undo().unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
    assert_eq!(repo.read("data.bin"), "newer and ignored");
    repo.write("data.bin", "precious");
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("data.bin"), "precious");
}

#[test]
fn refuses_operations_that_would_overwrite_ignored_files() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a", "one");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("local.cfg", "tracked", "adds the file");
    repo.git(&["switch", "-q", "main"]);
    repo.write(".git/info/exclude", "local.cfg\n");
    repo.write("local.cfg", "my settings");
    let r = &repo.repo;
    for result in [
        r.switch("topic"),
        r.checkout_detached("topic"),
        r.reset("topic", ResetMode::Hard),
        r.restore_version("topic"),
        r.merge("topic", MergeMode::Auto),
        r.rebase("topic"),
        r.cherry_pick(&["topic".into()]),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::DirtyWorktree, "{error}");
        assert!(error.message.contains("local.cfg"));
    }
    assert_eq!(repo.read("local.cfg"), "my settings");
}

#[test]
fn keeps_exact_bytes_despite_conversion() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n2\n", "one");
    repo.write(
        ".gitattributes",
        "*.txt text=auto\n*.nb filter=strip\n*.id ident\n*.u16 working-tree-encoding=UTF-16LE\n",
    );
    repo.git(&["config", "core.autocrlf", "input"]);
    repo.git(&["config", "core.safecrlf", "false"]);
    // A filter that drops content on purpose, like nbstripout
    repo.git(&["config", "filter.strip.clean", "sed /output/d"]);
    repo.git(&["config", "filter.strip.smudge", "cat"]);
    repo.git(&["config", "filter.strip.required", "true"]);
    repo.write("a.txt", "1\r\n2\r\nx\r\n");
    repo.write("n.nb", "code\noutput 42\n");
    repo.write("i.id", "$Id: whatever $\n");
    let wide: Vec<u8> = "宽\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
    repo.write("w.u16", &wide);
    cycle(&repo, "discard converted", |repo| repo.discard(&[]).unwrap());
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("n.nb"), "code\noutput 42\n");
    cycle(&repo, "stage", |repo| repo.stage(&[]).unwrap());
    cycle(&repo, "hard reset", |repo| {
        repo.reset("HEAD", ResetMode::Hard).unwrap()
    });
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("a.txt"), "1\r\n2\r\nx\r\n");
    assert_eq!(repo.read("n.nb"), "code\noutput 42\n");
}

#[test]
fn keeps_unusual_index_entries() {
    let repo = busy();
    repo.git(&["add", "-N", "new/deep/untracked.txt"]);
    repo.git(&["update-index", "--assume-unchanged", "c.txt"]);
    repo.git(&["update-index", "--skip-worktree", "run.sh"]);
    cycle(&repo, "unstage", |repo| repo.unstage(&[]).unwrap());
    repo.repo.undo().unwrap();
    cycle(&repo, "discard", |repo| repo.discard(&[]).unwrap());
    repo.repo.undo().unwrap();
    cycle(&repo, "hard reset", |repo| {
        repo.reset("HEAD~1", ResetMode::Hard).unwrap()
    });
}

#[test]
fn tracked_files_matching_ignore_rules_are_saved() {
    let repo = busy();
    repo.repo.stage(&[]).unwrap();
    repo.git(&["add", "-f", "debug.log"]);
    repo.write("debug.log", "edited\n");
    cycle(&repo, "discard", |repo| repo.discard(&[]).unwrap());
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("debug.log"), "edited\n");
}

#[test]
fn works_before_the_first_commit() {
    let repo = TestRepo::new();
    repo.write("a.txt", "a");
    cycle(&repo, "stage", |repo| repo.stage(&[]).unwrap());
    cycle(&repo, "unstage", |repo| repo.unstage(&[]).unwrap());
    repo.repo.undo().unwrap();
    cycle(&repo, "first commit", |repo| commit(repo, "first"));
    repo.repo.undo().unwrap();
    assert!(repo.repo.resolve("HEAD").is_err());
}

#[test]
fn files_and_folders_can_swap() {
    let repo = TestRepo::new();
    repo.commit("x", "file", "file");
    repo.git(&["rm", "-q", "x"]);
    repo.commit("x/y", "nested", "folder");
    cycle(&repo, "folder to file", |repo| {
        repo.reset("HEAD~1", ResetMode::Hard).unwrap();
    });
}

#[test]
fn large_files_are_reported_instead_of_lost() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a", "one");
    let huge = vec![b'x'; 2 << 20];
    repo.write("huge.bin", &huge);
    repo.write("a.txt", "b");
    // Unrelated operations stay undoable
    cycle(&repo, "stage", |repo| repo.stage(&paths(&["a.txt"])).unwrap());
    let error = repo.repo.discard(&paths(&["huge.bin"])).unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
    assert!(repo.path().join("huge.bin").exists());
    // Something else, such as a hook, may still remove it
    let result = repo.repo.mutate("hook", "", |_| {
        fs::remove_file(repo.path().join("huge.bin"))?;
        Ok(())
    });
    result.unwrap();
    let entry = repo.repo.journal(1).unwrap().remove(0);
    assert!(!entry.undoable);
    for error in [
        repo.repo.undo().unwrap_err(),
        repo.repo.restore_snapshot(&entry.id).unwrap_err(),
    ] {
        assert_eq!(error.code, ErrorCode::ConfirmationRequired);
        assert!(error.message.contains("huge.bin"), "{error}");
    }
    repo.write("huge.bin", &huge);
    repo.repo.stage(&paths(&["huge.bin"])).unwrap();
}

#[test]
fn nested_repositories_and_submodules_are_left_alone() {
    let repo = busy();
    let nested = repo.path().join("nested");
    Repository::init(&nested).unwrap();
    fs::write(nested.join("inner.txt"), "inner").unwrap();
    cycle(&repo, "discard", |repo| repo.discard(&[]).unwrap());
    assert_eq!(repo.read("nested/inner.txt"), "inner");
    repo.repo.undo().unwrap();
    fs::remove_dir_all(nested).unwrap();

    let library = TestRepo::new();
    library.commit("lib.txt", "lib", "lib");
    let url = library.path().to_string_lossy().into_owned();
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        &url,
        "sub",
    ]);
    repo.repo.stage(&[]).unwrap();
    cycle(&repo, "commit submodule", |repo| commit(repo, "submodule"));
    repo.write("b.txt", "z");
    cycle(&repo, "discard", |repo| repo.discard(&[]).unwrap());
    assert_eq!(repo.read("sub/lib.txt"), "lib");
}

#[test]
fn survives_a_damaged_journal() {
    let repo = busy();
    repo.repo.stage(&[]).unwrap();
    let path = repo.repo.common_dir().join("gitxium").join("journal.jsonl");
    let mut data = fs::read(&path).unwrap();
    data.extend_from_slice(br#"{"event":"begin","id":"99"#);
    fs::write(&path, data).unwrap();
    assert_eq!(repo.repo.journal(10).unwrap().len(), 1);
    commit(&repo.repo, "after the crash");
    let journal = repo.repo.journal(10).unwrap();
    assert_eq!(journal.len(), 2);
    assert_eq!(journal[0].action, "commit");
    repo.repo.undo().unwrap();
    repo.repo.undo().unwrap();
}

#[test]
fn an_interrupted_operation_can_only_be_restored_explicitly() {
    let repo = busy();
    let before = fingerprint(&repo.repo);
    // The process dies halfway: no outcome is recorded
    drop(super::begin(&repo.repo, "reset", "HEAD").unwrap());
    repo.git(&["reset", "-q", "--hard"]);
    let entry = repo.repo.journal(1).unwrap().remove(0);
    assert!(!entry.success && !entry.undoable);
    assert_eq!(
        repo.repo.undo().unwrap_err().code,
        ErrorCode::ConfirmationRequired
    );
    repo.repo.restore_snapshot(&entry.id).unwrap();
    assert_same(&fingerprint(&repo.repo), &before, "restore after crash");
}

#[test]
fn concurrent_writers_take_turns() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a", "one");
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let path = repo.path();
            scope.spawn(move || {
                // Separate handles share no in-process lock, like separate processes
                let own = Repository::open(path).unwrap().with_actor(Actor::Agent);
                for round in 0..5 {
                    own.create_branch(&format!("w{writer}-{round}"), None, false)
                        .unwrap();
                }
            });
        }
    });
    let journal = repo.repo.journal(100).unwrap();
    assert_eq!(journal.len(), 20);
    assert!(journal.windows(2).all(|pair| pair[0].id > pair[1].id));
    assert!(journal.iter().all(|entry| entry.success && entry.undoable));
    for _ in 0..20 {
        repo.repo.undo().unwrap();
    }
    assert_eq!(repo.git(&["branch", "--format=%(refname:short)"]), "main");
    assert_eq!(repo.repo.undo().unwrap_err().code, ErrorCode::NotFound);
}

#[test]
fn a_waiting_writer_comes_before_one_that_just_finished() {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a", "one");
    let held = super::lock(&repo.repo).unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let _lock = super::lock(&Repository::open(repo.path()).unwrap()).unwrap();
            std::time::Instant::now()
        });
        // The queue is taken as soon as the other one waits
        let queue = fs::File::options()
            .write(true)
            .open(super::folder(&repo.repo).join("queue"))
            .unwrap();
        while queue.try_lock().is_ok() {
            queue.unlock().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        drop(held);
        let again = super::lock(&Repository::open(repo.path()).unwrap()).unwrap();
        let mine = std::time::Instant::now();
        drop(again);
        assert!(waiting.join().unwrap() < mine);
    });
}

#[test]
fn redo_ends_with_a_new_operation() {
    let repo = busy();
    assert_eq!(repo.repo.redo().unwrap_err().code, ErrorCode::NotFound);
    repo.repo.stage(&[]).unwrap();
    commit(&repo.repo, "one");
    let end = fingerprint(&repo.repo);
    repo.repo.undo().unwrap();
    repo.repo.undo().unwrap();
    repo.repo.redo().unwrap();
    repo.repo.redo().unwrap();
    assert_same(&fingerprint(&repo.repo), &end, "redo twice");
    repo.repo.undo().unwrap();
    let journal = repo.repo.journal(10).unwrap();
    let original = journal.iter().find(|entry| entry.action == "commit").unwrap();
    assert_eq!(original.undone_by.as_ref(), Some(&journal[0].id));
    repo.repo.create_branch("new", None, false).unwrap();
    assert_eq!(repo.repo.redo().unwrap_err().code, ErrorCode::NotFound);
}

#[test]
fn pruning_removes_old_snapshots_only() {
    let repo = busy();
    for name in ["a", "b", "c", "d"] {
        repo.repo.create_branch(name, None, false).unwrap();
    }
    assert_eq!(repo.repo.prune_journal(2).unwrap(), 2);
    assert_eq!(repo.repo.prune_journal(2).unwrap(), 0);
    assert_eq!(repo.repo.journal(10).unwrap().len(), 2);
    let refs = repo.git(&["for-each-ref", "--format=%(refname)", "refs/gitxium"]);
    assert_eq!(refs.lines().count(), 2);
    repo.repo.undo().unwrap();
    repo.repo.undo().unwrap();
    assert_eq!(repo.repo.undo().unwrap_err().code, ErrorCode::NotFound);
}

#[test]
fn worktrees_have_separate_histories() {
    let repo = busy();
    let path = repo.sibling("linked");
    repo.repo.add_worktree(&path, "linked", true).unwrap();
    let linked = Repository::open(&path).unwrap();
    fs::write(path.join("b.txt"), "linked edit").unwrap();
    cycle_repo(&linked, "stage in linked", |repo| repo.stage(&[]).unwrap());
    cycle_repo(&linked, "commit in linked", |repo| commit(repo, "linked"));
    let tip = linked.resolve("HEAD").unwrap();
    assert_eq!(repo.repo.journal(10).unwrap().len(), 1);
    // Going back in the main worktree must not move the branch someone works on elsewhere
    let checkpoint = repo.repo.checkpoint("main").unwrap();
    fs::write(path.join("b.txt"), "again").unwrap();
    linked.stage(&[]).unwrap();
    commit(&linked, "linked again");
    assert_ne!(linked.resolve("HEAD").unwrap(), tip);
    let latest = linked.resolve("HEAD").unwrap();
    repo.repo.restore_snapshot(&checkpoint.id).unwrap();
    assert_eq!(linked.resolve("HEAD").unwrap(), latest);
    let foreign = linked.journal(1).unwrap().remove(0);
    assert!(repo.repo.restore_snapshot(&foreign.id).is_err());
}

#[test]
fn works_with_split_index_and_sparse_checkout() {
    let repo = busy();
    repo.git(&["config", "core.splitIndex", "true"]);
    repo.git(&["update-index", "--split-index"]);
    cycle(&repo, "stage", |repo| repo.stage(&[]).unwrap());
    cycle(&repo, "hard reset", |repo| {
        repo.reset("HEAD", ResetMode::Hard).unwrap()
    });

    let repo = TestRepo::new();
    repo.commit("in/a", "a", "one");
    repo.commit("out/b", "b", "two");
    repo.git(&["sparse-checkout", "set", "--cone", "--sparse-index", "in"]);
    assert!(!repo.path().join("out").exists());
    repo.write("in/a", "changed");
    repo.write("in/new", "new");
    cycle(&repo, "stage", |repo| repo.stage(&paths(&["in"])).unwrap());
    cycle(&repo, "commit", |repo| commit(repo, "sparse"));
    cycle(&repo, "hard reset", |repo| {
        repo.reset("HEAD~2", ResetMode::Hard).unwrap();
    });
    assert!(!repo.path().join("out").exists());
}

/// Needs git-lfs; without it there is nothing to check.
#[test]
fn large_file_storage_keeps_working() {
    if Git::bare().args(["lfs", "version"]).run().is_err() {
        return;
    }
    let repo = TestRepo::new();
    repo.git(&["lfs", "install", "--local", "--skip-repo"]);
    repo.write(".gitattributes", "*.bin filter=lfs diff=lfs merge=lfs -text\n");
    repo.commit("a.bin", "first version", "one");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "attributes"]);
    repo.write("a.bin", "edited and never staged");
    repo.write("b.bin", "untracked");
    cycle(&repo, "discard", |repo| repo.discard(&[]).unwrap());
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("a.bin"), "edited and never staged");
    assert_eq!(repo.read("b.bin"), "untracked");
    // Only pointers go into the object store
    let objects = Git::at(repo.path())
        .args(["cat-file", "--batch", "--batch-all-objects"])
        .run()
        .unwrap()
        .text();
    assert!(!objects.contains("edited and never staged"));
}

#[cfg(unix)]
#[test]
fn unreadable_files_do_not_block_other_operations() {
    use std::os::unix::fs::PermissionsExt;
    let repo = busy();
    repo.write("locked.txt", "no access");
    let path = repo.path().join("locked.txt");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&path).is_ok() {
        // Root can read everything
        return;
    }
    cycle(&repo, "stage", |repo| repo.stage(&paths(&["b.txt"])).unwrap());
    let error = repo.repo.discard(&paths(&["locked.txt"])).unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
    assert!(path.exists());
}

/// The global identity can only be tested in a process with its own home, so this test starts itself again.
#[test]
fn the_global_identity_is_not_part_of_the_journal() {
    const NAME: &str = "journal::tests::the_global_identity_is_not_part_of_the_journal";
    let repo = TestRepo::new();
    if std::env::var_os("GITXIUM_TEST_CHILD").is_some() {
        repo.repo
            .set_identity("全局", "global@example.com", true)
            .unwrap();
        assert!(repo.repo.journal(1).unwrap().is_empty());
        return;
    }
    let config = repo.sibling("global-config");
    fs::write(&config, "").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME])
        .env("GITXIUM_TEST_CHILD", "1")
        .env("GIT_CONFIG_GLOBAL", &config)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(fs::read_to_string(config).unwrap().contains("global@example.com"));
}

#[test]
fn supports_other_repository_formats() {
    for (key, value) in [("--object-format", "sha256"), ("--ref-format", "reftable")] {
        let dir = tempfile::tempdir().unwrap();
        let created = Git::at(dir.path())
            .writes()
            .args(["init", "-q", "-b", "main", &format!("{key}={value}")])
            .run();
        if created.is_err() {
            // Older git versions lack the format
            continue;
        }
        let repo = Repository::open(dir.path()).unwrap();
        repo.set_identity("n", "n@example.com", false).unwrap();
        let write = |text: &str| fs::write(dir.path().join("a.txt"), text).unwrap();
        write("1\n");
        repo.stage(&[]).unwrap();
        commit(&repo, "one");
        repo.create_branch("topic", None, true).unwrap();
        write("2\n");
        repo.stage(&[]).unwrap();
        commit(&repo, "two");
        repo.switch("main").unwrap();
        write("3\n");
        cycle_repo(&repo, "stage", |repo| repo.stage(&[]).unwrap());
        cycle_repo(&repo, "commit", |repo| commit(repo, "three"));
        cycle_repo(&repo, "pick", |repo| {
            assert_eq!(
                repo.cherry_pick(&["topic".into()]).unwrap_err().code,
                ErrorCode::Conflict
            );
        });
        cycle_repo(&repo, "abort", |repo| repo.abort_ongoing().unwrap());
        cycle_repo(&repo, "detach", |repo| repo.checkout_detached("HEAD~1").unwrap());
        cycle_repo(&repo, "delete", |repo| repo.delete_branch("topic", true).unwrap());
    }
}

#[test]
fn bare_repositories_work() {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let bare = Repository::open(repo.add_origin()).unwrap();
    cycle_repo(&bare, "branch", |repo| {
        repo.create_branch("x", None, false).unwrap()
    });
    cycle_repo(&bare, "delete", |repo| repo.delete_branch("x", true).unwrap());
}

#[test]
fn credentials_stay_out_of_the_object_store() {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    repo.repo
        .add_remote("origin", "https://user:hunter2secret@example.com/x.git")
        .unwrap();
    repo.repo.checkpoint("x").unwrap();
    let dump = Git::at(repo.path())
        .args(["cat-file", "--batch", "--batch-all-objects"])
        .run()
        .unwrap();
    assert!(!String::from_utf8_lossy(&dump.stdout).contains("hunter2secret"));
}

/// Deterministic pseudo random numbers, so failures can be reproduced from the seed.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % limit as u64).unwrap()
    }
}

/// Edits files behind the journal's back, as an editor would.
fn random_edit(repo: &TestRepo, random: &mut Random) {
    let names = ["a.txt", "目录/b c.txt", "目录/d.txt", "e", "x.log"];
    let name = names[random.below(names.len())];
    let path = repo.path().join(name);
    match random.below(5) {
        0 => {
            let _ = fs::remove_file(path);
        }
        1 => repo.write(name, "crlf\r\nline\r\n"),
        _ => {
            let lines: String = (0..random.below(6))
                .map(|_| format!("line {}\n", random.below(4)))
                .collect();
            repo.write(name, lines + ["", "no newline"][random.below(2)]);
        }
    }
}

fn random_operation(repo: &Repository, random: &mut Random) -> String {
    let branches = ["main", "one", "two/deep"];
    let branch = branches[random.below(branches.len())];
    let file = ["a.txt", "目录/b c.txt", "目录", "e"][random.below(4)].to_owned();
    let choice = random.below(23);
    let result = match choice {
        0 | 1 => repo.stage(&[]),
        2 => repo.stage(&[file]),
        3 => repo.unstage(&[]),
        4 => repo.discard(&[file]),
        5 => repo.discard(&[]),
        6..=8 => repo.commit("提交", &CommitOptions::default()).map(drop),
        9 => repo.create_branch(branch, None, random.below(2) == 0),
        10 | 11 => repo.switch(branch),
        12 => repo.delete_branch(branch, true),
        13 => repo.merge(branch, MergeMode::Auto),
        14 => repo.rebase(branch),
        15 => repo.stash_push(None, random.below(2) == 0),
        16 => repo.stash_apply(0, random.below(2) == 0),
        17 => repo.reset(
            "HEAD~1",
            [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard][random.below(3)],
        ),
        18 => repo.abort_ongoing(),
        19 => repo.resolve_conflict(&file, &Resolution::Ours),
        20 => repo.continue_ongoing(),
        21 => repo.cherry_pick(&[branch.to_owned()]),
        _ => repo.restore_version("HEAD~1"),
    };
    format!("{choice} {result:?}")
}

/// Any sequence of operations, successful or not, can be undone back to the start and redone to the end.
#[test]
fn random_sequences_can_be_undone_and_redone() {
    let seeds: Vec<u64> = match std::env::var("GITXIUM_SEEDS") {
        Ok(count) => (1..=count.parse().unwrap()).collect(),
        Err(_) => (1..=8).collect(),
    };
    let queue = std::sync::Mutex::new(seeds);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let Some(seed) = queue.lock().unwrap().pop() else {
                        return;
                    };
                    random_sequence(seed);
                }
            });
        }
    });
}

fn random_sequence(seed: u64) {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let repo = TestRepo::new();
    repo.write(".gitignore", "*.log\n");
    repo.write("a.txt", "a\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "base"]);
    let mut log = vec![];
    // States right before and after each operation; edits happen in between
    let mut steps: Vec<(Fingerprint, Fingerprint)> = vec![];
    for _ in 0..12 {
        let before = fingerprint(&repo.repo);
        log.push(random_operation(&repo.repo, &mut random));
        let after = fingerprint(&repo.repo);
        if before != after {
            steps.push((before, after));
            // Checked at once as well, so a failure points at the operation
            let what = format!("seed {seed}, {log:#?}");
            repo.repo
                .undo()
                .unwrap_or_else(|error| panic!("{what}: {error:?}"));
            let last = steps.last().unwrap();
            assert_same(&fingerprint(&repo.repo), &last.0, &what);
            repo.repo
                .redo()
                .unwrap_or_else(|error| panic!("{what}: {error:?}"));
            assert_same(&fingerprint(&repo.repo), &last.1, &what);
        }
        for _ in 0..random.below(3) {
            random_edit(&repo, &mut random);
        }
    }
    let end = fingerprint(&repo.repo);
    let checkpoint = repo.repo.checkpoint("end").unwrap();
    // Any earlier state is reachable, no matter what happened in between
    let journal = repo.repo.journal(1000).unwrap();
    let operations: Vec<_> = journal
        .iter()
        .rev()
        .filter(|entry| entry.undoable && !["undo", "redo", "checkpoint"].contains(&entry.action.as_str()))
        .collect();
    assert_eq!(operations.len(), steps.len(), "seed {seed}, {log:#?}");
    for (entry, (before, _)) in operations.iter().zip(&steps).rev() {
        repo.repo
            .restore_snapshot(&entry.id)
            .unwrap_or_else(|error| panic!("seed {seed} {log:#?}: {error:?}"));
        let mut now = fingerprint(&repo.repo);
        let mut before = before.clone();
        // Ignored files are never part of a snapshot
        now.retain(|key, _| !key.contains(".log"));
        before.retain(|key, _| !key.contains(".log"));
        assert_same(&now, &before, &format!("seed {seed}, back to {}", entry.action));
    }
    repo.repo.restore_snapshot(&checkpoint.id).unwrap();
    assert_same(
        &fingerprint(&repo.repo),
        &end,
        &format!("seed {seed}, back to the end"),
    );
}

/// Run with `cargo test --release -- --ignored --nocapture snapshot_speed`.
#[test]
#[ignore = "measures speed"]
fn snapshot_speed() {
    let repo = TestRepo::new();
    for file in 0..10_000 {
        repo.write(
            &format!("src/dir{}/file{file}.txt", file % 200),
            format!("content of file {file}\n").repeat(40),
        );
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "many files"]);
    let time = |name: &str, run: &dyn Fn()| {
        let start = std::time::Instant::now();
        run();
        println!("{name}: {:?}", start.elapsed());
    };
    time("first snapshot", &|| drop(repo.repo.checkpoint("x").unwrap()));
    for _ in 0..5 {
        time("unchanged snapshot", &|| drop(repo.repo.checkpoint("x").unwrap()));
    }
    for file in 0..100 {
        repo.write(&format!("src/dir{file}/file{file}.txt"), "changed\n");
    }
    time("100 changed files", &|| drop(repo.repo.checkpoint("x").unwrap()));
    time("unchanged snapshot", &|| drop(repo.repo.checkpoint("x").unwrap()));
    time("stage", &|| repo.repo.stage(&[]).unwrap());
    time("undo", &|| drop(repo.repo.undo().unwrap()));
    time("discard", &|| repo.repo.discard(&[]).unwrap());
    time("undo", &|| drop(repo.repo.undo().unwrap()));
    time("plain git status", &|| drop(repo.git(&["status", "--porcelain"])));
}
