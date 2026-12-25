<p align="center">
  <img src="assets/icon/png/128.png" width="96" height="96" alt="GitXium icon">
</p>

<h1 align="center">GitXium</h1>

<p align="center">An open source, cross platform Git client written in Rust and GPUI, for Git newcomers, professional developers and AI agents.</p>

<p align="center">
  <a href="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml"><img src="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="README.md">简体中文</a>
</p>

> **0.1.0 is out**, download it from [Releases](https://github.com/wangwanjie/GitXium/releases/latest). It is the first version; features and known issues are in [CHANGELOG.md](CHANGELOG.md) (in Chinese).

## What it is for

A Git client does three things: show where you are, let you change things with confidence, and sync with other people (or agents). GitXium addresses four problems of traditional clients: they are slow, mistakes are scary, you must know Git to use them, and agents can only scrape text.

## Highlights

- **Everything can be undone**: a snapshot is recorded before the repository changes. For operations that reach a remote, such as push, only the local side can be restored, and the app says so.
- **Simple and pro modes**: simple mode speaks of "save a version, sync, timeline, go back here"; pro mode offers the history graph, line level staging, rebase and conflict resolution.
- **Agents are first class**: the `gitxium` command line and MCP server share one engine, return stable JSON and preview dangerous operations first.
- **Same behaviour as your terminal**: only the system git is used, so hooks, credentials, signing and LFS keep working.
- **Native UI**: GPU rendered without a WebView, with four languages and several themes.

Performance targets are in [docs/PLAN.md](docs/PLAN.md) (in Chinese); `scripts/bench.sh` measures them.

## Screenshots

| History | Changes | Simple mode |
| --- | --- | --- |
| ![History](docs/screenshots/professional-history-dark.png) | ![Changes](docs/screenshots/professional-changes-light.png) | ![Simple mode](docs/screenshots/simple-changes-light.png) |

## Install

**git 2.30 or newer** is required. Download from [Releases](https://github.com/wangwanjie/GitXium/releases):

| System | File | Notes |
| --- | --- | --- |
| macOS 12+ (Apple silicon / Intel) | `GitXium_<version>_macos_arm64.dmg` / `_x86_64.dmg` | Drag into Applications; the CLI is `GitXium.app/Contents/Helpers/gitxium` |
| Windows 10 1809+ x64 | `..._windows_x64_setup.exe` or `..._portable.zip` | The installer can add `gitxium` to PATH; in the zip the CLI is in `cli\` |
| Linux x64 | `..._linux_x64.deb` or `.AppImage` | Needs a working Vulkan driver; the deb installs `gitxium` and `gitxium-app` |

Later versions update from within the app: by default GitXium asks GitHub for a new version every 6 hours, downloads it in the background and installs it with a restart once you agree. Change this to notifications only or turn it off under Settings → General, or use "Check for Updates" in the menu. 0.1.0 does not have this yet.

Verify downloads against `SHA256SUMS.txt`. The minimum system versions have not been tested on every old system.

To use the CLI on macOS, link it into your PATH:

```bash
ln -s /Applications/GitXium.app/Contents/Helpers/gitxium /usr/local/bin/gitxium
```

**Unsigned packages**: the Windows installer is not code signed yet, so SmartScreen warns about it. macOS files with `-unsigned` in the name are CI test builds that are not notarized and Gatekeeper blocks them; download the notarized file without a suffix.

## Connecting AI agents

Use MCP or the command line, see [docs/AGENT.md](docs/AGENT.md).

## Build from source

You need [rustup](https://rustup.rs) (the toolchain is pinned by `rust-toolchain.toml`) and git.

- macOS: Xcode command line tools.
- Windows: Visual Studio Build Tools with the Windows SDK.
- Linux: the packages in [packaging/linux/build-deps.txt](packaging/linux/build-deps.txt) (Debian / Ubuntu names).

```bash
cargo run -p gitxium-app
```

```bash
cargo build --release -p gitxium-app -p gitxium-cli
```

Packaging scripts: `scripts/build_dmg.sh` (macOS), `scripts/package_windows.sh` (Git Bash, needs Inno Setup 6 and 7-Zip), `scripts/package_linux.sh`.

## Compared with other clients

| | GitXium | SourceTree |
| --- | --- | --- |
| Source code | Open (Apache-2.0) | Closed |
| Price | Free | Free |
| Platforms | macOS, Windows, Linux | macOS, Windows |
| Maturity | First version, 0.1 | Established product |

Only verifiable facts are listed. If you need a dependable client today, pick an established one.

## Contributing

See the [contribution guide](CONTRIBUTING.md), [security policy](SECURITY.md) and [architecture](docs/ARCHITECTURE.md) (in Chinese). Issues and pull requests in English are welcome.

License: [Apache-2.0](LICENSE)
