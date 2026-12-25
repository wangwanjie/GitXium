use super::*;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn installation(kind: Kind, root: &Path) -> Installation {
    Installation {
        kind,
        root: root.to_owned(),
        start: root.to_owned(),
        target: target(kind),
    }
}

fn names(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).unwrap().flatten();
    let mut names: Vec<String> = entries
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_build_from_source_is_left_alone() {
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("target/debug/gitxium-app");
    write(&program, "");
    assert_eq!(Installation::of(&program, |_| None), None);
}

#[test]
fn files_are_exchanged_and_others_stay() {
    let folder = tempfile::tempdir().unwrap();
    let (root, new, backup) = (
        folder.path().join("root"),
        folder.path().join("new"),
        folder.path().join("backup"),
    );
    write(&root.join("GitXium.exe"), "old");
    write(&root.join("cli/gitxium.exe"), "old cli");
    write(&root.join("mine.txt"), "mine");
    write(&new.join("GitXium.exe"), "new");
    write(&new.join("cli/gitxium.exe"), "new cli");
    write(&new.join("more/added.txt"), "added");
    exchange_files(&root, &new, &backup).unwrap();
    assert_eq!(read(root.join("GitXium.exe")), "new");
    assert_eq!(read(root.join("cli/gitxium.exe")), "new cli");
    assert_eq!(read(root.join("more/added.txt")), "added");
    assert_eq!(read(root.join("mine.txt")), "mine");
    assert_eq!(read(backup.join("cli/gitxium.exe")), "old cli");
}

#[test]
fn a_failure_half_way_brings_everything_back() {
    let folder = tempfile::tempdir().unwrap();
    let (root, new, backup) = (
        folder.path().join("root"),
        folder.path().join("new"),
        folder.path().join("backup"),
    );
    for name in ["a", "b", "c", "d"] {
        write(&root.join(name), &format!("old {name}"));
        write(&new.join(name), &format!("new {name}"));
    }
    write(&new.join("e"), "new e");
    // Something in the way of one of the copies
    write(&backup.join("c/in the way"), "");
    assert!(exchange_files(&root, &new, &backup).is_err());
    for name in ["a", "b", "c", "d"] {
        assert_eq!(read(root.join(name)), format!("old {name}"));
    }
    assert!(!root.join("e").exists());
}

#[test]
fn leftovers_of_an_update_are_removed_at_the_next_start() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("GitXium.app");
    write(&root.join("x"), "");
    write(&folder.path().join(".GitXium-update-abc/previous.app/x"), "");
    write(&folder.path().join("other"), "");
    installation(Kind::MacApp, &root).clean_up();
    assert_eq!(names(folder.path()), ["GitXium.app", "other"]);
}

#[cfg(unix)]
#[test]
fn a_folder_of_an_administrator_is_reported_as_such() {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("GitXium.AppImage");
    write(&root, "old");
    let allow =
        |mode| std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    // Root may write anywhere
    let powerful = std::fs::write(folder.path().join("probe"), "").is_ok();
    let image = installation(Kind::AppImage, &root);
    let (replaceable, result) = (image.is_replaceable(), image.install(&root, folder.path()));
    allow(0o755);
    assert!(image.is_replaceable());
    if !powerful {
        assert!(!replaceable);
        assert_eq!(result.unwrap_err().code, ErrorCode::NotPermitted);
        assert_eq!(read(&root), "old");
    }
}

#[cfg(unix)]
#[test]
fn an_image_is_replaced_and_can_be_started() {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = tempfile::tempdir().unwrap();
    let (root, package) = (folder.path().join("GitXium.AppImage"), folder.path().join("new"));
    write(&root, "old");
    write(&package, "new");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    let installed = installation(Kind::AppImage, &root)
        .install(&package, folder.path())
        .unwrap();
    assert!(matches!(installed, Installed::Restart(path) if path == root));
    assert_eq!(read(&root), "new");
    let mode = std::fs::metadata(&root).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(names(folder.path()), ["GitXium.AppImage", "new"]);
}

#[cfg(target_os = "linux")]
#[test]
fn an_image_is_recognized_by_what_it_runs_from() {
    let folder = tempfile::tempdir().unwrap();
    let base = dunce::canonicalize(folder.path()).unwrap();
    let (image, mounted) = (base.join("GitXium.AppImage"), base.join("mounted"));
    write(&image, "");
    let variable = |name: &str| match name {
        "APPIMAGE" => Some(image.clone()),
        "APPDIR" => Some(mounted.clone()),
        _ => None,
    };
    let found = Installation::of(&mounted.join("usr/bin/gitxium-app"), variable).unwrap();
    assert_eq!((found.kind, &found.start), (Kind::AppImage, &image));
    // Started by a program that is an image itself
    assert_eq!(
        Installation::of(Path::new("/opt/gitxium/gitxium-app"), variable),
        None
    );
}

#[cfg(windows)]
#[test]
fn an_unpacked_folder_is_told_from_an_installed_one() {
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("GitXium.exe");
    write(&program, "");
    assert_eq!(Installation::of(&program, |_| None), None);
    write(&folder.path().join("cli/gitxium.exe"), "");
    let kind = |program: &Path| Installation::of(program, |_| None).unwrap().kind;
    assert_eq!(kind(&program), Kind::WindowsPortable);
    write(&folder.path().join("unins000.exe"), "");
    assert_eq!(kind(&program), Kind::WindowsSetup);
}

#[cfg(windows)]
#[test]
fn an_unpacked_folder_is_replaced_while_its_program_runs() {
    let folder = tempfile::tempdir().unwrap();
    let (root, scratch) = (folder.path().join("root"), folder.path().join("scratch"));
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    std::fs::create_dir_all(root.join("cli")).unwrap();
    std::fs::copy(system.join("ping.exe"), root.join("GitXium.exe")).unwrap();
    write(&root.join("cli/gitxium.exe"), "old");
    write(&scratch.join("GitXium/GitXium.exe"), "new");
    write(&scratch.join("GitXium/cli/gitxium.exe"), "new");
    let archive = folder.path().join("new.zip");
    run(command(system.join("tar.exe"))
        .args(["-a", "-cf"])
        .arg(&archive)
        .arg("-C")
        .arg(&scratch)
        .arg("GitXium"))
    .unwrap();
    let mut running = command(root.join("GitXium.exe"))
        .args(["-n", "30", "127.0.0.1"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let portable = Installation::of(&root.join("GitXium.exe"), |_| None).unwrap();
    let result = portable.install(&archive, &scratch);
    let alive = running.try_wait().unwrap().is_none();
    running.kill().unwrap();
    running.wait().unwrap();
    assert!(matches!(result, Ok(Installed::Restart(path)) if path == root.join("GitXium.exe")));
    assert!(alive);
    assert_eq!(read(root.join("GitXium.exe")), "new");
    assert_eq!(read(root.join("cli/gitxium.exe")), "new");
    portable.clean_up();
    assert_eq!(names(&root), ["GitXium.exe", "cli"]);
}

/// A bundle that `codesign` accepts, with a program that says which version it is.
#[cfg(target_os = "macos")]
fn bundle(folder: &Path, version: &str) -> PathBuf {
    let app = folder.join("GitXium.app");
    let program = app.join("Contents/MacOS/GitXium");
    write(&program, &format!("#!/bin/sh\necho {version}\n"));
    run(command("/bin/chmod").arg("755").arg(&program)).unwrap();
    write(
        &app.join("Contents/Info.plist"),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
         <key>CFBundleExecutable</key><string>GitXium</string>\
         <key>CFBundleIdentifier</key><string>test.GitXium</string></dict></plist>",
    );
    run(command("/usr/bin/codesign").args(["--sign", "-"]).arg(&app)).unwrap();
    app
}

#[cfg(target_os = "macos")]
fn image(folder: &Path, name: &str) -> PathBuf {
    let image = folder.join(name);
    run(command("/usr/bin/hdiutil")
        .args(["create", "-fs", "HFS+", "-volname", "GitXium", "-srcfolder"])
        .arg(folder.join("content"))
        .arg(&image))
    .unwrap();
    image
}

#[cfg(target_os = "macos")]
#[test]
fn a_bundle_is_replaced_from_an_image() {
    let folder = tempfile::tempdir().unwrap();
    let base = folder.path();
    let old = bundle(&base.join("Applications"), "old");
    let new = bundle(&base.join("content"), "new");
    let package = image(base, "new.dmg");
    let app = Installation::of(&old.join("Contents/MacOS/GitXium"), |_| None).unwrap();
    assert_eq!(app, installation(Kind::MacApp, &old));
    let installed = app.install(&package, base).unwrap();
    assert!(matches!(installed, Installed::Restart(path) if path == old));
    assert_eq!(
        run(&mut command(old.join("Contents/MacOS/GitXium"))).unwrap(),
        "new\n"
    );
    app.clean_up();
    assert_eq!(names(&base.join("Applications")), ["GitXium.app"]);

    // Changed after it was signed
    write(&new.join("Contents/MacOS/GitXium"), "#!/bin/sh\necho changed\n");
    let changed = image(base, "changed.dmg");
    assert!(app.install(&changed, base).is_err());
    assert_eq!(
        run(&mut command(old.join("Contents/MacOS/GitXium"))).unwrap(),
        "new\n"
    );
    assert_eq!(names(&base.join("Applications")), ["GitXium.app"]);
    // Nothing stays mounted
    let mounted = run(command("/usr/bin/hdiutil").arg("info")).unwrap();
    assert!(!mounted.contains(&*base.to_string_lossy()));
}

#[cfg(target_os = "macos")]
#[test]
fn another_developer_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let app = bundle(folder.path(), "x");
    assert_eq!(team(&app), None);
    check_signature(&app, None).unwrap();
    assert!(check_signature(&app, Some("ABCDE12345")).is_err());
}
