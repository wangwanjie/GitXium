<p align="center">
  <img src="assets/icon/png/128.png" width="96" height="96" alt="GitXium 图标">
</p>

<h1 align="center">GitXium</h1>

<p align="center"><b>能撤销的 Git 客户端</b></p>

<p align="center">合并错了、变基乱了、reset 过头了，点一下撤销就回到原来的样子。<br>开源免费，不用注册，支持 macOS、Windows 和 Linux，人和 AI Agent 都能用。</p>

<p align="center">
  <a href="https://gitxium.vanjay.cn/"><b>官网</b></a> ·
  <a href="https://github.com/wangwanjie/GitXium/releases/latest"><b>下载</b></a> ·
  <a href="#性能">性能报告</a> ·
  <a href="docs/AGENT.md">Agent 接入</a> ·
  <a href="CHANGELOG.md">更新日志</a> ·
  <a href="#赞助">赞助</a> ·
  <a href="README.en.md">English</a>
</p>

<p align="center">
  <a href="https://github.com/wangwanjie/GitXium/releases/latest"><img src="https://img.shields.io/github/v/release/wangwanjie/GitXium?label=release" alt="最新版本"></a>
  <a href="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml"><img src="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI 状态"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="Apache-2.0 许可证"></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey" alt="支持 macOS、Windows、Linux">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/zh/history-0-dark.webp">
    <img src="website/assets/shots/zh/history-0-light.webp" alt="GitXium 历史页：左侧是分支和标签，中间是分支图，右侧是提交详情">
  </picture>
</p>

## 看一次撤销

Agent 刚提交了一次，又打了个标签。撤掉标签，再撤掉提交，它改的文件还在；点重做，提交又回来。

<p align="center">
  <img src="website/assets/shots/zh/undo.webp" alt="动图：先撤销新建标签，再撤销 Agent 的提交，最后重做。每次撤销前都列出会发生什么">
</p>

在[官网](https://gitxium.vanjay.cn/)可以自己点着试，不用先下载。

## 为什么用 GitXium

| 你可能遇到过 | GitXium 怎么做 |
| --- | --- |
| 提交错了分支、密钥进了提交、合并后代码不见了，得上网查命令 | 点「遇到麻烦？」，按发生了什么找到办法，执行前先看结果 |
| 每周写周报要逐个仓库翻提交 | 「工作回顾」汇总各仓库里自己的提交，一键复制 |
| 变基到一半乱了，只能翻 reflog 找回来 | 每次改动仓库前自动存快照，在操作记录里点撤销即可，没提交的文件也一起恢复 |
| AI Agent 改了一堆东西，不知道哪些能要 | 列出它的提交、文件和步骤，可以只收几个提交、一个文件或几行 |
| 同事不懂 Git，教不会暂存区和变基 | 切到简洁模式，只有「保存版本」「同步」「时间线」；你照样用专业模式打开同一个仓库 |
| 仓库一大，客户端就卡 | 历史边读边显示，10 万次提交的仓库读出首批历史约 20 毫秒（[测试方法](#性能)） |
| 从 SourceTree 换过来，快捷键和仓库列表都要重来 | 导入 SourceTree 的书签和分组，快捷键可选 SourceTree 或 JetBrains 的习惯 |
| 客户端和终端的结果不一样 | 直接调用你系统里的 git，钩子、凭据、签名和 LFS 照常生效 |

GitXium 用 Rust 和 [GPUI](https://www.gpui.rs) 编写，界面由 GPU 绘制，不是网页套壳。全部功能免费，源码以 Apache-2.0 许可开放。

## 主要功能

### 撤销最近一步，或者回到更早

提交、合并、变基、拣选、重置、丢弃改动、删除本地分支和储藏，都能撤销，也能重做。界面、`gitxium` 命令行和 Agent 的操作记在同一份记录里，每条都写明是谁做的。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/zh/journal-dark.webp">
    <img src="website/assets/shots/zh/journal-light.webp" alt="操作记录：每条都注明来自命令行还是 Agent，并能整体回到那一步之前">
  </picture>
</p>

有两种情况撤销不了：已经推送到远端的内容只能恢复本地部分，所以推送前会列出要发送的提交等你确认；被 `.gitignore` 忽略的文件和其他工作树里未提交的改动不在快照内。在终端里直接运行的 `git` 命令也不会经过 GitXium 存快照。

### 检查 Agent 做了什么

Agent 做完任务后，「任务交接」会列出它的说明、提交、改过的文件和没做完的事。它说测试通过了，但 GitXium 没有替你跑过，就会标明「没有核实」。收下多少由你决定，也可以留言要求修改。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/zh/handover-dark.webp">
    <img src="website/assets/shots/zh/handover-light.webp" width="760" alt="任务交接：Agent 的说明标着没有核实，下面是可以勾选的提交和文件">
  </picture>
</p>

### 看着结果解决冲突

两边的内容放在左右，中间是合并后的结果。每处冲突可以选一边、两边都要，或者直接在中间改；也可以在单独的合并窗口里处理，或把 GitXium 设为 `git mergetool`。合并和变基之前会先列出预计冲突的文件（合并需要 git 2.38，变基需要 2.40）。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/zh/merge-0-dark.webp">
    <img src="website/assets/shots/zh/merge-0-light.webp" width="680" alt="三栏合并：左边是当前分支，右边是合入的分支，中间是合成结果">
  </picture>
</p>

### 简洁模式和专业模式

简洁模式只有改动列表和「保存版本」，专业模式有暂存区、分支图和变基。两种模式打开的是同一个仓库，随时能换。

| 简洁模式 | 专业模式 |
| --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/zh/simple-dark.webp"><img src="website/assets/shots/zh/simple-light.webp" alt="简洁模式：勾选文件后保存版本"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="website/assets/shots/zh/professional-dark.webp"><img src="website/assets/shots/zh/professional-light.webp" alt="专业模式：已暂存与未暂存的文件，右侧是差异"></picture> |

### 16 套主题

浅色 7 套、深色 9 套，可以分别指定白天和夜里用哪一套，跟随系统切换。界面字体和代码字体也能换，还能写自己的主题文件，保存后立即生效。

<p align="center">
  <img src="website/assets/shots/zh/themes.webp" alt="同一个仓库的 16 套主题：晴空、墨夜、宣纸、极光、樱粉、余烬、抹茶、石墨、海盐、深海、松林、霓虹、Solarized 浅色、Solarized 深色、高对比浅色、高对比深色">
</p>

### 功能清单

| 类别 | 内容 |
| --- | --- |
| 历史 | 分支图、按作者 / 日期 / 路径 / 内容搜索、文件历史、行历史、逐行追溯（blame）、任意两处比较 |
| 提交 | 按文件、块、行暂存；修订；GPG / SSH 签名；提交前检查疑似密钥和大文件 |
| 整理历史 | 排序、合并、拆分、改说明、移除提交，执行前预览结果 |
| 分支与同步 | 合并、变基、拣选、还原、储藏、标签、工作树、子模块、Git LFS、Git Flow、稀疏检出 |
| 差异 | 并排或合并显示、语法高亮、图片对比、十六进制、在差异里直接编辑、行批注 |
| 合并请求与议题 | GitHub、GitLab、Gitee、Gitea / Forgejo，支持自托管地址 |
| 打开网页 | 提交、分支、文件直达网页；另支持极狐 GitLab、Bitbucket、Azure DevOps、GitCode、CNB、Codeup、CODING、腾讯工蜂、Gogs、Gerrit、SourceHut、AWS CodeCommit，自托管服务器自动识别 |
| 找回与排查 | 找回不在任何分支上的提交、二分定位出错的提交 |
| 效率 | 命令面板、可改键的快捷键、可分屏的内置终端、多标签与多窗口、批量拉取分支、自定义操作 |
| 对比与合并文件 | 任意两个文件或文件夹；可作为 `git mergetool` 和 `git difftool` |
| 上手 | 第一次启动有使用向导，每一步都能直接试；可从 SourceTree 导入 |
| AI 辅助（默认关闭） | 写提交说明，解释改动、提交、冲突和错误；可用 Claude Code、Codex、Anthropic API 或兼容 OpenAI 的接口 |
| 外观与语言 | 16 套主题；简体中文、繁体中文、英文、日文 |

## 性能

以下是读取内核在 Apple M2 Max（32 GB）上的实测值，测量时机器还有其他负载。数字**包含**启动 git 的时间（搜索和图布局只算内存计算），**不含**界面绘制。

| 项目 | 目标 | 10 万次提交 | 150 万次提交 |
| --- | --- | --- | --- |
| 读出首批 200 条历史 | < 300 ms | **20 ms** | 26 ms |
| 搜索提交（中文） | < 50 ms | **0.33 ms** | 4.2 ms |
| 计算分支图布局 | < 200 ms | **15 ms** | 232 ms |
| 读完全部历史 | 未设 | 326 ms | 8.9 s |

打开 5 万行的差异用时 **49 ms**（目标 < 300 ms）。目标只针对 10 万次提交和 5 万行差异。

0.2.1 重做了历史的存储方式。在一个有 22.7 万次提交、1.7 万个引用的真实仓库上：

| 内存占用 | 0.2.0 | 0.2.1 |
| --- | --- | --- |
| 专业模式，载入后 | 520 MB | **215 MB** |
| 专业模式，峰值 | 913 MB | **302 MB** |
| 简洁模式，载入后 | 588 MB | **182 MB** |

0.3.0 又处理了大仓库里的界面停顿。同一个仓库上，界面线程被占用的最长时间：

| 操作 | 改前 | 改后 |
| --- | --- | --- |
| 切换到当前分支的历史 | 4401 ms | **9 ms** |
| 删除分支 | 248 ms | **11 ms** |
| 撤销删除 | 253 ms | **6 ms** |

还没做好的地方：首次冷启动可能超过 1 秒，目标是 500 毫秒；约 150 万次提交的仓库，首批历史之后的内容要等几秒；超过 1 万行的差异不做语法着色。

完整数据、测试环境和已知瓶颈见[性能报告](docs/PERFORMANCE.md)。你可以在自己的机器上复测：

```bash
cargo bench -p gitxium-core --bench read
```

## 安装

需要先安装 **git 2.30 或更高版本**，然后在[官网](https://gitxium.vanjay.cn/#download)或 [Releases](https://github.com/wangwanjie/GitXium/releases/latest) 下载：

| 系统 | 文件 | 说明 |
| --- | --- | --- |
| macOS 12+（Apple 芯片 / Intel） | `GitXium_<版本>_macos_arm64.dmg` / `_x86_64.dmg` | 已签名公证，拖入「应用程序」 |
| Windows 10 1809+ x64 | `..._windows_x64_setup.exe` 或 `..._portable.zip` | 安装程序可把 `gitxium` 加入 PATH；便携版的命令行在 `cli\` 目录 |
| Linux x64 | `..._linux_x64.deb` 或 `..._x86_64.AppImage` | 需要可用的 Vulkan 驱动；deb 会安装 `gitxium` 与 `gitxium-app` |

- **Windows 安装包还没有代码签名**，SmartScreen 会提示风险。可以用发布页的 `SHA256SUMS.txt` 核对下载的文件。
- Linux 和 macOS Intel 版还没有在真机上完整试用，系统版本下限也没有逐一实测。遇到问题请[告诉我们](https://github.com/wangwanjie/GitXium/issues)。

**更新**：默认每 6 小时向 GitHub 检查一次新版本并在后台下载，经你同意后重启安装，更新包要通过签名校验。可在「设置 → 通用」改为仅提醒或关闭。0.1.0 没有此功能，需要手动下载一次新版本。

**命令行**：macOS 上建立链接后，就能在终端使用 `gitxium`：

```bash
sudo ln -s /Applications/GitXium.app/Contents/Helpers/gitxium /usr/local/bin/gitxium
```

## 接入 AI Agent

先把 `gitxium` 加入 PATH，再在项目目录里执行其中一条：

```bash
claude mcp add gitxium -- gitxium mcp
```

```bash
codex mcp add gitxium -- gitxium mcp
```

Cursor 等其他工具的配置见[接入文档](docs/AGENT.md)。接入以后：

- Agent 通过 GitXium 做的每次改动都先存快照，并在操作记录里标明来源。
- 提交前检查疑似密钥，发现就拦下，Agent 没有绕过的参数。
- 推送、删除远端分支等操作要先预览再确认。加上 `--strict` 后，必须由人批准。
- 可以限制为只读（`--policy read-only`）、只改本机（`--policy local-writes`），或保护指定分支（`--protect-branch main`）。

这些限制只约束 GitXium 自己的工具，拦不住 Agent 直接在终端里运行 `git`；要拦住得在 Agent 客户端里限制终端权限。

不用 MCP 时，命令行也能输出稳定的 JSON，并支持预演和撤销：

```bash
gitxium --json status
```

```bash
gitxium --dry-run merge feature
```

```bash
gitxium undo
```

## 隐私与安全

- 访问令牌和 AI 密钥存放在系统钥匙串。
- AI 功能默认关闭。解释内容前先列出会发送什么，你确认后才发送。
- 崩溃报告只保存在本机，不含文件内容和登录信息。

发现安全问题请按[安全策略](SECURITY.md)报告。

## 常见问题

**会改动我的仓库格式吗？** 不会，它仍是普通的 Git 仓库，可以随时换回终端或其他客户端。快照存放在仓库的 `refs/gitxium/` 和 git 目录下的 `gitxium/` 里，会占用一些空间，应用内可以查看占用并清理。

**和其他客户端怎么选？** 下表按各家官网和仓库在 2026 年 12 月的说明整理。

| | 系统 | 源码与价格 |
| --- | --- | --- |
| GitXium | macOS、Windows、Linux | Apache-2.0，全部免费 |
| [GitHub Desktop](https://github.com/desktop/desktop) | macOS、Windows；Linux 没有官方支持 | MIT，免费 |
| [Sourcetree](https://www.sourcetreeapp.com/) | macOS、Windows | 免费 |
| [GitKraken](https://www.gitkraken.com/pricing) | macOS、Windows、Linux | 免费版不支持托管在远端的私有仓库 |
| [GitButler](https://github.com/gitbutlerapp/gitbutler) | macOS、Windows、Linux | Fair Source，两年后转为 MIT |

想要在操作前看清后果、做错了能整体退回，或者要检查 AI Agent 的提交，可以试试 GitXium。GitButler 也有操作时间线和撤销，如果你想同时在几条虚拟分支上工作，它更合适。只用 GitHub、想要最简单的界面，GitHub Desktop 就够了。

**现在能用在日常工作里吗？** GitXium 还处于 0.x 阶段，更新较快。建议先看[更新日志](CHANGELOG.md)里的已知问题；如果你要的是经过多年使用检验的客户端，成熟产品更合适。

**以后会收费吗？** 目前全部功能免费，代码以 Apache-2.0 许可开放，你可以自行构建和修改。

## 从源码构建

需要 [rustup](https://rustup.rs)（工具链版本由 `rust-toolchain.toml` 固定）和 git。

- macOS：安装 Xcode 命令行工具。
- Windows：安装 Visual Studio Build Tools（含 Windows SDK）。
- Linux：安装 [packaging/linux/build-deps.txt](packaging/linux/build-deps.txt) 列出的软件包（Debian / Ubuntu 名称）。

直接运行：

```bash
cargo run -p gitxium-app
```

构建发布版：

```bash
cargo build --release -p gitxium-app -p gitxium-cli
```

打包脚本：`scripts/build_dmg.sh`（macOS）、`scripts/package_windows.sh`（Git Bash，需 Inno Setup 6 与 7-Zip）、`scripts/package_linux.sh`。

## 参与

欢迎用中文或英文[提交问题](https://github.com/wangwanjie/GitXium/issues)和 Pull Request。开始前请看[贡献指南](CONTRIBUTING.md)。

| 文档 | 内容 |
| --- | --- |
| [产品规划](docs/PLAN.md) | 目标、范围和验收线 |
| [架构](docs/ARCHITECTURE.md) | 代码分层，以及快照和撤销的实现 |
| [性能报告](docs/PERFORMANCE.md) | 测试数据、方法和已知瓶颈 |
| [Agent 接入](docs/AGENT.md) | MCP 工具、命令行和权限 |

## 赞助

GitXium 的功能全部免费。如果它帮到了你，可以请作者喝杯咖啡；点个 Star、提问题和推荐给朋友也是帮忙。

| 微信 | USDT · TRC20（Tron） | USDT · ERC20 或 Arbitrum One |
| :---: | :---: | :---: |
| <img src="website/assets/donate/wechat.png" width="180" alt="微信收款码"> | <img src="website/assets/donate/usdt-trc20.png" width="180" alt="USDT 收款码，TRC20 网络"> | <img src="website/assets/donate/usdt-evm.png" width="180" alt="USDT 收款码，ERC20 或 Arbitrum One 网络"> |

TRC20 地址：

```text
TQMuNoHmcUAZb8swHenWuZBVrSznahen2f
```

ERC20 或 Arbitrum One 地址：

```text
0x17b699795b2dfacbe10b76d77d9bf50340cc54be
```

转账前请核对网络和地址，选错网络无法找回。

## 许可证

[Apache-2.0](LICENSE)
