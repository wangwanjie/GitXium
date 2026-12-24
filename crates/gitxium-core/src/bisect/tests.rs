use super::*;
use crate::testing::TestRepo;

/// Eight versions of `app`; the sixth one breaks it.
fn broken_repo() -> (TestRepo, Vec<Oid>) {
    let repo = TestRepo::new();
    let commits = (1..=8)
        .map(|number| {
            let state = if number >= 6 { "broken" } else { "works" };
            repo.commit(
                "app",
                &format!("{state} {number}\n"),
                &format!("version {number}"),
            )
        })
        .collect();
    (repo, commits)
}

fn start(repo: &TestRepo, good: &str, bad: &str) -> BisectSession {
    let plan = repo.repo.inspect_bisect(good, bad).unwrap();
    repo.repo.start_bisect(&plan, &Cancel::new()).unwrap();
    only(repo)
}

fn only(repo: &TestRepo) -> BisectSession {
    // A new handle, like after a restart: nothing may depend on memory
    let mut all = Repository::open(repo.path()).unwrap().bisects().unwrap();
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn verdict(session: &BisectSession) -> BisectVerdict {
    let app = fs::read_to_string(session.path.join("app")).unwrap();
    if app.starts_with("broken") {
        BisectVerdict::Bad
    } else {
        BisectVerdict::Good
    }
}

fn mark(repo: &TestRepo, session: &BisectSession, verdict: BisectVerdict) -> BisectSession {
    let current = &session.current.as_ref().unwrap().id;
    repo.repo.mark_bisect(&session.path, current, verdict).unwrap();
    only(repo)
}

/// Everything in the main worktree a search must leave alone.
fn position(repo: &TestRepo) -> Vec<String> {
    let mut state: Vec<String> = [
        &["symbolic-ref", "HEAD"][..],
        &["for-each-ref", "refs/heads", "refs/tags", "refs/bisect"],
        &["status", "--porcelain"],
        &["diff"],
        &["diff", "--cached"],
        &["stash", "list"],
        &["worktree", "list"],
        &["config", "--local", "--list"],
    ]
    .iter()
    .map(|args| repo.git(args))
    .collect();
    state.push(repo.read("untracked"));
    state
}

fn busy_repo() -> (TestRepo, Vec<Oid>) {
    let (repo, commits) = broken_repo();
    repo.write("app", "staged\n");
    repo.git(&["add", "app"]);
    repo.write("app", "unstaged\n");
    repo.write("untracked", "mine\n");
    (repo, commits)
}

#[test]
fn finds_the_first_bad_commit_and_returns_everything() {
    let (repo, commits) = busy_repo();
    let before = position(&repo);
    let plan = repo.repo.inspect_bisect(&commits[0][..10], "main").unwrap();
    assert_eq!((plan.commits, plan.steps), (7, 2));
    assert_eq!(
        (plan.good.id.as_str(), plan.bad.subject.as_str()),
        (commits[0].as_str(), "version 8")
    );
    assert_eq!(position(&repo), before, "looking changes nothing");
    assert!(repo.repo.journal(9).unwrap().is_empty());

    let mut session = start(&repo, &commits[0], "main");
    assert!(session.own && session.available && !session.here && !session.can_undo);
    assert_eq!(session.remaining, Some(3));
    let mut steps = 0;
    while session.outcome.is_none() {
        session = mark(&repo, &session, verdict(&session));
        steps += 1;
        assert!(steps < 5);
    }
    let Some(BisectOutcome::Found { commit }) = &session.outcome else {
        panic!("{:?}", session.outcome);
    };
    assert_eq!(
        (commit.id.as_str(), commit.subject.as_str()),
        (commits[5].as_str(), "version 6")
    );
    assert_eq!(session.marks.len(), steps + 2);
    assert_eq!(repo.read("app"), "unstaged\n");
    repo.repo.end_bisect(&session.path, false).unwrap();
    assert!(!session.path.exists());
    assert!(repo.repo.bisects().unwrap().is_empty());
    assert_eq!(position(&repo), before);
}

#[test]
fn a_verdict_and_the_end_can_be_taken_back() {
    let (repo, commits) = broken_repo();
    let first = start(&repo, &commits[0], &commits[7]);
    let second = mark(&repo, &first, BisectVerdict::Bad);
    assert!(second.can_undo && second.current != first.current);
    repo.repo.undo_bisect_mark(&first.path).unwrap();
    assert_eq!(only(&repo), first);
    let nothing = repo.repo.undo_bisect_mark(&first.path).unwrap_err();
    assert_eq!(nothing.code, ErrorCode::NotFound);
    // The search still works afterwards
    let again = mark(&repo, &first, BisectVerdict::Good);
    assert_eq!(
        again.marks.last().map(|(verdict, _)| *verdict),
        Some(BisectVerdict::Good)
    );

    repo.repo.end_bisect(&again.path, false).unwrap();
    repo.repo.undo().unwrap();
    assert_eq!(only(&repo), again);
    // Undoing the start afterwards takes the folder away again
    repo.repo.undo().unwrap();
    assert!(repo.repo.bisects().unwrap().is_empty() && !again.path.exists());
}

#[test]
fn skipping_everything_leaves_several_candidates() {
    let (repo, commits) = broken_repo();
    let mut session = start(&repo, &commits[4], &commits[7]);
    for _ in 0..2 {
        assert!(session.outcome.is_none());
        session = mark(&repo, &session, BisectVerdict::Skip);
    }
    let Some(BisectOutcome::Undecided { commits: left, count }) = &session.outcome else {
        panic!("{:?}", session.outcome);
    };
    assert_eq!((left.len(), *count), (3, 3));
    assert!(left.iter().all(|commit| !commit.subject.is_empty()));
}

#[test]
fn neighbours_are_decided_at_once() {
    let (repo, commits) = broken_repo();
    let session = start(&repo, &commits[4], &commits[5]);
    assert!(matches!(&session.outcome, Some(BisectOutcome::Found { commit }) if commit.id == commits[5]));
}

#[test]
fn only_the_version_that_was_looked_at_is_marked() {
    let (repo, commits) = broken_repo();
    let session = start(&repo, &commits[0], &commits[7]);
    let looked_at = session.current.as_ref().unwrap().id.clone();
    // Someone else answers first
    let next = mark(&repo, &session, verdict(&session));
    let stale = repo
        .repo
        .mark_bisect(&session.path, &looked_at, BisectVerdict::Bad)
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::StalePlan);
    assert_eq!(only(&repo), next);
    // A changed file would stop git halfway, after it has recorded the verdict
    fs::write(session.path.join("app"), "patched\n").unwrap();
    let current = &next.current.as_ref().unwrap().id;
    let dirty = repo
        .repo
        .mark_bisect(&session.path, current, BisectVerdict::Bad)
        .unwrap_err();
    assert_eq!(dirty.code, ErrorCode::DirtyWorktree);
    assert_eq!(only(&repo), next);
    repo.repo.end_bisect(&session.path, true).unwrap();
    let ended = repo
        .repo
        .mark_bisect(&session.path, current, BisectVerdict::Bad)
        .unwrap_err();
    assert_eq!(ended.code, ErrorCode::NotFound);
}

#[test]
fn changed_files_are_only_taken_away_on_request() {
    let (repo, commits) = broken_repo();
    let session = start(&repo, &commits[0], &commits[7]);
    fs::write(session.path.join("notes"), "what I found\n").unwrap();
    assert_eq!(repo.repo.bisect_changes(&session.path).unwrap(), 1);
    let error = repo.repo.end_bisect(&session.path, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    assert!(session.path.join("notes").exists());
    repo.repo.end_bisect(&session.path, true).unwrap();
    assert!(!session.path.exists());
    repo.repo.undo().unwrap();
    assert_eq!(
        fs::read_to_string(session.path.join("notes")).unwrap(),
        "what I found\n"
    );
}

#[cfg(unix)]
#[test]
fn hooks_from_the_repository_never_run() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, commits) = broken_repo();
    let log = repo.sibling("hook-ran");
    let hook = repo.path().join("hooks/post-checkout");
    repo.write(
        "hooks/post-checkout",
        format!("#!/bin/sh\necho ran >> '{}'\n", log.display()),
    );
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    repo.git(&["add", "hooks"]);
    repo.git(&["commit", "-q", "-m", "hooks"]);
    repo.git(&["config", "core.hooksPath", "hooks"]);
    repo.git(&["checkout", "-q", "HEAD"]);
    assert!(log.exists(), "the hook works");
    fs::remove_file(&log).unwrap();
    let session = start(&repo, &commits[0], "main");
    let session = mark(&repo, &session, verdict(&session));
    repo.repo.end_bisect(&session.path, false).unwrap();
    assert!(!log.exists());
}

#[test]
fn a_search_from_the_terminal_is_continued_and_ended_in_place() {
    let (repo, commits) = broken_repo();
    let head = repo.git(&["symbolic-ref", "HEAD"]);
    repo.git(&["bisect", "start", "--term-old=fast", "--term-new=slow"]);
    let waiting = only(&repo);
    assert!(waiting.here && !waiting.own && waiting.remaining.is_none() && waiting.outcome.is_none());
    repo.git(&["bisect", "slow", &commits[7]]);
    repo.git(&["bisect", "fast", &commits[0]]);
    let session = only(&repo);
    assert_eq!(session.marks[0].0, BisectVerdict::Bad);
    assert_eq!(session.marks[1].0, BisectVerdict::Good);
    let session = mark(&repo, &session, verdict(&session));
    assert_eq!(session.marks.len(), 3);
    repo.repo.end_bisect(&session.path, false).unwrap();
    assert!(repo.repo.bisects().unwrap().is_empty());
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), head);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), commits[7]);
    assert!(repo.path().join("app").exists());
}

#[test]
fn a_missing_folder_can_still_be_ended() {
    let (repo, commits) = broken_repo();
    let session = start(&repo, &commits[0], &commits[7]);
    fs::remove_dir_all(&session.path).unwrap();
    let missing = only(&repo);
    assert!(missing.own && !missing.available && missing.current.is_none());
    repo.repo.end_bisect(&session.path, false).unwrap();
    assert!(repo.repo.bisects().unwrap().is_empty());
    assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
}

#[test]
fn unusable_versions_and_folders_are_refused() {
    let (repo, commits) = broken_repo();
    let code = |good: &str, bad: &str| repo.repo.inspect_bisect(good, bad).unwrap_err().code;
    assert_eq!(code(&commits[3], &commits[3]), ErrorCode::InvalidArgument);
    assert_eq!(code("--all", "main"), ErrorCode::InvalidArgument);
    assert_eq!(code("missing", "main"), ErrorCode::NotFound);
    let swapped = repo.repo.inspect_bisect("main", &commits[0]).unwrap_err();
    assert!(swapped.hint.unwrap().contains("wrong way round"));
    repo.git(&["checkout", "-q", "--orphan", "other"]);
    repo.commit("else", "x", "unrelated");
    assert_eq!(code("other", "main"), ErrorCode::InvalidArgument);

    let plan = repo.repo.inspect_bisect(&commits[0], "main").unwrap();
    fs::create_dir(&plan.path).unwrap();
    fs::write(plan.path.join("mine"), "").unwrap();
    let taken = repo.repo.start_bisect(&plan, &Cancel::new()).unwrap_err();
    assert_eq!(taken.code, ErrorCode::StalePlan);
    assert!(plan.path.join("mine").exists());
    let other = repo.repo.inspect_bisect(&commits[0], "main").unwrap();
    assert_ne!(other.path, plan.path);
    let cancel = Cancel::new();
    cancel.cancel();
    assert!(repo.repo.start_bisect(&other, &cancel).is_err());
    assert!(!other.path.exists());
    assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
}

#[test]
fn a_search_cannot_remove_the_folder_it_is_ended_from() {
    let (repo, commits) = broken_repo();
    let session = start(&repo, &commits[0], &commits[7]);
    let inside = Repository::open(&session.path).unwrap();
    assert!(inside.bisects().unwrap()[0].here);
    assert_eq!(
        inside.end_bisect(&session.path, true).unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    repo.git(&["worktree", "lock", &session.path.to_string_lossy()]);
    assert_eq!(
        repo.repo.end_bisect(&session.path, true).unwrap_err().code,
        ErrorCode::Locked
    );
    assert!(session.path.join("app").exists());
}

#[test]
fn starting_twice_at_once_keeps_the_first_search() {
    let repo = TestRepo::new();
    let good = repo.commit("app", "works 1\n", "One");
    repo.commit("app", "works 2\n", "Two");
    let bad = repo.commit("app", "broken 3\n", "Three");
    let plan = repo.repo.inspect_bisect(&good, &bad).unwrap();
    let start = || repo.repo.start_bisect(&plan, &Cancel::new());
    let results = std::thread::scope(|scope| {
        let handles = [scope.spawn(start), scope.spawn(start)];
        handles.map(|handle| handle.join().unwrap())
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    // The one that came too late must not have cleaned up after the other
    assert!(only(&repo).available);
    assert!(plan.path.join("app").exists());
}
