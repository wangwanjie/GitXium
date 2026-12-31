//! Seam to the hosting platforms in core: accounts, tokens and opening pages.

use gitxium_core::{
    Repository, Result,
    ai::KeyStore,
    hosting::{Account, Accounts, Client, GitLogin, Hosted, Platform, Project, Token, WebPage},
    model::{RefInfo, RefKind, Remote},
    proxy::Proxy,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Entity, Window,
    component::{WindowExt as _, notification::Notification},
};

use crate::{
    actions::target::{FileSource, Object},
    commands::split_remote,
    settings::AppSettings,
    state::{Op, RepoState},
    windows,
};

/// Tests must not touch the keychain of whoever runs them.
#[cfg(test)]
pub static KEYS: std::sync::LazyLock<gitxium_core::testing::MemoryKeys> =
    std::sync::LazyLock::new(gitxium_core::testing::MemoryKeys::default);

pub fn keys() -> &'static dyn KeyStore {
    #[cfg(test)]
    return &*KEYS;
    #[cfg(not(test))]
    &gitxium_core::hosting::account::KEYS
}

/// Changes whenever an account or a proxy did. Whoever keeps a connection to a platform watches it and connects anew.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub struct Connections(u64);

impl gpui_kit::Global for Connections {}

impl Connections {
    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub fn changed(cx: &mut App) {
        cx.default_global::<Self>().0 += 1;
        learn(cx);
    }
}

/// The accounts and what servers were found to run, kept so that names of commands need no file and no Git.
struct Known(Accounts);

impl gpui_kit::Global for Known {}

/// Reads again what is known about servers. Until that is done, names tell what the addresses of the remotes say.
pub fn learn(cx: &mut App) {
    if !cx.has_global::<AppSettings>() {
        return;
    }
    let dir = config_dir(cx);
    let work = cx.background_spawn(async move { Accounts::load(&dir) });
    cx.spawn(async move |cx| {
        // Whoever needs the accounts themselves reports a damaged list
        if let Ok(accounts) = work.await {
            cx.update(|cx| {
                if cx.try_global::<Known>().is_none_or(|known| known.0 != accounts) {
                    cx.set_global(Known(accounts));
                    cx.refresh_windows();
                }
            });
        }
    })
    .detach();
}

pub fn known(cx: &App) -> Option<&Accounts> {
    cx.try_global::<Known>().map(|known| &known.0)
}

/// The remote whose pages a command opens, and what to call the place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub remote: String,
    /// With the port, where there is one.
    pub host: String,
}

/// Where the page of an object is, as far as the loaded remotes tell. Without an object it is the page of the project.
pub fn site(state: &RepoState, accounts: Option<&Accounts>, object: Option<&Object>) -> Option<Site> {
    let remotes = state.remotes.value.as_deref()?;
    let of_name = |name: &str| split_remote(remotes, name).map(|(remote, _)| remote);
    let wanted = match object {
        Some(Object::Remote(remote)) => Some(remote.name.clone()),
        Some(Object::Ref {
            remote: Some(remote), ..
        }) => Some(remote.clone()),
        Some(Object::Ref { info, .. }) => match info.kind {
            RefKind::RemoteBranch => of_name(&info.name),
            RefKind::LocalBranch => tracked(info).and_then(of_name),
            RefKind::Tag => None,
        },
        _ => None,
    };
    let site = |remote: &Remote| {
        let host = match accounts {
            Some(accounts) => accounts.web_host(&remote.fetch_url),
            None => Accounts::default().web_host(&remote.fetch_url),
        };
        Some(Site {
            remote: remote.name.clone(),
            host: host?,
        })
    };
    if let Some(wanted) = wanted {
        return remotes.iter().find(|remote| remote.name == wanted).and_then(site);
    }
    // The same order in which core looks: the remote the current branch belongs to, then `origin`
    let upstream = state.status().and_then(|status| status.upstream.as_deref());
    let current = upstream.and_then(of_name);
    let mut remotes: Vec<&Remote> = remotes.iter().collect();
    remotes.sort_by_key(|remote| (Some(&remote.name) != current.as_ref(), remote.name != "origin"));
    remotes.into_iter().find_map(site)
}

fn tracked(info: &RefInfo) -> Option<&str> {
    info.upstream.as_deref().filter(|_| !info.upstream_gone)
}

/// The name of a button or menu entry that opens a page.
pub fn open_on(host: &str) -> String {
    t!("hosting.open_on", host = crate::format::shortened(host))
}

/// The same for a page whose address is known.
pub fn open_label(url: &str) -> String {
    gitxium_core::hosting::address::host_of(url).map_or_else(|| t!("hosting.open_page"), open_on)
}

pub fn config_dir(cx: &App) -> std::path::PathBuf {
    cx.global::<AppSettings>().dir().to_owned()
}

/// Checks a token and stores it. Blocks; run in the background.
pub fn sign_in(dir: &std::path::Path, platform: Platform, address: &str, token: &str) -> Result<Account> {
    let token = Token::new(token)?;
    let account = Client::sign_in(platform, address, &token, Proxy::Inherit, &Cancel::new())?;
    Accounts::add(dir, keys(), account.clone(), &token)?;
    Ok(account)
}

/// How Git signs in to download from a project; `None` leaves it to Git. Blocks; run in the background.
pub fn git_login(dir: &std::path::Path, project: &Project) -> Result<Option<GitLogin>> {
    let accounts = Accounts::load(dir)?;
    match accounts.for_project(project) {
        Some(account) => Ok(Some(GitLogin::new(account, account.token(keys())?))),
        None => Ok(None),
    }
}

/// Where a page is, once somebody has been asked for it.
#[derive(Debug, Clone)]
pub enum Place {
    Project,
    Commit(String),
    Branch(String),
    File {
        revision: Option<String>,
        path: String,
        line: Option<u32>,
    },
}

enum Found {
    Page(String),
    NoPlatform,
    /// The commit is only here, so the page would not exist.
    NotUploaded,
}

fn find(
    repo: &Repository,
    dir: &std::path::Path,
    place: &Place,
    remote: Option<&str>,
    cancel: &Cancel,
) -> Result<Found> {
    let all = repo.find_hosted(dir, remote, cancel)?;
    let Some(Hosted { remote, project }) = all.into_iter().next() else {
        return Ok(Found::NoPlatform);
    };
    let id;
    let page = match place {
        Place::Project => WebPage::Home,
        Place::Branch(name) => WebPage::Branch(name),
        Place::Commit(commit) => {
            id = commit.clone();
            WebPage::Commit(&id)
        }
        Place::File { revision, path, line } => {
            id = match revision {
                Some(revision) => revision.clone(),
                None => repo.resolve("HEAD")?,
            };
            WebPage::File {
                revision: &id,
                path,
                line: *line,
            }
        }
    };
    let commit = match &page {
        WebPage::Commit(id) | WebPage::File { revision: id, .. } => Some(*id),
        _ => None,
    };
    if let Some(commit) = commit
        && !repo.is_on_remote(&remote, commit)?
    {
        return Ok(Found::NotUploaded);
    }
    Ok(project.page(&page).map_or(Found::NoPlatform, Found::Page))
}

/// Opens the page of an object, or of the project, on the host that the command has named.
pub fn open_page_of(repo: &Entity<RepoState>, object: Option<&Object>, cx: &mut App) {
    let state = repo.read(cx);
    let Some(site) = site(state, known(cx), object) else {
        return;
    };
    let on_remote = |name: &str| {
        let remotes = state.remotes.value.as_deref()?;
        split_remote(remotes, name).map(|(_, branch)| Place::Branch(branch))
    };
    let place = match object {
        Some(Object::Commit(id)) => Place::Commit(id.clone()),
        Some(Object::Ref { info, .. }) => {
            let branch = match info.kind {
                RefKind::RemoteBranch => on_remote(&info.name),
                RefKind::LocalBranch => tracked(info).and_then(on_remote),
                RefKind::Tag => None,
            };
            // The page of the commit exists whatever the platform calls tags
            branch.unwrap_or_else(|| Place::Commit(info.target.clone()))
        }
        Some(Object::Files(files)) => {
            let Some(file) = files.single() else {
                return;
            };
            Place::File {
                revision: match &files.source {
                    FileSource::Commit(id) | FileSource::Tree(id) => Some(id.clone()),
                    _ => None,
                },
                path: file.path.clone(),
                line: None,
            }
        }
        _ => Place::Project,
    };
    open_place(repo, place, Some(site.remote), cx);
}

/// Opens the page of something in the browser, or says why there is none.
pub fn open_place(repo: &Entity<RepoState>, place: Place, remote: Option<String>, cx: &mut App) {
    let dir = config_dir(cx);
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("hosting.web.checking"), cx, move |repo, cancel, _| {
            find(repo, &dir, &place, remote.as_deref(), cancel)
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let Some(found) = work.await else {
            return;
        };
        cx.update(|cx| match found {
            Found::Page(url) => {
                open(&url, cx);
                // A server may just have told what it runs, and where its pages are
                learn(cx);
            }
            Found::NoPlatform => {
                windows::tell(&repo, Notification::warning(t!("hosting.web.no_platform")), cx)
            }
            Found::NotUploaded => {
                windows::tell(&repo, Notification::warning(t!("hosting.web.not_uploaded")), cx)
            }
        });
    })
    .detach();
}

#[cfg(test)]
#[derive(Default)]
pub struct Opened(pub Vec<String>);

#[cfg(test)]
impl gpui_kit::Global for Opened {}

/// Only web addresses ever reach the browser, whoever wrote them.
pub fn open(url: &str, cx: &mut App) {
    if let Some(url) = gitxium_core::hosting::address::safe_link(url) {
        #[cfg(test)]
        cx.default_global::<Opened>().0.push(url.to_owned());
        #[cfg(not(test))]
        cx.open_url(url);
    }
}

pub fn copied(window: &mut Window, cx: &mut App) {
    struct Copied;
    window.push_notification(Notification::info(t!("app.history.copied")).id::<Copied>(), cx);
}
