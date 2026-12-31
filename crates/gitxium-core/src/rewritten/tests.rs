use super::*;
use crate::{
    runner::{Git, trace},
    sync::SyncState,
    testing::TestRepo,
};

/// `origin/main` had `Start, Two, Three`, all of them here. Someone replaced the last two by `Two better`.
fn replaced(own: &[(&str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "Start");
    repo.commit("a", "1\n2\n", "Two");
    repo.commit("c", "3\n", "Three");
    repo.add_origin();
    for (path, text) in own {
        repo.commit(path, text, &format!("Mine {path}"));
    }
    force_push(
        &repo,
        &["reset", "-q", "--hard", "HEAD~2"],
        Some(("a", "1\ntwo\n", "Two better")),
    );
    repo
}

/// Another clone changes `main` and forces it upon the remote; the result is fetched.
fn force_push(repo: &TestRepo, first: &[&str], then: Option<(&str, &str, &str)>) {
    let clone = repo.sibling("colleague");
    let origin = repo.sibling("origin.git");
    let _ = std::fs::remove_dir_all(&clone);
    repo.git(&["clone", "-q", &origin.to_string_lossy(), &clone.to_string_lossy()]);
    let run = |args: &[&str]| {
        Git::at(&clone)
            .writes()
            .args(["-c", "user.name=x", "-c", "user.email=x@example.com"])
            .args(args)
            .run()
            .unwrap()
    };
    run(first);
    if let Some((path, text, message)) = then {
        std::fs::write(clone.join(path), text).unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", message]);
    }
    run(&["push", "-qf"]);
    repo.git(&["fetch", "-q"]);
}

fn subjects(commits: &Commits) -> Vec<&str> {
    commits
        .commits
        .iter()
        .map(|commit| commit.subject.as_str())
        .collect()
}

fn log(repo: &TestRepo) -> String {
    repo.git(&["log", "--format=%s"])
}

#[test]
fn tells_own_commits_from_replaced_ones() {
    let repo = replaced(&[("mine", "x\n"), ("more", "y\n")]);
    let plan = repo.repo.sync_plan(None).unwrap();
    assert_eq!(plan.state, SyncState::Diverged);
    assert_eq!((plan.outgoing.count, plan.incoming.count), (4, 1));
    let rewritten = plan.rewritten.as_ref().unwrap();
    assert_eq!(rewritten.fork, repo.git(&["rev-parse", "HEAD~2"]));
    assert_eq!(subjects(&rewritten.own), ["Mine more", "Mine mine"]);
    assert_eq!((rewritten.replaced, rewritten.own_merges), (2, 0));
    let dropped = rewritten.dropped.as_ref().unwrap();
    assert_eq!(subjects(dropped), ["Three", "Two"]);

    let before = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(repo.repo.sync_take_new(&plan).unwrap().commits, 2);
    assert_eq!(log(&repo), "Mine more\nMine mine\nTwo better\nStart");
    let after = repo.repo.sync_plan(None).unwrap();
    assert_eq!((after.state, after.rewritten), (SyncState::Ahead, None));
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), before);
}

#[test]
fn without_own_commits_the_branch_just_moves() {
    let repo = replaced(&[]);
    repo.write("c", "changed\n");
    repo.git(&["checkout", "-q", "HEAD", "--", "c"]);
    repo.write("new", "x\n");
    repo.git(&["add", "new"]);
    let plan = repo.repo.sync_plan(None).unwrap();
    assert_eq!(plan.rewritten.as_ref().unwrap().own.count, 0);
    assert_eq!(repo.repo.sync_take_new(&plan).unwrap(), Taken::default());
    assert_eq!(
        repo.git(&["rev-parse", "HEAD"]),
        repo.git(&["rev-parse", "origin/main"])
    );
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");
    assert_eq!(repo.git(&["rev-parse", "--abbrev-ref", "@{u}"]), "origin/main");
    // What was staged still is
    assert_eq!(repo.git(&["status", "--porcelain"]), "A  new");
}

#[test]
fn a_remote_that_only_lost_commits_is_noticed() {
    let repo = replaced(&[]);
    repo.git(&["reset", "-q", "--hard", "origin/main"]);
    force_push(&repo, &["reset", "-q", "--hard", "HEAD~1"], None);
    let plan = repo.repo.sync_plan(None).unwrap();
    // Looks as if there was something to upload
    assert_eq!(plan.state, SyncState::Ahead);
    assert_eq!(plan.rewritten.as_ref().unwrap().own.count, 0);
    repo.repo.sync_take_new(&plan).unwrap();
    assert_eq!(log(&repo), "Start");
}

#[test]
fn uncommitted_changes_survive() {
    for own in [&[][..], &[("mine", "x\n")][..]] {
        let repo = replaced(own);
        // The new version has another content in the second line
        repo.write("a", "1\nzwei\n");
        repo.write("untracked", "x\n");
        let plan = repo.repo.sync_plan(None).unwrap();
        let taken = repo.repo.sync_take_new(&plan).unwrap();
        assert_eq!(taken.conflicts, ["a"], "{own:?}");
        let text = repo.read("a");
        assert!(text.contains("zwei") && text.contains("two"), "{text}");
        let stash = taken.stash.unwrap();
        assert_eq!(repo.git(&["show", &format!("{stash}:a")]), "1\nzwei");
        assert_eq!(repo.read("untracked"), "x\n");
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("a"), "1\nzwei\n");
        assert_eq!(repo.git(&["stash", "list"]), "");

        // Both fit together
        repo.write("a", "0\n1\n2\n");
        assert_eq!(repo.repo.sync_take_new(&plan).unwrap().stash, None);
        assert_eq!(repo.read("a"), "0\n1\ntwo\n");
    }
}

#[test]
fn new_files_in_the_way_stop_it_before_anything_changes() {
    for own in [&[][..], &[("mine", "x\n")][..]] {
        let repo = replaced(own);
        force_push(&repo, &["status"], Some(("incoming", "theirs\n", "Incoming")));
        repo.write("incoming", "mine\n");
        repo.write("a", "0\n1\n2\n");
        let head = repo.git(&["rev-parse", "HEAD"]);
        let plan = repo.repo.sync_plan(None).unwrap();
        let error = repo.repo.sync_take_new(&plan).unwrap_err();
        assert_eq!(error.code, ErrorCode::DirtyWorktree, "{error:?}");
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["branch", "--show-current"]), "main");
        assert_eq!(
            (repo.read("incoming"), repo.read("a")),
            ("mine\n".into(), "0\n1\n2\n".into())
        );
        assert_eq!(repo.git(&["stash", "list"]), "");
    }
}

#[test]
fn an_own_commit_that_does_not_fit_stops_like_any_rebase() {
    let repo = replaced(&[("a", "1\n2\nmine\n")]);
    let plan = repo.repo.sync_plan(None).unwrap();
    let error = repo.repo.sync_take_new(&plan).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(repo.repo.status().unwrap().ongoing.is_some());
    // Not twice at the same time
    assert_eq!(
        repo.repo.sync_take_new(&plan).unwrap_err().code,
        ErrorCode::Conflict
    );
    repo.repo.abort_ongoing().unwrap();
    assert_eq!(repo.read("a"), "1\n2\nmine\n");
}

#[test]
fn own_merges_are_made_again() {
    let repo = replaced(&[("mine", "x\n")]);
    repo.git(&["switch", "-qc", "side", "HEAD~1"]);
    repo.commit("side", "x\n", "Side");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "side"]);
    let plan = repo.repo.sync_plan(None).unwrap();
    let rewritten = plan.rewritten.as_ref().unwrap();
    assert_eq!((rewritten.own.count, rewritten.own_merges), (3, 1));
    repo.repo.sync_take_new(&plan).unwrap();
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
    assert!(!log(&repo).contains("Three"));
}

#[test]
fn ordinary_histories_are_left_alone() {
    // Both sides went on
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "Start");
    repo.add_origin();
    repo.commit("b", "1\n", "Mine");
    force_push(&repo, &["status"], Some(("c", "1\n", "Theirs")));
    let plan = repo.repo.sync_plan(None).unwrap();
    assert_eq!((plan.state, &plan.rewritten), (SyncState::Diverged, &None));
    let error = repo.repo.sync_take_new(&plan).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    // The user changed a commit after uploading it
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "Start");
    repo.commit("a", "2\n", "Two");
    repo.add_origin();
    repo.git(&["commit", "-q", "--amend", "-m", "Better"]);
    let plan = repo.repo.sync_plan(None).unwrap();
    assert_eq!((plan.state, plan.rewritten), (SyncState::Diverged, None));

    // Without a record nothing is claimed
    let repo = replaced(&[("mine", "x\n")]);
    std::fs::remove_file(repo.repo.git_dir().join("logs/refs/remotes/origin/main")).unwrap();
    let plan = repo.repo.sync_plan(None).unwrap();
    assert_eq!((plan.state, plan.rewritten), (SyncState::Diverged, None));
}

#[test]
fn a_plan_that_is_out_of_date_is_refused() {
    let repo = replaced(&[("mine", "x\n")]);
    let plan = repo.repo.sync_plan(None).unwrap();
    let head = repo.commit("later", "x\n", "Later");
    let error = repo.repo.sync_take_new(&plan).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
}

#[test]
fn looking_costs_no_process_unless_there_is_a_reason() {
    let ahead = TestRepo::new();
    ahead.commit("a", "1\n", "Start");
    ahead.add_origin();
    ahead.commit("a", "2\n", "Mine");
    let count = |repo: &TestRepo| trace::during(repo.path(), || repo.repo.sync_plan(None).unwrap()).1;
    let commands = count(&ahead);
    assert!(!commands.iter().any(|command| command.contains("fork-point")));
    // Only who is affected waits for the comparison
    let repo = replaced(&[("mine", "x\n")]);
    let commands = count(&repo);
    assert!(commands.len() <= 15, "{}", commands.join("\n"));
}

#[test]
fn an_ignored_file_that_own_commits_had_for_a_while_stays() {
    let repo = replaced(&[(".gitignore", "env\n")]);
    repo.write("env", "committed");
    repo.git(&["add", "-f", "env"]);
    repo.git(&["commit", "-qm", "by mistake"]);
    repo.git(&["rm", "-q", "--cached", "env"]);
    repo.git(&["commit", "-qm", "taken out"]);
    repo.write("env", "secret");
    let plan = repo.repo.sync_plan(None).unwrap();
    let error = repo.repo.sync_take_new(&plan).unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::DirtyWorktree);
    assert_eq!(repo.read("env"), "secret");
}
