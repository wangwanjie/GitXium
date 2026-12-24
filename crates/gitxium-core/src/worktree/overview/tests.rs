use super::*;
use crate::testing::TestRepo;

fn linked(repo: &TestRepo, name: &str) -> PathBuf {
    let path = repo.sibling(name);
    repo.repo.add_worktree(&path, name, true).unwrap();
    dunce::canonicalize(path).unwrap()
}

fn info(repo: &TestRepo, path: &Path) -> WorktreeInfo {
    let overview = repo.repo.worktree_overview().unwrap();
    let found = overview
        .worktrees
        .into_iter()
        .find(|info| canonical(&info.worktree.path) == canonical(path));
    found.unwrap()
}

fn blocker(repo: &TestRepo, path: &Path) -> Option<RemovalBlocker> {
    let plan = repo.repo.inspect_worktree_removal(path).unwrap();
    if plan.blocker.is_some() {
        // A plan that is blocked can never be carried out, and nothing is recorded for the attempt
        let entries = repo.repo.journal(100).unwrap().len();
        repo.repo.remove_worktree_planned(&plan).unwrap_err();
        assert_eq!(repo.repo.journal(100).unwrap().len(), entries);
        assert_eq!(
            repo.repo
                .worktrees()
                .unwrap()
                .iter()
                .filter(|w| w.path == plan.path)
                .count(),
            1
        );
    }
    plan.blocker
}

#[test]
fn describes_every_worktree() {
    let repo = TestRepo::new();
    repo.commit("a", "a\n", "one");
    let (clean, dirty, gone) = (
        linked(&repo, "clean"),
        linked(&repo, "dirty"),
        linked(&repo, "gone"),
    );
    fs::write(dirty.join("a"), "changed\n").unwrap();
    fs::write(dirty.join("new"), "new\n").unwrap();
    fs::remove_dir_all(&gone).unwrap();
    repo.git(&[
        "worktree",
        "lock",
        "--reason",
        "在外接硬盘上",
        &clean.to_string_lossy(),
    ]);
    let before = repo.git(&["worktree", "list", "--porcelain"]);

    let main = info(&repo, repo.path());
    assert!(main.worktree.is_main);
    assert_eq!(
        (main.files, main.in_use),
        (WorktreeFiles::Clean, Some(WorktreeUse::Current))
    );
    let clean = info(&repo, &clean);
    assert_eq!((clean.files, clean.in_use), (WorktreeFiles::Clean, None));
    assert_eq!(clean.lock_reason.as_deref(), Some("在外接硬盘上"));
    assert_eq!(info(&repo, &dirty).files, WorktreeFiles::Changed { count: 2 });
    let gone = info(&repo, &gone);
    assert!(gone.worktree.prunable);
    assert_eq!(gone.files, WorktreeFiles::Missing);
    assert_eq!(repo.git(&["worktree", "list", "--porcelain"]), before);
}

#[test]
fn removal_is_previewed_and_can_be_undone_completely() {
    let repo = TestRepo::new();
    repo.commit(".gitignore", "build/\n.env\n", "one");
    let path = linked(&repo, "side");
    fs::create_dir(path.join("build")).unwrap();
    fs::write(path.join("build/out"), "o").unwrap();
    fs::write(path.join(".env"), "KEY=1").unwrap();
    let plan = repo.repo.inspect_worktree_removal(&path).unwrap();
    assert_eq!(plan.ignored, [".env", "build/"]);
    assert!(plan.folder && plan.recoverable && plan.blocker.is_none() && plan.lonely_commits == 0);
    assert_eq!(plan.branch.as_deref(), Some("side"));
    assert!(path.exists(), "a preview removes nothing");
    repo.repo.remove_worktree_planned(&plan).unwrap();
    assert!(!path.exists());
    assert!(!repo.git(&["branch", "--list", "side"]).is_empty());
    repo.repo.undo().unwrap();
    assert_eq!(fs::read_to_string(path.join(".env")).unwrap(), "KEY=1");
    assert_eq!(info(&repo, &path).files, WorktreeFiles::Clean);
}

#[test]
fn anything_unclear_blocks_the_removal() {
    let repo = TestRepo::new();
    repo.commit("a", "a\n", "one");
    let path = linked(&repo, "side");
    assert_eq!(blocker(&repo, repo.path()), Some(RemovalBlocker::Main));
    fs::write(path.join("new"), "").unwrap();
    assert_eq!(blocker(&repo, &path), Some(RemovalBlocker::Changed { count: 1 }));
    fs::remove_file(path.join("new")).unwrap();
    assert_eq!(blocker(&repo, &path), None);

    let git_dir = Repository::open(&path).unwrap().git_dir().to_owned();
    fs::write(git_dir.join("index.lock"), "").unwrap();
    assert_eq!(blocker(&repo, &path), Some(RemovalBlocker::GitRunning));
    fs::remove_file(git_dir.join("index.lock")).unwrap();
    fs::write(git_dir.join("BISECT_LOG"), "").unwrap();
    assert_eq!(blocker(&repo, &path), Some(RemovalBlocker::Ongoing));
    fs::remove_file(git_dir.join("BISECT_LOG")).unwrap();

    repo.git(&["worktree", "lock", &path.to_string_lossy()]);
    assert_eq!(blocker(&repo, &path), Some(RemovalBlocker::Locked));
    repo.git(&["worktree", "unlock", &path.to_string_lossy()]);

    let index = fs::read(git_dir.join("index")).unwrap();
    fs::write(git_dir.join("index"), "damaged").unwrap();
    assert_eq!(blocker(&repo, &path), Some(RemovalBlocker::Unknown));
    fs::write(git_dir.join("index"), index).unwrap();
    assert_eq!(blocker(&repo, &path), None);
    let inside = Repository::open(&path).unwrap();
    let plan = inside.inspect_worktree_removal(&path).unwrap();
    assert_eq!(plan.blocker, Some(RemovalBlocker::Current));
}

#[test]
fn a_folder_without_its_git_file_is_not_judged_by_the_repository_around_it() {
    let repo = TestRepo::new();
    repo.commit(".gitignore", "inner/\n", "one");
    let path = repo.path().join("inner");
    repo.repo.add_worktree(&path, "inner", true).unwrap();
    fs::write(path.join("work"), "not committed").unwrap();
    fs::remove_file(path.join(".git")).unwrap();
    // The repository around it is clean, because it ignores the folder
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(blocker(&repo, &path), Some(RemovalBlocker::Unknown));
    assert!(repo.repo.remove_worktree(&path, false).is_err());
    assert_eq!(fs::read_to_string(path.join("work")).unwrap(), "not committed");
}

#[test]
fn changes_after_the_preview_stop_the_removal() {
    let repo = TestRepo::new();
    repo.commit("a", "a\n", "one");
    let path = linked(&repo, "side");
    let plan = repo.repo.inspect_worktree_removal(&path).unwrap();
    fs::write(path.join("a"), "later\n").unwrap();
    let error = repo.repo.remove_worktree_planned(&plan).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    assert_eq!(fs::read_to_string(path.join("a")).unwrap(), "later\n");
}

#[test]
fn missing_folders_and_lonely_commits_are_pointed_out() {
    let repo = TestRepo::new();
    repo.commit("a", "a\n", "one");
    let path = repo.sibling("detached");
    repo.git(&["worktree", "add", "-q", "--detach", &path.to_string_lossy()]);
    let inside = Repository::open(&path).unwrap();
    let commit = ["commit", "-q", "--allow-empty", "-m", "only here"];
    inside.git().writes().args(commit).run().unwrap();
    assert_eq!(
        repo.repo.inspect_worktree_removal(&path).unwrap().lonely_commits,
        1
    );
    fs::remove_dir_all(&path).unwrap();
    let plan = repo.repo.inspect_worktree_removal(&path).unwrap();
    assert!(!plan.folder && plan.blocker.is_none());
    repo.repo.remove_worktree_planned(&plan).unwrap();
    assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
}

#[test]
fn folders_git_forgot_are_reported_but_never_touched() {
    let repo = TestRepo::new();
    repo.commit("a", "a\n", "one");
    let path = linked(&repo, "forgotten");
    let other = TestRepo::new();
    other.commit("b", "b\n", "other");
    repo.git(&[
        "clone",
        "-q",
        &other.path().to_string_lossy(),
        &repo.sibling("clone").to_string_lossy(),
    ]);
    assert!(repo.repo.worktree_overview().unwrap().leftovers.is_empty());
    fs::remove_dir_all(repo.path().join(".git/worktrees/forgotten")).unwrap();
    let overview = repo.repo.worktree_overview().unwrap();
    assert_eq!(overview.worktrees.len(), 1);
    let found: Vec<_> = overview.leftovers.iter().map(|path| canonical(path)).collect();
    assert_eq!(found, [canonical(&path)]);
    assert!(repo.repo.inspect_worktree_removal(&path).is_err());
    assert!(path.join("a").exists());
}
