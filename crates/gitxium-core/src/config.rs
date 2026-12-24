//! Where GitXium keeps what belongs to the user rather than to a repository.

use std::path::{Path, PathBuf};

/// Overrides the configuration folder, so tests and scripts never touch the user's own.
pub const DIR_ENV: &str = "GITXIUM_CONFIG_DIR";

/// The platform's configuration folder for GitXium.
pub fn dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(DIR_ENV).filter(|dir| !dir.is_empty()) {
        return dir.into();
    }
    let home = || home_dir().unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support/GitXium")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map_or_else(home, PathBuf::from)
            .join("GitXium")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home().join(".config"), PathBuf::from)
            .join("gitxium")
    }
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Replaces a file completely or not at all.
pub fn write_atomically(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // Another process, such as a second start or the command line, must not write into the same file
    let temporary = dir.join(format!("{name}.{}.tmp", std::process::id()));
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(temporary, dir.join(name))
}
