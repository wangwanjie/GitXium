//! Real shells: starting, typing, resizing, and that nothing is left after the end.
#![cfg(unix)]

use std::{
    process::Command,
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant},
};

use gitxium_terminal::{
    Color, CursorShape, Event, Found, Grab, Named, Options, Preferences, Session, Size, Spot, Step, Target,
    fixed,
};

/// Only matters when something hangs; a busy computer can take ten times as long as an idle one.
const LIMIT: Duration = Duration::from_secs(30);

struct Running {
    session: Session,
    events: Receiver<Event>,
    _folder: tempfile::TempDir,
}

/// A plain shell without anybody's startup files.
fn start() -> Running {
    start_with(&["-i"], |_| {})
}

fn start_with(arguments: &[&str], edit: impl FnOnce(&mut Options)) -> Running {
    let folder = tempfile::tempdir().unwrap();
    let mut options = Options::new(folder.path().canonicalize().unwrap());
    let owned = arguments.iter().map(|argument| (*argument).to_owned());
    options.program = Some(("/bin/sh".into(), owned.collect()));
    edit(&mut options);
    let (sender, events) = channel();
    let sender = std::sync::Mutex::new(sender);
    let session = Session::open(options, move |event| {
        let _ = sender.lock().unwrap().send(event);
    })
    .unwrap();
    // What is typed before the prompt appears is echoed first, and the prompt then ends up in front of
    // the output on the same line
    if arguments == ["-i"] {
        wait("the prompt", || !session.frame().screen().trim().is_empty());
    }
    Running {
        session,
        events,
        _folder: folder,
    }
}

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < LIMIT, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Running {
    fn run(&self, line: &str) {
        self.session.type_in(format!("{line}\r").into_bytes());
    }

    fn wait_for(&self, text: &str) {
        let shown = || self.session.frame().screen();
        let start = Instant::now();
        while !shown().lines().any(|line| line.trim() == text) {
            assert!(start.elapsed() < LIMIT, "no {text:?} in:\n{}", shown());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// As the system lists it; a zombie is still there and has the state Z.
fn exists(id: &str) -> bool {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", id])
        .output()
        .unwrap();
    !output.stdout.is_empty()
}

#[test]
fn a_shell_starts_in_the_folder_and_answers() {
    let shell = start();
    shell.run("printf '%s\\n' \"at:$(pwd -P)\" | tail -c 9; echo; printf 'size:'; stty size");
    shell.wait_for("size:24 80");
    let folder = shell._folder.path().canonicalize().unwrap();
    shell.run("pwd -P > where; echo \"$TERM\"");
    shell.wait_for("xterm-256color");
    let place = std::fs::read_to_string(folder.join("where")).unwrap();
    assert_eq!(place.trim(), folder.to_str().unwrap());
}

#[test]
fn a_new_size_reaches_the_programs() {
    let shell = start();
    let _ = shell.session.resize(Size {
        columns: 100,
        rows: 30,
        cell: (8, 16),
    });
    shell.run("stty size");
    shell.wait_for("30 100");
    assert_eq!(shell.session.frame().lines.len(), 30);
    // Nonsense while a window is being laid out must not reach the system
    let _ = shell.session.resize(Size {
        columns: 0,
        rows: 0,
        cell: (0, 0),
    });
    let _ = shell.session.resize(Size {
        columns: u16::MAX,
        rows: u16::MAX,
        cell: (u16::MAX, u16::MAX),
    });
    // Read from a file, as the shell redraws its line after each change
    let answer = shell._folder.path().join("answer");
    shell.run("stty size > answer.new && mv answer.new answer");
    wait("the size", || answer.exists());
    assert_eq!(std::fs::read_to_string(answer).unwrap().trim(), "500 1000");
}

#[test]
fn colors_wide_characters_and_styles_are_kept_apart() {
    let shell = start();
    shell.run(r"clear; printf '\033[31mred\033[0m 中文x \033[1;4mbold\033[0m \033[48;2;1;2;3m!\033[0m\n'; echo done");
    shell.wait_for("done");
    let frame = shell.session.frame();
    let line = (0..frame.lines.len())
        .find(|row| frame.text(*row).starts_with("red"))
        .map(|row| &frame.lines[row])
        .unwrap();
    assert_eq!(line[0].text, "red");
    assert_eq!(line[0].color, Color::Named(Named::Classic(1)));
    let wide = line.iter().find(|run| run.text == "文").unwrap();
    assert_eq!(wide.columns, 6..8);
    let bold = line.iter().find(|run| run.text == "bold").unwrap();
    assert!(bold.bold && bold.underline && bold.columns.start == 10);
    assert!(
        matches!(line.last().unwrap().background, Color::Exact(rgb) if (rgb.r, rgb.g, rgb.b) == (1, 2, 3))
    );
}

#[test]
fn colors_by_number_leave_their_look_to_the_theme() {
    let shell = start();
    shell.run(r"clear; printf '\033[48;5;236;38;5;76mbar\033[48;5;4;38;5;15mold\033[0m\n'; echo done");
    shell.wait_for("done");
    let frame = shell.session.frame();
    let line = (0..frame.lines.len())
        .find(|row| frame.text(*row).starts_with("barold"))
        .map(|row| &frame.lines[row])
        .unwrap();
    let colors = |ix: usize| (line[ix].color, line[ix].background);
    assert_eq!(colors(0), (Color::Indexed(76), Color::Indexed(236)));
    let classic = |index| Color::Named(Named::Classic(index));
    assert_eq!(colors(1), (classic(15), classic(4)));
    let values = [16, 76, 231, 232, 236, 255].map(|index| {
        let color = fixed(index);
        (color.r, color.g, color.b)
    });
    let gray = |shade| (shade, shade, shade);
    assert_eq!(
        values,
        [gray(0), (95, 215, 0), gray(255), gray(8), gray(48), gray(238)]
    );
}

#[test]
fn old_lines_can_be_scrolled_to_and_copied() {
    let shell = start();
    shell.run("i=0; while [ $i -lt 100 ]; do echo line-$i; i=$((i+1)); done; echo done");
    shell.wait_for("done");
    let before = shell.session.frame();
    assert!(before.history > 70 && before.offset == 0);
    shell.session.scroll(60);
    let back = shell.session.frame();
    assert_eq!(back.offset, 60);
    let row = (0..24).find(|row| back.text(*row).starts_with("line-")).unwrap();
    let spot = |column, right_half| Spot {
        column,
        row,
        right_half,
    };
    shell.session.select(spot(0, false), Grab::Characters);
    shell.session.extend_selection(spot(3, true));
    assert_eq!(shell.session.background().selected_text().unwrap(), "line");
    assert!(shell.session.frame().lines[row].iter().any(|run| run.selected));
    shell.session.select(spot(1, false), Grab::Lines);
    assert_eq!(
        shell.session.background().selected_text().unwrap().trim_end(),
        back.text(row)
    );
    // Typing returns to the prompt
    shell.run("echo again");
    shell.wait_for("again");
    assert_eq!(shell.session.frame().offset, 0);
    assert!(shell.session.background().selected_text().is_none());
}

#[test]
fn a_program_in_front_is_named_and_an_idle_shell_is_not() {
    let shell = start();
    shell.run("echo ready");
    shell.wait_for("ready");
    wait("the shell waits", || shell.session.job().is_none());
    shell.run("sleep 300");
    wait("sleep runs", || shell.session.job().as_deref() == Some("sleep"));
    shell.session.write(&b"\x03"[..]);
    wait("sleep was interrupted", || shell.session.job().is_none());
}

#[test]
fn the_end_takes_everything_along_and_leaves_no_zombie() {
    let shell = start();
    shell.run("sleep 301 & echo background=$!");
    let mut id = String::new();
    wait("the background job", || {
        let screen = shell.session.frame().screen();
        let found = screen.lines().find_map(|line| line.strip_prefix("background="));
        id = found.unwrap_or_default().trim().to_owned();
        !id.is_empty()
    });
    shell.run("sleep 302");
    wait("sleep runs", || shell.session.job().is_some());
    let own = shell.session.process_id().to_string();
    assert!(exists(&own) && exists(&id));
    shell.session.end();
    assert!(shell.session.wait_gone(LIMIT));
    // Not even as a zombie: this very process is its parent
    assert!(!exists(&own));
    wait("the background job is gone", || !exists(&id));
}

#[test]
fn a_shell_that_ignores_the_goodbye_is_ended_all_the_same() {
    let shell = start_with(
        &[
            "-c",
            "trap '' HUP TERM INT; echo stubborn; while :; do sleep 1; done",
        ],
        |_| {},
    );
    shell.wait_for("stubborn");
    let own = shell.session.process_id().to_string();
    let start = Instant::now();
    drop(shell);
    wait("it is gone", || !exists(&own));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn an_exit_is_reported_and_collected_right_away() {
    let shell = start();
    let own = shell.session.process_id().to_string();
    shell.run("exit 7");
    let code = std::iter::from_fn(|| shell.events.recv_timeout(LIMIT).ok()).find_map(|event| match event {
        Event::Exited(code) => Some(code),
        _ => None,
    });
    assert_eq!(code, Some(Some(7)));
    // Although the session, whose last output is still to be read, is kept
    assert!(shell.session.wait_gone(LIMIT));
    assert!(!exists(&own));
    assert!(shell.session.has_exited() && shell.session.job().is_none());
    shell.session.type_in(&b"nobody listens"[..]);
    let _ = shell.session.resize(Size::default());
}

#[test]
fn news_come_once_until_they_are_read() {
    let shell = start();
    shell.run("echo ready");
    shell.wait_for("ready");
    // The prompt after it can be late. An event thrown away without looking at the screen would be the last one
    wait("silence", || {
        shell.session.frame();
        std::thread::sleep(Duration::from_millis(200));
        shell.events.try_iter().count() == 0
    });
    shell.run("i=0; while [ $i -lt 2000 ]; do echo $i; i=$((i+1)); done; echo finished > mark");
    let mark = shell._folder.path().join("mark");
    wait("the loop", || mark.exists());
    // On a busy computer the output is read later than the file appears
    let mut changes = 0;
    let mut news = || {
        let new = shell.events.try_iter().filter(|event| *event == Event::Changed);
        changes += new.count();
        changes
    };
    wait("the news", || news() > 0);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(news(), 1);
}

#[test]
fn a_missing_folder_or_program_is_an_error() {
    let folder = tempfile::tempdir().unwrap();
    let missing = Options::new(folder.path().join("gone"));
    assert!(Session::open(missing, |_| {}).is_err());
    let mut options = Options::new(folder.path());
    options.program = Some(("/no/such/shell".into(), Vec::new()));
    assert!(Session::open(options, |_| {}).is_err());
}

/// Sends control sequences and returns what the terminal typed into the shell in return.
fn answers(shell: &Running, sequences: &str) -> String {
    let folder = shell._folder.path();
    std::fs::write(folder.join("evil"), sequences).unwrap();
    shell.run("stty raw -echo min 0 time 10; cat evil; cat > answer; stty sane; mv answer answers");
    let file = folder.join("answers");
    wait("the answers", || file.exists());
    std::fs::read_to_string(file).unwrap()
}

#[test]
fn output_cannot_reach_the_clipboard_and_colors_are_answered() {
    let shell = start_with(&["-i"], |options| {
        options.palette.background = gitxium_terminal::Rgb { r: 1, g: 2, b: 3 };
    });
    let answers = answers(&shell, "\x1b]52;c;aGk=\x07\x1b]52;c;?\x07\x1b]11;?\x07");
    assert_eq!(answers, "\x1b]11;rgb:0101/0202/0303\x07");
    assert_eq!(shell.session.news().copied, None);
}

#[test]
fn text_is_copied_only_when_allowed_and_never_read() {
    let shell = start_with(&["-i"], |options| options.preferences.may_copy = true);
    let long = "eHh4".repeat(300_000);
    let sequences = format!("\x1b]52;c;aGk=\x07\x1b]52;c;?\x07\x1b]52;c;{long}\x07");
    assert_eq!(answers(&shell, &sequences), "");
    // What was too long to pass in one piece does not take the place of the other text
    assert_eq!(shell.session.news().copied.as_deref(), Some("hi"));
    assert_eq!(shell.session.news().copied, None);
}

#[test]
fn no_answer_contains_text_of_the_output() {
    let shell = start();
    let word = "touch pwned";
    let sequences = [
        // Titles, and the ways to ask for them
        format!("\x1b]0;{word}\x07\x1b]2;{word}\x1b\\\x1b[21t\x1b[20t\x1b[22t\x1b[23t"),
        // Colors with something else around the question
        format!("\x1b]10;?;{word}\x07\x1b]4;1;?;{word};?\x07\x1b]11;{word}\x07\x1b]4;{word};?\x07"),
        // Status, version, attributes, modes and settings
        format!(
            "\x1b[c\x1b[>c\x1b[5n\x1b[6n\x1b[>q\x1b[?25$p\x1b[4$p\x1b[14t\x1b[18t\x1bP$q{word}\x1b\\\x1bP+q{word}\x1b\\"
        ),
        format!(
            "\x1bZ\x05\x1b]8;;http://{word}\x07x\x1b]8;;\x07\x1b]7;{word}\x07\x1b]1337;{word}\x07\x1b_{word}\x1b\\"
        ),
    ];
    let answers = answers(&shell, &sequences.concat());
    assert!(answers.contains("\x1b[0n"), "{answers:?}");
    assert!(
        !answers.contains("touch") && !answers.contains("pwned"),
        "{answers:?}"
    );
    assert!(!answers.contains(['\r', '\n']), "{answers:?}");
}

#[test]
fn a_flood_of_titles_and_questions_stays_small() {
    let shell = start();
    let events = || {
        shell
            .events
            .try_iter()
            .filter(|event| *event == Event::News)
            .count()
    };
    shell.session.news();
    events();
    let title = format!("\x1b]0;{}\u{202e}\x07\x07\x1b[5n", "t".repeat(3000));
    let start = Instant::now();
    let answers = answers(&shell, &title.repeat(10_000));
    let seconds = start.elapsed().as_secs() as usize + 2;
    let count = answers.len() / 4;
    assert!(count <= 2000 * seconds, "{count} in {seconds} seconds");
    assert_eq!(events(), 1);
    let news = shell.session.news();
    assert!(news.bell && news.title.unwrap().len() <= 120);
}

#[test]
fn everything_scrolled_away_can_be_found_and_shown() {
    let shell = start();
    shell.run("i=0; while [ $i -lt 3000 ]; do echo row-$i-end; i=$((i+1)); done; echo Fin");
    shell.wait_for("Fin");
    let search = shell.session.background();
    let shown = || (search.selected_text().unwrap_or_default(), shell.session.frame());
    let at_selection = |frame: &gitxium_terminal::Frame| {
        let row = frame
            .lines
            .iter()
            .position(|runs| runs.iter().any(|run| run.selected));
        frame.text(row.expect("the match is in view"))
    };
    assert_eq!(search.find("ROW-1234-", Step::Stay), Found::Nothing);
    assert_eq!(search.find("row-1234-", Step::Stay), Found::Shown);
    let (text, frame) = shown();
    assert_eq!(
        (text.as_str(), at_selection(&frame).as_str()),
        ("row-1234-", "row-1234-end")
    );

    // From there up and down, and around the ends
    for (step, wanted) in [
        (Step::Older, "row-1233-end"),
        (Step::Newer, "row-1234-end"),
        (Step::Newer, "row-1235-end"),
    ] {
        assert_eq!(search.find("-end", step), Found::Shown);
        assert_eq!(at_selection(&shown().1), wanted);
    }
    assert_eq!(search.find("fin", Step::Newer), Found::Shown);
    assert_eq!(search.find("row-0-", Step::Newer), Found::Shown);
    assert_eq!(at_selection(&shown().1), "row-0-end");
    // The only one is found again
    for step in [Step::Older, Step::Newer, Step::Stay] {
        assert_eq!(search.find("row-0-", step), Found::Shown);
    }
    assert_eq!(search.find("", Step::Stay), Found::Nothing);

    shell.session.mark("end");
    let marked = shown().1.lines.iter().flatten().filter(|run| run.found).count();
    assert!(marked > 10, "{marked}");
    shell.session.mark("");
    assert!(shell.session.frame().lines.iter().flatten().all(|run| !run.found));
}

#[test]
fn a_line_without_an_end_is_searched_as_well() {
    let shell = start();
    let mut text = "x".repeat(80 * 700);
    text.insert_str(80 * 350 - 3, "needle");
    std::fs::write(shell._folder.path().join("long"), text).unwrap();
    shell.run("clear; cat long; echo; echo Fin");
    shell.wait_for("Fin");
    let search = shell.session.background();
    for step in [Step::Older, Step::Older, Step::Newer, Step::Newer] {
        assert_eq!(search.find("needle", step), Found::Shown);
        // Across the edge of the screen
        assert_eq!(search.selected_text().as_deref(), Some("needle"));
    }
    assert_eq!(search.find("needles", Step::Older), Found::Nothing);
}

#[test]
fn links_are_found_where_they_are_shown() {
    let shell = start();
    let long = format!("https://a.example/{}", "y".repeat(100));
    shell.run(&format!(
        r"clear; printf 'see {long} now\n\033]8;;https://b.example/\033\\safe\033]8;;file:///x\033\\bad\033]8;;\033\\\nsrc/a.rs:3\n'; echo Fin"
    ));
    shell.wait_for("Fin");
    let frame = shell.session.frame();
    let link = |text: &str| {
        let (row, column) = (0..24)
            .find_map(|row| Some((row, frame.text(row).find(text)?)))
            .unwrap();
        shell.session.link_at(Spot {
            column,
            row,
            right_half: false,
        })
    };
    let web = link("a.example").unwrap();
    assert_eq!(web.target, Target::Web(long));
    assert_eq!(web.cells, [(0, 4..80), (1, 0..42)]);
    // The address counts, whatever the text says
    let hidden = link("safe").unwrap();
    assert_eq!(hidden.target, Target::Web("https://b.example/".into()));
    assert_eq!(hidden.cells, [(2, 0..4)]);
    assert_eq!(link("bad"), None);
    let file = link("src/a.rs").unwrap();
    assert_eq!(
        file.target,
        Target::File(vec!["src/a.rs:3".into(), "src/a.rs".into()])
    );
}

#[test]
fn the_folder_of_the_shell_is_known() {
    let shell = start();
    let folder = shell._folder.path().canonicalize().unwrap();
    assert_eq!(shell.session.background().folder().unwrap(), folder);
    shell.run("mkdir 'a 中'; cd 'a 中'; echo there");
    shell.wait_for("there");
    assert_eq!(shell.session.background().folder().unwrap(), folder.join("a 中"));
    shell.run("exit");
    wait("the end", || shell.session.has_exited());
    assert_eq!(shell.session.background().folder(), None);
}

#[test]
fn the_history_never_exceeds_its_limit() {
    let shell = start_with(&["-i"], |options| options.preferences.history = 500);
    shell.run("i=0; while [ $i -lt 2000 ]; do echo $i; i=$((i+1)); done; echo Fin");
    shell.wait_for("Fin");
    assert_eq!(shell.session.frame().history, 500);
    shell.session.set_preferences(&Preferences {
        history: 100,
        cursor: CursorShape::Beam,
        may_copy: false,
    });
    let frame = shell.session.frame();
    assert_eq!(
        (frame.history, frame.cursor.unwrap().shape),
        (100, CursorShape::Beam)
    );
    shell.session.clear();
    let frame = shell.session.frame();
    assert_eq!((frame.history, frame.cursor.unwrap().row), (0, 0));
    assert!(!frame.screen().contains("Fin"));
    // The shell goes on in the line it is in
    shell.run("echo on; seq 30");
    shell.wait_for("30");
    assert!(shell.session.frame().history > 0);
}

#[test]
fn a_prompt_stays_where_it_is_while_the_text_grows() {
    // What a line editor does: it goes up by the rows its prompt had, and draws it for the new width
    let script = r#"
        draw() { cols=$(stty size | cut -d" " -f2); printf '\n%s\n> ' "$(printf '%*s' "$((cols - 1))" '' | tr ' ' '-')"; }
        trap 'printf "\r\033[2A\033[J"; draw' WINCH
        printf 'output\n\033[?2004h'; draw
        while :; do sleep 0.05; done
    "#;
    let shell = start_with(&["-c", script], |options| {
        options.size = Size {
            columns: 60,
            rows: 20,
            cell: (8, 16),
        };
    });
    let rule = |columns: usize| format!("output\n\n{}\n>", "-".repeat(columns - 1));
    wait("the prompt", || shell.session.frame().screen() == rule(60));
    // Narrower and narrower, then back
    for columns in [55, 50, 45, 40, 48, 60] {
        let size = Size {
            columns,
            rows: 20,
            cell: (8, 16),
        };
        assert!(!shell.session.resize(size));
        let expected = rule(columns.into());
        let shown = || shell.session.frame().screen();
        let start = Instant::now();
        while shown() != expected {
            assert!(start.elapsed() < LIMIT, "{columns} columns:\n{}", shown());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn output_above_a_prompt_is_not_cut() {
    let script = r"printf '\033[?2004h%s\nshort\n> ' 0123456789012345678901234567890123456789; sleep 30";
    let shell = start_with(&["-c", script], |options| {
        options.size = Size {
            columns: 40,
            rows: 10,
            cell: (8, 16),
        };
    });
    wait("the prompt", || shell.session.frame().screen().ends_with('>'));
    assert!(!shell.session.resize(Size {
        columns: 30,
        rows: 10,
        cell: (8, 16)
    }));
    // The first part of the line has gone up, out of view
    assert_eq!(shell.session.frame().screen(), "0123456789\nshort\n>");
}

#[test]
fn many_lines_are_fitted_to_a_new_width_elsewhere() {
    let shell = start();
    shell.run("i=0; while [ $i -lt 2000 ]; do echo $i; i=$((i+1)); done; echo Fin");
    shell.wait_for("Fin");
    let size = |columns| Size {
        columns,
        rows: 30,
        cell: (8, 16),
    };
    assert!(shell.session.resize(size(60)));
    assert!(shell.session.resize(size(50)));
    assert_eq!(shell.session.frame_now(), None);
    let (one, other) = (shell.session.background(), shell.session.background());
    std::thread::spawn(move || one.fit()).join().unwrap();
    assert_eq!(shell.session.frame_now(), None);
    other.fit();
    let frame = shell.session.frame_now().unwrap();
    assert_eq!((frame.columns, frame.lines.len()), (50, 30));
    assert!(!shell.session.resize(size(50)));
}

#[test]
fn a_tower_of_marks_is_cut_down() {
    let shell = start();
    std::fs::write(
        shell._folder.path().join("marks"),
        format!("a{}", "\u{301}".repeat(50_000)),
    )
    .unwrap();
    shell.run("clear; cat marks; echo; echo Fin");
    shell.wait_for("Fin");
    let frame = shell.session.frame();
    assert!(frame.lines.iter().flatten().all(|run| run.text.len() < 200));
}

/// Several repositories can be opened as terminals at once.
#[test]
fn many_sessions_start_at_the_same_time() {
    let folder = tempfile::tempdir().unwrap();
    let place = folder.path().canonicalize().unwrap();
    for _ in 0..4 {
        std::thread::scope(|scope| {
            let starting: Vec<_> = (0..24)
                .map(|_| {
                    let mut options = Options::new(&place);
                    options.program = Some(("/bin/sh".into(), vec!["-c".into(), "exit".into()]));
                    scope.spawn(|| Session::open(options, |_| {}).map(drop))
                })
                .collect();
            for session in starting {
                session.join().unwrap().unwrap();
            }
        });
    }
}
