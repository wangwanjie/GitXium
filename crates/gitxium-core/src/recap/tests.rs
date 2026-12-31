use std::path::Path;

use jiff::ZonedDateTime;

use super::{
    text::{Arrange, Format, Labels, Style, sections},
    *,
};
use crate::testing::TestRepo;

/// A Thursday at noon.
fn now() -> ZonedDateTime {
    "2026-12-31T12:00[UTC]".parse().unwrap()
}

/// Commits as somebody at a time. The time of the commit is the same.
fn commit_as(repo: &TestRepo, email: &str, date: &str, message: &str) -> String {
    let when = format!("{date}T10:00:00Z");
    Git::at(repo.path())
        .writes()
        .env("GIT_AUTHOR_DATE", &when)
        .env("GIT_COMMITTER_DATE", &when)
        .env("GIT_AUTHOR_EMAIL", email)
        .args(["commit", "-q", "--allow-empty", "-m", message])
        .run()
        .unwrap();
    repo.git(&["rev-parse", "HEAD"])
}

const ME: &str = "test@example.com";

fn place(repo: &TestRepo, name: &str) -> Place {
    Place {
        path: repo.path().to_owned(),
        name: name.into(),
    }
}

fn request(places: Vec<Place>, span: Span) -> Request {
    Request {
        places,
        period: Period::of(span, &now()).unwrap(),
        emails: vec![],
        merges: false,
    }
}

fn read(request: &Request) -> Recap {
    gather(request, &Cancel::new(), &mut |_, _| {}).unwrap()
}

fn subjects(recap: &Recap) -> Vec<&str> {
    recap.commits().map(|commit| commit.subject.as_str()).collect()
}

fn english() -> Labels {
    Labels::read(|key| {
        let word = key.rsplit('.').next().unwrap();
        match word {
            "uncommitted" => "{count} uncommitted".into(),
            "unpushed" => "{count} unpushed".into(),
            "item" => "{name}: {items}".into(),
            "separator" => ", ".into(),
            word => word.to_owned(),
        }
    })
}

#[test]
fn own_commits_of_all_branches_by_day() {
    let repo = TestRepo::new();
    commit_as(&repo, ME, "2026-12-27", "Sunday before");
    commit_as(&repo, ME, "2026-12-28", "feat: Monday");
    commit_as(&repo, "ada@example.com", "2026-12-29", "Of somebody else");
    repo.git(&["checkout", "-q", "-b", "topic"]);
    commit_as(&repo, "TEST@Example.com", "2026-12-30", "On another branch");
    commit_as(&repo, "work@example.com", "2026-12-31", "From work");
    repo.git(&["checkout", "-q", "main"]);

    let mut request = request(vec![place(&repo, "app")], Span::ThisWeek);
    let recap = read(&request);
    assert_eq!(subjects(&recap), ["On another branch", "feat: Monday"]);
    let days: Vec<_> = recap.repositories[0]
        .days
        .iter()
        .map(|day| day.date.as_str())
        .collect();
    assert_eq!(days, ["2026-12-30", "2026-12-28"]);
    assert!(recap.repositories[0].emails.contains(&ME.to_owned()));

    request.emails = vec![" Work@example.com ".into(), String::new()];
    assert_eq!(subjects(&read(&request)).len(), 3);
    request.period = Period::of(Span::LastWeek, &now()).unwrap();
    assert_eq!(subjects(&read(&request)), ["Sunday before"]);
    request.period = Period::of(Span::Yesterday, &now()).unwrap();
    assert_eq!(subjects(&read(&request)), ["On another branch"]);
}

#[test]
fn remote_branches_and_a_detached_head_count() {
    let repo = TestRepo::new();
    commit_as(&repo, ME, "2026-12-31", "Kept");
    repo.add_origin();
    repo.git(&["checkout", "-q", "-b", "gone"]);
    commit_as(&repo, ME, "2026-12-31", "Only on the remote");
    repo.git(&["push", "-q", "origin", "gone"]);
    repo.git(&["checkout", "-q", "--detach", "main"]);
    repo.git(&["branch", "-D", "gone"]);
    commit_as(&repo, ME, "2026-12-31", "On no branch");
    let recap = read(&request(vec![place(&repo, "app")], Span::Today));
    let mut found = subjects(&recap);
    found.sort_unstable();
    assert_eq!(found, ["Kept", "On no branch", "Only on the remote"]);
    assert_eq!(recap.repositories[0].unfinished.branch, None);
}

#[test]
fn copies_count_once_and_merges_not_at_all() {
    let repo = TestRepo::new();
    commit_as(&repo, ME, "2026-12-01", "Base");
    repo.git(&["checkout", "-q", "-b", "topic"]);
    // Written yesterday; the copy is made later, under another ID
    let original = commit_as(&repo, ME, "2026-12-30", "Fix the parser");
    repo.git(&["checkout", "-q", "main"]);
    commit_as(&repo, ME, "2026-12-30", "Meanwhile");
    repo.git(&["cherry-pick", "--allow-empty", &original]);
    let copy = repo.git(&["rev-parse", "HEAD"]);
    assert_ne!(copy, original);
    repo.git(&["merge", "-q", "--no-ff", "-m", "Merge topic", "topic"]);

    let yesterday = request(vec![place(&repo, "app")], Span::Yesterday);
    let recap = read(&yesterday);
    let mut found = subjects(&recap);
    found.sort_unstable();
    assert_eq!(found, ["Fix the parser", "Meanwhile"]);
    let fix = recap
        .commits()
        .find(|commit| commit.subject == "Fix the parser")
        .unwrap();
    // The later copy is what the user works with now
    assert_eq!(fix.id, copy);
    assert!(fix.copies.contains(&original));

    let today = Request {
        merges: true,
        period: Period::parse("2026-12-01", &ZonedDateTime::now().date().to_string(), &now()).unwrap(),
        ..yesterday
    };
    assert!(subjects(&read(&today)).contains(&"Merge topic"));
}

#[test]
fn a_commit_of_two_worktrees_or_clones_counts_for_the_first() {
    let repo = TestRepo::new();
    commit_as(&repo, ME, "2026-12-31", "Shared");
    repo.add_origin();
    commit_as(&repo, ME, "2026-12-31", "Not pushed");
    let tree = repo.sibling("tree");
    repo.git(&["worktree", "add", "-q", "-b", "side", tree.to_str().unwrap()]);
    let other = TestRepo::new();
    commit_as(&other, ME, "2026-12-01", "Another project");
    // Scripts commit the same to many repositories at once
    commit_as(&other, ME, "2026-12-31", "Shared");
    let second = Place {
        path: tree,
        name: "tree".into(),
    };
    let request = request(
        vec![place(&repo, "app"), second, place(&other, "other")],
        Span::Today,
    );
    let mut outcomes = vec![None; 3];
    let recap = gather(&request, &Cancel::new(), &mut |ix, outcome| {
        outcomes[ix] = Some(outcome.clone());
    })
    .unwrap();
    let counts: Vec<_> = recap
        .repositories
        .iter()
        .map(|repo| repo.commits().count())
        .collect();
    assert_eq!(counts, [2, 0, 1]);
    let unpushed: Vec<_> = recap
        .repositories
        .iter()
        .map(|repo| repo.unfinished.unpushed)
        .collect();
    assert_eq!(unpushed, [Some(1), None, None]);
    // Without the first one the second has them
    let rest = Recap::assemble(request.period, outcomes[1..].iter().flatten());
    assert_eq!(rest.repositories[0].commits().count(), 2);
    let all: HashSet<Oid> = rest.commits().map(|commit| commit.id.clone()).collect();
    assert_eq!(rest.without(&all).commits().count(), 0);
}

#[test]
fn unfinished_work_is_reported() {
    let repo = TestRepo::new();
    commit_as(&repo, ME, "2026-12-31", "Pushed");
    repo.add_origin();
    commit_as(&repo, ME, "2026-12-31", "Here only");
    repo.write("new.txt", "text\n");
    let recap = read(&request(vec![place(&repo, "app")], Span::Today));
    let state = &recap.repositories[0].unfinished;
    assert_eq!((state.uncommitted, state.unpushed), (1, Some(1)));
    assert_eq!(state.branch.as_deref(), Some("main"));
    assert_eq!(english().unfinished(state), "1 uncommitted, 1 unpushed");
}

#[test]
fn missing_broken_and_new_repositories_stop_nothing() {
    let (repo, new, broken) = (TestRepo::new(), TestRepo::new(), TestRepo::new());
    commit_as(&repo, ME, "2026-12-31", "Work");
    std::fs::write(broken.path().join(".git/config"), "[broken").unwrap();
    let gone = Place {
        path: repo.sibling("gone"),
        name: "gone".into(),
    };
    let places = vec![
        gone,
        place(&broken, "broken"),
        place(&new, "new"),
        place(&repo, "app"),
    ];
    let mut heard = 0;
    let recap = gather(&request(places, Span::Today), &Cancel::new(), &mut |_, _| {
        heard += 1
    })
    .unwrap();
    assert_eq!(heard, 4);
    let skipped: Vec<_> = recap
        .skipped
        .iter()
        .map(|skipped| skipped.name.as_str())
        .collect();
    assert_eq!(skipped, ["gone", "broken"]);
    assert_eq!(recap.skipped[0].code, ErrorCode::NotFound);
    let names: Vec<_> = recap.repositories.iter().map(|repo| repo.name.as_str()).collect();
    assert_eq!(names, ["new", "app"]);
    assert_eq!(subjects(&recap), ["Work"]);
    assert!(!recap.lacks_identity());
    assert!(read(&request(vec![], Span::Today)).repositories.is_empty());
}

#[test]
fn a_cancelled_recap_ends_with_an_error() {
    let repo = TestRepo::new();
    let cancel = Cancel::new();
    cancel.cancel();
    let result = gather(
        &request(vec![place(&repo, "app")], Span::Today),
        &cancel,
        &mut |_, _| panic!("nobody waits for this any more"),
    );
    assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
}

#[test]
fn mailmap_leads_from_an_old_address_to_the_new_one() {
    let repo = TestRepo::new();
    commit_as(&repo, "old@example.com", "2026-12-31", "Long ago");
    let request = request(vec![place(&repo, "app")], Span::Today);
    assert_eq!(read(&request).commits().count(), 0);
    repo.write(".mailmap", "Tester <test@example.com> <old@example.com>\n");
    assert_eq!(subjects(&read(&request)), ["Long ago"]);
}

fn entry(subject: &str, time: i64) -> Entry {
    Entry::new(
        format!("{time:040}"),
        "Ada".into(),
        ME.into(),
        time,
        subject.into(),
    )
}

#[test]
fn subjects_are_sorted_into_sections() {
    let cases = [
        (
            "feat(ui): Add a page",
            Section::Features,
            Some("ui"),
            "Add a page",
        ),
        ("fix!: Drop it", Section::Breaking, None, "Drop it"),
        ("🐛 Fix it", Section::Fixes, None, "Fix it"),
        ("chore: :memo: Tidy", Section::Other, None, "Tidy"),
        ("Note: read this", Section::Other, None, "Note: read this"),
        ("feat:", Section::Features, None, "feat:"),
        ("", Section::Other, None, ""),
    ];
    for (subject, section, scope, text) in cases {
        let entry = entry(subject, 1);
        assert_eq!(entry.section, section, "{subject}");
        assert_eq!(entry.scope.as_deref(), scope);
        assert_eq!(entry.text, text);
    }
    let all = [entry("Plain", 1), entry("docs: Say it", 2), entry("feat: New", 3)];
    let order: Vec<_> = sections(&all).into_iter().map(|(section, _)| section).collect();
    assert_eq!(order, [Section::Features, Section::Documentation, Section::Other]);
}

fn sample(subjects: &[&str]) -> Recap {
    let period = Period::parse("2026-12-30", "2026-12-31", &now()).unwrap();
    let start = period.since();
    let commits = subjects.iter().enumerate();
    // Every one on the next day
    let commits = commits.map(|(ix, subject)| entry(subject, start + ix as i64 * 86_400));
    let repo = |name: &str, commits: Vec<Entry>| RepoRecap {
        path: Path::new("/").join(name),
        name: name.into(),
        emails: vec![ME.into()],
        days: by_day(commits, &period),
        unfinished: Unfinished {
            uncommitted: 2,
            ..Unfinished::default()
        },
        common_dir: name.into(),
    };
    let repos = [repo("app", commits.collect()), repo("idle", vec![])];
    Recap::assemble(period.clone(), &repos.map(Outcome::Read))
}

#[test]
fn a_report_in_markdown_and_in_plain_text() {
    let recap = sample(&["feat(ui): Add <b>", "Tidy up"]);
    let mut style = Style::new(Format::Markdown);
    assert_eq!(
        text::recap(&recap, &english(), style),
        "# title 2026-12-30 – 2026-12-31\n\n## app\n\n### features\n\n- ui: Add \\<b>\n\n### other\n\n- Tidy up\n\n\
## unfinished\n\n- app: 2 uncommitted\n- idle: 2 uncommitted\n"
    );
    style.arrange = Arrange::Days;
    style.unfinished = false;
    style.ids = true;
    assert_eq!(
        text::recap(&recap, &english(), style),
        "# title 2026-12-30 – 2026-12-31\n\n## app\n\n### 2026-12-30\n\n- feat(ui): Add \\<b> (00000000)\n\n\
### 2026-12-31\n\n- Tidy up (00000000)\n"
    );
    let mut style = Style::new(Format::Plain);
    style.unfinished = false;
    assert_eq!(
        text::recap(&recap, &english(), style),
        "title 2026-12-30 – 2026-12-31\n\napp\nfeatures\n- ui: Add <b>\nother\n- Tidy up\n"
    );
    // Nothing tells what kind of changes they are
    let plain = text::recap(&sample(&["One", "Two"]), &english(), style);
    assert_eq!(plain, "title 2026-12-30 – 2026-12-31\n\napp\n- One\n- Two\n");
    let empty = text::recap(&sample(&[]), &english(), style);
    assert_eq!(empty, "title 2026-12-30 – 2026-12-31\n\nnothing\n");
}

#[test]
fn markdown_in_subjects_stays_as_it_is_read() {
    let cases = [
        ("Use `Vec<String>` for *all*", "- Use `Vec<String>` for \\*all\\*"),
        (
            "Rename snake_case and __init__",
            "- Rename snake_case and \\_\\_init\\_\\_",
        ),
        ("A lone ` and <br>", "- A lone ` and \\<br>"),
    ];
    let mut style = Style::new(Format::Markdown);
    style.unfinished = false;
    for (subject, expected) in cases {
        let text = text::recap(&sample(&[subject]), &english(), style);
        assert!(text.contains(expected), "{text}");
    }
}

/// Two versions with a fix that was picked for the older one.
fn released() -> TestRepo {
    let repo = TestRepo::new();
    commit_as(&repo, ME, "2026-12-01", "Begin");
    repo.git(&["tag", "v1.0"]);
    let fix = commit_as(&repo, "ada@example.com", "2026-12-02", "fix: Crash");
    commit_as(&repo, ME, "2026-12-03", "feat!: New format");
    repo.git(&["checkout", "-q", "-b", "old", "v1.0"]);
    repo.git(&["cherry-pick", "--allow-empty", &fix]);
    repo.git(&["tag", "-a", "-m", "Fixed", "v1.0.1"]);
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["tag", "v1.1"]);
    commit_as(&repo, ME, "2026-12-04", "Afterwards");
    repo
}

#[test]
fn release_notes_begin_at_the_previous_tag() {
    let repo = released();
    let previous = |name: &str| repo.repo.previous_tag(name).unwrap();
    assert_eq!(previous("v1.1").as_deref(), Some("v1.0"));
    assert_eq!(previous("refs/tags/v1.1").as_deref(), Some("v1.0"));
    assert_eq!(previous("HEAD").as_deref(), Some("v1.1"));
    assert_eq!(previous("refs/heads/main").as_deref(), Some("v1.1"));
    assert_eq!(previous("v1.0"), None);

    let notes = |from: Option<&str>, to: &str| {
        let notes = repo.repo.release_notes(from, to, false, &Cancel::new());
        notes.unwrap()
    };
    let all = |notes: &release::ReleaseNotes| {
        let commits = notes.commits.iter();
        commits.map(|commit| commit.subject.clone()).collect::<Vec<_>>()
    };
    let new = notes(Some("v1.0"), "refs/tags/v1.1");
    assert_eq!(all(&new), ["feat!: New format", "fix: Crash"]);
    assert_eq!((new.to.name.as_str(), new.date.as_str()), ("v1.1", "2026-12-03"));
    // The other version has the fix already
    let later = notes(Some("v1.0.1"), "v1.1");
    assert_eq!((all(&later).len(), later.already_there), (1, 1));
    assert_eq!(all(&notes(None, "v1.0")), ["Begin"]);
    assert!(notes(Some("v1.1"), "v1.1").commits.is_empty());

    let mut style = Style::new(Format::Markdown);
    style.authors = true;
    let text = text::release(&new, &english(), style);
    let name = repo.git(&["log", "-1", "--format=%an"]);
    assert_eq!(
        text,
        format!(
            "# v1.1 (2026-12-03)\n\n### breaking\n\n- New format ({name})\n\n### fixes\n\n- Crash ({name})\n"
        )
    );
    let plain = text::release(
        &notes(Some("v1.1"), "v1.1"),
        &english(),
        Style::new(Format::Plain),
    );
    assert_eq!(plain, "v1.1 (2026-12-03)\n\nnothing\n");
    // What has no version yet is not called by the name Git has for it
    let plain = text::release(
        &notes(Some("v1.1"), "HEAD"),
        &english(),
        Style::new(Format::Plain),
    );
    assert!(plain.starts_with("unreleased ("), "{plain}");
}

#[test]
fn notes_of_unknown_versions_are_refused() {
    let repo = released();
    for (from, to) in [
        (None, "v9"),
        (Some("v9"), "v1.1"),
        (None, "--all"),
        (Some("-x"), "v1.1"),
    ] {
        assert!(
            repo.repo.release_notes(from, to, false, &Cancel::new()).is_err(),
            "{from:?} {to}"
        );
    }
    let empty = TestRepo::new();
    assert!(empty.repo.previous_tag("HEAD").is_err());
}
