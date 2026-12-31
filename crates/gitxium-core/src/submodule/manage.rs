//! Adding, changing and removing submodules.
//!
//! A submodule consists of its entry in the index, a section in `.gitmodules`, one in the configuration, a folder with
//! its files, and the repository Git keeps for it in `modules` below the Git directory. Undo restores the first three.
//! `follow_return` then brings the folder in line, from what is still in `modules` and without a download.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;

use super::{Submodule, transport};
use crate::{
    error::{ErrorCode, GitError, Result, redact},
    index::{LITERAL, clean_paths, covers, summary},
    journal::{Raw, nul_split},
    model::{JournalEntry, Oid},
    remote::{Progress, check_url, run_network},
    repo::Repository,
    runner::{Cancel, Git},
    worktree::canonical,
};

const LIST: &str = ".gitmodules";
/// Ignored files and folders a removal names.
const MAX_IGNORED: usize = 20;
/// A login in an address that is this long is an access token rather than a name.
const TOKEN_LENGTH: usize = 20;
/// Different names tried for a new submodule before giving up.
const MAX_NAMES: usize = 100;

/// What to add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewSubmodule {
    /// Goes into `.gitmodules`, which everyone gets. May be relative to the address of this repository.
    pub url: String,
    /// Relative to the root; named after the address when empty.
    pub path: Option<String>,
    /// The branch to follow later; the default one of the remote when empty.
    pub branch: Option<String>,
    /// The commit a preview named. Adding fails when the remote has moved on since.
    pub commit: Option<Oid>,
}

/// What is wrong with an entry, found without looking at the repository or the remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmoduleProblem {
    Address,
    /// The address contains a password, and everyone would get to see it.
    Password,
    Folder,
    Branch,
}

impl NewSubmodule {
    fn chosen_path(&self) -> Option<&str> {
        self.path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
    }

    fn chosen_branch(&self) -> Option<&str> {
        let branch = self.branch.as_deref().map(str::trim);
        branch.filter(|branch| !branch.is_empty())
    }

    /// The folder it would go into, or what is wrong. Fast enough to run while typing.
    pub fn check(&self) -> std::result::Result<String, SubmoduleProblem> {
        let url = self.url.trim();
        check_url(url).map_err(|_| SubmoduleProblem::Address)?;
        check_shared_url(url).map_err(|_| SubmoduleProblem::Password)?;
        let path = match self.chosen_path() {
            Some(path) => clean_place(path).map_err(|_| SubmoduleProblem::Folder)?,
            None => folder_from_address(url).ok_or(SubmoduleProblem::Folder)?,
        };
        if let Some(branch) = self.chosen_branch() {
            crate::refs::check_branch(branch).map_err(|_| SubmoduleProblem::Branch)?;
        }
        Ok(path)
    }
}

impl SubmoduleEdit {
    /// What is wrong with the new values, if anything.
    pub fn check(&self) -> std::result::Result<(), SubmoduleProblem> {
        if let Some(url) = &self.url {
            check_url(url.trim()).map_err(|_| SubmoduleProblem::Address)?;
            check_shared_url(url.trim()).map_err(|_| SubmoduleProblem::Password)?;
        }
        match &self.branch {
            Some(Some(branch)) => check_followed(branch.trim()).map_err(|_| SubmoduleProblem::Branch),
            _ => Ok(()),
        }
    }
}

/// What adding a submodule would do, after asking its remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubmoduleAddition {
    pub url: String,
    pub path: String,
    /// Its name in `.gitmodules`.
    pub name: String,
    /// The branch it will follow, when one was chosen.
    pub branch: Option<String>,
    /// The branch the commit is taken from; `None` when the remote does not say.
    pub from_branch: Option<String>,
    /// The latest commit there, which gets checked out and recorded.
    pub commit: Oid,
    /// An earlier download from the same address is still there and is used again.
    pub reuses: bool,
}

/// What to change; `None` leaves it as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubmoduleEdit {
    pub url: Option<String>,
    /// The inner `None` follows the default branch of the remote again.
    pub branch: Option<Option<String>>,
}

/// What would go away with a submodule, including those inside it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SubmoduleRemoval {
    pub path: String,
    pub name: String,
    /// Changed and new files that no commit has.
    pub changed: usize,
    /// Ignored files and folders, such as build output. No snapshot has them.
    pub ignored: Vec<String>,
    /// Commits that no branch of a remote has.
    pub unpushed: usize,
    pub stashes: usize,
    /// Its repository is kept below the Git directory.
    pub downloaded: bool,
}

impl SubmoduleRemoval {
    /// Fails when work would be lost that nobody agreed to lose. See `Repository::remove_submodule`.
    pub fn check(&self, purge: bool, discard: bool) -> Result<()> {
        if discard {
            return Ok(());
        }
        if self.changed > 0 {
            return Err(GitError::new(
                ErrorCode::DirtyWorktree,
                format!(
                    "the submodule {} has {} files with uncommitted changes",
                    self.path, self.changed
                ),
            )
            .with_hint("Open the submodule and commit or stash them there, or agree to discard them."));
        }
        if purge && self.has_own_work() {
            return Err(GitError::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "only this computer has {} commits and {} stashes of the submodule {}",
                    self.unpushed, self.stashes, self.path
                ),
            )
            .with_hint("Open the submodule and push them, keep its repository, or agree to discard them."));
        }
        Ok(())
    }

    /// Whether undo cannot bring back everything.
    pub fn is_final(&self, purge: bool) -> bool {
        purge || self.changed > 0 || !self.ignored.is_empty()
    }

    /// Whether something would be lost for good if the repository below the Git directory went away as well.
    pub fn has_own_work(&self) -> bool {
        self.changed > 0 || self.unpushed > 0 || self.stashes > 0
    }
}

/// The folder a submodule gets when none is named: the last part of the address, as `git clone` does it.
pub fn folder_from_address(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/.git").unwrap_or(url);
    let name = url.rsplit(['/', ':', '\\']).next().unwrap_or_default();
    let name = name.strip_suffix(".git").unwrap_or(name);
    let usable = !name.is_empty() && !name.starts_with(['-', '.']);
    usable.then(|| name.to_owned())
}

fn already_exists(what: String) -> GitError {
    GitError::new(ErrorCode::AlreadyExists, what).with_hint("Choose another folder for the submodule.")
}

/// Tidies the path a submodule is to have. It ends up in a file that others check out, so it is taken literally.
fn clean_place(path: &str) -> Result<String> {
    clean_paths(&[path.to_owned()])?;
    let parts: Vec<_> = Path::new(path)
        .components()
        .filter_map(|part| match part {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect();
    let is_git = parts.iter().any(|part| part.eq_ignore_ascii_case(".git"));
    if parts.is_empty() || is_git || parts[0].starts_with('-') || path.contains(['\n', '\r']) {
        return Err(GitError::invalid(format!("invalid path: {path:?}"))
            .with_hint("Use a folder inside the repository, such as libs/name."));
    }
    Ok(parts.join("/"))
}

/// An address everyone who clones this repository gets to see.
fn check_shared_url(url: &str) -> Result<()> {
    check_url(url)?;
    if url.contains('\r') {
        return Err(GitError::invalid("invalid address"));
    }
    let login = url
        .split_once("://")
        .and_then(|(_, rest)| rest.split('/').next()?.rsplit_once('@'));
    let is_web = url.starts_with("http://") || url.starts_with("https://");
    if login.is_some_and(|(login, _)| login.contains(':') || is_web && login.len() >= TOKEN_LENGTH) {
        return Err(
            GitError::invalid(format!(
                "the address contains a password or token: {}",
                redact(url)
            ))
            .with_hint(
                "It would be saved in .gitmodules, which is part of every commit. Leave it out; Git asks for it or takes it from its credential helper.",
            ),
        );
    }
    Ok(())
}

fn check_followed(branch: &str) -> Result<()> {
    // The same name as the branch checked out outside
    if branch == "." {
        return Ok(());
    }
    crate::refs::check_branch(branch)
}

/// Resolves an address such as `../lib.git` the way Git does: from the address of the repository around it.
fn resolve_address(base: &str, url: &str) -> String {
    // A folder of Windows, such as `C:\team\app`. Everywhere else a backslash is a letter like any other.
    let is_windows_path = base.starts_with(r"\\") || base.get(1..3) == Some(r":\");
    let is_separator = |letter: char| letter == '/' || letter == ':' || is_windows_path && letter == '\\';
    let mut base = base
        .trim_end_matches(|letter| letter != ':' && is_separator(letter))
        .to_owned();
    let mut rest = url;
    let mut separator = '/';
    loop {
        if let Some(next) = rest.strip_prefix("./") {
            rest = next;
        } else if let Some(next) = rest.strip_prefix("../") {
            rest = next;
            let Some(at) = base.rfind(is_separator) else {
                break;
            };
            separator = if base[at..].starts_with(':') { ':' } else { '/' };
            base.truncate(at);
        } else {
            break;
        }
    }
    format!("{base}{separator}{}", rest.trim_end_matches('/'))
}

fn is_relative(url: &str) -> bool {
    url.starts_with("./") || url.starts_with("../")
}

/// The operation an entry stands for: for an undo, the one it took back.
pub(crate) fn original_action(entry: &JournalEntry) -> &str {
    match entry.action.as_str() {
        "undo" => &entry.target,
        action => action,
    }
}

/// What was there before an undo or redo: each submodule, and whether it was set up.
pub(crate) struct Followed(Vec<(Submodule, bool)>);

/// Brings the folders of submodules in line after an operation on them was undone or redone. Best effort: whatever does
/// not work out shows as a state in the list and can be updated there. Nothing is downloaded, and no folder goes away
/// that has anything in it which a commit does not have.
pub(crate) fn follow_return(repo: &Repository, before: &Followed) {
    let after = repo.followed();
    let set_up = |all: &Followed, path: &str| {
        let mut all = all.0.iter();
        all.any(|(module, set_up)| module.path == path && *set_up)
    };
    for (module, was_set_up) in &before.0 {
        if *was_set_up && !set_up(&after, &module.path) {
            let still = after.0.iter().any(|(other, _)| other.path == module.path);
            repo.clear_spotless(&module.path, still);
        }
    }
    for (module, is_set_up) in &after.0 {
        let Some(address) = repo.registered_address(&module.name).filter(|_| *is_set_up) else {
            continue;
        };
        match repo.submodule_at(&module.path) {
            // Changing the address also told the submodule
            Some(inner) => {
                let known = inner.git().args(["remote", "get-url", "origin"]).output();
                if known.is_ok_and(|known| known.code == 0 && known.line() != address) {
                    let _ = inner
                        .git()
                        .writes()
                        .args(["remote", "set-url", "--", "origin", &address])
                        .run();
                }
            }
            None if !set_up(before, &module.path) && repo.module_folder(&module.name).is_some() => {
                let _ = repo
                    .git()
                    .writes()
                    .env("GIT_ALLOW_PROTOCOL", "none")
                    .args(["submodule", "--quiet", "update", "--recursive", "--checkout"])
                    .args(["--no-fetch", "--"])
                    .arg(&module.path)
                    .run();
            }
            None => {}
        }
    }
}

impl Repository {
    /// What was listed before an undo, for `follow_return`.
    pub(crate) fn submodules_to_follow(&self, action: &str) -> Option<Followed> {
        let concerned = matches!(
            action,
            "submodule.add" | "submodule.remove" | "submodule.deinit" | "submodule.edit"
        );
        concerned.then(|| self.followed())
    }

    fn followed(&self) -> Followed {
        let modules = self.listed_submodules().unwrap_or_default().into_iter();
        let marked = modules.map(|module| {
            let set_up = self.registered_address(&module.name).is_some();
            (module, set_up)
        });
        Followed(marked.collect())
    }

    /// The address in the configuration, which `init` puts there.
    fn registered_address(&self, name: &str) -> Option<String> {
        let output = self
            .git()
            .args(["config", "--get", &format!("submodule.{name}.url")])
            .output()
            .ok()?;
        (output.code == 0).then(|| output.line())
    }

    /// Where Git keeps the repository of the submodule with this name. Names come from a file that is part of the
    /// repository, so they may be anything.
    fn module_place(&self, name: &str) -> Result<PathBuf> {
        clean_place(name).map(|name| self.git_dir().join("modules").join(name))
    }

    fn module_folder(&self, name: &str) -> Option<PathBuf> {
        let place = self.module_place(name).ok()?;
        (fs::symlink_metadata(&place).is_ok_and(|folder| folder.is_dir()) && place.join("HEAD").is_file())
            .then_some(place)
    }

    /// Whether every file in here is in a commit that a branch, a tag or a remote has. Ignored files count as well.
    fn is_spotless(&self) -> Result<bool> {
        let status = self
            .git()
            .args(["status", "--porcelain", "--ignored", "--untracked-files=normal"])
            .run()?;
        if !status.stdout.is_empty() || self.refuse_leaving_head("", false).is_err() {
            return Ok(false);
        }
        for module in self.listed_submodules()? {
            if let Some(inner) = self.submodule_at(&module.path)
                && !inner.is_spotless()?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Removes the files of a submodule that has nothing of its own in it. `keep` leaves the empty folder, as Git does
    /// for one that is not set up.
    fn clear_spotless(&self, path: &str, keep: bool) {
        let full = self.root().join(path);
        // With the repository itself inside, the folder is the only place that has it
        let is_link = full.join(".git").is_file();
        let Some(inner) = self.submodule_at(path).filter(|_| is_link) else {
            return;
        };
        if !inner.is_spotless().unwrap_or(false) || fs::remove_dir_all(&full).is_err() {
            return;
        }
        if keep {
            let _ = fs::create_dir(&full);
            return;
        }
        self.remove_empty_parents(&full);
    }

    /// Git keeps no empty folders, and neither do we above one that is gone.
    fn remove_empty_parents(&self, full: &Path) {
        for parent in full.ancestors().skip(1) {
            if parent == self.root() || fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }

    /// The address a relative one starts from: the remote of the current branch, or this folder without one.
    fn base_address(&self) -> Result<String> {
        let remotes = self.remote_names()?;
        let tracked = match self.current_branch()? {
            Some(branch) => {
                let key = format!("branch.{branch}.remote");
                Some(self.git().args(["config", "--get", &key]).output()?.line())
            }
            None => None,
        };
        let remote = tracked
            .filter(|name| remotes.contains(name))
            .or_else(|| remotes.iter().find(|name| *name == "origin").cloned());
        match remote {
            Some(remote) => Ok(self
                .git()
                .args(["remote", "get-url", "--", &remote])
                .run()?
                .line()),
            None => Ok(self.root().to_string_lossy().into_owned()),
        }
    }

    fn check_free_place(&self, path: &str, modules: &[Submodule]) -> Result<()> {
        if let Some(around) = modules
            .iter()
            .find(|module| path.starts_with(&format!("{}/", module.path)))
        {
            return Err(
                GitError::invalid(format!("{path} is inside the submodule {}", around.path))
                    .with_hint("Open that submodule and add the new one there."),
            );
        }
        let known = self
            .git()
            .args([LITERAL, "ls-files", "-z", "--", path])
            .run()?
            .stdout;
        if !known.is_empty() {
            return Err(already_exists(format!(
                "{path} is already part of this repository"
            )));
        }
        let full = self.root().join(path);
        if let Ok(there) = fs::symlink_metadata(&full)
            && (!there.is_dir() || fs::read_dir(&full)?.next().is_some())
        {
            return Err(already_exists(format!("{path} already exists and is not empty")));
        }
        let ignored = self
            .git()
            .args(["check-ignore", "-q", "-z", "--stdin"])
            .stdin(format!("{path}\0"))
            .output()?;
        if ignored.code == 0 {
            return Err(GitError::invalid(format!("{path} is ignored by .gitignore"))
                .with_hint("Choose another folder, or change the rule first."));
        }
        Ok(())
    }

    /// Finds a name that is free. A repository an earlier submodule left behind is used again if it comes from the
    /// same address; one from elsewhere is left alone.
    fn free_name(&self, path: &str, address: &str, modules: &[Submodule]) -> Result<(String, bool)> {
        for ix in 1..=MAX_NAMES {
            let name = if ix == 1 {
                path.to_owned()
            } else {
                format!("{path}-{ix}")
            };
            if modules.iter().any(|module| module.name == name) {
                continue;
            }
            if fs::symlink_metadata(self.module_place(&name)?).is_err() {
                return Ok((name, false));
            }
            let Some(folder) = self.module_folder(&name) else {
                continue;
            };
            let from = Git::at(&folder)
                .args(["config", "--file", "config", "--get", "remote.origin.url"])
                .output()?;
            if from.code == 0 && from.line() == address {
                return Ok((name, true));
            }
        }
        Err(already_exists(format!("no free name for {path}")))
    }

    /// Checks an address, a folder and a branch, and asks the remote what adding them as a submodule would bring.
    pub fn inspect_submodule(&self, new: &NewSubmodule, cancel: &Cancel) -> Result<SubmoduleAddition> {
        self.require_worktree()?;
        let url = new.url.trim();
        check_shared_url(url)?;
        let path = match new.chosen_path() {
            Some(path) => clean_place(path)?,
            None => folder_from_address(url).ok_or_else(|| {
                GitError::invalid("the address does not tell a folder name")
                    .with_hint("Choose a folder for the submodule.")
            })?,
        };
        let branch = new.chosen_branch();
        if let Some(branch) = branch {
            crate::refs::check_branch(branch)?;
        }
        let modules = self.listed_submodules()?;
        self.check_free_place(&path, &modules)?;
        let address = if is_relative(url) {
            resolve_address(&self.base_address()?, url)
        } else {
            url.to_owned()
        };
        let (name, reuses) = self.free_name(&path, &address, &modules)?;
        let listing = transport(self.git())
            // The same limits as for the download that follows, where the address may come from somebody else
            .env("GIT_PROTOCOL_FROM_USER", "0")
            .args([
                "ls-remote",
                "--symref",
                "--",
                address.as_str(),
                "HEAD",
                "refs/heads/*",
            ])
            .cancel(cancel)
            .run()?
            .text();
        let mut default = None;
        let mut tips = vec![];
        for line in listing.lines() {
            let Some((what, name)) = line.split_once('\t') else {
                continue;
            };
            match what.strip_prefix("ref: refs/heads/") {
                Some(branch) if name == "HEAD" => default = Some(branch.to_owned()),
                Some(_) => {}
                None => tips.push((name, what)),
            }
        }
        let wanted = branch.map_or_else(|| "HEAD".to_owned(), |branch| format!("refs/heads/{branch}"));
        let Some((_, commit)) = tips.iter().find(|(name, _)| *name == wanted) else {
            return Err(match branch {
                Some(branch) if !tips.is_empty() => GitError::new(
                    ErrorCode::NotFound,
                    format!("{} has no branch {branch}", redact(url)),
                )
                .with_hint("Check the name, or leave it empty to follow the default branch."),
                _ => GitError::new(ErrorCode::NotFound, format!("{} has no commits yet", redact(url)))
                    .with_hint("A submodule is pinned to a commit, so push one there first."),
            });
        };
        Ok(SubmoduleAddition {
            commit: (*commit).to_owned(),
            from_branch: branch.map(str::to_owned).or(default),
            branch: branch.map(str::to_owned),
            url: url.to_owned(),
            path,
            name,
            reuses,
        })
    }

    /// Downloads a repository into a folder and stages it as a submodule, together with those inside it. When this
    /// fails or is cancelled, only what it created is removed again.
    pub fn add_submodule(
        &self,
        new: &NewSubmodule,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<SubmoduleAddition> {
        let plan = self.inspect_submodule(new, cancel)?;
        if new.commit.as_ref().is_some_and(|commit| *commit != plan.commit) {
            return Err(GitError::stale("the latest commit of the submodule"));
        }
        let (path, name) = (plan.path.as_str(), plan.name.as_str());
        let full = self.root().join(path);
        let place = self.module_place(name)?;
        let had_folder = full.exists();
        let list = self.root().join(LIST);
        self.mutate("submodule.add", path, |git| {
            // Asking the remote took a while. Whatever turned up in the folder since must not be cleaned up below.
            self.check_free_place(path, &self.listed_submodules()?)?;
            let git = || transport(git.clone());
            // Git wants to see the file as long as the last commit has it, even when its removal is staged
            let starts_over = !list.exists() && self.index_entry(LIST)?.is_none();
            if starts_over {
                fs::write(&list, "")?;
            }
            let added = (|| -> Result<()> {
                let mut add = git().args(["submodule", "add", "--progress", "--name", name]);
                if plan.reuses {
                    let fetch = transport(Git::at(&place).writes()).args(["fetch", "--progress", "origin"]);
                    run_network(fetch, cancel, on_progress)?;
                    // Without a branch here: Git would reset the one in there, along with commits only it has
                    add = add.arg("--force");
                } else if let Some(branch) = &plan.branch {
                    add = add.args(["--branch", branch]);
                }
                run_network(add.args(["--", &plan.url, path]), cancel, on_progress)?;
                if plan.reuses {
                    Git::at(&full)
                        .writes()
                        .args(["checkout", "-q", "--detach", &plan.commit, "--"])
                        .run()?;
                    if let Some(branch) = &plan.branch {
                        self.follow_branch(path, Some(branch))?;
                    }
                    git().args([LITERAL, "add", "--", path, LIST]).run()?;
                }
                Ok(())
            })();
            if let Err(error) = added {
                // What is recorded already is for undo to take back
                let recorded = self.pins([path].into_iter()).is_ok_and(|pins| !pins.is_empty());
                if !recorded {
                    clean_up(&full, had_folder);
                    if !plan.reuses {
                        let _ = fs::remove_dir_all(&place);
                    }
                    if !had_folder {
                        self.remove_empty_parents(&full);
                    }
                    if starts_over {
                        let _ = fs::remove_file(&list);
                    }
                }
                return Err(error);
            }
            let inner = self.downloaded_submodule(path)?;
            inner
                .check_out_submodules(&[], None, cancel, on_progress)
                .map_err(|error| {
                    let hint =
                        format!("{path} was added, but not everything inside it. Update it to try again.");
                    error.with_hint(hint)
                })
        })?;
        Ok(plan)
    }

    fn follow_branch(&self, path: &str, branch: Option<&str>) -> Result<()> {
        let git = self.git().writes().args(["submodule", "--quiet", "set-branch"]);
        let git = match branch {
            Some(branch) => git.args(["--branch", branch]),
            None => git.arg("--default"),
        };
        git.args(["--", path]).run()?;
        Ok(())
    }

    /// Whether `.gitmodules` has changes that are not staged.
    fn has_loose_list(&self) -> Result<bool> {
        let git = self.git().args(["diff", "--quiet", "--", LIST]);
        Ok(git.output()?.code != 0)
    }

    /// Changes the address or the branch a submodule follows. The checked out commit stays.
    pub fn edit_submodule(&self, path: &str, edit: &SubmoduleEdit) -> Result<()> {
        let module = self.known_submodule(path)?;
        let path = module.path.as_str();
        // Addresses are shown without their login; one that comes back that way was not touched
        let url = edit
            .url
            .as_deref()
            .map(str::trim)
            .filter(|url| *url != module.url);
        if let Some(url) = url {
            check_shared_url(url)?;
        }
        let branch = edit.branch.as_ref().map(|branch| {
            let branch = branch.as_deref().map(str::trim);
            branch.filter(|branch| !branch.is_empty())
        });
        let branch = branch.filter(|branch| *branch != module.branch.as_deref());
        if let Some(Some(branch)) = branch {
            check_followed(branch)?;
        }
        if url.is_none() && branch.is_none() {
            return Err(GitError::invalid("nothing would change")
                .with_hint("Enter another address or another branch."));
        }
        let was_loose = self.has_loose_list()?;
        self.mutate("submodule.edit", path, |git| {
            if let Some(url) = url {
                git.clone()
                    .args(["submodule", "--quiet", "set-url", "--", path, url])
                    .run()?;
            }
            if let Some(branch) = branch {
                self.follow_branch(path, branch)?;
            }
            // Adding and removing stage it as well. Edits by hand are left for their author to stage.
            if !was_loose {
                git.args(["add", "--", LIST]).run()?;
            }
            Ok(())
        })
    }

    /// Checks out the latest commit of the branch each submodule follows, which then differs from what is recorded.
    /// Those inside them stay at the commits recorded there. No paths means all of them.
    pub fn update_submodules_to_latest(
        &self,
        paths: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let chosen = clean_paths(paths)?;
        self.mutate("submodule.update_latest", &summary(&chosen), |git| {
            self.refuse_leaving(&chosen, "", true)?;
            let git = transport(git)
                .args([
                    "submodule",
                    "update",
                    "--init",
                    "--remote",
                    "--checkout",
                    "--progress",
                    "--",
                ])
                .args(paths);
            run_network(git, cancel, on_progress)?;
            for module in self.listed_submodules()? {
                if covers(&chosen, &Raw::from(module.path.as_str()))
                    && let Some(inner) = self.submodule_at(&module.path)
                {
                    inner.check_out_submodules(&[], None, cancel, on_progress)?;
                }
            }
            Ok(())
        })
    }

    /// Asks the remotes of the downloaded submodules for new commits, without checking anything out. No paths means
    /// all of them. One that cannot be reached does not keep the others from being asked.
    pub fn fetch_submodules(
        &self,
        paths: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let chosen = clean_paths(paths)?;
        self.mutate("submodule.fetch", &summary(&chosen), |_| {
            let mut failed = None;
            for module in self.listed_submodules()? {
                if !covers(&chosen, &Raw::from(module.path.as_str())) {
                    continue;
                }
                let Some(inner) = self.submodule_at(&module.path) else {
                    continue;
                };
                let git =
                    transport(inner.git().writes()).args(["fetch", "--progress", "--no-recurse-submodules"]);
                match run_network(git, cancel, on_progress) {
                    Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                    Err(mut error) => {
                        error.message = format!("{}: {}", module.path, error.message);
                        failed.get_or_insert(error);
                    }
                    Ok(()) => {}
                }
            }
            failed.map_or(Ok(()), Err)
        })
    }

    /// Finds out what would go away with a submodule. Changes nothing.
    pub fn inspect_submodule_removal(&self, path: &str) -> Result<SubmoduleRemoval> {
        let module = self.known_submodule(path)?;
        let mut removal = SubmoduleRemoval {
            path: module.path.clone(),
            name: module.name.clone(),
            downloaded: self.module_folder(&module.name).is_some(),
            ..SubmoduleRemoval::default()
        };
        let mut counted = vec![];
        if let Some(inner) = self.submodule_at(&module.path) {
            inner.count_own_work("", &mut removal, &mut counted)?;
        }
        // Where the files are gone already, what was committed there is not
        if let Some(folder) = self.module_folder(&module.name) {
            let mut stores = vec![];
            find_stores(&folder, &mut stores)?;
            for store in stores {
                if !counted.contains(&canonical(&store)) {
                    count_own_commits(&|| Git::at(&store), &mut removal)?;
                }
            }
        }
        Ok(removal)
    }

    /// Adds up what only this repository and the submodules inside it have. `within` is its path in the outermost one.
    /// The repositories looked at are added to `counted`.
    fn count_own_work(
        &self,
        within: &str,
        removal: &mut SubmoduleRemoval,
        counted: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let status = self
            .git()
            .args([
                "status",
                "--porcelain",
                "-z",
                "--no-renames",
                "--ignored",
                "--untracked-files=normal",
                // Those inside are counted on their own
                "--ignore-submodules=dirty",
            ])
            .run()?;
        for line in nul_split(&status.stdout) {
            let line = line.text();
            match line.strip_prefix("!! ") {
                Some(name) if removal.ignored.len() < MAX_IGNORED => {
                    removal.ignored.push(format!("{within}{name}"));
                }
                Some(_) => {}
                None => removal.changed += 1,
            }
        }
        count_own_commits(&|| self.git(), removal)?;
        counted.push(canonical(self.git_dir()));
        for module in self.listed_submodules()? {
            if let Some(inner) = self.submodule_at(&module.path) {
                inner.count_own_work(&format!("{within}{}/", module.path), removal, counted)?;
            }
        }
        Ok(())
    }

    /// Saves uncommitted changes in the journals of the submodule and of those inside it, for as long as their
    /// repositories are kept.
    fn save_folder(&self, removal: &SubmoduleRemoval) -> Result<()> {
        if removal.changed > 0
            && let Some(inner) = self.submodule_at(&removal.path)
        {
            inner.save_changes(&canonical(self.git_dir()))?;
        }
        Ok(())
    }

    fn save_changes(&self, kept: &Path) -> Result<()> {
        if canonical(self.git_dir()).starts_with(kept) {
            self.checkpoint("submodule.remove")?;
        }
        for module in self.listed_submodules()? {
            if let Some(inner) = self.submodule_at(&module.path) {
                inner.save_changes(kept)?;
            }
        }
        Ok(())
    }

    /// Takes a submodule out of this repository: its entry, its sections in `.gitmodules` and the configuration, and
    /// its folder. The repository below the Git directory stays, so that undo needs no download, unless `purge` is set.
    /// `discard` agrees to lose what `inspect_submodule_removal` counts.
    pub fn remove_submodule(&self, path: &str, purge: bool, discard: bool) -> Result<()> {
        self.remove_submodule_if(path, purge, |removal| removal.check(purge, discard))
    }

    /// Like `remove_submodule`, for somebody who agreed to lose what `seen` counts, but nothing that came later.
    pub fn remove_inspected_submodule(&self, seen: &SubmoduleRemoval, purge: bool) -> Result<()> {
        self.remove_submodule_if(&seen.path, purge, |removal| {
            let own = |removal: &SubmoduleRemoval| (removal.changed, removal.unpushed, removal.stashes);
            if own(removal) == own(seen) {
                return Ok(());
            }
            Err(GitError::stale("the content of the submodule"))
        })
    }

    fn remove_submodule_if(
        &self,
        path: &str,
        purge: bool,
        agreed: impl Fn(&SubmoduleRemoval) -> Result<()>,
    ) -> Result<()> {
        self.known_submodule(path)?;
        self.mutate("submodule.remove", path.trim_end_matches('/'), |git| {
            let removal = self.inspect_submodule_removal(path)?;
            let path = removal.path.as_str();
            agreed(&removal)?;
            if self.has_loose_list()? {
                return Err(GitError::new(
                    ErrorCode::DirtyWorktree,
                    ".gitmodules has changes that are not staged",
                )
                .with_hint("Stage or discard them first; removing the submodule changes the same file."));
            }
            let place = self.module_folder(&removal.name).filter(|_| purge);
            if let Some(place) = &place {
                self.refuse_shared_place(&removal, place)?;
            }
            self.save_folder(&removal)?;
            git.clone()
                .args(["submodule", "--quiet", "deinit", "--force", "--", path])
                .run()?;
            git.clone()
                .args([LITERAL, "rm", "-q", "--force", "--", path])
                .run()?;
            let full = self.root().join(path);
            let _ = fs::remove_dir(&full);
            self.remove_empty_parents(&full);
            let list = self.root().join(LIST);
            if fs::read_to_string(&list).is_ok_and(|text| text.trim().is_empty()) {
                git.args(["rm", "-q", "--force", "--", LIST]).run()?;
            }
            if let Some(place) = place {
                fs::remove_dir_all(place)?;
            }
            Ok(())
        })
    }

    /// The name `a/b` lies inside the repository of `a`, which older versions of Git allowed.
    fn refuse_shared_place(&self, removal: &SubmoduleRemoval, place: &Path) -> Result<()> {
        let within = format!("{}/", removal.name);
        let modules = self.listed_submodules()?;
        let Some(other) = modules.iter().find(|module| module.name.starts_with(&within)) else {
            return Ok(());
        };
        Err(GitError::invalid(format!(
            "{} also contains the repository of the submodule {}",
            place.display(),
            other.path
        ))
        .with_hint("Remove the submodule, but keep its repository."))
    }

    /// Removes the files of a submodule and its address from the configuration, but leaves it in the repository.
    pub fn deinit_submodule(&self, path: &str, discard: bool) -> Result<()> {
        let module = self.known_submodule(path)?;
        if !module.is_downloaded() && self.registered_address(&module.name).is_none() {
            return Err(GitError::invalid(format!(
                "the submodule {} is not set up",
                module.path
            )));
        }
        self.mutate("submodule.deinit", &module.path, |git| {
            let removal = self.inspect_submodule_removal(&module.path)?;
            removal.check(false, discard)?;
            self.save_folder(&removal)?;
            git.args(["submodule", "--quiet", "deinit", "--force", "--", &module.path])
                .run()?;
            Ok(())
        })
    }
}

/// Finds the repository in a folder below `modules`, and those of the submodules inside it. One that was taken out of
/// its worktree still has its commits here.
fn find_stores(folder: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    if folder.join("HEAD").is_file() {
        found.push(folder.to_owned());
        let inside = folder.join("modules");
        if inside.is_dir() {
            find_stores(&inside, found)?;
        }
        return Ok(());
    }
    // A name such as `libs/name` lies in folders of its own
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            find_stores(&entry.path(), found)?;
        }
    }
    Ok(())
}

/// Counts commits and stashes that no remote has. A tag alone proves nothing, as it may never have been pushed.
fn count_own_commits(git: &dyn Fn() -> Git, removal: &mut SubmoduleRemoval) -> Result<()> {
    let exists = |name: &str| -> Result<bool> {
        let found = git().args(["rev-parse", "-q", "--verify", name]).output()?;
        Ok(found.code == 0)
    };
    // Any other failure is an error: "none" would allow deleting them
    let count = |arguments: &[&str]| -> Result<usize> {
        let output = git().args(["rev-list", "--count"]).args(arguments).run()?;
        output
            .line()
            .parse()
            .map_err(|_| GitError::invalid("git did not tell the number of commits"))
    };
    let mut tips = vec!["--branches"];
    if exists("HEAD^{commit}")? {
        tips.push("HEAD");
    }
    tips.extend(["--not", "--remotes", "--"]);
    removal.unpushed += count(&tips)?;
    if exists("refs/stash")? {
        removal.stashes += count(&["--walk-reflogs", "refs/stash", "--"])?;
    }
    Ok(())
}

/// Removes what a failed download left in a folder that did not exist or was empty before.
fn clean_up(folder: &Path, keep: bool) {
    let _ = fs::remove_dir_all(folder);
    if keep {
        let _ = fs::create_dir(folder);
    }
}

#[cfg(test)]
mod tests;
