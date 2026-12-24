use super::*;
use crate::testing::TestRepo;

fn find<'a>(list: &'a RescueCandidates, source: RescueSource, id: &str) -> Option<&'a RescueCandidate> {
    list.candidates
        .iter()
        .find(|candidate| candidate.source == source && candidate.id == id)
}

/// Everything a rescue must leave alone.
fn position(repo: &TestRepo) -> Vec<String> {
    vec![
        repo.git(&["symbolic-ref", "-q", "HEAD"]),
        repo.git(&["rev-parse", "HEAD"]),
        repo.git(&["status", "--porcelain"]),
        repo.git(&["diff", "HEAD"]),
        repo.git(&["diff", "--cached"]),
    ]
}

fn object_path(repo: &TestRepo, id: &str) -> PathBuf {
    repo.path().join(".git/objects").join(&id[..2]).join(&id[2..])
}

#[test]
fn a_deleted_branch_is_found_and_rescued_without_moving_anything() {
    let repo = TestRepo::new();
    let base = repo.commit("a", "1\n", "base");
    repo.repo.create_branch("topic", None, true).unwrap();
    let lost = repo.commit("b", "b\n", "lost 工作");
    repo.repo.switch("main").unwrap();
    repo.repo.delete_branch("topic", true).unwrap();
    repo.write("a", "2\n");
    repo.git(&["add", "a"]);
    repo.write("a", "3\n");

    let list = repo.repo.rescue_candidates().unwrap();
    assert!(!list.truncated);
    for source in [RescueSource::Reflog, RescueSource::Journal] {
        let found = find(&list, source, &lost).unwrap_or_else(|| panic!("{source:?}"));
        assert_eq!(
            (found.subject.as_str(), found.author.as_str()),
            ("lost 工作", "测试者")
        );
        assert!(found.exists && !found.reachable, "{found:?}");
        assert!(find(&list, source, &base).is_some_and(|base| base.reachable));
    }
    let journal = find(&list, RescueSource::Journal, &lost).unwrap();
    assert_eq!(
        (journal.name.as_str(), journal.event.as_deref()),
        ("topic", Some("branch.delete"))
    );
    assert!(list.candidates.is_sorted_by(|a, b| a.time >= b.time));

    let before = position(&repo);
    repo.repo.rescue_branch("rescue/一", &lost).unwrap();
    assert_eq!(position(&repo), before);
    assert_eq!(repo.git(&["rev-parse", "rescue/一"]), lost);
    let list = repo.repo.rescue_candidates().unwrap();
    assert!(find(&list, RescueSource::Reflog, &lost).unwrap().reachable);
    let taken = repo.repo.rescue_branch("rescue/一", &base).unwrap_err();
    assert_eq!(taken.code, ErrorCode::AlreadyExists);
    assert_eq!(repo.git(&["rev-parse", "rescue/一"]), lost);
    // The failed attempt changed nothing, so undo goes straight to the branch
    repo.repo.undo().unwrap();
    assert!(repo.git(&["branch", "--list", "rescue/*"]).is_empty());
    assert_eq!(position(&repo), before);
}

#[test]
fn commits_on_a_detached_head_count_as_lost() {
    let repo = TestRepo::new();
    let base = repo.commit("a", "1\n", "base");
    repo.repo.checkout_detached(&base).unwrap();
    repo.write("a", "2\n");
    repo.repo.stage(&[]).unwrap();
    repo.git(&["commit", "-q", "-m", "detached"]);
    let detached = repo.git(&["rev-parse", "HEAD"]);
    // Still checked out, but nothing would lead to it after the next switch
    let list = repo.repo.rescue_candidates().unwrap();
    assert!(!find(&list, RescueSource::Reflog, &detached).unwrap().reachable);
    repo.repo.switch("main").unwrap();
    let list = repo.repo.rescue_candidates().unwrap();
    let found = find(&list, RescueSource::Journal, &detached).unwrap();
    assert_eq!((found.name.as_str(), found.reachable), ("HEAD", false));
}

#[test]
fn the_journal_remembers_what_other_programs_removed() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    repo.git(&["branch", "side"]);
    repo.git(&["checkout", "-q", "side"]);
    let lost = repo.commit("b", "b\n", "outside");
    repo.git(&["checkout", "-q", "main"]);
    repo.repo.create_tag("mark", "HEAD", None).unwrap();
    repo.git(&["branch", "-q", "-D", "side"]);
    repo.git(&["reflog", "expire", "--expire=all", "--all"]);
    repo.repo.create_tag("later", "HEAD", None).unwrap();
    let list = repo.repo.rescue_candidates().unwrap();
    assert!(find(&list, RescueSource::Reflog, &lost).is_none());
    let found = find(&list, RescueSource::Journal, &lost).unwrap();
    assert_eq!((found.name.as_str(), &found.event), ("side", &None));
    assert!(found.exists);
}

#[test]
fn checkpoints_are_listed_by_name() {
    let repo = TestRepo::new();
    repo.repo.checkpoint("还没有提交").unwrap();
    let head = repo.commit("a", "1\n", "base");
    repo.write("a", "unsaved\n");
    repo.repo.checkpoint("第一次").unwrap();
    repo.repo.checkpoint("第二次").unwrap();
    let list = repo.repo.rescue_candidates().unwrap();
    let names: HashSet<&str> = list
        .candidates
        .iter()
        .filter(|candidate| candidate.source == RescueSource::Checkpoint)
        .map(|candidate| {
            assert_eq!(candidate.id, head);
            candidate.name.as_str()
        })
        .collect();
    assert_eq!(names, HashSet::from(["第一次", "第二次"]));
}

#[test]
fn removed_objects_are_never_promised() {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "base");
    repo.git(&["checkout", "-q", "--detach"]);
    let parent = repo.commit("b", "b\n", "parent");
    let gone = repo.commit("c", "c\n", "gone");
    let blob = repo.git(&["rev-parse", "HEAD:c"]);
    let child = repo.commit("d", "d\n", "child");
    repo.git(&["checkout", "-q", "main"]);

    // A missing file is not visible in the list, but the rescue notices it
    fs::remove_file(object_path(&repo, &blob)).unwrap();
    let list = repo.repo.rescue_candidates().unwrap();
    assert!(find(&list, RescueSource::Reflog, &gone).unwrap().exists);
    let error = repo.repo.rescue_branch("rescue", &gone).unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);

    fs::remove_file(object_path(&repo, &gone)).unwrap();
    let list = repo.repo.rescue_candidates().unwrap();
    let found = find(&list, RescueSource::Reflog, &gone).unwrap();
    assert!(!found.exists && !found.reachable && found.subject.is_empty());
    // Its child exists although its history is broken; the commit before is untouched
    let child_entry = find(&list, RescueSource::Reflog, &child).unwrap();
    assert!(child_entry.exists && !child_entry.reachable);
    for id in [&gone, &child] {
        let error = repo.repo.rescue_branch("rescue", id).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound, "{error}");
    }
    assert!(repo.git(&["branch", "--list", "rescue"]).is_empty());
    repo.repo.rescue_branch("rescue", &parent).unwrap();
}

#[test]
fn names_and_ids_are_checked() {
    let repo = TestRepo::new();
    let head = repo.commit("a", "1\n", "base");
    for (name, id) in [
        ("-f", head.as_str()),
        ("", &head),
        ("a b", &head),
        ("ok", "--all"),
        ("ok", "main"),
        ("ok", &head[..8]),
    ] {
        let error = repo.repo.rescue_branch(name, id).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{name} {id}");
    }
    assert!(repo.repo.journal(10).unwrap().is_empty(), "nothing was attempted");
}

#[test]
fn listing_writes_nothing_and_works_in_empty_and_linked_worktrees() {
    let repo = TestRepo::new();
    assert_eq!(
        repo.repo.rescue_candidates().unwrap(),
        RescueCandidates::default()
    );
    repo.commit("a", "1\n", "base");
    let path = repo.sibling("linked");
    repo.git(&["worktree", "add", "-q", "--detach", &path.to_string_lossy()]);
    let linked = Repository::open(&path).unwrap();
    fs::write(path.join("x"), "x").unwrap();
    linked.git().writes().args(["add", "x"]).run().unwrap();
    linked
        .git()
        .writes()
        .args(["commit", "-q", "-m", "in linked"])
        .run()
        .unwrap();
    let id = linked.resolve("HEAD").unwrap();
    for repository in [&repo.repo, &linked] {
        let list = repository.rescue_candidates().unwrap();
        assert!(find(&list, RescueSource::Reflog, &id).is_some());
    }
    assert!(!repo.path().join(".git/gitxium").exists());
    assert!(!linked.git_dir().join("gitxium").exists());
}

#[test]
fn reads_reflog_lines_without_messages_and_reports_older_ones() {
    let (a, b, zero) = ("a".repeat(40), "b".repeat(40), "0".repeat(40));
    let mut entries = vec![];
    let text = format!("{a} {b} Li Lei <l@e> 100 +0800\n{b} {zero} N <n@e> 200 +0000\tmoved: x\n");
    assert!(!parse_log(&text, "HEAD", &mut entries));
    let found: Vec<_> = entries
        .iter()
        .map(|entry| (&entry.id, entry.time, &entry.event))
        .collect();
    assert_eq!(found, [(&b, 100, &None), (&a, 100, &None)]);
    let many = format!("{a} {b} N <n@e> 1 +0000\tx\n").repeat(LINES + 1);
    assert!(parse_log(&many, "HEAD", &mut entries));
}
