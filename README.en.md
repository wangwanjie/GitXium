<p align="center">
  <img src="assets/icon/png/128.png" width="96" height="96" alt="GitXium icon">
</p>

<h1 align="center">GitXium</h1>

<p align="center"><b>The Git client with undo</b></p>

<p align="center">Bad merge, tangled rebase, one reset too far: click undo and you are back where you were.<br>Free and open source, no account needed, for macOS, Windows and Linux, for people and AI agents.</p>

<p align="center">
  <a href="https://gitxium.vanjay.cn/en/"><b>Website</b></a> ·
  <a href="https://github.com/wangwanjie/GitXium/releases/latest"><b>Download</b></a> ·
  <a href="#performance">Performance</a> ·
  <a href="docs/AGENT.md">Agent guide</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="#support">Support</a> ·
  <a href="README.md">简体中文</a>
</p>

<p align="center">
  <a href="https://github.com/wangwanjie/GitXium/releases/latest"><img src="https://img.shields.io/github/v/release/wangwanjie/GitXium?label=release" alt="Latest release"></a>
  <a href="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml"><img src="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="Apache-2.0 license"></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey" alt="Runs on macOS, Windows and Linux">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/en/history-0-dark.webp">
    <img src="website/assets/shots/en/history-0-light.webp" alt="GitXium history: branches and tags on the left, the commit graph in the middle, commit details on the right">
  </picture>
</p>

## Undo in action

An agent has just made a commit, and a tag was added after it. Undo the tag, then the commit: the file it added is still there. Redo, and the commit is back.

<p align="center">
  <img src="website/assets/shots/en/undo.webp" alt="Animation: undo a new tag, undo the agent's commit, then redo it. Each undo first lists what will happen">
</p>

You can click through this yourself on the [website](https://gitxium.vanjay.cn/en/) before downloading anything.

## Why GitXium

| You may have been here | What GitXium does |
| --- | --- |
| You commit to the wrong branch, a key gets into a commit or merged code is missing, and you search the web for commands | "Something went wrong?" lists the ways out by what happened and shows the result first |
| Every week you go through each repository to write your report | "Work recap" collects your commits from all repositories, ready to copy |
| A rebase went wrong and you are digging through the reflog | Takes a snapshot before every change to the repository. Undo it from the list of operations, uncommitted files included |
| An AI agent changed a lot and you are not sure what to keep | Lists its commits, files and steps. Take a few commits, one file or just some lines |
| A colleague does not know Git, and staging and rebasing are hard to teach | Simple mode has "Save version", sync and a timeline. You open the same repository in professional mode |
| Your client crawls in a large repository | Shows history while it is still loading. The first batch from 100,000 commits is read in about 20 ms ([how it was measured](#performance)) |
| Leaving SourceTree means new shortcuts and an empty repository list | Imports your SourceTree bookmarks and folders, and offers SourceTree or JetBrains shortcuts |
| Your client and your terminal disagree | Runs the git installed on your system, so hooks, credentials, signing and LFS keep working |

GitXium is written in Rust with [GPUI](https://www.gpui.rs). The interface is drawn by the GPU, not by a web page in a wrapper. Every feature is free, and the source is open under Apache-2.0.

## Features

### Undo the last step, or go back further

Commits, merges, rebases, cherry-picks, resets, discarded changes, deleted local branches and stashes can all be undone and redone. What you do in the app, with the `gitxium` command line or through an agent goes into one list that says who did it.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/en/journal-dark.webp">
    <img src="website/assets/shots/en/journal-light.webp" alt="Operations: each one says whether the command line or an agent did it, and can be rolled back">
  </picture>
</p>

Undo has limits. Once something is pushed, only your local side can be restored, so GitXium lists what it will send and asks first. Files ignored by `.gitignore` and uncommitted changes in other worktrees are not in the snapshot. Plain `git` commands you run in a terminal do not go through GitXium and take no snapshot.

### Check what an agent did

When an agent finishes a task, the handover page shows its summary, commits, changed files and what it left undone. If it says the tests passed, GitXium marks that as not verified, because GitXium did not run them. You decide how much to accept, or send it back with a note.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/en/handover-dark.webp">
    <img src="website/assets/shots/en/handover-light.webp" width="760" alt="Task handover: the agent's summary is marked as not verified, with commits and files to pick from">
  </picture>
</p>

### Resolve conflicts while seeing the result

The two sides are left and right, and the merged result is in the middle. For each conflict pick one side, keep both, or edit the result directly. You can also work in a merge window of its own, or make GitXium your `git mergetool`. Before a merge or rebase, GitXium lists the files expected to conflict (this needs git 2.38 for merges and 2.40 for rebases).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/en/merge-0-dark.webp">
    <img src="website/assets/shots/en/merge-0-light.webp" width="680" alt="Three-pane merge: current branch on the left, incoming branch on the right, result in the middle">
  </picture>
</p>

### Simple and professional modes

Simple mode has a list of changes and a "Save version" button. Professional mode has the staging area, the commit graph and rebasing. Both open the same repository, and you can switch at any time.

| Simple | Professional |
| --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/en/simple-dark.webp"><img src="website/assets/shots/en/simple-light.webp" alt="Simple mode: tick files and save a version"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/en/professional-dark.webp"><img src="website/assets/shots/en/professional-light.webp" alt="Professional mode: staged and unstaged files with the diff on the right"></picture> |

### 16 themes

Seven light and nine dark. Pick one of each and GitXium follows the system between them. You can also change the interface and code fonts, or write a theme file of your own that applies as soon as you save it.

<p align="center">
  <img src="website/assets/shots/en/themes.webp" alt="The same repository in 16 themes: Daylight, Midnight, Paper, Aurora, Blossom, Ember, Matcha, Graphite, Sea Salt, Abyss, Pine, Neon, Solarized Light, Solarized Dark, High Contrast Light and High Contrast Dark">
</p>

### Everything else

| Area | What you get |
| --- | --- |
| History | Commit graph; search by author, date, path or content; file history, line history and blame; compare any two points |
| Committing | Stage by file, block or line; amend; GPG and SSH signing; checks for likely secrets and large files before you commit |
| Rewriting history | Reorder, squash, split, reword and drop commits, with a preview of the result |
| Branches and sync | Merge, rebase, cherry-pick, revert, stash, tags, worktrees, submodules, Git LFS, Git Flow, sparse checkout |
| Diffs | Side by side or unified, syntax highlighting, image comparison, hex view, editing inside the diff, line notes |
| Pull requests and issues | GitHub, GitLab, Gitee and Gitea / Forgejo, including self-hosted servers |
| Web pages | Open commits, branches and files in the browser; also for JiHu GitLab, Bitbucket, Azure DevOps, GitCode, CNB, Codeup, CODING, Tencent Code, Gogs, Gerrit, SourceHut and AWS CodeCommit. Self-hosted servers are recognized |
| Recovery and debugging | Find commits that are no longer on any branch; bisect to the commit that broke something |
| Working faster | Command palette, customizable shortcuts, built-in terminal with split panes, tabs and multiple windows, pulling many branches at once, custom actions |
| Comparing and merging files | Any two files or folders; works as your `git mergetool` and `git difftool` |
| Getting started | A tour on first launch where every step can be tried; import from SourceTree |
| AI help (off by default) | Writes commit messages; explains changes, commits, conflicts and errors. Works with Claude Code, Codex, the Anthropic API or any OpenAI-compatible endpoint |
| Appearance and language | 16 themes; English, Simplified Chinese, Traditional Chinese and Japanese |

## Performance

These numbers are for the reading engine on an Apple M2 Max with 32 GB, measured while the machine was also doing other work. They **include** starting git (search and graph layout are in-memory work only) and **exclude** drawing the interface.

| Operation | Target | 100,000 commits | 1.5 million commits |
| --- | --- | --- | --- |
| Read the first 200 commits | < 300 ms | **20 ms** | 26 ms |
| Search commits (English phrase) | < 50 ms | **0.34 ms** | 4.5 ms |
| Lay out the commit graph | < 200 ms | **15 ms** | 232 ms |
| Read the whole history | none set | 326 ms | 8.9 s |

Opening a 50,000-line diff takes **49 ms** (target: under 300 ms). The targets apply to 100,000 commits and 50,000-line diffs only.

Version 0.2.1 changed how history is stored. In a real repository with 227,000 commits and 17,000 refs:

| Memory use | 0.2.0 | 0.2.1 |
| --- | --- | --- |
| Professional mode, after loading | 520 MB | **215 MB** |
| Professional mode, peak | 913 MB | **302 MB** |
| Simple mode, after loading | 588 MB | **182 MB** |

Version 0.3.0 removed pauses in large repositories. In the same repository, the longest time the UI thread was busy:

| Action | Before | After |
| --- | --- | --- |
| Switch the history to the current branch | 4401 ms | **9 ms** |
| Delete a branch | 248 ms | **11 ms** |
| Undo the deletion | 253 ms | **6 ms** |

What still needs work: the first cold start can take more than 1 second, against a target of 500 ms. With around 1.5 million commits, history after the first batch takes several seconds. Diffs of more than 10,000 lines have no syntax highlighting.

The [performance report](docs/PERFORMANCE.md) (in Chinese) has all the data, the test setup and the known bottlenecks. To measure it on your own machine:

```bash
cargo bench -p gitxium-core --bench read
```

## Install

You need **git 2.30 or newer**. Download GitXium from the [website](https://gitxium.vanjay.cn/en/#download) or from [Releases](https://github.com/wangwanjie/GitXium/releases/latest):

| System | File | Notes |
| --- | --- | --- |
| macOS 12+ (Apple silicon / Intel) | `GitXium_<version>_macos_arm64.dmg` / `_x86_64.dmg` | Signed and notarized; drag into Applications |
| Windows 10 1809+ x64 | `..._windows_x64_setup.exe` or `..._portable.zip` | The installer can add `gitxium` to PATH; in the zip the command line is in `cli\` |
| Linux x64 | `..._linux_x64.deb` or `..._x86_64.AppImage` | Needs a working Vulkan driver; the deb installs `gitxium` and `gitxium-app` |

- **The Windows installer is not code-signed yet**, so SmartScreen shows a warning. You can check downloads against `SHA256SUMS.txt` on the release page.
- The Linux and Intel Mac versions have not been fully tried on real machines, and the minimum system versions have not all been tested. If something breaks, [tell us](https://github.com/wangwanjie/GitXium/issues).

**Updates**: by default GitXium asks GitHub for a new version every 6 hours, downloads it in the background and installs it with a restart once you agree. Updates must pass a signature check. Change this to notifications only, or turn it off, under Settings → General. Version 0.1.0 cannot update itself, so download the new version by hand once.

**Command line**: on macOS, create a link to use `gitxium` in your terminal:

```bash
sudo ln -s /Applications/GitXium.app/Contents/Helpers/gitxium /usr/local/bin/gitxium
```

## Connecting AI agents

Put `gitxium` on your PATH, then run one of these in your project folder:

```bash
claude mcp add gitxium -- gitxium mcp
```

```bash
codex mcp add gitxium -- gitxium mcp
```

For Cursor and other tools, see the [agent guide](docs/AGENT.md) (in Chinese). Once connected:

- Every change an agent makes through GitXium takes a snapshot first and is marked as the agent's in the list of operations.
- Commits are checked for likely secrets and stopped if any are found. The agent has no option to skip this.
- Pushing, deleting remote branches and similar operations need a preview and a confirmation. With `--strict`, a person has to approve them.
- You can limit an agent to reading (`--policy read-only`) or to local changes (`--policy local-writes`), or protect a branch (`--protect-branch main`).

These limits only cover GitXium's own tools. They cannot stop an agent from running `git` in a terminal; restrict terminal access in the agent's client for that.

Without MCP, the command line offers stable JSON, dry runs and undo as well:

```bash
gitxium --json status
```

```bash
gitxium --dry-run merge feature
```

```bash
gitxium undo
```

## Privacy and security

- Access tokens and AI keys are kept in the system keychain.
- AI features are off by default. Before explaining something, GitXium lists what it would send and waits for your confirmation.
- Crash reports stay on your computer and contain no file contents or login details.

Please report security problems as described in the [security policy](SECURITY.md).

## Questions

**Does it change my repository format?** No. It stays an ordinary Git repository, and you can go back to the terminal or another client at any time. Snapshots live under `refs/gitxium/` and in a `gitxium/` folder inside the git directory. They take some space, which you can review and clean up in the app.

**How does it compare with other clients?** This table follows each project's own website or repository as of December 2026.

| | Systems | Source and price |
| --- | --- | --- |
| GitXium | macOS, Windows, Linux | Apache-2.0, everything is free |
| [GitHub Desktop](https://github.com/desktop/desktop) | macOS, Windows; Linux is not officially supported | MIT, free |
| [Sourcetree](https://www.sourcetreeapp.com/) | macOS, Windows | Free |
| [GitKraken](https://www.gitkraken.com/pricing) | macOS, Windows, Linux | The free plan does not cover privately hosted remotes |
| [GitButler](https://github.com/gitbutlerapp/gitbutler) | macOS, Windows, Linux | Fair Source, becomes MIT after two years |

Try GitXium if you want to see what an operation will do before it runs, take the whole thing back afterwards, or review what an AI agent committed. GitButler has an undo timeline as well, and is the better fit for working on several virtual branches at once. If you only use GitHub and want the simplest interface, GitHub Desktop is enough.

**Is it ready for daily work?** GitXium is still at 0.x and changes quickly. Read the known issues in the [changelog](CHANGELOG.md) (in Chinese) first. If you need a client proven by years of use, an established one is a better fit.

**Will it cost money later?** Every feature is free today, and the code is open under Apache-2.0, so you can build and modify it yourself.

## Build from source

You need [rustup](https://rustup.rs) (the toolchain is pinned by `rust-toolchain.toml`) and git.

- macOS: Xcode command line tools.
- Windows: Visual Studio Build Tools with the Windows SDK.
- Linux: the packages in [packaging/linux/build-deps.txt](packaging/linux/build-deps.txt) (Debian / Ubuntu names).

Run it:

```bash
cargo run -p gitxium-app
```

Make a release build:

```bash
cargo build --release -p gitxium-app -p gitxium-cli
```

Packaging scripts: `scripts/build_dmg.sh` (macOS), `scripts/package_windows.sh` (Git Bash, needs Inno Setup 6 and 7-Zip), `scripts/package_linux.sh`.

## Contributing

[Issues](https://github.com/wangwanjie/GitXium/issues) and pull requests are welcome in English or Chinese. Please read the [contribution guide](CONTRIBUTING.md) first. The documents below are in Chinese.

| Document | Contents |
| --- | --- |
| [Product plan](docs/PLAN.md) | Goals, scope and targets |
| [Architecture](docs/ARCHITECTURE.md) | How the code is layered, and how snapshots and undo work |
| [Performance report](docs/PERFORMANCE.md) | Data, methods and known bottlenecks |
| [Agent guide](docs/AGENT.md) | MCP tools, command line and permissions |

## Support

Everything in GitXium is free. If it helped you, you can buy the author a coffee. A star, a bug report or telling a friend helps as well.

| WeChat Pay | USDT · TRC20 (Tron) | USDT · ERC20 or Arbitrum One |
| :---: | :---: | :---: |
| <img src="website/assets/donate/wechat.png" width="180" alt="WeChat Pay code"> | <img src="website/assets/donate/usdt-trc20.png" width="180" alt="USDT address code, TRC20 network"> | <img src="website/assets/donate/usdt-evm.png" width="180" alt="USDT address code, ERC20 or Arbitrum One network"> |

TRC20 address:

```text
TQMuNoHmcUAZb8swHenWuZBVrSznahen2f
```

ERC20 or Arbitrum One address:

```text
0x17b699795b2dfacbe10b76d77d9bf50340cc54be
```

Check the network and the address before you send. Transfers on the wrong network cannot be recovered.

## License

[Apache-2.0](LICENSE)
