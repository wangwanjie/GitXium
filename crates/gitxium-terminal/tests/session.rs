//! Real shells: starting, typing, resizing, and that nothing is left after the end.
#![cfg(unix)]

use std::{
    process::Command,
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant},
};

use gitxium_terminal::{Color, Event, Grab, Named, Options, Session, Size, Spot};

const LIMIT: Duration = Duration::from_secs(10);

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
    shell.session.resize(Size {
        columns: 100,
        rows: 30,
        cell: (8, 16),
    });
    shell.run("stty size");
    shell.wait_for("30 100");
    assert_eq!(shell.session.frame().lines.len(), 30);
    // Nonsense while a window is being laid out must not reach the system
    shell.session.resize(Size {
        columns: 0,
        rows: 0,
        cell: (0, 0),
    });
    shell.session.resize(Size {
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
    assert_eq!(shell.session.selected_text().unwrap(), "line");
    assert!(shell.session.frame().lines[row].iter().any(|run| run.selected));
    shell.session.select(spot(1, false), Grab::Lines);
    assert_eq!(shell.session.selected_text().unwrap().trim_end(), back.text(row));
    // Typing returns to the prompt
    shell.run("echo again");
    shell.wait_for("again");
    assert_eq!(shell.session.frame().offset, 0);
    assert!(shell.session.selected_text().is_none());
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
    shell.session.resize(Size::default());
}

#[test]
fn news_come_once_until_they_are_read() {
    let shell = start();
    shell.run("echo ready");
    shell.wait_for("ready");
    std::thread::sleep(Duration::from_millis(200));
    shell.session.frame();
    while shell.events.try_recv().is_ok() {}
    shell.run("i=0; while [ $i -lt 2000 ]; do echo $i; i=$((i+1)); done; echo finished > mark");
    let mark = shell._folder.path().join("mark");
    wait("the loop", || mark.exists());
    let changes = shell.events.try_iter().filter(|event| *event == Event::Changed);
    assert_eq!(changes.count(), 1);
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

#[test]
fn output_cannot_reach_the_clipboard_and_colors_are_answered() {
    let shell = start_with(&["-i"], |options| {
        options.palette.background = gitxium_terminal::Rgb { r: 1, g: 2, b: 3 };
    });
    shell.run(concat!(
        r#"stty raw -echo min 0 time 20; printf '\033]52;c;aGk=\007'; printf '\033]11;?\007'; "#,
        r#"answer=$(dd bs=64 count=1 2>/dev/null); stty sane; "#,
        r#"printf '%s\n' "$answer" | tr -d '\033\007'; echo done"#
    ));
    shell.wait_for("done");
    let events: Vec<Event> = shell.events.try_iter().collect();
    assert!(events.iter().all(|event| !matches!(event, Event::Title(_))));
    assert!(shell.session.frame().screen().contains("rgb:0101/0202/0303"));
}
