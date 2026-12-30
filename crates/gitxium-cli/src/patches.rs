//! Changes as patch files, and single files of a version, saved outside the repository.

use std::{fmt, path::PathBuf};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    fingerprint::{Watch, digest},
    mailbox::PatchMail,
    model::Risk,
    patch::{ApplyOptions, PatchCheck, PatchSource},
    remote::Progress,
    runner::Cancel,
};
use serde_json::{Value, json};

use crate::{
    ops::{Bound, Operation, Preview, check_path},
    step::{Moves, Step},
};

/// A patch is read into memory as a whole.
pub const LARGEST: u64 = 64 << 20;

/// The bytes of a patch. Shown as a digest, which is all a plan needs.
pub struct Patch(Vec<u8>);

impl fmt::Debug for Patch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&digest(&self.0))
    }
}

#[derive(Debug)]
pub enum PatchStep {
    Export {
        source: PatchSource,
        output: PathBuf,
        replace: bool,
    },
    /// Each commit to a file of its own in a folder.
    ExportSeries { commits: Vec<String>, folder: PathBuf },
    ExportFile {
        revision: String,
        path: String,
        output: PathBuf,
        replace: bool,
    },
    Apply {
        patch: Patch,
        options: ApplyOptions,
        check: PatchCheck,
    },
    /// Makes commits from the patch.
    Mailbox {
        patch: Patch,
        three_way: bool,
        mails: Vec<PatchMail>,
        check: PatchCheck,
    },
}

/// What to export, from the choices both entry points offer.
pub fn source(commits: Vec<String>, staged: bool, paths: Vec<String>) -> Result<PatchSource> {
    paths.iter().try_for_each(|path| check_path(path))?;
    for commit in &commits {
        gitxium_core::repo::check_revision(commit)?;
    }
    if !commits.is_empty() && (staged || !paths.is_empty()) {
        return Err(GitError::invalid(
            "commits are exported completely; leave out paths and staged",
        ));
    }
    Ok(match commits.len() {
        0 if staged => PatchSource::Staged { paths },
        0 => PatchSource::Unstaged { paths },
        _ => PatchSource::Commits { ids: commits },
    })
}

/// Pinned, so that a plan stays with the commits it showed.
fn pinned(repo: &Repository, commits: &[String]) -> Result<Vec<String>> {
    commits.iter().map(|commit| repo.resolve(commit)).collect()
}

pub fn export(repo: &Repository, source: PatchSource, output: PathBuf, replace: bool) -> Result<Operation> {
    let source = match source {
        PatchSource::Commits { ids } => PatchSource::Commits {
            ids: pinned(repo, &ids)?,
        },
        other => other,
    };
    Ok(PatchStep::Export {
        source,
        output,
        replace,
    }
    .into())
}

pub fn export_series(repo: &Repository, commits: &[String], folder: PathBuf) -> Result<Operation> {
    if commits.is_empty() {
        return Err(GitError::invalid("name the commits to export"));
    }
    Ok(PatchStep::ExportSeries {
        commits: pinned(repo, commits)?,
        folder,
    }
    .into())
}

pub fn export_file(
    repo: &Repository,
    revision: &str,
    path: &str,
    output: PathBuf,
    replace: bool,
) -> Result<Operation> {
    check_path(path)?;
    gitxium_core::repo::check_revision(revision)?;
    Ok(PatchStep::ExportFile {
        revision: repo.resolve(revision)?,
        path: path.to_owned(),
        output,
        replace,
    }
    .into())
}

pub fn apply(repo: &Repository, patch: Vec<u8>, options: ApplyOptions) -> Result<Operation> {
    Ok(PatchStep::Apply {
        check: repo.check_patch_with(&patch, options)?,
        patch: Patch(patch),
        options,
    }
    .into())
}

pub fn apply_commits(repo: &Repository, patch: Vec<u8>, three_way: bool) -> Result<Operation> {
    let options = ApplyOptions {
        staged: true,
        reverse: false,
        three_way,
    };
    Ok(PatchStep::Mailbox {
        mails: repo.read_mailbox(&patch)?,
        check: repo.check_patch_with(&patch, options)?,
        patch: Patch(patch),
        three_way,
    }
    .into())
}

/// What a patch holds and whether it fits. Changes nothing.
pub fn inspect(repo: &Repository, patch: &[u8], options: ApplyOptions) -> Result<Value> {
    let check = repo.check_patch_with(patch, options)?;
    let commits = if gitxium_core::mailbox::is_mailbox(patch) {
        repo.read_mailbox(patch)?
    } else {
        vec![]
    };
    Ok(json!({ "fits": check.fits(), "files": check.files, "problems": check.problems, "commits": commits }))
}

fn free(output: &std::path::Path, replace: bool) -> Result<()> {
    if replace || output.symlink_metadata().is_err() {
        return Ok(());
    }
    Err(GitError::new(
        ErrorCode::AlreadyExists,
        format!("{} already exists", output.display()),
    )
    .with_hint("Nothing was written. Choose another name, or ask for it to be replaced."))
}

fn describe(check: &PatchCheck, preview: &mut Preview) {
    preview.taken = check.files.clone();
    preview.notes.extend(check.problems.iter().cloned());
    if !check.fits() {
        preview
            .notes
            .push("The patch does not fit as it is, so applying it would be refused.".into());
    }
}

impl Step for PatchStep {
    fn action(&self) -> &'static str {
        match self {
            Self::Export { .. } | Self::ExportSeries { .. } => "patch.export",
            Self::ExportFile { .. } => "file.export",
            Self::Apply { options, .. } if options.reverse => "patch.reverse",
            Self::Apply { .. } => "patch.apply",
            Self::Mailbox { .. } => "patch.am",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Export { output, .. } | Self::ExportFile { output, .. } => output.display().to_string(),
            Self::ExportSeries { folder, .. } => folder.display().to_string(),
            Self::Apply { check, .. } => format!("{} file(s)", check.files.len()),
            Self::Mailbox { mails, .. } => format!("{} commit(s)", mails.len()),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::Export { .. } | Self::ExportSeries { .. } | Self::ExportFile { .. } => Risk::Safe,
            _ => Risk::Caution,
        }
    }

    fn undoable(&self) -> bool {
        self.risk() != Risk::Safe
    }

    fn scope(&self) -> Option<String> {
        (self.risk() == Risk::Safe)
            .then(|| "files outside the repository; the repository stays as it is".into())
    }

    fn folders(&self) -> Vec<PathBuf> {
        match self {
            Self::Export { output, .. } | Self::ExportFile { output, .. } => vec![output.clone()],
            Self::ExportSeries { folder, .. } => vec![folder.clone()],
            _ => vec![],
        }
    }

    fn watched(&self) -> Vec<Watch> {
        match self {
            Self::Export {
                source: PatchSource::Staged { paths },
                ..
            } => vec![Watch::Head, Watch::Index(paths.clone())],
            Self::Export {
                source: PatchSource::Unstaged { paths },
                ..
            } => vec![Watch::Index(paths.clone()), Watch::Files(paths.clone())],
            Self::Export { .. } | Self::ExportSeries { .. } | Self::ExportFile { .. } => vec![],
            Self::Apply { check, options, .. } => {
                let paths: Vec<String> = check.files.iter().map(|file| file.path.clone()).collect();
                let mut all = vec![Watch::Files(paths.clone())];
                if options.staged || options.three_way {
                    all.push(Watch::Index(paths));
                }
                all
            }
            Self::Mailbox { .. } => vec![Watch::Head, Watch::Index(vec![]), Watch::Ongoing],
        }
    }

    fn moves(&self) -> Moves {
        match self {
            Self::Mailbox { .. } => Moves::current(),
            _ => Moves::default(),
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        match self {
            Self::Export {
                source,
                output,
                replace,
            } => {
                free(output, *replace)?;
                let size = repo.export_patch(source)?.len();
                preview.summary = format!("save a patch of {size} bytes as {}", output.display());
                if output.exists() {
                    preview
                        .notes
                        .push("The file that is there now is replaced for good.".into());
                }
            }
            Self::ExportSeries { commits, folder } => {
                preview.summary = format!("save {} patch file(s) in {}", commits.len(), folder.display());
            }
            Self::ExportFile {
                revision,
                path,
                output,
                replace,
            } => {
                free(output, *replace)?;
                let version = crate::output::short(revision);
                preview.summary = format!("save {path} of {version} as {}", output.display());
                if output.exists() {
                    preview
                        .notes
                        .push("The file that is there now is replaced for good.".into());
                }
            }
            Self::Apply { check, options, .. } => {
                let verb = if options.reverse { "take back" } else { "apply" };
                preview.summary = format!("{verb} a patch for {} file(s)", check.files.len());
                describe(check, preview);
            }
            Self::Mailbox { mails, check, .. } => {
                preview.summary = format!("make {} commit(s) from a patch", mails.len());
                for mail in mails.iter().take(20) {
                    let subject = crate::output::one_line(&mail.subject);
                    preview
                        .notes
                        .push(format!("{subject} — {} <{}>", mail.author, mail.email));
                }
                // Later commits of a series build on earlier ones, so this is no answer for all of them
                describe(check, preview);
            }
        }
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        cancel: &Cancel,
        _: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match self {
            Self::Export {
                source,
                output,
                replace,
            } => {
                free(output, *replace)?;
                repo.save_patch(source, output)?;
                Ok(json!({ "files": [output] }))
            }
            Self::ExportSeries { commits, folder } => {
                Ok(json!({ "files": repo.save_patch_series(commits, folder)? }))
            }
            Self::ExportFile {
                revision,
                path,
                output,
                replace,
            } => {
                free(output, *replace)?;
                repo.export_file(revision, path, output, cancel)?;
                Ok(json!({ "files": [output] }))
            }
            Self::Apply { patch, options, .. } => {
                repo.apply_patch_with(&patch.0, *options)?;
                Ok(Value::Null)
            }
            Self::Mailbox { patch, three_way, .. } => {
                repo.apply_mailbox(&patch.0, *three_way)?;
                Ok(json!({ "commit": repo.resolve("HEAD")? }))
            }
        }
    }

    fn next_step(&self) -> Option<&'static str> {
        match self {
            Self::Apply { .. } => Some("Look at the changes, then commit them when the user wants it."),
            Self::Mailbox { .. } => Some("Look at the new commits; they were not checked for secrets."),
            _ => None,
        }
    }
}
