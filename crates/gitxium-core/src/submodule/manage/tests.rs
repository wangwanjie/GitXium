use super::*;
use crate::{submodule::SubmoduleState, testing::TestRepo};

fn quiet(_: Progress) {}

fn address(repo: &TestRepo) -> String {
    repo.path().to_string_lossy().into_owned()
}

/// A library with two commits and a second branch that has one more.
fn library() -> TestRepo {
    let library = TestRepo::new();
    library.commit("lib.txt", "1", "first");
    library.commit("lib.txt", "2", "second");
    library.git(&["checkout", "-q", "-b", "next"]);
    library.commit("lib.txt", "3", "third");
    library.git(&["checkout", "-q", "main"]);
    library
}

fn new(url: impl Into<String>, path: &str) -> NewSubmodule {
    NewSubmodule {
        url: url.into(),
        path: Some(path.into()),
        ..NewSubmodule::default()
    }
}

fn add(repo: &TestRepo, new: &NewSubmodule) -> Result<SubmoduleAddition> {
    repo.repo.add_submodule(new, &Cancel::new(), &mut quiet)
}

/// A repository with a committed submodule in `libs/a b`.
fn project() -> (TestRepo, TestRepo) {
    let (library, repo) = (library(), TestRepo::new());
    repo.commit("a", "a", "one");
    add(&repo, &new(address(&library), "libs/a b")).unwrap();
    repo.git(&["commit", "-qm", "add library"]);
    (repo, library)
}

const PATH: &str = "libs/a b";

fn only(repo: &TestRepo) -> Submodule {
    let mut modules = repo.repo.submodules().unwrap();
    assert_eq!(modules.len(), 1);
    modules.remove(0)
}

fn commit_inside(repo: &TestRepo, path: &str, message: &str) {
    let identity = ["-c", "user.name=x", "-c", "user.email=x@x"];
    let commit = ["commit", "-qam", message];
    repo.git(&[&["-C", path][..], &identity, &commit].concat());
}

#[test]
fn adds_and_takes_back() {
    let (library, repo) = (library(), TestRepo::new());
    repo.commit("a", "a", "one");
    let wanted = new(address(&library), "libs/a b/");
    let plan = repo.repo.inspect_submodule(&wanted, &Cancel::new()).unwrap();
    assert_eq!((plan.path.as_str(), plan.name.as_str()), (PATH, PATH));
    assert_eq!(plan.commit, library.git(&["rev-parse", "main"]));
    assert_eq!((plan.from_branch.as_deref(), plan.branch), (Some("main"), None));
    assert!(
        repo.repo.submodules().unwrap().is_empty(),
        "a preview changes nothing"
    );

    add(&repo, &wanted).unwrap();
    let module = only(&repo);
    assert_eq!(module.state, SubmoduleState::UpToDate);
    assert_eq!(module.on_branch.as_deref(), Some("main"));
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]).lines().count(), 2);

    repo.repo.undo().unwrap();
    assert!(repo.repo.submodules().unwrap().is_empty());
    assert!(
        !repo.path().join("libs").exists(),
        "nothing was in it but what a commit has"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "");

    // Back from what is still below the Git directory, even though the address is gone
    let elsewhere = library.sibling("moved");
    fs::rename(library.path(), &elsewhere).unwrap();
    repo.repo.redo().unwrap();
    assert_eq!(only(&repo).state, SubmoduleState::UpToDate);
    assert_eq!(repo.read("libs/a b/lib.txt"), "2");
}

#[test]
fn undo_leaves_a_folder_with_work_in_it() {
    let (library, repo) = (library(), TestRepo::new());
    repo.commit("a", "a", "one");
    add(&repo, &new(address(&library), PATH)).unwrap();
    repo.write("libs/a b/notes.txt", "mine");
    repo.repo.undo().unwrap();
    assert!(repo.repo.submodules().unwrap().is_empty());
    assert_eq!(repo.read("libs/a b/notes.txt"), "mine");
}

#[test]
fn adds_to_a_repository_without_commits_and_with_those_inside() {
    let deepest = library();
    let library = library();
    let nested = NewSubmodule {
        branch: Some("next".into()),
        ..new(address(&deepest), "deep")
    };
    add(&library, &nested).unwrap();
    assert_eq!(only(&library).branch.as_deref(), Some("next"));
    library.git(&["commit", "-qm", "nested"]);

    let repo = TestRepo::new();
    let unnamed = NewSubmodule {
        path: None,
        ..new(address(&library), "")
    };
    let plan = add(&repo, &unnamed).unwrap();
    // The folder of a test repository has a space and other letters in its name
    assert_eq!(plan.path, "仓库 repo");
    assert_eq!(repo.read("仓库 repo/deep/lib.txt"), "3");
    repo.repo.undo().unwrap();
    assert!(!repo.path().join(&plan.path).exists());
}

#[test]
fn refuses_what_cannot_become_a_submodule() {
    let (repo, library) = project();
    repo.write(".gitignore", "build/\n");
    repo.write("full/x", "x");
    let url = address(&library);
    let code = |new: NewSubmodule| {
        repo.repo
            .inspect_submodule(&new, &Cancel::new())
            .unwrap_err()
            .code
    };
    for path in [
        "../x",
        "/x",
        "-x",
        "x/.git/y",
        ".GIT",
        ".",
        "build/x",
        "libs/a b/inner",
    ] {
        assert_eq!(code(new(&url, path)), ErrorCode::InvalidArgument, "{path}");
    }
    for path in [PATH, "libs", "a", "full"] {
        assert_eq!(code(new(&url, path)), ErrorCode::AlreadyExists, "{path}");
    }
    for url in [
        "",
        "--upload-pack=touch x",
        "a\nb",
        "https://me:secret@host/x.git",
    ] {
        assert_eq!(code(new(url, "x")), ErrorCode::InvalidArgument, "{url}");
    }
    let secret = repo
        .repo
        .inspect_submodule(&new("https://me:secret@host/x.git", "x"), &Cancel::new())
        .unwrap_err();
    assert!(!secret.message.contains("secret@"), "{secret}");
    let on = |branch: &str| NewSubmodule {
        branch: Some(branch.into()),
        ..new(&url, "x")
    };
    assert_eq!(code(on("--force")), ErrorCode::InvalidArgument);
    assert_eq!(code(on("missing")), ErrorCode::NotFound);
    assert_eq!(code(new(address(&TestRepo::new()), "x")), ErrorCode::NotFound);
    let gone = library.sibling("gone").to_string_lossy().into_owned();
    assert!(add(&repo, &new(gone, "x")).is_err());
    assert!(!repo.path().join("x").exists());
}

#[test]
fn a_failed_download_leaves_nothing_behind() {
    let (repo, library) = (TestRepo::new(), library());
    repo.commit("a", "a", "one");
    let cancel = Cancel::new();
    let stop = cancel.clone();
    let result = repo
        .repo
        .add_submodule(&new(address(&library), "x"), &cancel, &mut |_| stop.cancel());
    // A local copy may be done before it reports anything
    if let Err(error) = result {
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(!repo.path().join("x").exists());
        assert!(!repo.repo.git_dir().join("modules/x").exists());
    }

    // A hook that refuses the checkout stands for a full disk or a broken connection
    let folder = repo.path().join("y");
    fs::create_dir(&folder).unwrap();
    fs::write(repo.path().join(".git/index.lock"), "").unwrap();
    assert!(add(&repo, &new(address(&library), "y")).is_err());
    fs::remove_file(repo.path().join(".git/index.lock")).unwrap();
    assert!(folder.is_dir() && fs::read_dir(&folder).unwrap().next().is_none());
    assert!(!repo.repo.git_dir().join("modules/y").exists());
}

#[test]
fn relative_addresses_start_at_the_remote() {
    for (base, url, full) in [
        (
            "https://host/team/app.git",
            "../lib.git",
            "https://host/team/lib.git",
        ),
        ("https://host/team/app/", "../../x/lib", "https://host/x/lib"),
        ("git@host:app.git", "../lib.git", "git@host:lib.git"),
        ("git@host:team/app.git", "../lib.git/", "git@host:team/lib.git"),
        ("/srv/app", "./lib", "/srv/app/lib"),
        (r"C:\team\app.git", "../lib.git", r"C:\team/lib.git"),
        (r"\\nas\team\app\", "../../x/lib", r"\\nas/x/lib"),
        (r"/srv/odd\name", "../lib", "/srv/lib"),
    ] {
        assert_eq!(resolve_address(base, url), full, "{base} {url}");
    }
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    repo.add_origin();
    let library = library();
    let copy = repo.sibling("lib.git");
    let copy = copy.to_string_lossy();
    library.git(&["clone", "-q", "--bare", ".", &copy]);
    let plan = add(
        &repo,
        &NewSubmodule {
            path: None,
            ..new("../lib.git", "")
        },
    )
    .unwrap();
    assert_eq!((plan.path.as_str(), plan.url.as_str()), ("lib", "../lib.git"));
    assert_eq!(repo.read("lib/lib.txt"), "2");
}

#[test]
fn names_the_folder_after_the_address() {
    for (url, name) in [
        ("https://host/team/lib.git", Some("lib")),
        ("https://host/team/lib/", Some("lib")),
        ("git@host:lib.git", Some("lib")),
        ("/srv/lib/.git", Some("lib")),
        ("https://host/-x", None),
        ("", None),
    ] {
        assert_eq!(folder_from_address(url).as_deref(), name, "{url}");
    }
}

#[test]
fn removes_and_brings_back_without_a_download() {
    let (repo, library) = project();
    let place = repo.repo.git_dir().join("modules").join(PATH);
    let before = fs::read_to_string(repo.path().join(".gitmodules")).unwrap();
    fs::rename(library.path(), library.sibling("moved")).unwrap();

    repo.repo.remove_submodule(PATH, false, false).unwrap();
    assert!(repo.repo.submodules().unwrap().is_empty());
    assert!(!repo.path().join("libs").exists() && !repo.path().join(".gitmodules").exists());
    assert!(repo.repo.registered_address(PATH).is_none());
    assert!(place.join("HEAD").is_file(), "the repository is kept");

    repo.repo.undo().unwrap();
    assert_eq!(repo.read(".gitmodules"), before);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(only(&repo).state, SubmoduleState::UpToDate);
    assert_eq!(repo.read("libs/a b/lib.txt"), "2");

    repo.repo.redo().unwrap();
    assert!(!repo.path().join("libs").exists());
    repo.repo.undo().unwrap();
    repo.repo.remove_submodule(PATH, true, false).unwrap();
    assert!(!place.exists());
    // Undo still brings back the entry, for a download later
    repo.repo.undo().unwrap();
    assert_eq!(only(&repo).state, SubmoduleState::NotInitialized);
}

#[test]
fn removal_counts_and_guards_what_only_this_computer_has() {
    let (repo, _library) = project();
    let inspect = || repo.repo.inspect_submodule_removal(PATH).unwrap();
    assert!(!inspect().has_own_work() && inspect().downloaded);

    repo.write("libs/a b/.git-is-not-here", "new");
    repo.write("libs/a b/lib.txt", "edited");
    repo.git(&["-C", PATH, "stash", "-q"]);
    repo.write("libs/a b/lib.txt", "mine");
    commit_inside(&repo, PATH, "mine");
    let exclude = repo
        .repo
        .git_dir()
        .join("modules")
        .join(PATH)
        .join("info/exclude");
    fs::write(exclude, "cache\n").unwrap();
    repo.write("libs/a b/cache/x", "x");
    let found = inspect();
    assert_eq!((found.changed, found.unpushed, found.stashes), (1, 1, 1));
    assert_eq!(found.ignored, ["cache/"]);

    let refused = |purge| repo.repo.remove_submodule(PATH, purge, false).unwrap_err().code;
    assert_eq!(refused(false), ErrorCode::DirtyWorktree);
    assert_eq!(refused(true), ErrorCode::DirtyWorktree);
    let kept = SubmoduleRemoval {
        changed: 0,
        ..found.clone()
    };
    assert_eq!(
        kept.check(true, false).unwrap_err().code,
        ErrorCode::ConfirmationRequired
    );
    assert!(kept.check(false, false).is_ok() && kept.is_final(false));
    assert_eq!(
        repo.repo.deinit_submodule(PATH, false).unwrap_err().code,
        ErrorCode::DirtyWorktree
    );
    assert_eq!(repo.read("libs/a b/lib.txt"), "mine");

    repo.repo.remove_submodule(PATH, false, true).unwrap();
    repo.repo.undo().unwrap();
    // The commit is in the repository that was kept, and the uncommitted file in a snapshot there
    let inner = repo.repo.submodule_at(PATH).unwrap();
    assert_eq!(inspect().unpushed, 1);
    let saved = inner.journal(1).unwrap().remove(0);
    assert_eq!(saved.action, "checkpoint");
    inner.restore_snapshot(&saved.id).unwrap();
    assert_eq!(repo.read("libs/a b/.git-is-not-here"), "new");
}

#[test]
fn removal_minds_a_changed_list_and_unknown_paths() {
    let (repo, _library) = project();
    let list = repo.read(".gitmodules");
    repo.write(".gitmodules", format!("{list}# note\n"));
    let error = repo.repo.remove_submodule(PATH, false, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyWorktree);
    assert_eq!(repo.read("libs/a b/lib.txt"), "2");
    for path in ["a", "libs", "nowhere"] {
        let error = repo.repo.remove_submodule(path, false, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound, "{path}");
    }
}

#[test]
fn never_leaves_the_folder_for_repositories() {
    let (repo, _library) = project();
    let outside = repo.sibling("outside");
    Repository::init(&outside).unwrap();
    let names = ["../../../outside", "/etc", "a/../../x", "-x", ".git"];
    for name in names {
        assert!(repo.repo.module_folder(name).is_none(), "{name}");
    }
}

#[test]
fn changes_the_address_and_the_branch() {
    let (repo, library) = project();
    let copy = library.sibling("copy.git").to_string_lossy().into_owned();
    library.git(&["clone", "-q", "--bare", ".", &copy]);
    let remote = || repo.git(&["-C", PATH, "remote", "get-url", "origin"]);
    let edit = |url: Option<&str>, branch: Option<Option<&str>>| {
        let edit = SubmoduleEdit {
            url: url.map(str::to_owned),
            branch: branch.map(|branch| branch.map(str::to_owned)),
        };
        repo.repo.edit_submodule(PATH, &edit)
    };
    edit(Some(&copy), Some(Some("next"))).unwrap();
    let module = only(&repo);
    assert_eq!((&module.url, module.branch.as_deref()), (&copy, Some("next")));
    assert_eq!(remote(), copy);
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  .gitmodules");
    let same = edit(Some(&copy), Some(Some("next"))).unwrap_err();
    assert_eq!(same.code, ErrorCode::InvalidArgument);

    repo.repo.undo().unwrap();
    assert_eq!(remote(), address(&library));
    assert_eq!(only(&repo).branch, None);

    edit(None, Some(Some("next"))).unwrap();
    edit(None, Some(None)).unwrap();
    assert_eq!(only(&repo).branch, None);
    for (url, branch) in [(Some("-x"), None), (None, Some(Some("-x")))] {
        assert!(edit(url, branch).is_err());
    }
}

#[test]
fn follows_the_remote_on_request() {
    let (repo, library) = project();
    let gap = |module: &Submodule| (module.ahead, module.behind);
    assert_eq!(gap(&only(&repo)), (0, 0));
    assert_eq!(only(&repo).tracked.as_deref(), Some("origin/HEAD"));
    let newer = library.commit("lib.txt", "4", "fourth");
    repo.repo
        .fetch_submodules(&[], &Cancel::new(), &mut quiet)
        .unwrap();
    assert_eq!(gap(&only(&repo)), (0, 1));
    assert_eq!(repo.read("libs/a b/lib.txt"), "2", "only looked");

    let latest = || {
        repo.repo
            .update_submodules_to_latest(&[PATH.into()], &Cancel::new(), &mut quiet)
    };
    repo.write("libs/a b/lib.txt", "edited");
    assert_eq!(latest().unwrap_err().code, ErrorCode::DirtyWorktree);
    repo.git(&["-C", PATH, "checkout", "-q", "."]);
    latest().unwrap();
    let module = only(&repo);
    assert_eq!(
        (module.state, module.checked_out),
        (SubmoduleState::Moved, Some(newer))
    );

    let follow = SubmoduleEdit {
        branch: Some(Some("next".into())),
        ..SubmoduleEdit::default()
    };
    repo.repo.edit_submodule(PATH, &follow).unwrap();
    latest().unwrap();
    assert_eq!(repo.read("libs/a b/lib.txt"), "3");
    assert_eq!(only(&repo).tracked.as_deref(), Some("origin/next"));

    // One that cannot be reached is named
    fs::rename(library.path(), library.sibling("moved")).unwrap();
    let error = repo
        .repo
        .fetch_submodules(&[], &Cancel::new(), &mut quiet)
        .unwrap_err();
    assert!(error.message.starts_with(PATH), "{error}");
}

#[test]
fn takes_down_and_sets_up_again() {
    let (repo, _library) = project();
    repo.repo.deinit_submodule(PATH, false).unwrap();
    assert_eq!(only(&repo).state, SubmoduleState::NotInitialized);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    let again = repo.repo.deinit_submodule(PATH, false).unwrap_err();
    assert_eq!(again.code, ErrorCode::InvalidArgument);
    repo.repo.undo().unwrap();
    assert_eq!(only(&repo).state, SubmoduleState::UpToDate);
    repo.repo.redo().unwrap();
    assert_eq!(only(&repo).state, SubmoduleState::NotInitialized);
}

#[test]
fn a_repository_left_behind_is_used_again_or_left_alone() {
    let (repo, library) = project();
    repo.write("libs/a b/lib.txt", "mine");
    commit_inside(&repo, PATH, "mine");
    let mine = repo.git(&["-C", PATH, "rev-parse", "main"]);
    repo.repo.remove_submodule(PATH, false, false).unwrap();
    let newer = library.commit("lib.txt", "5", "fifth");

    let outdated = NewSubmodule {
        commit: Some(mine.clone()),
        ..new(address(&library), PATH)
    };
    assert_eq!(add(&repo, &outdated).unwrap_err().code, ErrorCode::StalePlan);
    let plan = add(&repo, &new(address(&library), PATH)).unwrap();
    assert!(plan.reuses && plan.commit == newer);
    let module = only(&repo);
    assert_eq!(
        (module.recorded, module.state),
        (Some(newer), SubmoduleState::UpToDate)
    );
    assert_eq!(repo.git(&["-C", PATH, "rev-parse", "main"]), mine, "still there");

    repo.repo.remove_submodule(PATH, false, false).unwrap();
    let other = self::library();
    let plan = add(&repo, &new(address(&other), PATH)).unwrap();
    assert_eq!((plan.name.as_str(), plan.reuses), ("libs/a b-2", false));
}

#[test]
fn every_kind_of_difference_has_its_commits() {
    use crate::model::DiffSource;
    let (repo, _library) = project();
    let first = only(&repo).recorded;
    repo.git(&["-C", PATH, "checkout", "-q", "origin/next"]);
    let next = only(&repo).checked_out;
    repo.git(&["add", PATH]);
    repo.git(&["commit", "-qm", "newer library"]);
    let ends = |source| repo.repo.submodule_pointers(&source, PATH).unwrap();
    let both = [first.clone(), next.clone()];
    let range = |from: &str, to: &str| DiffSource::Range {
        from: from.into(),
        to: to.into(),
        three_dot: false,
    };
    assert_eq!(ends(range("HEAD~1", "HEAD")), both);
    assert_eq!(ends(range("HEAD~2", "HEAD~1")), [None, first.clone()]);
    assert_eq!(ends(DiffSource::Commit { id: "HEAD".into() }), both);
    let nested = repo.path().join("nested");
    Repository::init(&nested).unwrap();
    let identity = ["-c", "user.name=x", "-c", "user.email=x@x"];
    let commit = ["commit", "-q", "--allow-empty", "-m", "x"];
    repo.git(&[&["-C", "nested"][..], &identity, &commit].concat());
    let head = repo.git(&["-C", "nested", "rev-parse", "HEAD"]);
    let untracked = repo.repo.submodule_pointers(&DiffSource::Unstaged, "nested/");
    assert_eq!(untracked.unwrap(), [None, Some(head)]);
    assert_eq!(ends(DiffSource::Restoring { id: "HEAD~1".into() }), [next, first]);
}

#[test]
fn entries_are_checked_while_typing() {
    let check = |url: &str, path: &str, branch: &str| {
        let new = NewSubmodule {
            branch: Some(branch.into()),
            ..new(url, path)
        };
        new.check()
    };
    let url = "https://host/team/lib.git";
    assert_eq!(check(url, "", ""), Ok("lib".into()));
    assert_eq!(check("../lib", " libs/x/ ", "next"), Ok("libs/x".into()));
    for (url, path, branch, problem) in [
        ("", "", "", SubmoduleProblem::Address),
        ("https://me:secret@host/x", "", "", SubmoduleProblem::Password),
        (url, "../x", "", SubmoduleProblem::Folder),
        (url, "", "a b", SubmoduleProblem::Branch),
    ] {
        assert_eq!(check(url, path, branch), Err(problem));
    }
    let follow = |branch: &str| SubmoduleEdit {
        url: None,
        branch: Some(Some(branch.into())),
    };
    assert_eq!(follow(".").check(), Ok(()));
    assert_eq!(follow("-x").check(), Err(SubmoduleProblem::Branch));
}

/// Git keeps the repositories of submodules once per worktree.
#[test]
fn linked_worktrees_have_their_own() {
    let (repo, _library) = project();
    let there = repo.sibling("linked");
    repo.git(&["worktree", "add", "-q", "-b", "topic", &there.to_string_lossy()]);
    let linked = Repository::open(&there).unwrap();
    let state = |of: &Repository| of.submodules().unwrap().first().map(|module| module.state);
    assert_eq!(state(&linked), Some(SubmoduleState::NotInitialized));
    linked.update_submodules(&[], &Cancel::new(), &mut quiet).unwrap();
    assert_eq!(state(&linked), Some(SubmoduleState::UpToDate));
    linked.remove_submodule(PATH, true, false).unwrap();
    assert_eq!(state(&linked), None);
    assert_eq!(state(&repo.repo), Some(SubmoduleState::UpToDate), "left alone");
    assert_eq!(repo.read("libs/a b/lib.txt"), "2");
    linked.undo().unwrap();
    assert_eq!(state(&linked), Some(SubmoduleState::NotInitialized));
}

#[test]
fn a_tag_does_not_make_a_commit_look_pushed() {
    let (repo, _library) = project();
    repo.write("libs/a b/lib.txt", "mine");
    commit_inside(&repo, PATH, "mine");
    repo.git(&["-C", PATH, "tag", "wip"]);
    assert_eq!(repo.repo.inspect_submodule_removal(PATH).unwrap().unpushed, 1);
    let error = repo.repo.remove_submodule(PATH, true, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
}

/// A project whose submodule has another one inside, in `deep`.
fn nested() -> (TestRepo, [TestRepo; 2]) {
    let (deep, library, repo) = (library(), TestRepo::new(), TestRepo::new());
    library.commit("lib.txt", "1", "first");
    add(&library, &new(address(&deep), "deep")).unwrap();
    library.git(&["commit", "-qm", "add deep"]);
    repo.commit("a", "a", "one");
    add(&repo, &new(address(&library), PATH)).unwrap();
    repo.git(&["commit", "-qm", "add library"]);
    (repo, [deep, library])
}

#[test]
fn commits_of_a_nested_submodule_count_without_its_files() {
    let (repo, _others) = nested();
    repo.write("libs/a b/deep/lib.txt", "mine");
    commit_inside(&repo, "libs/a b/deep", "mine");
    let unpushed = || repo.repo.inspect_submodule_removal(PATH).unwrap().unpushed;
    assert_eq!(unpushed(), 1, "counted once");
    repo.git(&["-C", PATH, "submodule", "--quiet", "deinit", "--force", "deep"]);
    assert_eq!(unpushed(), 1);
    let error = repo.repo.remove_submodule(PATH, true, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
}

#[test]
fn changes_in_a_nested_submodule_are_saved_before_its_files_go() {
    let (repo, _others) = nested();
    repo.write("libs/a b/deep/lib.txt", "mine");
    repo.repo.remove_submodule(PATH, false, true).unwrap();
    repo.repo.undo().unwrap();
    let inner = repo
        .repo
        .submodule_at(PATH)
        .unwrap()
        .submodule_at("deep")
        .unwrap();
    let saved = inner.journal(1).unwrap().remove(0);
    assert_eq!(saved.action, "checkpoint");
    inner.restore_snapshot(&saved.id).unwrap();
    assert_eq!(repo.read("libs/a b/deep/lib.txt"), "mine");
}

#[test]
fn work_that_came_after_the_look_is_not_removed() {
    let (repo, _library) = project();
    let seen = repo.repo.inspect_submodule_removal(PATH).unwrap();
    repo.write("libs/a b/lib.txt", "mine");
    commit_inside(&repo, PATH, "mine");
    let error = repo.repo.remove_inspected_submodule(&seen, true).unwrap_err();
    assert_eq!(error.code, ErrorCode::StalePlan);
    assert_eq!(repo.read("libs/a b/lib.txt"), "mine");
    let seen = repo.repo.inspect_submodule_removal(PATH).unwrap();
    repo.repo.remove_inspected_submodule(&seen, true).unwrap();
    assert!(!repo.path().join("libs").exists());
}

#[test]
fn tokens_do_not_get_into_the_shared_list() {
    let token = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
    for url in [
        format!("https://{token}@example.com/a.git"),
        "https://me:secret@example.com/a.git".into(),
    ] {
        let error = check_shared_url(&url).unwrap_err();
        assert!(!format!("{error:?}").contains(token), "{error:?}");
    }
    for url in [
        "https://someone@bitbucket.org/a/b.git",
        "ssh://git@example.com/a.git",
        "git@example.com:a.git",
    ] {
        check_shared_url(url).unwrap();
    }
}

#[test]
fn files_that_turn_up_while_the_remote_is_asked_stay() {
    let (library, repo) = (library(), TestRepo::new());
    repo.commit("a", "a", "one");
    let file = repo.path().join("libs/lib/mine.txt");
    let late = file.clone();
    // Runs after the address was looked at, and before the download
    let racing = repo.repo.only_if(None, move |_| {
        fs::create_dir_all(late.parent().unwrap())?;
        fs::write(&late, "mine")?;
        Ok(())
    });
    let wanted = new(address(&library), "libs/lib");
    let error = racing
        .add_submodule(&wanted, &Cancel::new(), &mut quiet)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::AlreadyExists);
    assert_eq!(fs::read_to_string(file).unwrap(), "mine");
}
