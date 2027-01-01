//! The version of the system, which GPUI does not tell.

/// Names and values; empty where nothing is known.
pub(super) fn facts() -> Vec<(&'static str, String)> {
    let mut facts = vec![("system", version().unwrap_or_else(|| std::env::consts::OS.into()))];
    if cfg!(target_os = "linux") {
        // Both have problems of their own
        for (name, variable) in [
            ("session", "XDG_SESSION_TYPE"),
            ("desktop", "XDG_CURRENT_DESKTOP"),
        ] {
            let value = std::env::var(variable).unwrap_or_default();
            if !value.is_empty() {
                facts.push((name, value));
            }
        }
        facts.push(("appimage", std::env::var_os("APPIMAGE").is_some().to_string()));
    }
    facts
}

#[cfg(target_os = "macos")]
fn version() -> Option<String> {
    let text = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    let value = |key: &str| {
        let (_, rest) = text.split_once(&format!("<key>{key}</key>"))?;
        let (_, rest) = rest.split_once("<string>")?;
        Some(rest.split_once("</string>")?.0.to_owned())
    };
    Some(format!(
        "macOS {} ({})",
        value("ProductVersion")?,
        value("ProductBuildVersion")?
    ))
}

#[cfg(target_os = "linux")]
fn version() -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let name = text.lines().find_map(|line| line.strip_prefix("PRETTY_NAME="))?;
    Some(format!("Linux, {}", name.trim_matches('"')))
}

#[cfg(windows)]
fn version() -> Option<String> {
    use windows_sys::{
        Wdk::System::SystemServices::RtlGetVersion, Win32::System::SystemInformation::OSVERSIONINFOW,
    };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        dwMajorVersion: 0,
        dwMinorVersion: 0,
        dwBuildNumber: 0,
        dwPlatformId: 0,
        szCSDVersion: [0; 128],
    };
    // SAFETY: the structure is writable and tells its own size
    let status = unsafe { RtlGetVersion(&mut info) };
    (status == 0).then(|| {
        format!(
            "Windows {}.{}.{}",
            info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
        )
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn version() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_has_a_version() {
        let facts = facts();
        assert!(
            facts[0].1.contains(|c: char| c.is_ascii_digit()) || cfg!(target_os = "linux"),
            "{facts:?}"
        );
    }
}
