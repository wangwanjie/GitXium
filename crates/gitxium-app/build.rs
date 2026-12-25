//! Embeds the icon and version resource into the Windows executable.
//!
//! The application manifest is deliberately not set here: gpui already embeds one, and a second
//! manifest resource makes the link fail.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(windows)]
    windows_resources();
}

#[cfg(windows)]
fn windows_resources() {
    const ICON: &str = "../../assets/icon/gitxium.ico";
    println!("cargo:rerun-if-changed={ICON}");

    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(ICON)
        .set("ProductName", "GitXium")
        .set("FileDescription", "GitXium")
        .set("OriginalFilename", "GitXium.exe")
        .set("LegalCopyright", "GitXium contributors. Apache-2.0.");
    if let Err(error) = resource.compile() {
        panic!("cannot compile the Windows resources: {error}");
    }

    // Published builds are GUI programs, so that no console window opens next to them; debug
    // builds keep the console to show logs
    let release = std::env::var("PROFILE").is_ok_and(|profile| profile == "release");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc");
    if msvc {
        // The first thread has only 1 MB otherwise, a fraction of what other systems give it
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
    if release && msvc {
        println!("cargo:rustc-link-arg-bins=/SUBSYSTEM:WINDOWS");
        println!("cargo:rustc-link-arg-bins=/ENTRY:mainCRTStartup");
    }
}
