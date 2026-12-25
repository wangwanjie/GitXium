//! Replacing the running installation with a downloaded package, in the way each kind of package needs. Everything that
//! can fail happens next to the installation first; the exchange itself only renames, and is taken back if it fails.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use tempfile::TempDir;

use crate::error::{ErrorCode, GitError, Result};

/// Folders for the exchange, next to what is replaced. The next start removes them.
const STAGE: &str = ".GitXium-update-";
/// How often to look whether the installer is ready.
const LOOK: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    MacApp,
    /// Put there by the installer, which also replaces it.
    WindowsSetup,
    /// Unpacked by hand.
    WindowsPortable,
    AppImage,
    Deb,
}

/// How this process was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub kind: Kind,
    /// What gets replaced: the application bundle, the folder or the file.
    root: PathBuf,
    /// What starts the application afterwards.
    start: PathBuf,
    /// The name of its package in the list of a release.
    pub target: Option<&'static str>,
}

/// How to go on after installing.
#[derive(Debug)]
pub enum Installed {
    /// The new version is in place; this starts it.
    Restart(PathBuf),
    /// The installer waits for this process to end and starts the new version itself. If it ends earlier, it failed.
    Quit(Child),
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::new(ErrorCode::CommandFailed, message)
        .with_hint("The installed version was not changed. Download the new one from the release page.")
}

/// A folder that only an administrator may change, or that nobody can.
fn not_writable(error: std::io::Error, folder: &Path) -> GitError {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    if matches!(error.kind(), PermissionDenied | ReadOnlyFilesystem) {
        return GitError::new(
            ErrorCode::NotPermitted,
            format!("no permission to change {}", folder.display()),
        )
        .with_hint("Move GitXium to a folder that you can change, or download the new version yourself.");
    }
    error.into()
}

fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW
        command.creation_flags(0x0800_0000);
    }
    command
}

/// Runs a program of the system and returns everything it wrote.
fn run(command: &mut Command) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .map_err(|error| failed(format!("cannot run {name}: {error}")))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if output.status.success() {
        return Ok(text);
    }
    Err(failed(format!(
        "{name} failed ({}): {}",
        output.status,
        text.trim()
    )))
}

/// Puts `new` where `old` is and keeps the old one as `backup`.
fn exchange(old: &Path, new: &Path, backup: &Path) -> Result<()> {
    std::fs::rename(old, backup).map_err(|error| not_writable(error, old))?;
    if let Err(error) = std::fs::rename(new, old) {
        std::fs::rename(backup, old)?;
        return Err(error.into());
    }
    Ok(())
}

/// Exchanges every file that `new` contains, and leaves others in `root` alone. Running programs on Windows can be
/// renamed but not overwritten, so this works for them as well.
fn exchange_files(root: &Path, new: &Path, backup: &Path) -> Result<()> {
    let mut files = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(new.join(&folder))? {
            let entry = entry?;
            let path = folder.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    let mut done: Vec<&PathBuf> = Vec::new();
    let result = files.iter().try_for_each(|file| -> Result<()> {
        let (old, kept) = (root.join(file), backup.join(file));
        for folder in [old.parent(), kept.parent()].into_iter().flatten() {
            std::fs::create_dir_all(folder)?;
        }
        if old.exists() {
            exchange(&old, &new.join(file), &kept)?;
        } else {
            std::fs::rename(new.join(file), &old)?;
        }
        done.push(file);
        Ok(())
    });
    if let Err(error) = result {
        // Half of each version may not even start
        for file in done {
            let (old, kept) = (root.join(file), backup.join(file));
            let _ = std::fs::rename(&old, new.join(file));
            if kept.exists() {
                let _ = std::fs::rename(kept, old);
            }
        }
        return Err(error);
    }
    Ok(())
}

fn target(kind: Kind) -> Option<&'static str> {
    let arm = cfg!(target_arch = "aarch64");
    match kind {
        Kind::MacApp if arm => Some("macos-arm64"),
        Kind::MacApp => Some("macos-x64"),
        _ if arm => None,
        Kind::WindowsSetup => Some("windows-x64-setup"),
        Kind::WindowsPortable => Some("windows-x64-portable"),
        Kind::AppImage => Some("linux-x64-appimage"),
        Kind::Deb => Some("linux-x64-deb"),
    }
}

impl Installation {
    /// `None` for builds from source and for packages of others, which are updated the way they were installed.
    pub fn detect() -> Option<Self> {
        let program = std::env::current_exe().ok()?;
        // Links are resolved, because what they point to has to be replaced
        let program = dunce::canonicalize(&program).unwrap_or(program);
        Self::of(&program, |name| std::env::var_os(name).map(PathBuf::from))
    }

    fn of(program: &Path, variable: impl Fn(&str) -> Option<PathBuf>) -> Option<Self> {
        let folder = program.parent()?;
        let found = |kind, root: &Path, start: &Path| {
            Some(Self {
                kind,
                root: root.to_owned(),
                start: start.to_owned(),
                target: target(kind),
            })
        };
        if cfg!(target_os = "macos") {
            let bundle = folder.parent()?.parent()?;
            let is_bundle = bundle.extension().is_some_and(|extension| extension == "app");
            return is_bundle.then(|| found(Kind::MacApp, bundle, bundle)).flatten();
        }
        if cfg!(windows) {
            if folder.join("unins000.exe").is_file() {
                return found(Kind::WindowsSetup, folder, program);
            }
            // A build from source lies next to other files
            let portable = folder.join("cli").join("gitxium.exe").is_file();
            return portable
                .then(|| found(Kind::WindowsPortable, folder, program))
                .flatten();
        }
        // Programs started from another AppImage inherit its variables
        let mounted = variable("APPDIR").is_some_and(|mounted| {
            let mounted = dunce::canonicalize(&mounted).unwrap_or(mounted);
            program.starts_with(mounted)
        });
        if let Some(image) = variable("APPIMAGE").filter(|image| mounted && image.is_file()) {
            return found(Kind::AppImage, &image, &image);
        }
        let packaged = program == Path::new("/usr/bin/gitxium-app")
            && Path::new("/var/lib/dpkg/info/gitxium.list").is_file();
        packaged.then(|| found(Kind::Deb, program, program)).flatten()
    }

    /// A file that is replaced as a whole, so that tests of the interface need no real package.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_tests(file: &Path) -> Self {
        Self {
            kind: Kind::AppImage,
            root: file.to_owned(),
            start: file.to_owned(),
            target: Some("linux-x64-appimage"),
        }
    }

    /// Whether this process could replace the installation. Asked before anything is downloaded for nothing: a bundle
    /// may run from a disk image, and a folder may belong to an administrator.
    pub fn is_replaceable(&self) -> bool {
        match self.kind {
            // The installer and the package manager ask for permission themselves
            Kind::WindowsSetup => true,
            Kind::Deb => Path::new("/usr/bin/pkexec").is_file(),
            Kind::MacApp | Kind::WindowsPortable | Kind::AppImage => self.stage().is_ok(),
        }
    }

    /// Where the exchange happens, on the same volume as the installation.
    fn beside(&self) -> &Path {
        match self.kind {
            Kind::WindowsSetup | Kind::WindowsPortable => &self.root,
            _ => self.root.parent().unwrap_or(&self.root),
        }
    }

    fn stage(&self) -> Result<TempDir> {
        let folder = self.beside();
        tempfile::Builder::new()
            .prefix(STAGE)
            .tempdir_in(folder)
            .map_err(|error| not_writable(error, folder))
    }

    /// Removes the version that the last update replaced. It could not do so itself while it was running.
    pub fn clean_up(&self) {
        if self.kind == Kind::Deb {
            return;
        }
        let entries = std::fs::read_dir(self.beside()).into_iter().flatten().flatten();
        for entry in entries {
            if entry.file_name().to_string_lossy().starts_with(STAGE) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Installs a package that `Package::check` accepted. `scratch` is a folder for temporary files. Blocks, for as
    /// long as the system asks for a password; run in the background.
    pub fn install(&self, package: &Path, scratch: &Path) -> Result<Installed> {
        match self.kind {
            Kind::MacApp => self.replace_bundle(package, scratch)?,
            Kind::WindowsSetup => return self.run_setup(package, scratch),
            Kind::WindowsPortable => self.replace_folder(package)?,
            Kind::AppImage => self.replace_image(package)?,
            Kind::Deb => install_deb(package)?,
        }
        Ok(Installed::Restart(self.start.clone()))
    }

    fn replace_bundle(&self, image: &Path, scratch: &Path) -> Result<()> {
        let stage = self.stage()?;
        let mount = tempfile::tempdir_in(scratch)?;
        let new = stage.path().join("GitXium.app");
        run(command("/usr/bin/hdiutil")
            .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
            .arg(mount.path())
            .arg(image))?;
        let copied = run(command("/usr/bin/ditto")
            .arg(mount.path().join("GitXium.app"))
            .arg(&new));
        let detach = |force: &[&str]| {
            let mut detach = command("/usr/bin/hdiutil");
            run(detach.arg("detach").arg(mount.path()).args(force))
        };
        // Something that indexes the volume may hold on to it
        if detach(&[]).is_err() {
            let _ = detach(&["-force"]);
        }
        copied?;
        check_signature(&new, team(&self.root).as_deref())?;
        exchange(&self.root, &new, &stage.path().join("previous.app"))?;
        // The running program still reads from the old bundle; `clean_up` removes it
        let _ = stage.keep();
        Ok(())
    }

    fn replace_image(&self, package: &Path) -> Result<()> {
        let stage = self.stage()?;
        let new = stage.path().join("GitXium.AppImage");
        std::fs::copy(package, &new)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&self.root)?.permissions().mode();
            std::fs::set_permissions(&new, std::fs::Permissions::from_mode(mode | 0o700))?;
        }
        // Replaces the file in one step; the running program keeps the old one open
        std::fs::rename(&new, &self.root).map_err(|error| not_writable(error, &self.root))
    }

    fn replace_folder(&self, archive: &Path) -> Result<()> {
        let stage = self.stage()?;
        let (unpacked, previous) = (stage.path().join("new"), stage.path().join("previous"));
        std::fs::create_dir(&unpacked)?;
        // Part of Windows since 1803, and it reads zip files. Another tar earlier in PATH may not
        let system = std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32/tar.exe"));
        let tar = system.unwrap_or_else(|| "tar".into());
        run(command(tar).arg("-xf").arg(archive).arg("-C").arg(&unpacked))?;
        let new = unpacked.join("GitXium");
        if !new.join("GitXium.exe").is_file() {
            return Err(failed("the package does not contain GitXium"));
        }
        let result = exchange_files(&self.root, &new, &previous);
        // Contains the running program, or after a failure perhaps the only copy of a file
        let _ = stage.keep();
        result
    }

    /// Starts the installer without its windows. See packaging/windows/gitxium.iss for what it does differently.
    fn run_setup(&self, setup: &Path, scratch: &Path) -> Result<Installed> {
        let ready = scratch.join("installer-ready");
        let _ = std::fs::remove_file(&ready);
        let mut child = command(setup)
            .args([
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/NOCLOSEAPPLICATIONS",
            ])
            .arg(format!("/UPDATEPID={}", std::process::id()))
            .arg(format!("/UPDATEREADY={}", ready.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir(scratch)
            .spawn()
            .map_err(|error| failed(format!("cannot start the installer: {error}")))?;
        // It may first ask for permission, and only goes on once that is given
        while !ready.exists() {
            if let Some(status) = child.try_wait()? {
                return Err(failed(format!("the installer gave up ({status})")));
            }
            std::thread::sleep(LOOK);
        }
        Ok(Installed::Quit(child))
    }
}

/// The team that signed a bundle; `None` for builds without a developer certificate.
fn team(bundle: &Path) -> Option<String> {
    let text = run(command("/usr/bin/codesign")
        .args(["-dv", "--verbose=2"])
        .arg(bundle))
    .ok()?;
    let team = text
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))?;
    // Otherwise "not set"
    let plain = !team.is_empty() && team.bytes().all(|byte| byte.is_ascii_alphanumeric());
    plain.then(|| team.to_owned())
}

/// The new bundle must be intact, and from the same developer as the one it replaces. macOS ties the keychain entries
/// and permissions of an application to that.
fn check_signature(bundle: &Path, team: Option<&str>) -> Result<()> {
    let mut verify = command("/usr/bin/codesign");
    verify.args(["--verify", "--deep", "--strict"]);
    if let Some(team) = team {
        verify.arg(format!(
            "-R=anchor apple generic and certificate leaf[subject.OU] = \"{team}\""
        ));
    }
    run(verify.arg(bundle)).map(|_| ())
}

/// The system asks for the password of an administrator.
fn install_deb(package: &Path) -> Result<()> {
    let missing = || {
        GitError::new(ErrorCode::NotPermitted, "pkexec is not installed")
            .with_hint("Download the package and install it with your package manager.")
    };
    // apt also installs what a newer version additionally needs
    let output = command("pkexec")
        .args(["apt-get", "install", "--yes"])
        .arg(package)
        .output()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => missing(),
            _ => error.into(),
        })?;
    match output.status.code() {
        Some(0) => Ok(()),
        Some(126) => Err(GitError::new(
            ErrorCode::Cancelled,
            "the permission to install was not given",
        )),
        Some(127) => Err(GitError::new(
            ErrorCode::NotPermitted,
            "the system did not allow to install the package",
        )
        .with_hint("Download the package and install it with your package manager.")),
        _ => Err(failed(format!(
            "installing the package failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

#[cfg(test)]
mod tests;
