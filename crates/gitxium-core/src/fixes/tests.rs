use super::*;
use crate::{commit::Author, runner::Git, testing::TestRepo};

fn at(repo: &TestRepo, revision: &str) -> String {
    repo.git(&["rev-parse", revision])
}

fn subjects(repo: &TestRepo, range: &str) -> Vec<String> {
    let text = repo.git(&["log", "--topo-order", "--reverse", "--format=%s", range]);
    text.lines().map(str::to_owned).collect()
}

fn names(titles: &[crate::rewrite::CommitTitle]) -> Vec<&str> {
    titles.iter().map(|title| title.subject.as_str()).collect()
}

/// Everything that must survive or come back: status, both kinds of changes, branches and HEAD.
fn state(repo: &TestRepo) -> Vec<String> {
    vec![
        repo.git(&["status", "--porcelain"]),
        repo.git(&["diff"]),
        repo.git(&["diff", "--cached"]),
        repo.git(&["for-each-ref", "refs/heads"]),
        repo.git(&["symbolic-ref", "-q", "HEAD"]),
    ]
}

fn uncommitted(repo: &TestRepo) -> Vec<String> {
    state(repo)[..3].to_vec()
}

/// `main` is published with `base`; `one`, `two` and `three` came later and each has a file of its own.
fn ahead() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("base", "base\n", "base");
    repo.add_origin();
    for name in ["one", "two", "three"] {
        repo.commit(name, name, name);
    }
    repo
}

/// Staged, staged and edited again, edited, and unknown to Git.
fn make_dirty(repo: &TestRepo) {
    repo.write("base", "staged\n");
    repo.git(&["add", "base"]);
    repo.write("base", "staged\nand edited\n");
    repo.write("untracked", "mine");
}

fn to_new(name: &str, commits: &[&str], switch: bool) -> MoveRequest {
    MoveRequest {
        commits: commits.iter().map(|commit| (*commit).to_owned()).collect(),
        target: MoveTarget::New(name.into()),
        switch,
    }
}

fn to_existing(name: &str, commits: &[&str], switch: bool) -> MoveRequest {
    MoveRequest {
        target: MoveTarget::Existing(name.into()),
        ..to_new(name, commits, switch)
    }
}

#[test]
fn commits_move_to_a_new_branch_with_all_unfinished_work() {
    for switch in [true, false] {
        let repo = ahead();
        make_dirty(&repo);
        let (before, tip) = (state(&repo), at(&repo, "HEAD"));
        let plan = repo
            .repo
            .move_plan(&to_new("topic", &["HEAD~1", "HEAD"], switch))
            .unwrap();
        assert_eq!(plan.blockers, []);
        assert_eq!(names(&plan.commits), ["two", "three"]);
        assert_eq!((plan.published(), plan.along(), plan.copies()), (0, 0, false));
        repo.repo.move_commits(&plan, false).unwrap();
        assert_eq!(at(&repo, "topic"), tip);
        assert_eq!(subjects(&repo, "main"), ["base", "one"]);
        let head = if switch { "topic" } else { "main" };
        assert_eq!(repo.git(&["symbolic-ref", "--short", "HEAD"]), head);
        assert_eq!(repo.path().join("three").exists(), switch);
        assert_eq!(uncommitted(&repo), before[..3]);
        // The new branch follows nothing, least of all the branch of the old one
        assert!(!repo.tracking_config().contains("branch.topic"));
        repo.repo.undo().unwrap();
        assert_eq!(state(&repo), before);
        assert_eq!(repo.read("three"), "three");
    }
}

#[test]
fn without_a_choice_everything_unpushed_moves() {
    let repo = ahead();
    let plan = repo.repo.move_plan(&to_new("topic", &[], false)).unwrap();
    assert_eq!(names(&plan.commits), ["one", "two", "three"]);
    assert_eq!(plan.base.as_ref().unwrap().subject, "base");
    // An older commit takes along what builds on it, and that is said
    let older = repo.repo.move_plan(&to_new("topic", &["HEAD~2"], false)).unwrap();
    assert_eq!((older.commits.len(), older.along()), (3, 2));
    let list = repo.repo.movable_commits(10).unwrap();
    let list: Vec<_> = list
        .iter()
        .map(|commit| (commit.title.subject.as_str(), commit.published))
        .collect();
    assert_eq!(
        list,
        [("three", false), ("two", false), ("one", false), ("base", true)]
    );
    // Where nothing ever was pushed, only the latest one is certain
    let local = TestRepo::new();
    local.commit("a", "a", "a");
    local.commit("b", "b", "b");
    let plan = local.repo.move_plan(&to_new("topic", &[], true)).unwrap();
    assert_eq!(names(&plan.commits), ["b"]);
    let all = local.repo.move_plan(&to_new("topic", &["HEAD~1"], true)).unwrap();
    assert_eq!(all.blockers, [FixBlocker::First]);
}

#[test]
fn an_existing_branch_gets_copies() {
    for switch in [true, false] {
        let repo = ahead();
        repo.git(&["branch", "topic", "main~3"]);
        repo.git(&["switch", "-q", "topic"]);
        repo.commit("other", "other", "other");
        repo.git(&["switch", "-q", "main"]);
        make_dirty(&repo);
        let before = state(&repo);
        let date = repo.git(&["log", "-1", "--format=%an %ad", "main"]);
        let plan = repo
            .repo
            .move_plan(&to_existing("topic", &["HEAD~1", "HEAD"], switch))
            .unwrap();
        assert_eq!((plan.blockers.len(), plan.present.len()), (0, 0), "{plan:?}");
        repo.repo.move_commits(&plan, false).unwrap();
        assert_eq!(subjects(&repo, "topic"), ["base", "other", "two", "three"]);
        assert_eq!(subjects(&repo, "main"), ["base", "one"]);
        assert_eq!(repo.git(&["log", "-1", "--format=%an %ad", "topic"]), date);
        assert_eq!(uncommitted(&repo), before[..3]);
        assert_eq!(repo.path().join("one").exists(), !switch);
        assert_eq!(repo.path().join("other").exists(), switch);
        repo.git(&["fsck", "--strict"]);
        repo.repo.undo().unwrap();
        assert_eq!(state(&repo), before);
    }
}

#[test]
fn what_the_other_branch_has_already_is_not_copied_again() {
    let repo = ahead();
    // It starts where the commits are, and somebody went on there
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("three", "changed", "more");
    repo.git(&["switch", "-q", "main"]);
    let topic = at(&repo, "topic");
    let plan = repo.repo.move_plan(&to_existing("topic", &[], false)).unwrap();
    assert_eq!(names(&plan.present), ["one", "two", "three"]);
    repo.repo.move_commits(&plan, false).unwrap();
    assert_eq!(
        (at(&repo, "topic"), subjects(&repo, "main")),
        (topic, vec!["base".to_owned()])
    );
    repo.repo.undo().unwrap();
    // The same change under another ID
    repo.git(&["switch", "-qc", "picked", "main~3"]);
    repo.commit("x", "x", "x");
    repo.git(&["cherry-pick", "main~1"]);
    repo.git(&["switch", "-q", "main"]);
    let plan = repo.repo.move_plan(&to_existing("picked", &[], false)).unwrap();
    assert_eq!(names(&plan.present), ["two"]);
    repo.repo.move_commits(&plan, false).unwrap();
    assert_eq!(subjects(&repo, "picked"), ["base", "x", "two", "one", "three"]);
}

#[test]
fn a_conflict_is_foretold_and_changes_nothing() {
    let repo = ahead();
    repo.commit("base", "ours\n", "clash");
    repo.git(&["switch", "-qc", "topic", "main~4"]);
    repo.commit("base", "theirs\n", "theirs");
    repo.git(&["switch", "-q", "main"]);
    let before = state(&repo);
    let plan = repo.repo.move_plan(&to_existing("topic", &[], false)).unwrap();
    let [FixBlocker::Obstacle(Obstacle::Conflict { commit, files })] = &plan.blockers[..] else {
        panic!("{plan:?}");
    };
    assert_eq!((commit.subject.as_str(), files[0].as_str()), ("clash", "base"));
    let error = repo.repo.move_commits(&plan, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(state(&repo), before);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

#[test]
fn merges_in_the_range_keep_their_shape() {
    let repo = ahead();
    repo.git(&["switch", "-qc", "side"]);
    repo.commit("s", "s", "s");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("m", "m", "m");
    repo.git(&["merge", "-q", "--no-edit", "side"]);
    // A commit that came in with the merge is not where the branch could go back to
    let plan = repo.repo.move_plan(&to_new("topic", &["side"], false)).unwrap();
    assert_eq!(plan.blockers, [FixBlocker::NotIncluded]);
    repo.git(&["branch", "topic", "main~5"]);
    repo.git(&["switch", "-q", "topic"]);
    repo.commit("t", "t", "t");
    repo.git(&["switch", "-q", "main"]);
    let tree = repo.git(&["ls-tree", "-r", "main"]);
    let plan = repo.repo.move_plan(&to_existing("topic", &[], false)).unwrap();
    assert_eq!((plan.blockers.len(), plan.commits.len()), (0, 6), "{plan:?}");
    repo.repo.move_commits(&plan, false).unwrap();
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "topic"]), "1");
    let moved = repo.git(&["ls-tree", "-r", "topic"]);
    let moved: Vec<&str> = moved.lines().filter(|line| !line.ends_with("\tt")).collect();
    assert_eq!(moved, tree.lines().collect::<Vec<_>>());
}

#[test]
fn published_commits_only_move_when_that_is_known() {
    let repo = ahead();
    repo.git(&["push", "-q", "origin", "main~1:main"]);
    let remote = repo.git(&["ls-remote", "origin"]);
    let plan = repo.repo.move_plan(&to_new("topic", &["HEAD~2"], false)).unwrap();
    assert_eq!((plan.published(), plan.blockers.len()), (2, 0));
    let before = state(&repo);
    let error = repo.repo.move_commits(&plan, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
    assert_eq!(state(&repo), before);
    repo.repo.move_commits(&plan, true).unwrap();
    assert_eq!(subjects(&repo, "main"), ["base"]);
    assert_eq!(repo.git(&["ls-remote", "origin"]), remote);
    repo.repo.undo().unwrap();
    // On another branch of the remote they are in nobody's way
    repo.git(&["push", "-q", "-f", "origin", "main~3:main", "main:elsewhere"]);
    let plan = repo.repo.move_plan(&to_new("topic", &["HEAD~2"], false)).unwrap();
    assert_eq!(plan.published(), 0);
}

#[test]
fn changes_that_would_be_overwritten_are_named() {
    let repo = ahead();
    repo.write("three", "still working on it");
    repo.git(&["branch", "other", "main~3"]);
    let before = state(&repo);
    let stay = repo.repo.move_plan(&to_new("topic", &["HEAD"], false)).unwrap();
    assert_eq!(stay.blockers, [FixBlocker::InTheWay(vec!["three".into()])]);
    assert_eq!(
        repo.repo.move_commits(&stay, false).unwrap_err().code,
        ErrorCode::DirtyWorktree
    );
    // Edited after the preview: found before the first file is written
    repo.git(&["checkout", "-q", "--", "three"]);
    let clean = repo.repo.move_plan(&to_new("topic", &["HEAD"], false)).unwrap();
    assert_eq!(clean.blockers, []);
    repo.write("three", "still working on it");
    assert_eq!(
        repo.repo.move_commits(&clean, false).unwrap_err().code,
        ErrorCode::DirtyWorktree
    );
    assert_eq!(state(&repo), before);
    // Going along with the commits, nothing has to be written
    let along = repo.repo.move_plan(&to_new("topic", &["HEAD"], true)).unwrap();
    repo.repo.move_commits(&along, false).unwrap();
    assert_eq!(repo.read("three"), "still working on it");
}

#[test]
fn an_unknown_file_where_the_other_branch_has_one_is_kept() {
    let repo = ahead();
    repo.git(&["switch", "-qc", "topic", "main~3"]);
    repo.commit("notes", "theirs", "notes");
    repo.git(&["switch", "-q", "main"]);
    repo.write("notes", "mine");
    let plan = repo.repo.move_plan(&to_existing("topic", &[], true)).unwrap();
    assert_eq!(plan.blockers, [FixBlocker::InTheWay(vec!["notes".into()])]);
    let stay = repo.repo.move_plan(&to_existing("topic", &[], false)).unwrap();
    repo.repo.move_commits(&stay, false).unwrap();
    assert_eq!(repo.read("notes"), "mine");
}

#[test]
fn what_cannot_be_moved_is_explained() {
    let repo = ahead();
    let blockers = |request: &MoveRequest| repo.repo.move_plan(request).unwrap().blockers;
    assert_eq!(
        blockers(&to_existing("main", &[], false)),
        [FixBlocker::SameBranch]
    );
    let code = |request: &MoveRequest| repo.repo.move_plan(request).unwrap_err().code;
    repo.git(&["branch", "taken"]);
    assert_eq!(code(&to_new("taken", &[], false)), ErrorCode::AlreadyExists);
    assert_eq!(code(&to_existing("missing", &[], false)), ErrorCode::NotFound);
    assert_eq!(code(&to_new("-f", &[], false)), ErrorCode::InvalidArgument);
    assert_eq!(code(&to_new("a..b", &[], false)), ErrorCode::InvalidArgument);
    let other = repo.sibling("other");
    repo.git(&["worktree", "add", "-q", &other.to_string_lossy(), "taken"]);
    assert!(matches!(
        blockers(&to_existing("taken", &[], false))[..],
        [FixBlocker::TargetElsewhere(_)]
    ));
    repo.git(&["switch", "-q", "--detach"]);
    assert_eq!(
        blockers(&to_new("topic", &["HEAD"], false)),
        [FixBlocker::Detached]
    );
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["push", "-q", "origin", "main"]);
    assert_eq!(
        blockers(&to_new("topic", &[], false)),
        [FixBlocker::NothingUnpushed]
    );
}

#[test]
fn an_outdated_plan_moves_nothing() {
    let repo = ahead();
    let plan = repo.repo.move_plan(&to_new("topic", &[], false)).unwrap();
    repo.commit("four", "four", "four");
    let before = state(&repo);
    let error = repo.repo.move_commits(&plan, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    assert_eq!(state(&repo), before);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

// ---- The author ----

fn person(name: &str, email: &str) -> Author {
    Author {
        name: name.into(),
        email: email.into(),
    }
}

fn by(scope: AuthorScope, author: Author) -> AuthorRequest {
    AuthorRequest {
        scope,
        from: vec![],
        author,
    }
}

const FACTS: &str = "--format=%T %ad %cd %B";

#[test]
fn the_author_changes_and_nothing_else() {
    let repo = ahead();
    repo.git(&["switch", "-qc", "side", "main~1"]);
    repo.commit("s", "s", "s\n\nBody.\n\nTrailer: x");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "side"]);
    repo.git(&["branch", "-D", "side"]);
    make_dirty(&repo);
    let (before, facts) = (state(&repo), repo.git(&["log", "--topo-order", FACTS]));
    let me = person("王 小明", "Me@Work.example");
    let plan = repo.repo.author_plan(&by(AuthorScope::Unpushed, me)).unwrap();
    assert_eq!(plan.blockers, []);
    assert_eq!((plan.changed(), plan.rewritten), (5, 5));
    assert_eq!(plan.authors(), [(person("测试者", "test@example.com"), 5)]);
    // Within another second, so that a changed date would show
    std::thread::sleep(std::time::Duration::from_millis(1100));
    repo.repo.correct_author(&plan).unwrap();
    assert_eq!(repo.git(&["log", "--topo-order", FACTS]), facts);
    let people = repo.git(&["log", "--format=%an <%ae> %cn <%ce>", "origin/main..main"]);
    assert!(
        people
            .lines()
            .all(|line| line == "王 小明 <Me@Work.example> 王 小明 <Me@Work.example>"),
        "{people}"
    );
    assert_eq!(
        repo.git(&["log", "-1", "--format=%ae", "origin/main"]),
        "test@example.com"
    );
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "main"]), "1");
    assert_eq!(uncommitted(&repo), before[..3]);
    repo.git(&["fsck", "--strict"]);
    repo.repo.undo().unwrap();
    assert_eq!(state(&repo), before);
}

#[test]
fn only_the_chosen_commits_and_people_change() {
    let repo = ahead();
    let colleague = "--author=Colleague <c@example.com>";
    repo.write("four", "four");
    repo.git(&["add", "four"]);
    repo.git(&["commit", "-qm", "four", colleague]);
    let one = at(&repo, "main~3");
    let me = person("Me", "me@example.com");
    let request = by(AuthorScope::Commits(vec![at(&repo, "main~2")]), me.clone());
    let plan = repo.repo.author_plan(&request).unwrap();
    assert_eq!((plan.changed(), plan.rewritten), (1, 3));
    repo.repo.correct_author(&plan).unwrap();
    let authors = || repo.git(&["log", "--reverse", "--format=%ae/%ce", "origin/main..main"]);
    assert_eq!(
        authors().lines().collect::<Vec<_>>(),
        [
            "test@example.com/test@example.com",
            "me@example.com/me@example.com",
            "test@example.com/test@example.com",
            "c@example.com/test@example.com"
        ]
    );
    // What comes before stays the very same commit
    assert_eq!(at(&repo, "main~3"), one);
    // The colleague is left alone when only the own address is corrected
    let request = AuthorRequest {
        from: vec!["TEST@example.com".into()],
        ..by(AuthorScope::Unpushed, me.clone())
    };
    let plan = repo.repo.author_plan(&request).unwrap();
    assert_eq!(
        (plan.commits.len(), plan.changed(), plan.authors().len()),
        (4, 2, 3)
    );
    let foreign: Vec<bool> = plan.commits.iter().map(|commit| commit.foreign).collect();
    assert_eq!(foreign, [false, false, false, true]);
    repo.repo.correct_author(&plan).unwrap();
    assert_eq!(
        authors().lines().last().unwrap(),
        "c@example.com/test@example.com"
    );
    // Whoever committed for somebody else stays who committed
    let plan = repo
        .repo
        .author_plan(&by(AuthorScope::Unpushed, me.clone()))
        .unwrap();
    assert_eq!(plan.changed(), 1);
    repo.repo.correct_author(&plan).unwrap();
    assert_eq!(
        authors().lines().last().unwrap(),
        "me@example.com/test@example.com"
    );
    let plan = repo.repo.author_plan(&by(AuthorScope::Unpushed, me)).unwrap();
    assert_eq!(plan.blockers, [FixBlocker::NothingToChange]);
}

#[test]
fn an_author_in_another_encoding_is_understood() {
    let repo = ahead();
    repo.git(&["config", "i18n.commitEncoding", "GBK"]);
    repo.git(&["config", "user.name", "Tester"]);
    // "提交" in GBK
    let file = repo.sibling("message");
    std::fs::write(&file, [0xcc, 0xe1, 0xbd, 0xbb, b'\n']).unwrap();
    repo.git(&["commit", "-q", "--allow-empty", "-F", &file.to_string_lossy()]);
    repo.git(&["config", "--unset", "i18n.commitEncoding"]);
    assert_eq!(subjects(&repo, "main~1..main"), ["提交"]);
    for (name, encoding) in [("Plain", "GBK"), ("名字", "")] {
        let request = by(
            AuthorScope::Commits(vec!["HEAD".into()]),
            person(name, "a@b.example"),
        );
        let plan = repo.repo.author_plan(&request).unwrap();
        repo.repo.correct_author(&plan).unwrap();
        assert_eq!(subjects(&repo, "main~1..main"), ["提交"]);
        assert_eq!(
            repo.git(&["log", "-1", "--format=%an|%e"]),
            format!("{name}|{encoding}")
        );
    }
}

#[test]
fn published_commits_keep_their_author() {
    let repo = ahead();
    let me = || person("Me", "me@example.com");
    let blockers = |scope| repo.repo.author_plan(&by(scope, me())).unwrap().blockers;
    let commits = AuthorScope::Commits(vec!["main~3".into(), "main".into()]);
    assert_eq!(blockers(commits.clone()), [FixBlocker::Published(1)]);
    let plan = repo.repo.author_plan(&by(commits, me())).unwrap();
    assert!(repo.repo.correct_author(&plan).is_err());
    // Pushed after the preview
    let plan = repo.repo.author_plan(&by(AuthorScope::Unpushed, me())).unwrap();
    repo.git(&["push", "-q", "origin", "main"]);
    let head = at(&repo, "HEAD");
    assert_eq!(
        repo.repo.correct_author(&plan).unwrap_err().code,
        ErrorCode::StalePlan
    );
    assert_eq!(at(&repo, "HEAD"), head);
    assert_eq!(blockers(AuthorScope::Unpushed), [FixBlocker::NothingUnpushed]);
    for bad in [person("", "a@b"), person("a", "a\nb"), person("a<", "b")] {
        assert!(repo.repo.author_plan(&by(AuthorScope::Unpushed, bad)).is_err());
    }
}

// ---- Another name than usual ----

fn use_identity(repo: &TestRepo, email: &str) {
    repo.git(&["config", "user.email", email]);
}

#[test]
fn another_identity_than_usual_is_noticed_once() {
    let repo = TestRepo::new();
    assert_eq!(repo.repo.identity_notice().unwrap(), None);
    repo.commit("a", "1", "one");
    repo.commit("a", "2", "two");
    use_identity(&repo, "private@example.com");
    // Two commits are no habit
    assert_eq!(repo.repo.identity_notice().unwrap(), None);
    use_identity(&repo, "test@example.com");
    repo.commit("a", "3", "three");
    assert_eq!(repo.repo.identity_notice().unwrap(), None);
    use_identity(&repo, "Test@Example.com");
    assert_eq!(repo.repo.identity_notice().unwrap(), None);
    use_identity(&repo, "private@example.com");
    let notice = repo.repo.identity_notice().unwrap().unwrap();
    assert_eq!(
        (notice.usual.email.as_str(), notice.commits),
        ("test@example.com", 3)
    );
    assert_eq!(notice.now.email, "private@example.com");
    repo.repo.accept_identity("Private@example.com").unwrap();
    assert_eq!(repo.repo.identity_notice().unwrap(), None);
    use_identity(&repo, "third@example.com");
    assert!(repo.repo.identity_notice().unwrap().is_some());
    // Used on purpose, by all appearances
    repo.commit("a", "4", "four");
    assert_eq!(repo.repo.identity_notice().unwrap(), None);
}

#[test]
fn fetched_commits_say_nothing_about_the_user() {
    let repo = ahead();
    let clone = repo.sibling("clone");
    let origin = repo.sibling("origin.git");
    repo.git(&["push", "-q", "origin", "main"]);
    Git::bare()
        .writes()
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(&clone)
        .run()
        .unwrap();
    let clone = Repository::open(&clone).unwrap();
    clone.set_identity("Me", "me@example.com", false).unwrap();
    assert_eq!(clone.identity_notice().unwrap(), None);
}

#[test]
fn corrected_commits_count_as_the_new_habit() {
    let repo = ahead();
    use_identity(&repo, "me@example.com");
    assert!(repo.repo.identity_notice().unwrap().is_some());
    let request = by(AuthorScope::Unpushed, person("Me", "me@example.com"));
    let plan = repo.repo.author_plan(&request).unwrap();
    repo.repo.correct_author(&plan).unwrap();
    assert_eq!(repo.repo.identity_notice().unwrap(), None);
}

// ---- A file that should not be there ----

fn without(path: &str, keep_file: bool, ignore: bool) -> RemovalRequest {
    RemovalRequest {
        path: path.into(),
        keep_file,
        ignore,
    }
}

/// `base` is published. A key comes with `one`, changes alone in `key only`, and `three` has nothing to do with it.
fn leaked() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("base", "base\n", "base");
    repo.add_origin();
    repo.write("config/密钥", "secret 1");
    repo.commit("one", "one", "zero");
    repo.git(&["add", "-A"]);
    repo.write("one", "one!");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "one"]);
    repo.commit("config/密钥", "secret 2", "key only");
    repo.commit("three", "three", "three");
    repo
}

/// Whether any commit that is not on the remote has the path.
fn is_known(repo: &TestRepo, path: &str) -> bool {
    !repo
        .git(&["log", "--format=%h", "origin/main..HEAD", "--", path])
        .is_empty()
}

#[test]
fn a_file_leaves_every_unpushed_commit() {
    for (keep, ignore) in [(true, true), (true, false), (false, false), (false, true)] {
        let repo = leaked();
        make_dirty(&repo);
        let before = state(&repo);
        let plan = repo
            .repo
            .removal_plan(&without("config/密钥", keep, ignore))
            .unwrap();
        assert_eq!(plan.blockers, []);
        assert_eq!(names(&plan.commits), ["one", "key only"]);
        assert_eq!(names(&plan.dropped), ["key only"]);
        assert_eq!((plan.rewritten, plan.largest, plan.tracked), (3, 8, true));
        assert!(!plan.is_published() && plan.still_in.is_empty());
        repo.repo.remove_from_commits(&plan).unwrap();
        assert!(!is_known(&repo, "config"));
        assert_eq!(subjects(&repo, "HEAD"), ["base", "zero", "one", "three"]);
        assert_eq!(repo.path().join("config/密钥").exists(), keep);
        let status = repo.git(&["-c", "core.quotePath=false", "status", "--porcelain", "-uall"]);
        assert_eq!(status.contains("config/密钥"), keep && !ignore, "{status}");
        assert_eq!(status.contains(".gitignore"), ignore);
        assert_eq!(repo.read("base"), "staged\nand edited\n");
        assert!(status.contains("MM base"), "{status}");
        repo.git(&["fsck", "--strict"]);
        repo.repo.undo().unwrap();
        assert_eq!(state(&repo), before);
        assert_eq!(repo.read("config/密钥"), "secret 2");
    }
}

#[test]
fn a_file_that_was_deleted_later_is_still_found() {
    let repo = leaked();
    repo.git(&["rm", "-q", "config/密钥"]);
    repo.git(&["commit", "-qm", "delete it"]);
    // A new one that Git does not know is not part of this
    repo.write("config/密钥", "a new one");
    let plan = repo.repo.removal_plan(&without("config", false, false)).unwrap();
    assert_eq!(names(&plan.dropped), ["key only", "delete it"]);
    assert!(!plan.tracked);
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    repo.repo.remove_from_commits(&plan).unwrap();
    assert!(!is_known(&repo, "config"));
    assert_eq!(repo.git(&["rev-parse", "HEAD^{tree}"]), tree);
    assert_eq!(repo.read("config/密钥"), "a new one");
}

#[test]
fn the_same_content_elsewhere_is_pointed_out() {
    let repo = leaked();
    repo.commit("backup/key", "secret 1", "backup");
    repo.git(&["branch", "copy"]);
    let plan = repo
        .repo
        .removal_plan(&without("config/密钥", true, false))
        .unwrap();
    assert_eq!(plan.still_in, ["backup/key"]);
    assert_eq!(plan.kept_by, ["copy"]);
}

#[test]
fn a_file_the_remote_knows_goes_back_to_that_version() {
    let repo = TestRepo::new();
    repo.commit("config", "public", "base");
    repo.add_origin();
    repo.commit("config", "password", "oops");
    repo.commit("other", "other", "other");
    for keep in [true, false] {
        let plan = repo.repo.removal_plan(&without("config", keep, true)).unwrap();
        assert!(plan.is_published() && !plan.can_ignore());
        assert_eq!(names(&plan.dropped), ["oops"]);
        repo.repo.remove_from_commits(&plan).unwrap();
        assert_eq!(repo.git(&["show", "HEAD:config"]), "public");
        assert!(!is_known(&repo, "config"));
        assert_eq!(repo.read("config"), if keep { "password" } else { "public" });
        assert!(!repo.path().join(".gitignore").exists());
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
    }
}

#[test]
fn merges_lose_a_side_that_only_had_the_file() {
    let repo = ahead();
    repo.git(&["switch", "-qc", "side"]);
    repo.commit("key", "secret", "key");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "--no-edit", "side"]);
    repo.git(&["branch", "-D", "side"]);
    repo.commit("last", "last", "last");
    let plan = repo.repo.removal_plan(&without("key", false, false)).unwrap();
    assert_eq!(plan.dropped.len(), 2, "{plan:?}");
    repo.repo.remove_from_commits(&plan).unwrap();
    assert_eq!(subjects(&repo, "HEAD"), ["base", "one", "two", "three", "last"]);
    repo.repo.undo().unwrap();
    // A side with something of its own stays
    repo.git(&["switch", "-qc", "side2"]);
    repo.commit("s", "s", "s");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("m", "m", "m");
    repo.git(&["merge", "-q", "--no-edit", "side2"]);
    let plan = repo.repo.removal_plan(&without("key", false, false)).unwrap();
    repo.repo.remove_from_commits(&plan).unwrap();
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
    assert!(!is_known(&repo, "key"));
    repo.git(&["fsck", "--strict"]);
}

#[test]
fn a_merge_of_newer_published_versions_keeps_the_newer_one() {
    let repo = TestRepo::new();
    repo.commit("config", "1", "base");
    repo.add_origin();
    repo.commit("mine", "mine", "mine");
    repo.commit("config", "password", "oops");
    repo.git(&["checkout", "-q", "HEAD~1", "--", "config"]);
    repo.git(&["commit", "-qm", "take it back"]);
    repo.git(&["switch", "-qc", "theirs", "origin/main"]);
    repo.commit("config", "2", "newer");
    repo.git(&["push", "-q", "origin", "theirs:main"]);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "origin/main"]);
    assert_eq!(repo.read("config"), "2");
    let plan = repo.repo.removal_plan(&without("config", true, false)).unwrap();
    assert_eq!(plan.blockers, []);
    repo.repo.remove_from_commits(&plan).unwrap();
    assert_eq!(repo.git(&["show", "HEAD:config"]), "2");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert!(!subjects(&repo, "HEAD").contains(&"oops".to_owned()));
}

#[test]
fn what_cannot_be_taken_out_is_explained() {
    let repo = leaked();
    let blockers = |path: &str| {
        repo.repo
            .removal_plan(&without(path, true, false))
            .unwrap()
            .blockers
    };
    assert_eq!(blockers("base"), [FixBlocker::NotInUnpushed]);
    assert_eq!(blockers("no such file"), [FixBlocker::NotInUnpushed]);
    for path in ["", ".", "../x", "/etc/passwd"] {
        assert!(
            repo.repo.removal_plan(&without(path, true, false)).is_err(),
            "{path}"
        );
    }
    let only = TestRepo::new();
    only.commit("key", "secret", "key");
    let plan = only.repo.removal_plan(&without("key", true, false)).unwrap();
    assert_eq!(plan.blockers, [FixBlocker::NothingLeft]);
    // The first commit may go as long as another one follows
    only.commit("a", "a", "a");
    let plan = only.repo.removal_plan(&without("key", true, false)).unwrap();
    only.repo.remove_from_commits(&plan).unwrap();
    assert_eq!(subjects(&only, "HEAD"), ["a"]);
    // Somebody commits in between
    let plan = repo.repo.removal_plan(&without("config", true, false)).unwrap();
    repo.commit("new", "new", "new");
    let error = repo.repo.remove_from_commits(&plan).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    assert!(is_known(&repo, "config"));
}

#[test]
fn a_file_too_large_for_undo_is_not_deleted() {
    let repo = ahead();
    // The limit for tests is one megabyte
    repo.commit("big", &"x".repeat(2 << 20), "big");
    assert!(!repo.repo.can_delete_for_removal("big"));
    let plan = repo.repo.removal_plan(&without("big", false, true)).unwrap();
    let head = at(&repo, "HEAD");
    let error = repo.repo.remove_from_commits(&plan).unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
    assert_eq!(at(&repo, "HEAD"), head);
    let plan = repo.repo.removal_plan(&without("big", true, true)).unwrap();
    repo.repo.remove_from_commits(&plan).unwrap();
    assert!(!is_known(&repo, "big") && repo.path().join("big").exists());
    // Undo never overwrites what no snapshot has, and says which file to move away
    let error = repo.repo.undo().unwrap_err();
    assert!(error.message.contains("big"), "{error:?}");
    std::fs::rename(repo.path().join("big"), repo.sibling("big")).unwrap();
    repo.repo.undo().unwrap();
    assert_eq!(at(&repo, "HEAD"), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn files_to_choose_from_start_with_the_suspicious_ones() {
    let repo = ahead();
    repo.commit(".env", "x", "env");
    repo.commit("medium", &"x".repeat(1000), "medium");
    repo.commit("medium", "x", "smaller");
    repo.git(&["rm", "-q", "one"]);
    repo.git(&["commit", "-qm", "gone"]);
    let files = repo.repo.unpushed_files().unwrap();
    assert_eq!((files[0].path.as_str(), files[0].note.is_some()), (".env", true));
    assert_eq!(
        (files[1].path.as_str(), files[1].size, files[1].commits),
        ("medium", 1000, 2)
    );
    assert!(files.iter().any(|file| file.path == "one" && file.commits == 2));
    assert!(!files.iter().any(|file| file.path == "base"));
}

#[cfg(unix)]
#[test]
fn a_refused_push_names_the_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = ahead();
    let id = {
        repo.commit("assets/big.bin", "0123456789", "big");
        at(&repo, "HEAD:assets/big.bin")
    };
    let hook = repo.sibling("origin.git").join("hooks/pre-receive");
    let refuse_with = |text: &str| {
        std::fs::write(
            &hook,
            format!("#!/bin/sh\ncat >&2 <<'EOF'\n{text}\nEOF\nexit 1\n"),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let push = repo.repo.push(
            &crate::remote::PushOptions::default(),
            &crate::runner::Cancel::new(),
            &mut |_| {},
        );
        push.unwrap_err()
    };
    for text in [
        "error: File assets/big.bin is 120.00 MB; this exceeds GitHub's file size limit of 100.00 MB\nerror: GH001: Large files detected.".to_owned(),
        format!("GitLab: You are attempting to check in one or more blobs which exceed the 100MiB limit:\n\n- {id} (120 MiB)"),
    ] {
        let error = refuse_with(&text);
        assert!(names_files(&error), "{}", error.message);
        assert!(error.hint.as_ref().unwrap().contains("were not pushed"), "{error:?}");
        let files = repo.repo.refused_files(&error).unwrap();
        assert_eq!((files.len(), files[0].path.as_str()), (1, "assets/big.bin"));
        assert_eq!(files[0].kind, RefusalKind::TooLarge);
    }
    let error = refuse_with("no pushes on Fridays");
    assert!(!names_files(&error) && repo.repo.refused_files(&error).unwrap().is_empty());
}

#[test]
fn a_submodule_is_not_deleted_along_with_its_entry() {
    let (library, repo) = (TestRepo::new(), ahead());
    library.commit("lib", "1", "lib");
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        "--",
        &library.path().to_string_lossy(),
        "sub",
    ]);
    repo.git(&["commit", "-qm", "with sub"]);
    let before = state(&repo);
    let plan = repo.repo.removal_plan(&without("sub", false, false)).unwrap();
    let error = repo.repo.remove_from_commits(&plan).unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::InvalidArgument);
    assert_eq!(state(&repo), before);
    assert_eq!(repo.read("sub/lib"), "1");
}
