//! Custom actions and other programs, with scripts that write down what they got.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;

use gitxium_core::{
    custom::{Action, Place, SHARED_FILE},
    tools::{Tool, ToolKind},
};
use gpui_kit::component::IndexPath;

use super::*;
use crate::{
    actions::{perform_custom, registry},
    commands::{self, CustomId},
    desktop::OwnAction,
};

fn own(id: &str, name: &str, program: &str, args: &[&str]) -> OwnAction {
    OwnAction {
        action: Action {
            id: id.into(),
            name: name.into(),
            program: program.into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
            changes: true,
            ..Action::default()
        },
        key: None,
    }
}

fn script(repo: &TestRepo, path: &str, text: &str) {
    repo.write(path, format!("#!/bin/sh\n{text}\n"));
    let file = repo.path().join(path);
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[gpui_kit::test]
async fn an_own_action_runs_from_its_key_and_can_be_undone(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a\n", "First");
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        let mut action = own("tag", "Mark this", "git", &["tag", "marked"]);
        action.key = Some("secondary-shift-m".into());
        settings.desktop.actions.push(action);
    })
    .await;
    ui.wait_for(cx, "workspace").await;
    ui.press(cx, primary!("shift-m"));
    ui.wait(cx, |_, _| repo.git(&["tag"]) == "marked").await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait(cx, |_, _| repo.git(&["tag"]).is_empty()).await;
}

#[gpui_kit::test]
async fn an_action_for_files_gets_the_selected_ones(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a\n", "First");
    repo.write("odd $(name).txt", "x");
    let out = repo.sibling("out");
    script(
        &repo,
        ".git/record",
        &format!("printf '%s\\n' \"$@\" > '{}'", out.display()),
    );
    let program = repo.path().join(".git/record").display().to_string();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        let mut action = own("record", "Record", &program, &["--", "{files}"]);
        action.action.place = Place::File;
        settings.desktop.actions.push(action);
    })
    .await;
    ui.wait_for(cx, "unstaged:odd $(name).txt").await;
    ui.act(cx, |window, cx| {
        perform_custom(CustomId::Own("record".into()), window, cx)
    });
    ui.click(cx, "unstaged:odd $(name).txt");
    ui.act(cx, |window, cx| {
        perform_custom(CustomId::Own("record".into()), window, cx)
    });
    ui.wait(cx, |_, _| {
        std::fs::read_to_string(&out).is_ok_and(|text| text == "--\nodd $(name).txt\n")
    })
    .await;
}

#[gpui_kit::test]
async fn shared_actions_ask_before_the_first_run_and_after_every_change(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a\n", "First");
    script(&repo, "tools/lint", "echo all clean");
    repo.write(
        SHARED_FILE,
        r#"{"version": 1, "actions": [{"id": "lint", "name": "Lint", "program": "./tools/lint", "show_output": true}]}"#,
    );
    let ui = Ui::repo(cx, &repo, true).await;
    let known = |cx: &App| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        let state = workspace.read(cx).state.clone();
        commands::custom_actions(Some(state.read(cx)), cx).len()
    };
    ui.wait(cx, |_, cx| known(cx) == 1).await;
    // From the palette, like anything else
    ui.press(cx, primary!("k"));
    ui.act(cx, |window, cx| window.input("lint (shared", cx));
    ui.wait(cx, |window, _| {
        let first = window.try_find(IndexPath::new(0).section(0));
        first.is_some_and(|row| row.label().is_some_and(|label| label.starts_with("Lint")))
    })
    .await;
    ui.press(cx, "enter");
    ui.wait_for(cx, "trust-actions").await;
    ui.click(cx, "trust-cancel");
    ui.wait_gone(cx, "trust-actions").await;
    let run = |cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            perform_custom(CustomId::Shared("lint".into()), window, cx)
        });
    };
    run(cx);
    ui.wait_for(cx, "trust-run").await;
    ui.click(cx, "trust-run");
    ui.wait_for(cx, "action-output").await;
    let output = ui.act(cx, |window, _| {
        window.find("action-output").label().unwrap().to_string()
    });
    assert_eq!(output, "all clean");
    ui.press(cx, "escape");
    ui.wait_gone(cx, "action-output").await;
    // Agreed, so it runs without a question
    run(cx);
    ui.wait_for(cx, "action-output").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "action-output").await;

    let fingerprint = |cx: &App| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        let state = workspace.read(cx).state.read(cx);
        state
            .shared_actions
            .value
            .clone()
            .flatten()
            .unwrap()
            .fingerprint
            .clone()
    };
    let before = cx.update(|cx| fingerprint(cx));
    script(&repo, "tools/lint", "echo hacked > proof");
    ui.perform(cx, &registry::REFRESH);
    ui.wait(cx, |_, cx| fingerprint(cx) != before).await;
    run(cx);
    ui.wait_for(cx, "trust-actions").await;
    assert!(!repo.path().join("proof").exists());
}

#[gpui_kit::test]
async fn an_action_is_written_in_the_form(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.perform(cx, &registry::EDIT_ACTIONS);
    ui.wait_for(cx, "custom-actions").await;
    ui.click(cx, "new-action");
    ui.wait_for(cx, "command-form").await;
    ui.click(cx, "command-name");
    ui.act(cx, |window, cx| window.input("Build", cx));
    // Without a program it stays open and says why
    ui.click(cx, "command-save");
    ui.wait_for(cx, "command-problem").await;
    ui.click(cx, "command-program");
    ui.act(cx, |window, cx| window.input("make", cx));
    ui.click(cx, "command-key");
    ui.press(cx, primary!("k"));
    ui.wait_for(cx, "command-problem").await;
    ui.click(cx, "command-key");
    ui.press(cx, primary!("shift-g"));
    ui.click(cx, "command-save");
    ui.wait_gone(cx, "command-form").await;
    let saved = cx.update(|cx| settings(cx).desktop.actions.clone());
    assert_eq!(saved.len(), 1);
    assert_eq!(
        (saved[0].action.name.as_str(), saved[0].action.program.as_str()),
        ("Build", "make")
    );
    assert_eq!(saved[0].key.as_deref(), Some("secondary-shift-g"));
    assert!(saved[0].action.changes);
    ui.wait_for(cx, "action:Build").await;
}

#[gpui_kit::test]
async fn files_and_changes_go_to_the_chosen_programs(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "old\n", "First");
    repo.write("a.txt", "new\n");
    let (edited, compared) = (repo.sibling("edited"), repo.sibling("compared"));
    script(
        &repo,
        ".git/edit",
        &format!("printf '%s' \"$1\" > '{}'", edited.display()),
    );
    script(
        &repo,
        ".git/compare",
        &format!(
            "cat \"$1\" \"$2\" > '{0}.new'; mv '{0}.new' '{0}'",
            compared.display()
        ),
    );
    let tool = |name: &str, args: &[&str]| Tool {
        name: name.into(),
        program: repo.path().join(".git").join(name).display().to_string(),
        args: args.iter().map(|arg| (*arg).into()).collect(),
    };
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        let tools = &mut settings.desktop.tools;
        tools.choose(ToolKind::Editor, Some(tool("edit", &["{path}"])));
        tools.choose(ToolKind::Diff, Some(tool("compare", &["{left}", "{right}"])));
    })
    .await;
    ui.wait_for(cx, "unstaged:a.txt").await;
    ui.click(cx, "unstaged:a.txt");
    ui.perform(cx, &registry::EDIT_OUTSIDE);
    let wanted = repo.path().join("a.txt").display().to_string();
    ui.wait(cx, |_, _| {
        std::fs::read_to_string(&edited).is_ok_and(|path| path == wanted)
    })
    .await;
    ui.perform(cx, &registry::EXTERNAL_DIFF);
    ui.wait(cx, |_, _| {
        std::fs::read_to_string(&compared).is_ok_and(|text| text == "old\nnew\n")
    })
    .await;
}
