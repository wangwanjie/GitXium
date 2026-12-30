//! Pages of the platforms that are only opened in the browser.

use super::address::{Page, Platform, Project, encode, is_commit};

/// The address of a page, `None` when the platform has no such page.
pub(super) fn page(project: &Project, page: &Page) -> Option<String> {
    match project.platform {
        Platform::Gerrit => return gerrit(project, page),
        Platform::CodeCommit => return code_commit(project, page),
        _ => {}
    }
    let slashed = |text: &str| encode(text, true);
    let full = |text: &str| encode(text, false);
    let at_line = |line: &Option<u32>| line.map_or_else(String::new, |line| format!("#L{line}"));
    let tail = match project.platform {
        Platform::Gogs => match page {
            Page::Home => String::new(),
            Page::Commit(id) => format!("/commit/{}", full(id)),
            Page::Branch(name) => format!("/src/{}", slashed(name)),
            Page::File { revision, path, line } => {
                format!("/src/{}/{}{}", slashed(revision), slashed(path), at_line(line))
            }
            Page::Pulls => "/pulls".into(),
            Page::Pull(number) => format!("/pulls/{number}"),
            Page::Issues => "/issues".into(),
            Page::Issue(id) => format!("/issues/{}", full(id)),
            Page::NewPull(branch) => format!("/compare/{}", slashed(branch)),
        },
        Platform::GitCode => match page {
            Page::Home => String::new(),
            Page::Commit(id) => format!("/commit/{}", full(id)),
            Page::Branch(name) => format!("/tree/{}", slashed(name)),
            Page::File { revision, path, line } => {
                format!("/blob/{}/{}{}", slashed(revision), slashed(path), at_line(line))
            }
            Page::Pulls | Page::NewPull(_) => "/pulls".into(),
            Page::Pull(number) => format!("/pull/{number}"),
            Page::Issues => "/issues".into(),
            Page::Issue(id) => format!("/issues/{}", full(id)),
        },
        Platform::Cnb => match page {
            Page::Home => String::new(),
            Page::Commit(id) => format!("/-/commit/{}", full(id)),
            Page::Branch(name) => format!("/-/tree/{}", slashed(name)),
            Page::File { revision, path, line } => {
                format!("/-/blob/{}/{}{}", slashed(revision), slashed(path), at_line(line))
            }
            Page::Pulls | Page::NewPull(_) => "/-/pulls".into(),
            Page::Pull(number) => format!("/-/pulls/{number}"),
            Page::Issues => "/-/issues".into(),
            Page::Issue(id) => format!("/-/issues/{}", full(id)),
        },
        Platform::Codeup => match page {
            Page::Home => String::new(),
            Page::Commit(id) => format!("/commits/{}", full(id)),
            Page::Branch(name) => format!("/tree/{}", slashed(name)),
            Page::File { revision, path, line } => {
                format!("/blob/{}/{}{}", slashed(revision), slashed(path), at_line(line))
            }
            Page::Pull(number) => format!("/change/{number}"),
            // Issues belong to another product, and the list of changes has no address that is documented
            Page::Pulls | Page::NewPull(_) | Page::Issues | Page::Issue(_) => return None,
        },
        Platform::Coding => match page {
            Page::Home => "/git".into(),
            Page::Commit(id) => format!("/git/commit/{}", full(id)),
            Page::Branch(name) => format!("/git/tree/{}", slashed(name)),
            Page::File { revision, path, .. } => {
                format!("/git/tree/{}/{}", slashed(revision), slashed(path))
            }
            Page::Pulls | Page::NewPull(_) => "/git/merges".into(),
            Page::Pull(number) => format!("/git/merge/{number}"),
            Page::Issues | Page::Issue(_) => return None,
        },
        // Descends from an old GitLab, whose addresses had no `/-/` yet
        Platform::TencentCode => match page {
            Page::Home => String::new(),
            Page::Commit(id) => format!("/commit/{}", full(id)),
            Page::Branch(name) => format!("/tree/{}", slashed(name)),
            Page::File { revision, path, line } => {
                format!("/blob/{}/{}{}", slashed(revision), slashed(path), at_line(line))
            }
            Page::Pulls | Page::NewPull(_) => "/merge_requests".into(),
            Page::Pull(number) => format!("/merge_requests/{number}"),
            Page::Issues => "/issues".into(),
            Page::Issue(id) => format!("/issues/{}", full(id)),
        },
        Platform::SourceHut => match page {
            Page::Home => String::new(),
            Page::Commit(id) => format!("/commit/{}", full(id)),
            Page::Branch(name) => format!("/tree/{}", slashed(name)),
            Page::File { revision, path, line } => {
                format!(
                    "/tree/{}/item/{}{}",
                    slashed(revision),
                    slashed(path),
                    at_line(line)
                )
            }
            // Patches travel by mail, and issues are kept in trackers of their own
            Page::Pulls | Page::Pull(_) | Page::NewPull(_) | Page::Issues | Page::Issue(_) => return None,
        },
        _ => return None,
    };
    Some(format!("{}/{}{tail}", project.base, encode(&project.path, true)))
}

/// Gerrit shows changes itself and leaves the code to Gitiles, which it comes with.
fn gerrit(project: &Project, page: &Page) -> Option<String> {
    // The prefix only makes Git sign in
    let path = project.path.strip_prefix("a/").unwrap_or(&project.path);
    let (base, name) = (&project.base, encode(path, true));
    let code = if project.host().ends_with(".googlesource.com") {
        format!("{base}/{name}")
    } else {
        format!("{base}/plugins/gitiles/{name}")
    };
    let at = |revision: &str| {
        if is_commit(revision) {
            encode(revision, false)
        } else {
            format!("refs/heads/{}", encode(revision, true))
        }
    };
    Some(match page {
        Page::Home => code,
        Page::Commit(id) => format!("{code}/+/{}", encode(id, false)),
        Page::Branch(branch) => format!("{code}/+/refs/heads/{}", encode(branch, true)),
        Page::File { revision, path, line } => format!(
            "{code}/+/{}/{}{}",
            at(revision),
            encode(path, true),
            line.map_or_else(String::new, |line| format!("#{line}"))
        ),
        // On googlesource.com the review is on another host than the code
        _ if project.host().ends_with(".googlesource.com") => return None,
        Page::Pulls | Page::NewPull(_) => format!("{base}/q/project:{}", encode(path, false)),
        Page::Pull(number) => format!("{base}/c/{name}/+/{number}"),
        Page::Issues | Page::Issue(_) => return None,
    })
}

fn code_commit(project: &Project, page: &Page) -> Option<String> {
    let home = format!("{}/{}", project.base, encode(&project.path, true));
    let at = |revision: &str| {
        if is_commit(revision) {
            encode(revision, false)
        } else {
            format!("refs/heads/{}", encode(revision, true))
        }
    };
    let tail = match page {
        Page::Home => "/browse".into(),
        Page::Commit(id) => format!("/commit/{}", encode(id, false)),
        Page::Branch(branch) => format!("/browse/refs/heads/{}", encode(branch, true)),
        Page::File { revision, path, line } => format!(
            "/browse/{}/--/{}{}",
            at(revision),
            encode(path, true),
            line.map_or_else(String::new, |line| format!("?lines={line}-{line}"))
        ),
        Page::Pulls | Page::NewPull(_) => "/pull-requests".into(),
        Page::Pull(number) => format!("/pull-requests/{number}/details"),
        Page::Issues | Page::Issue(_) => return None,
    };
    Some(format!("{home}{tail}"))
}
