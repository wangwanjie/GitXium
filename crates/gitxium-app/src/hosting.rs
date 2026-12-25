//! Seam to the hosting platforms in core: accounts, tokens and opening pages.

use gitxium_core::{
    Repository, Result,
    ai::KeyStore,
    hosting::{Account, Accounts, Client, GitLogin, Hosted, Platform, Project, Token, WebPage},
    proxy::Proxy,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    App, Entity, Window,
    component::{WindowExt as _, notification::Notification},
};

use crate::{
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
    }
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

fn find(repo: &Repository, dir: &std::path::Path, place: &Place, remote: Option<&str>) -> Result<Found> {
    let mut all = repo.hosted(&Accounts::load(dir)?)?;
    all.retain(|hosted| remote.is_none_or(|remote| hosted.remote == remote));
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

/// Opens the page of something in the browser, or says why there is none.
pub fn open_place(repo: &Entity<RepoState>, place: Place, remote: Option<String>, cx: &mut App) {
    let dir = config_dir(cx);
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("hosting.web.checking"), cx, move |repo, _, _| {
            find(repo, &dir, &place, remote.as_deref())
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let Some(found) = work.await else {
            return;
        };
        cx.update(|cx| match found {
            Found::Page(url) => open(&url, cx),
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
