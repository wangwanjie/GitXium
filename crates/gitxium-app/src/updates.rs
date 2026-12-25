//! Keeps the application itself up to date: looks for a newer version now and then, fetches it in the background, and
//! installs it when the user agrees to a restart. What is shown is in `views::updates`.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use gitxium_core::{
    ErrorCode, GitError, Result,
    runner::Cancel,
    update::{
        self, Release, Source,
        install::{Installation, Installed},
    },
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task, WeakEntity};

use crate::{
    closing,
    desktop::Updates,
    settings::{AppSettings, settings},
    views,
};

/// The first look leaves the start alone.
const FIRST: Duration = Duration::from_secs(10);
const PERIOD: Duration = Duration::from_secs(6 * 60 * 60);
/// How often a running download is shown anew.
const SHOW: Duration = Duration::from_millis(200);

#[derive(Debug, Clone)]
pub enum Stage {
    Idle,
    Checking,
    /// There is nothing newer.
    Current,
    Available(Release),
    Downloading(Release),
    /// The package has arrived.
    Ready(Release, PathBuf),
    Installing(Release),
    /// The new version is in place, and this path starts it.
    Installed(Release, PathBuf),
    Failed(GitError, Option<Release>),
}

impl Stage {
    pub fn release(&self) -> Option<&Release> {
        match self {
            Self::Idle | Self::Checking | Self::Current => None,
            Self::Available(release)
            | Self::Downloading(release)
            | Self::Ready(release, _)
            | Self::Installing(release)
            | Self::Installed(release, _) => Some(release),
            Self::Failed(_, release) => release.as_ref(),
        }
    }
}

pub struct Updater {
    pub stage: Stage,
    source: Source,
    /// `None` when GitXium was not installed from a package of its own.
    installation: Option<Installation>,
    /// Packages wait here until they are installed.
    folder: PathBuf,
    received: Arc<AtomicU64>,
    cancel: Cancel,
    work: Option<Task<()>>,
    /// The open dialog, which makes a notice unnecessary.
    pub dialog: Option<WeakEntity<views::updates::UpdateView>>,
    /// The version that was announced as available. Every look finds it again, and once is enough.
    told: Option<String>,
}

struct Shared(Entity<Updater>);

impl Global for Shared {}

pub fn init(cx: &mut App) {
    let folder = cx.global::<AppSettings>().dir().join("updates");
    let updater = cx.new(|_| Updater {
        stage: Stage::Idle,
        source: Source::official(),
        installation: Installation::detect(),
        folder,
        received: Arc::default(),
        cancel: Cancel::new(),
        work: None,
        dialog: None,
        told: None,
    });
    cx.set_global(Shared(updater));
}

pub fn updater(cx: &App) -> Entity<Updater> {
    cx.global::<Shared>().0.clone()
}

/// Looks for updates for as long as the application runs. Builds from source do not, as nobody could install one.
pub fn start(cx: &mut App) {
    let updater = updater(cx);
    let Some(installation) = updater.read(cx).installation.clone() else {
        return;
    };
    cx.background_spawn(async move { installation.clean_up() })
        .detach();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST).await;
        loop {
            cx.update(|cx| {
                if settings(cx).desktop.updates != Updates::Off {
                    updater.update(cx, |updater, cx| updater.check(cx));
                }
            });
            cx.background_executor().timer(PERIOD).await;
        }
    })
    .detach();
}

/// Installs what was downloaded. Only `closing` calls this, once nothing can get lost.
pub fn install(cx: &mut App) {
    updater(cx).update(cx, |updater, cx| updater.install(cx));
}

/// What a look for updates found.
enum Found {
    Nothing,
    Release(Release),
    /// It has been downloaded before.
    Package(Release, PathBuf),
}

fn look(
    source: &Source,
    installation: Option<&Installation>,
    folder: &Path,
    cancel: &Cancel,
) -> Result<Found> {
    let current = env!("CARGO_PKG_VERSION")
        .parse()
        .map_err(|_| GitError::invalid("this version has no valid number"))?;
    let installation = installation.filter(|installation| installation.is_replaceable());
    let target = installation.and_then(|installation| installation.target);
    let Some(release) = update::check(source, &current, target, cancel)? else {
        update::prune(folder, None);
        return Ok(Found::Nothing);
    };
    let file = update::downloaded(&release, folder);
    update::prune(folder, file.as_deref());
    Ok(match file {
        Some(file) => Found::Package(release, file),
        None => Found::Release(release),
    })
}

impl Updater {
    /// Replaces what a test must not touch: the installed application and the project's releases.
    #[cfg(test)]
    pub fn pretend(&mut self, source: Source, installation: Option<Installation>) {
        self.source = source;
        self.installation = installation;
    }

    fn set(&mut self, stage: Stage, cx: &mut Context<Self>) {
        self.stage = stage;
        cx.notify();
    }

    /// How much of the package has arrived, from 0 to 1.
    pub fn progress(&self) -> f32 {
        let release = self.stage.release();
        let size = release.and_then(|release| Some(release.package.as_ref()?.size));
        size.map_or(0., |size| {
            (self.received.load(Ordering::Relaxed) as f64 / size.max(1) as f64) as f32
        })
    }

    /// Looks for a newer version, and fetches it if the settings say so. Does nothing while an update is on its way.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        if !matches!(
            self.stage,
            Stage::Idle | Stage::Current | Stage::Available(_) | Stage::Failed(..)
        ) {
            return;
        }
        self.cancel = Cancel::new();
        let (source, installation) = (self.source.clone(), self.installation.clone());
        let (folder, cancel) = (self.folder.clone(), self.cancel.clone());
        let found =
            cx.background_spawn(async move { look(&source, installation.as_ref(), &folder, &cancel) });
        self.set(Stage::Checking, cx);
        self.work = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| match found {
                Ok(Found::Nothing) => this.set(Stage::Current, cx),
                Ok(Found::Package(release, file)) => {
                    this.set(Stage::Ready(release, file), cx);
                    this.announce(cx);
                }
                Ok(Found::Release(release)) => {
                    let fetches = release.package.is_some();
                    this.set(Stage::Available(release), cx);
                    if fetches && settings(cx).desktop.updates == Updates::Download {
                        this.download(cx);
                    } else {
                        this.announce(cx);
                    }
                }
                Err(error) => this.set(Stage::Failed(error, None), cx),
            });
        }));
    }

    pub fn download(&mut self, cx: &mut Context<Self>) {
        let Stage::Available(release) = &self.stage else {
            return;
        };
        let release = release.clone();
        self.cancel = Cancel::new();
        self.received = Arc::default();
        let (source, folder) = (self.source.clone(), self.folder.clone());
        let (cancel, received, wanted) = (self.cancel.clone(), self.received.clone(), release.clone());
        let fetched = cx.background_spawn(async move {
            let progress = |bytes| received.store(bytes, Ordering::Relaxed);
            update::download(&source, &wanted, &folder, &progress, &cancel)
        });
        self.set(Stage::Downloading(release.clone()), cx);
        self.work = Some(cx.spawn(async move |this, cx| {
            let shown = this.clone();
            let _show = cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(SHOW).await;
                    if shown.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            });
            let fetched = fetched.await;
            let _ = this.update(cx, |this, cx| match fetched {
                Ok(file) => {
                    this.set(Stage::Ready(release, file), cx);
                    this.announce(cx);
                }
                Err(error) if error.code == ErrorCode::Cancelled => {
                    this.set(Stage::Available(release), cx);
                }
                Err(error) => this.set(Stage::Failed(error, Some(release)), cx),
            });
        }));
    }

    /// Stops a download. What has arrived so far is dropped.
    pub fn stop(&mut self) {
        self.cancel.cancel();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let (Stage::Ready(release, file), Some(installation)) = (&self.stage, self.installation.clone())
        else {
            return;
        };
        let (release, file, scratch) = (release.clone(), file.clone(), self.folder.clone());
        let package = release.package.clone();
        let installed = cx.background_spawn(async move {
            // It may have been lying there for days
            if let Some(package) = package {
                package.check(&file)?;
            }
            installation.install(&file, &scratch)
        });
        self.set(Stage::Installing(release.clone()), cx);
        self.work = Some(cx.spawn(async move |this, cx| {
            let mut installer = match installed.await {
                Ok(Installed::Restart(path)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.set(Stage::Installed(release, path.clone()), cx);
                        // Something may have been begun meanwhile
                        closing::restart(Some(path), cx);
                    });
                    return;
                }
                Ok(Installed::Quit(installer)) => installer,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.set(Stage::Failed(error, Some(release)), cx);
                        this.announce(cx);
                    });
                    return;
                }
            };
            cx.update(|cx| closing::restart(None, cx));
            // Normally this process is gone before the installer is
            let ended = cx.background_spawn(async move { installer.wait() }).await;
            let _ = this.update(cx, |this, cx| {
                let how = ended.map_or_else(|error| error.to_string(), |status| status.to_string());
                let error = GitError::new(
                    ErrorCode::CommandFailed,
                    format!("the installer did not wait any longer ({how})"),
                );
                this.set(Stage::Failed(error, Some(release)), cx);
                this.announce(cx);
            });
        }));
    }

    /// Tells about the stage in the front window, unless the dialog shows it already.
    fn announce(&mut self, cx: &mut Context<Self>) {
        if let Stage::Available(release) = &self.stage {
            let version = Some(release.version.to_string());
            if self.told == version {
                return;
            }
            self.told = version;
        }
        let open = self.dialog.as_ref().and_then(WeakEntity::upgrade);
        if open.is_none() {
            let stage = self.stage.clone();
            cx.defer(move |cx| views::updates::notify(&stage, cx));
        }
    }
}
