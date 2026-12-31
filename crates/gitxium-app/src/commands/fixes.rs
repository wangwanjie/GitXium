//! Putting mistakes in local commits right. Each command looks at the repository, then opens a dialog that says what
//! would happen.

use gitxium_core::{GitError, fixes::UnpushedFile};

use super::*;
use crate::views::fixes;

/// Commits offered to be moved.
const RECENT: usize = 100;

/// Moves commits to another branch: the given ones with all that build on them, or whatever was not pushed yet.
pub fn move_commits(repo: &Entity<RepoState>, commits: Vec<String>, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        |repo| repo.movable_commits(RECENT),
        move |repo, recent, window, cx| fixes::open_move(repo, recent, commits, window, cx),
    );
}

/// Corrects who the given commits are by, or all that were not pushed yet. Starts from the identity in use.
pub fn correct_author(repo: &Entity<RepoState>, commits: Vec<String>, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        Repository::identity_info,
        move |repo, info, window, cx| {
            let text = |value: Option<gitxium_core::identity::Sourced>| {
                value.map_or_else(String::new, |value| value.value)
            };
            let author = (text(info.name), text(info.email));
            fixes::open_author(repo, author, commits, window, cx);
        },
    );
}

/// Takes a file out of all commits that were not pushed yet. Without a path, it is chosen from a list first.
pub fn take_out_file(repo: &Entity<RepoState>, path: Option<String>, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        {
            let given = path.is_some();
            move |repo| if given { Ok(vec![]) } else { repo.unpushed_files() }
        },
        move |repo, files, window, cx| fixes::open_file(repo, files, path, window, cx),
    );
}

/// The same for the files because of which a server refused a push.
pub fn take_out_refused(repo: &Entity<RepoState>, error: GitError, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        move |repo| {
            let refused = repo.refused_files(&error)?;
            let all = repo.unpushed_files()?;
            let files: Vec<UnpushedFile> = all
                .iter()
                .filter(|file| refused.iter().any(|refused| refused.path == file.path))
                .cloned()
                .collect();
            // Better the whole list than none, should the server name it differently
            Ok(if files.is_empty() { all } else { files })
        },
        |repo, files, window, cx| {
            let only = match &files[..] {
                [only] => Some(only.path.clone()),
                _ => None,
            };
            fixes::open_file(repo, files, only, window, cx);
        },
    );
}
