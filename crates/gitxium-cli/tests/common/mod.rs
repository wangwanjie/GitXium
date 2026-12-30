//! Runs the built `gitxium` binary against temporary repositories, isolated from the user's git setup.

// Each test binary uses its own part of these helpers
#![allow(dead_code)]

use std::{
    path::Path,
    process::{Command, Output, Stdio},
};

use serde_json::Value;

/// Where the settings are while a command runs in a folder. Only written to when something changes them.
pub const CONFIG: &str = ".gitxium-config";

pub fn command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gitxium"));
    command
        .current_dir(dir)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GITXIUM_LANG", "en")
        // Never the settings of whoever runs the tests
        .env("GITXIUM_CONFIG_DIR", dir.join(CONFIG))
        .stdin(Stdio::null());
    command
}

pub fn run(dir: &Path, args: &[&str]) -> Output {
    command(dir).args(args).output().expect("run gitxium")
}

/// Runs with `--json` and returns the exit code with the envelope; stdout must hold nothing else.
pub fn json(dir: &Path, args: &[&str]) -> (i32, Value) {
    let mut all = vec!["--json"];
    all.extend(args);
    let output = run(dir, &all);
    let text = String::from_utf8(output.stdout).expect("utf-8 stdout");
    let value = serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!(
            "{args:?}: {error}\nstdout: {text}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code().expect("exit code"), value)
}

/// Asserts success and returns `data`.
pub fn ok(dir: &Path, args: &[&str]) -> Value {
    let (code, value) = json(dir, args);
    assert_eq!((code, &value["ok"]), (0, &Value::Bool(true)), "{args:?}: {value}");
    value["data"].clone()
}

/// Asserts failure and returns `error`.
pub fn fails(dir: &Path, args: &[&str], code_name: &str, exit: i32) -> Value {
    let (code, value) = json(dir, args);
    assert_eq!(value["ok"], Value::Bool(false), "{args:?}: {value}");
    assert_eq!(value["error"]["code"], code_name, "{args:?}: {value}");
    assert_eq!(code, exit, "{args:?}: {value}");
    value["error"].clone()
}

pub fn paths(files: &Value) -> Vec<&str> {
    files
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect()
}

/// Built at run time so the repository holding these tests never contains something a scanner flags.
pub fn fake_key() -> String {
    format!("AKIA{}", "Q7RZ4M2XWN8KD3PL")
}
