//! `gitxium compare-files`: two files or two folders, whether or not they belong to a repository.

use std::{io::Read, path::Path};

use gitxium_core::{
    GitError, Result,
    model::FileDiff,
    pairs::{self, Pair, PairSide},
    runner::Cancel,
    view::Reach,
};
use serde_json::json;

use crate::{
    args::CompareArgs,
    commands::{self, Outcome, patch_text, reply},
    output,
};

/// `-` stands for standard input, for example what is on the clipboard.
fn side(base: &Path, path: &Path) -> Result<PairSide> {
    if path.as_os_str() != "-" {
        return Ok(PairSide::File(base.join(path)));
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(PairSide::Text(text))
}

pub fn run(base: &Path, args: &CompareArgs, dry_run: bool) -> Outcome {
    let (old, new) = (base.join(&args.old), base.join(&args.new));
    let piped = [&args.old, &args.new]
        .iter()
        .filter(|path| path.as_os_str() == "-")
        .count();
    if piped == 2 {
        return Err(GitError::invalid("only one side can be read from standard input").into());
    }
    if args.app {
        if piped > 0 {
            return Err(GitError::invalid("--app needs two paths").into());
        }
        let absolute = |path: &Path| {
            dunce::canonicalize(path).map_err(|_| {
                GitError::new(
                    gitxium_core::ErrorCode::NotFound,
                    format!("not found: {}", path.display()),
                )
            })
        };
        let arguments = vec!["--compare".into(), absolute(&old)?.into(), absolute(&new)?.into()];
        return commands::start_app(arguments, json!({ "old": old, "new": new }), dry_run);
    }
    let options = args.options();
    if piped == 0 && old.is_dir() && new.is_dir() {
        let mut comparison = pairs::compare_folders(&old, &new, &Cancel::new())?;
        if args.stat {
            let text = output::files_text(&comparison.files);
            return reply(&comparison, text);
        }
        let mut diffs: Vec<FileDiff> = vec![];
        for change in &mut comparison.files {
            let view = pairs::in_folders(&old, &new, change).view(
                options,
                args.encoding.as_deref(),
                Reach::Short,
            )?;
            change.additions = view.diff.change.additions;
            change.deletions = view.diff.change.deletions;
            diffs.push(view.diff);
        }
        let text = patch_text(&diffs);
        return reply(
            &json!({ "files": diffs, "same": comparison.same, "truncated": comparison.truncated }),
            text,
        );
    }
    let named = if args.new.as_os_str() == "-" { &old } else { &new };
    let pair = Pair {
        old: side(base, &args.old)?,
        new: side(base, &args.new)?,
        name: pairs::file_name(named),
    };
    let view = pair.view(options, args.encoding.as_deref(), Reach::Short)?;
    let same = view.diff.hunks.is_empty() && !view.diff.binary;
    let text = if same {
        String::new()
    } else if args.stat {
        output::files_text(std::slice::from_ref(&view.diff.change))
    } else {
        patch_text(std::slice::from_ref(&view.diff))
    };
    let files = if same { vec![] } else { vec![view.diff] };
    reply(&json!({ "files": files, "encoding": view.encoding }), text)
}
