<p align="center">
  <img src="assets/icon/png/128.png" width="96" height="96" alt="GitXium 图标">
</p>

<h1 align="center">GitXium</h1>

<p align="center">开源、跨平台的 Git 客户端，用 Rust 与 GPUI 编写。Git 新手、专业开发者和 AI Agent 都能用。</p>

<p align="center">
  <a href="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml"><img src="https://github.com/wangwanjie/GitXium/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="README.en.md">English</a>
</p>

> **0.1.0 已发布**，在 [Releases](https://github.com/wangwanjie/GitXium/releases/latest) 下载。这是首个版本，功能与已知问题见 [CHANGELOG.md](CHANGELOG.md)。

## 定位

Git 客户端只有三件事：看懂现状、放心地改、和别人（或 Agent）同步。GitXium 针对的是传统客户端的四个痛点：慢、怕改坏、要懂 Git 才能用、Agent 只能解析文本。

## 特色

- **全操作可撤销**：改动仓库前先记录快照。推送等影响远端的操作只能恢复本地部分，界面和接口会明确说明。
- **简洁 / 专业双模式**：简洁模式用「保存版本、同步、时间线、回到这里」表达，专业模式提供历史图、按行暂存、变基、冲突解决等。
- **Agent 一等公民**：命令行 `gitxium` 与 MCP 共用同一内核，输出稳定的 JSON，危险操作先预览。
- **行为与终端一致**：只调用系统 git，钩子、凭据、签名、LFS 照常生效。
- **原生界面**：GPU 绘制，不使用 WebView；界面支持四种语言与多套主题。

性能目标与实测方法见 [docs/PLAN.md](docs/PLAN.md) 和 `scripts/bench.sh`。

## 截图

| 历史 | 改动 | 简洁模式 |
| --- | --- | --- |
| ![历史](docs/screenshots/professional-history-dark.png) | ![改动](docs/screenshots/professional-changes-light.png) | ![简洁模式](docs/screenshots/simple-changes-light.png) |

## 安装

需要已安装 **git 2.30 或更高版本**。在 [Releases](https://github.com/wangwanjie/GitXium/releases) 下载：

| 系统 | 文件 | 说明 |
| --- | --- | --- |
| macOS 12+（Apple 芯片 / Intel） | `GitXium_<版本>_macos_arm64.dmg` / `_x86_64.dmg` | 拖入「应用程序」；命令行在 `GitXium.app/Contents/Helpers/gitxium` |
| Windows 10 1809+ x64 | `..._windows_x64_setup.exe` 或 `..._portable.zip` | 安装程序可把 `gitxium` 加入 PATH；便携版的命令行在 `cli\` 目录 |
| Linux x64 | `..._linux_x64.deb` 或 `.AppImage` | 需要可用的 Vulkan 驱动；deb 会安装 `gitxium` 与 `gitxium-app` |

之后的版本可在应用内更新：GitXium 默认每 6 小时向 GitHub 检查一次新版本并在后台下载，经你同意后重启安装。可在「设置 → 通用」改为仅提醒或关闭，也可从菜单「检查更新」手动检查。0.1.0 尚无此功能。

用 `SHA256SUMS.txt` 核对下载的文件。系统版本下限尚未在旧系统上逐一实测。

macOS 上若使用命令行，可以建立链接：

```bash
ln -s /Applications/GitXium.app/Contents/Helpers/gitxium /usr/local/bin/gitxium
```

**未签名的包**：Windows 安装包目前没有代码签名，SmartScreen 会提示风险。macOS 文件名带 `-unsigned` 的是 CI 生成的测试包，未经公证，Gatekeeper 会拦截；正式发布请下载不带后缀的已公证文件。

## 接入 AI Agent

通过 MCP 或命令行接入，配置方法见 [docs/AGENT.md](docs/AGENT.md)。

## 从源码构建

需要 [rustup](https://rustup.rs)（工具链版本由 `rust-toolchain.toml` 固定）和 git。

- macOS：安装 Xcode 命令行工具。
- Windows：安装 Visual Studio Build Tools（含 Windows SDK）。
- Linux：安装 [packaging/linux/build-deps.txt](packaging/linux/build-deps.txt) 列出的软件包（Debian / Ubuntu 名称）。

```bash
cargo run -p gitxium-app
```

```bash
cargo build --release -p gitxium-app -p gitxium-cli
```

打包脚本：`scripts/build_dmg.sh`（macOS）、`scripts/package_windows.sh`（Git Bash，需 Inno Setup 6 与 7-Zip）、`scripts/package_linux.sh`。

## 与其他客户端

| | GitXium | SourceTree |
| --- | --- | --- |
| 源码 | 开源（Apache-2.0） | 未开源 |
| 价格 | 免费 | 免费 |
| 平台 | macOS、Windows、Linux | macOS、Windows |
| 成熟度 | 首个版本 0.1 | 长期发布的成熟产品 |

只列出可以核实的客观项。今天就需要一个稳定可用的客户端时，请选择成熟产品。

## 参与

见 [贡献指南](CONTRIBUTING.md)、[安全策略](SECURITY.md)、[架构](docs/ARCHITECTURE.md)。

许可证：[Apache-2.0](LICENSE)
