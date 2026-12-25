//! Other programs on this computer: terminals, editors and diff viewers. Finds the common ones and starts them.
//! Programs and their arguments stay apart all the way; no shell ever sees them.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::{
    content::ContentSource,
    diff::check_path,
    error::{ErrorCode, GitError, Result},
    model::DiffSource,
    repo::Repository,
    runner::Cancel,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Terminal,
    Editor,
    Diff,
}

impl ToolKind {
    /// Placeholders its arguments may use.
    pub fn variables(self) -> &'static [&'static str] {
        match self {
            Self::Terminal | Self::Editor => &["path"],
            Self::Diff => &["left", "right"],
        }
    }
}

/// A program with the arguments it is started with. `{path}` and the like are filled in at that moment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tool {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
}

/// Replaces `{name}` by its value. Anything else in braces is an error, because the program would otherwise get
/// the placeholder itself; `{{` and `}}` stand for the braces.
pub fn fill(template: &str, value: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let brace = &rest[at..=at];
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix(brace) {
            out.push_str(brace);
            rest = after;
            continue;
        }
        let name = (brace == "{").then(|| rest.split_once('}')).flatten();
        let Some((name, after)) = name else {
            return Err(GitError::invalid(format!("unmatched brace in {template:?}"))
                .with_hint("Write {{ and }} for braces that are meant literally."));
        };
        let known = value(name).ok_or_else(|| {
            GitError::invalid(format!("{{{name}}} has no value here"))
                .with_hint("Use only the variables listed next to the arguments.")
        })?;
        out.push_str(&known);
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

/// Finds a program by name. Applications started from the Dock or a menu get a short PATH, so the usual places
/// for tools are searched as well.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 {
        // A relative one would depend on where this program happens to run
        return (path.is_absolute() && is_program(path)).then(|| path.to_owned());
    }
    let endings: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    search_path().into_iter().find_map(|folder| {
        endings
            .iter()
            .map(|ending| folder.join(format!("{name}{ending}")))
            .find(|path| is_program(path))
    })
}

fn is_program(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|data| data.is_file() && data.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn home() -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name).map(PathBuf::from)
}

fn search_path() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if cfg!(unix) {
        folders.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
        folders.extend(
            home()
                .into_iter()
                .flat_map(|home| [home.join(".local/bin"), home.join(".cargo/bin")]),
        );
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for folder in folders {
        // A relative entry would mean the folder of the repository, whose content is not to be trusted
        if folder.is_absolute() && !unique.contains(&folder) {
            unique.push(folder);
        }
    }
    unique
}

/// The same search path for the programs that are started, which look for others in turn.
pub(crate) fn extended_path() -> Option<OsString> {
    std::env::join_paths(search_path()).ok()
}

/// Known programs that are installed, in the order they are offered.
pub fn discover(kind: ToolKind) -> Vec<Tool> {
    let tool = |name: &str, program: &Path, args: &[&str]| Tool {
        name: name.to_owned(),
        program: program.display().to_string(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    };
    let mut found: Vec<Tool> = Vec::new();
    if cfg!(target_os = "macos") {
        let open = Path::new("/usr/bin/open");
        for (name, bundle, args) in mac_applications(kind) {
            let Some(path) = mac_bundle(bundle) else {
                continue;
            };
            let path = path.display().to_string();
            let mut all = vec!["-a", &path];
            all.extend(*args);
            found.push(tool(name, open, &all));
        }
    }
    for (name, program, args) in programs(kind) {
        if let Some(path) = find_program(program).or_else(|| windows_program(program)) {
            found.push(tool(name, &path, args));
        }
    }
    let mut names = std::collections::HashSet::new();
    found.retain(|tool| names.insert(tool.name.clone()));
    found
}

type Known = (&'static str, &'static str, &'static [&'static str]);

fn mac_bundle(name: &str) -> Option<PathBuf> {
    let mut folders = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/Applications/Utilities"),
    ];
    folders.extend(home().map(|home| home.join("Applications")));
    folders
        .into_iter()
        .map(|folder| folder.join(name))
        .find(|path| path.is_dir())
}

/// Applications that take a folder like a document need nothing but its path.
fn mac_applications(kind: ToolKind) -> &'static [Known] {
    match kind {
        ToolKind::Terminal => &[
            ("Terminal", "Terminal.app", &["{path}"]),
            ("iTerm", "iTerm.app", &["{path}"]),
            ("Ghostty", "Ghostty.app", &["{path}"]),
            ("Warp", "Warp.app", &["{path}"]),
            (
                "WezTerm",
                "WezTerm.app",
                &["-n", "--args", "start", "--cwd", "{path}"],
            ),
            ("kitty", "kitty.app", &["-n", "--args", "--directory", "{path}"]),
            (
                "Alacritty",
                "Alacritty.app",
                &["-n", "--args", "--working-directory", "{path}"],
            ),
        ],
        ToolKind::Editor => &[
            ("Visual Studio Code", "Visual Studio Code.app", &["{path}"]),
            ("Cursor", "Cursor.app", &["{path}"]),
            ("Windsurf", "Windsurf.app", &["{path}"]),
            ("Zed", "Zed.app", &["{path}"]),
            ("Xcode", "Xcode.app", &["{path}"]),
            ("Sublime Text", "Sublime Text.app", &["{path}"]),
            ("IntelliJ IDEA", "IntelliJ IDEA.app", &["{path}"]),
            ("Android Studio", "Android Studio.app", &["{path}"]),
            ("WebStorm", "WebStorm.app", &["{path}"]),
            ("PyCharm", "PyCharm.app", &["{path}"]),
            ("Nova", "Nova.app", &["{path}"]),
            ("BBEdit", "BBEdit.app", &["{path}"]),
        ],
        ToolKind::Diff => &[],
    }
}

fn programs(kind: ToolKind) -> &'static [Known] {
    const LINUX: bool = cfg!(all(unix, not(target_os = "macos")));
    match kind {
        ToolKind::Terminal if cfg!(windows) => &[
            ("Windows Terminal", "wt", &["-d", "{path}"]),
            ("PowerShell", "pwsh", &["-NoLogo"]),
            ("Windows PowerShell", "powershell", &["-NoLogo"]),
        ],
        ToolKind::Terminal if LINUX => &[
            (
                "GNOME Terminal",
                "gnome-terminal",
                &["--working-directory={path}"],
            ),
            ("Konsole", "konsole", &["--workdir", "{path}"]),
            ("Xfce Terminal", "xfce4-terminal", &["--working-directory={path}"]),
            ("Ghostty", "ghostty", &["--working-directory={path}"]),
            ("WezTerm", "wezterm", &["start", "--cwd", "{path}"]),
            ("kitty", "kitty", &["--directory", "{path}"]),
            ("Alacritty", "alacritty", &["--working-directory", "{path}"]),
            // Starts where it is told by the working directory
            ("xterm", "xterm", &[]),
        ],
        ToolKind::Terminal => &[],
        ToolKind::Editor => &[
            ("Visual Studio Code", "code", &["{path}"]),
            ("Cursor", "cursor", &["{path}"]),
            ("Windsurf", "windsurf", &["{path}"]),
            ("Zed", "zed", &["{path}"]),
            ("Sublime Text", "subl", &["{path}"]),
            ("IntelliJ IDEA", "idea", &["{path}"]),
            ("Kate", "kate", &["{path}"]),
            ("Text Editor", "gnome-text-editor", &["{path}"]),
            ("Notepad++", "notepad++", &["{path}"]),
        ],
        ToolKind::Diff => &[
            ("Beyond Compare", "bcomp", &["{left}", "{right}"]),
            ("Beyond Compare", "bcompare", &["{left}", "{right}"]),
            ("Kaleidoscope", "ksdiff", &["{left}", "{right}"]),
            ("FileMerge", "opendiff", &["{left}", "{right}"]),
            ("WinMerge", "WinMergeU", &["{left}", "{right}"]),
            ("Meld", "meld", &["{left}", "{right}"]),
            ("KDiff3", "kdiff3", &["{left}", "{right}"]),
            ("Visual Studio Code", "code", &["--diff", "{left}", "{right}"]),
            ("Cursor", "cursor", &["--diff", "{left}", "{right}"]),
            ("Zed", "zed", &["--diff", "{left}", "{right}"]),
        ],
    }
}

/// Installers on Windows seldom add their program to the PATH.
fn windows_program(name: &str) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let place = match name {
        "bcomp" => r"Beyond Compare 5\BComp.exe",
        "bcompare" => r"Beyond Compare 4\BComp.exe",
        "WinMergeU" => r"WinMerge\WinMergeU.exe",
        "meld" => r"Meld\Meld.exe",
        "kdiff3" => r"KDiff3\kdiff3.exe",
        "notepad++" => r"Notepad++\notepad++.exe",
        "subl" => r"Sublime Text\subl.exe",
        _ => return None,
    };
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|folder| Path::new(&folder).join(place))
        .find(|path| path.is_file())
}

impl Tool {
    /// The first installed one, for as long as the user has not chosen.
    pub fn default_for(kind: ToolKind) -> Result<Self> {
        discover(kind).into_iter().next().ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, "no suitable program was found")
                .with_hint("Choose a program in the settings.")
        })
    }

    /// Fails before anything is started when an argument uses an unknown placeholder.
    pub fn check(&self, kind: ToolKind) -> Result<()> {
        if self.program.trim().is_empty() {
            return Err(GitError::invalid("no program given"));
        }
        let known = |name: &str| kind.variables().contains(&name).then(String::new);
        self.args.iter().try_for_each(|arg| fill(arg, &known).map(drop))
    }

    /// What the program gets to open a folder in which it is started.
    fn arguments(&self, program: &Path, path: &Path) -> Result<Vec<String>> {
        let text = if is_windows_terminal(program) {
            // It takes `;` for the end of a command, also within a name. It starts in the folder anyway
            ".".to_owned()
        } else {
            path.display().to_string()
        };
        let value = |name: &str| (name == "path").then(|| text.clone());
        self.args.iter().map(|arg| fill(arg, &value)).collect()
    }

    fn find(&self) -> Result<PathBuf> {
        find_program(&self.program).ok_or_else(|| {
            GitError::new(
                ErrorCode::NotFound,
                format!("program not found: {}", self.program),
            )
            .with_hint("Choose another program in the settings.")
        })
    }

    /// Starts the program and does not wait for it.
    fn start(program: &Path, args: &[String], folder: &Path) -> Result<()> {
        let console = wants_console(program);
        let mut command = Command::new(program);
        command.args(args).current_dir(folder);
        if !console {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // CREATE_NEW_CONSOLE for shells; CREATE_NO_WINDOW for scripts that only start an editor
            command.creation_flags(if console { 0x0000_0010 } else { 0x0800_0000 });
        }
        if let Some(path) = extended_path() {
            command.env("PATH", path);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            // Quitting or interrupting this program must not take the other one along
            command.process_group(0);
        }
        let mut child = command.spawn()?;
        // Nobody else would collect its exit status, and it would remain as a zombie
        std::thread::Builder::new()
            .name("gitxium-tool".into())
            .spawn(move || {
                let _ = child.wait();
            })?;
        Ok(())
    }

    /// Opens a file or folder.
    pub fn open(&self, path: &Path) -> Result<()> {
        if !path.exists() {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("not found: {}", path.display()),
            ));
        }
        let folder = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        let program = self.find()?;
        Self::start(&program, &self.arguments(&program, path)?, folder)
    }

    pub fn compare(&self, folder: &Path, pair: &Pair) -> Result<()> {
        let (left, right) = (pair.left.display().to_string(), pair.right.display().to_string());
        let value = |name: &str| match name {
            "left" => Some(left.clone()),
            "right" => Some(right.clone()),
            _ => None,
        };
        let program = self.find()?;
        let args = self.args.iter().map(|arg| fill(arg, &value));
        Self::start(&program, &args.collect::<Result<Vec<_>>>()?, folder)
    }
}

fn is_windows_terminal(program: &Path) -> bool {
    let name = program
        .file_stem()
        .map(|name| name.to_string_lossy().to_lowercase());
    name.is_some_and(|name| ["wt", "wtd", "windowsterminal"].contains(&name.as_str()))
}

/// Shells on Windows have no window of their own and need one.
fn wants_console(program: &Path) -> bool {
    let name = program
        .file_stem()
        .map(|name| name.to_string_lossy().to_lowercase());
    cfg!(windows) && name.is_some_and(|name| ["pwsh", "powershell", "cmd"].contains(&name.as_str()))
}

/// Two versions of a file on disk. Copies disappear with this value, so it has to live as long as they are shown.
#[derive(Debug)]
pub struct Pair {
    pub left: PathBuf,
    /// The file of the worktree itself where that is the newer side, so that it can be edited.
    pub right: PathBuf,
    _copies: TempDir,
}

impl Repository {
    /// Writes both sides of a change to disk for another program. A side without the file is empty.
    pub fn diff_pair(
        &self,
        source: &DiffSource,
        path: &str,
        old_path: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Pair> {
        // A commit can hold any name, also one that leads elsewhere on this system
        check_path(path)?;
        old_path.map_or(Ok(()), check_path)?;
        let copies = tempfile::Builder::new().prefix("gitxium-diff-").tempdir()?;
        let (old, new) = self.content_sides(source)?;
        let left = match old {
            Some(old) => self.side(&old, old_path.unwrap_or(path), &copies.path().join("old"), cancel)?,
            None => empty(&copies.path().join("old"), path)?,
        };
        let right = self.side(&new, path, &copies.path().join("new"), cancel)?;
        Ok(Pair {
            left,
            right,
            _copies: copies,
        })
    }

    fn side(&self, source: &ContentSource, path: &str, folder: &Path, cancel: &Cancel) -> Result<PathBuf> {
        let object = match source {
            ContentSource::Worktree => {
                let file = self.root().join(path);
                // A link would lead the other program out of the repository
                let is_file = file.symlink_metadata().is_ok_and(|data| data.is_file());
                return if is_file { Ok(file) } else { empty(folder, path) };
            }
            ContentSource::Index => format!(":{path}"),
            ContentSource::Commit { id } => format!("{id}:{path}"),
        };
        let kind = self.git().args(["cat-file", "-t", &object]).output()?;
        if kind.code != 0 || kind.line() != "blob" {
            return empty(folder, path);
        }
        let target = empty(folder, path)?;
        let mut file = std::fs::File::create(&target)?;
        // With the line endings and filters of a checkout, or every line would differ from the file on disk
        self.git()
            .args(["cat-file", "--filters", &object])
            .cancel(cancel)
            .copy_to(&mut file)?;
        Ok(target)
    }
}

/// An empty file with the name of the original, which tells programs its type.
fn empty(folder: &Path, path: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    // Windows also separates folders with `\`, and names drives and hidden streams with `:`
    let name = path.rsplit('/').next().unwrap_or(path).replace(['\\', ':'], "_");
    let target = folder.join(name);
    std::fs::write(&target, b"")?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn placeholders_are_filled_and_mistakes_reported() {
        let value = |name: &str| (name == "path").then(|| "/a {b} $(c)".to_owned());
        assert_eq!(fill("--dir={path}", &value).unwrap(), "--dir=/a {b} $(c)");
        assert_eq!(fill("{{path}}", &value).unwrap(), "{path}");
        for wrong in ["{file}", "{path", "path}", "{"] {
            assert_eq!(
                fill(wrong, &value).unwrap_err().code,
                ErrorCode::InvalidArgument,
                "{wrong}"
            );
        }
    }

    #[test]
    fn every_known_program_uses_only_its_placeholders() {
        for kind in [ToolKind::Terminal, ToolKind::Editor, ToolKind::Diff] {
            for (name, program, args) in mac_applications(kind).iter().chain(programs(kind)) {
                let tool = Tool {
                    name: (*name).into(),
                    program: (*program).into(),
                    args: args.iter().map(|arg| (*arg).into()).collect(),
                };
                tool.check(kind).unwrap_or_else(|error| panic!("{name}: {error}"));
            }
            for tool in discover(kind) {
                assert!(Path::new(&tool.program).is_absolute(), "{tool:?}");
            }
        }
        assert!(Tool::default().check(ToolKind::Editor).is_err());
    }

    /// A program that writes down the arguments it got.
    #[cfg(unix)]
    fn recorder(folder: &Path) -> (Tool, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let (script, out) = (folder.join("record"), folder.join("args"));
        let text = format!(
            "#!/bin/sh\n{{ pwd -P; for a in \"$@\"; do printf '[%s]\\n' \"$a\"; done; }} > '{0}.new'\nmv '{0}.new' '{0}'\n",
            out.display()
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool = Tool {
            name: "Recorder".into(),
            program: script.display().to_string(),
            args: vec!["--at".into(), "{path}".into()],
        };
        (tool, out)
    }

    #[cfg(unix)]
    fn wait_for(path: &Path) -> String {
        for _ in 0..500 {
            if let Ok(text) = std::fs::read_to_string(path) {
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{} did not appear", path.display());
    }

    #[cfg(unix)]
    #[test]
    fn a_path_stays_one_argument_whatever_it_is_called() {
        let folder = tempfile::tempdir().unwrap();
        let (tool, out) = recorder(folder.path());
        let odd = folder.path().join("a b; touch hacked $(id)");
        std::fs::create_dir(&odd).unwrap();
        tool.open(&odd).unwrap();
        let text = wait_for(&out);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(Path::new(lines[0]), odd.canonicalize().unwrap());
        assert_eq!(lines[1..], ["[--at]".to_owned(), format!("[{}]", odd.display())]);
        assert_eq!(
            tool.open(&folder.path().join("gone")).unwrap_err().code,
            ErrorCode::NotFound
        );
        let missing = Tool {
            program: "no-such-program-anywhere".into(),
            ..tool
        };
        assert_eq!(missing.open(&odd).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn windows_terminal_never_gets_a_name_it_would_split() {
        let tool = |args: &[&str]| Tool {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            ..Tool::default()
        };
        let folder = Path::new("/work/x;calc");
        let built = |args: &[&str], program: &str| tool(args).arguments(Path::new(program), folder).unwrap();
        for program in [
            "/bin/wt.exe",
            "/bin/WT.EXE",
            "/bin/wt",
            "/bin/wtd.exe",
            "/bin/WindowsTerminal.exe",
        ] {
            assert_eq!(built(&["-d", "{path}"], program), ["-d", "."], "{program}");
        }
        // Also in the way a user may have written it
        assert_eq!(
            built(&["nt", "--startingDirectory={path}"], "/bin/wt.exe"),
            ["nt", "--startingDirectory=."]
        );
        assert_eq!(built(&["-d", "{path}"], "/bin/other"), ["-d", "/work/x;calc"]);
        assert!(
            tool(&["{file}"])
                .arguments(Path::new("/bin/wt.exe"), folder)
                .is_err()
        );
    }

    #[test]
    fn both_sides_of_a_change_are_written_out() {
        let repo = TestRepo::new();
        repo.commit("dir/a.txt", "one\n", "First");
        repo.write("dir/a.txt", "two\n");
        repo.git(&["add", "-A"]);
        repo.write("dir/a.txt", "three\n");
        repo.write("new.txt", "new\n");
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        let pair = |source: &DiffSource, path: &str| {
            repo.repo.diff_pair(source, path, None, &Cancel::new()).unwrap()
        };
        let unstaged = pair(&DiffSource::Unstaged, "dir/a.txt");
        assert_eq!(
            (read(&unstaged.left).as_str(), read(&unstaged.right).as_str()),
            ("two\n", "three\n")
        );
        // Edits in the other program have to reach the real file
        assert_eq!(unstaged.right, repo.path().join("dir/a.txt"));
        assert_eq!(unstaged.left.file_name().unwrap(), "a.txt");
        let staged = pair(&DiffSource::Staged, "dir/a.txt");
        assert_eq!(
            (read(&staged.left).as_str(), read(&staged.right).as_str()),
            ("one\n", "two\n")
        );
        let added = pair(&DiffSource::Worktree, "new.txt");
        assert_eq!(
            (read(&added.left).as_str(), read(&added.right).as_str()),
            ("", "new\n")
        );
        let id = repo.git(&["rev-parse", "HEAD"]);
        let first = pair(&DiffSource::Commit { id }, "dir/a.txt");
        assert_eq!(
            (read(&first.left).as_str(), read(&first.right).as_str()),
            ("", "one\n")
        );
        let left = first.left.clone();
        drop(first);
        assert!(!left.exists());
    }

    #[test]
    fn copies_never_leave_their_folder() {
        let folder = tempfile::tempdir().unwrap();
        for (path, name) in [
            (r"doc\..\..\evil.bat", "doc_.._.._evil.bat"),
            ("a/C:evil.bat", "C_evil.bat"),
            (r"a/\\host\share", "__host_share"),
        ] {
            assert_eq!(empty(folder.path(), path).unwrap(), folder.path().join(name));
        }
        let repo = TestRepo::new();
        repo.commit("a.txt", "a", "First");
        let compare = |path: &str, old: Option<&str>| {
            repo.repo
                .diff_pair(&DiffSource::Unstaged, path, old, &Cancel::new())
        };
        for wrong in ["../evil", "/evil", "", ".git/config"] {
            for result in [compare(wrong, None), compare("a.txt", Some(wrong))] {
                assert_eq!(result.unwrap_err().code, ErrorCode::InvalidArgument, "{wrong}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_name_from_another_system_stays_readable() {
        let repo = TestRepo::new();
        repo.commit(r"doc\..\..\evil.bat", "text", "Odd");
        let id = repo.git(&["rev-parse", "HEAD"]);
        let pair = repo
            .repo
            .diff_pair(
                &DiffSource::Commit { id },
                r"doc\..\..\evil.bat",
                None,
                &Cancel::new(),
            )
            .unwrap();
        assert_eq!(std::fs::read_to_string(&pair.right).unwrap(), "text");
        assert_eq!(pair.right.file_name().unwrap(), "doc_.._.._evil.bat");
    }

    #[test]
    fn copies_have_the_line_endings_of_the_worktree() {
        let repo = TestRepo::new();
        repo.commit(".gitattributes", "*.txt text eol=crlf\n", "Attributes");
        repo.commit("a.txt", "one\r\n", "File");
        repo.write("a.txt", "two\r\n");
        let pair = repo
            .repo
            .diff_pair(&DiffSource::Unstaged, "a.txt", None, &Cancel::new())
            .unwrap();
        assert_eq!(std::fs::read(&pair.left).unwrap(), b"one\r\n");
    }
}
