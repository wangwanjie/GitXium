//! Entry point of the `gitxium` command line and MCP server.

mod actions;
mod approval;
mod args;
mod blocks;
mod branch_sync;
mod branches;
mod capabilities;
mod commands;
mod compare;
mod conflicts;
mod execute;
mod explain;
mod files;
mod fix_steps;
mod fixes_cli;
mod flows;
mod handover;
mod history;
mod history_steps;
mod hosting;
mod local;
mod mcp;
mod merging;
mod missing;
mod modules;
mod ops;
mod output;
mod page;
mod pairs;
mod patches;
mod plan;
mod policy;
mod projects;
mod query;
mod recap;
mod refs_cli;
mod refs_steps;
mod requests;
mod rewriting;
mod step;
mod trees;

use std::{
    io::{IsTerminal, Write},
    process::ExitCode,
};

use clap::{Parser, error::ErrorKind};
use gitxium_core::GitError;

use crate::{args::Cli, execute::Failure};

/// A closed pipe, such as `gitxium log | head`, is a normal way to stop reading.
fn emit(stream: &mut (impl Write + IsTerminal), text: &str) {
    // Subjects and file names come from others. Pipes and files get every byte, so that a patch stays a patch.
    let text = if stream.is_terminal() {
        output::printable(text)
    } else {
        text.into()
    };
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.flush();
}

fn fail(json: bool, failure: &Failure) -> ExitCode {
    if json {
        emit(&mut std::io::stdout(), &format!("{}\n", output::failure(failure)));
    } else {
        emit(&mut std::io::stderr(), &output::failure_text(failure));
    }
    ExitCode::from(output::exit_code(failure.error.code))
}

/// Follows the system language unless `GITXIUM_LANG` names one, such as `ja` or `zh-Hant`.
fn choose_language() {
    let chosen = std::env::var("GITXIUM_LANG")
        .ok()
        .and_then(|locale| gitxium_i18n::Language::from_locale(&locale));
    if let Some(language) = chosen {
        gitxium_i18n::set_language(language);
    }
}

/// Windows gives the first thread only 1 MB, which reading the arguments alone can exceed.
const STACK: usize = 8 << 20;

fn main() -> ExitCode {
    let work = std::thread::Builder::new()
        .name("gitxium".into())
        .stack_size(STACK)
        .spawn(run);
    match work.map(std::thread::JoinHandle::join) {
        Ok(Ok(code)) => code,
        // The panic has been reported already
        Ok(Err(_)) => ExitCode::from(101),
        Err(error) => fail(false, &GitError::from(error).into()),
    }
}

fn run() -> ExitCode {
    choose_language();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let wants_json = std::env::args_os()
                .take_while(|arg| arg != "--")
                .any(|arg| arg == "--json");
            let informational = matches!(error.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion);
            if wants_json && !informational {
                let usage = GitError::invalid(error.render().to_string().trim().to_owned())
                    .with_hint("Run `gitxium --help` to see the accepted commands and options.");
                return fail(true, &usage.into());
            }
            let _ = error.print();
            return ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2));
        }
    };
    if let args::Command::Mcp(options) = &cli.command {
        return match mcp::serve(cli.directory.clone(), options) {
            Ok(()) => ExitCode::SUCCESS,
            // Standard output belongs to the protocol, so failures are always reported on stderr
            Err(error) => fail(false, &error.into()),
        };
    }
    if let Some(ended) = merging::run(&cli) {
        return ended.unwrap_or_else(|error| fail(cli.json, &error.into()));
    }
    match commands::run(&cli) {
        Ok(reply) => {
            let text = if cli.json {
                format!("{}\n", output::success(reply.data))
            } else {
                reply.text
            };
            emit(&mut std::io::stdout(), &text);
            ExitCode::SUCCESS
        }
        Err(failure) => fail(cli.json, &failure),
    }
}
