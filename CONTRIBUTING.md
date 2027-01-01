# 贡献指南

欢迎用中文或英文提交 Issue 与 Pull Request。反馈问题时，可以附上 GitXium「帮助 → 诊断包…」生成的文件。

## 开始之前

先读 [产品规划](docs/PLAN.md)、[架构](docs/ARCHITECTURE.md)、[界面规格](docs/DESIGN.md) 和 [协作规范](AGENTS.md)。协作规范对人与 AI Agent 同样适用。较大的改动请先开 Issue 讨论。

环境准备见 [README 的构建说明](README.md#从源码构建)。

## 要点

- 代码注释与提交信息用英文，`docs/` 等文档用中文。
- git 调用一律经过 `gitxium_core::runner::Git`；改变仓库的操作经过 `Repository::mutate`，保证可撤销。
- 界面线程不执行 git 或耗时计算。
- 界面文字来自 `gitxium-i18n`，四种语言同步添加；颜色取自主题。
- 测试使用 `gitxium_core::testing::TestRepo` 创建临时仓库，不要操作本项目仓库。
- 新增依赖需通过 `deny.toml` 的许可证与来源检查。

## 提交前检查

```bash
scripts/check.sh
```

它并行执行格式、clippy、全部测试、版本一致性、发布特性、依赖许可证、shellcheck 与 actionlint，任一失败即返回非零。所需工具：

```bash
cargo install cargo-deny
```

```bash
brew install shellcheck actionlint
```

需要示例数据时：

```bash
scripts/make_demo_repo.sh /tmp/demo
```

`--conflict` 生成停在合并冲突中的仓库，`--commits 100000` 生成性能测试用的大仓库。

## 发版（维护者）

1. 在 `CHANGELOG.md` 的 `[Unreleased]` 下写好内容，运行 `scripts/bump_version.sh X.Y.Z`，提交。
2. 推送标签 `vX.Y.Z`。`release.yml` 生成三平台安装包和草稿发布，其中 macOS 包已签名并公证。
3. 在 macOS 上运行 `scripts/publish_release.sh`。它核对草稿里的 DMG（团队签名、公证票据、校验和），并生成、签名和上传更新清单 `update.json`。清单里的更新说明取自本机的 `CHANGELOG.md`，会显示在应用的更新对话框里，所以要先定稿；缺少该版本的小节时脚本会停下。
4. 检查草稿，确认附件里有 `update.json` 和 `update.json.minisig`，然后手动发布。发布后已安装的应用才会看到新版本；缺少这两个文件时它们收不到更新。

GitHub 有时分配不到 macOS 机器，任务排队 15 分钟后被取消。这时草稿照常生成，只是缺少 DMG，两种补法任选：

- 在 Actions 页面点「Re-run failed jobs」，成功后 DMG 自动补进草稿。
- 在本机运行 `scripts/build_dmg.sh`，再运行 `scripts/publish_release.sh --local-macos` 上传。

### macOS 签名密钥

签名密钥存放在 GitHub 环境 `release`，只有 `main` 分支和 `v*` 标签的运行能读取，并且编译完成后才载入。首次配置、证书到期或更换密钥时：

1. 在「钥匙串访问」里只选中团队 `X6B6C6U6QV` 的 Developer ID Application 证书，导出为带密码的 `.p12`。
2. 在 App Store Connect「用户和访问 → 集成 → 团队密钥」新建角色为「开发者」的 API 密钥，下载 `.p8`（只能下载一次），记下密钥 ID 和 Issuer ID。
3. 运行下面的命令。它先核对证书和密钥，再创建环境并写入；加 `--check-only` 则只核对。

```bash
scripts/setup_ci_signing.sh --p12 证书.p12 --notary-key AuthKey.p8 --key-id 密钥ID --issuer-id IssuerID
```

配置后可在 `main` 上手动触发一次 Release 工作流试跑，它只产出安装包，不创建发布。

本机打包需要同一张证书和 notarytool 钥匙串配置 `vanjay_mac_stapler`（可用 `--keychain-profile` 覆盖）。

### 更新清单

更新清单用 minisign（`brew install minisign`）签名，私钥在维护者本机的 `~/.minisign/gitxium-update.key`（可用 `GITXIUM_UPDATE_SECRET_KEY` 指定），公钥是 `packaging/update-key.pub`，编译进应用。**私钥不进仓库和 CI，并且必须另行备份**：丢失后已安装的应用无法再收到更新，泄露后他人可以伪造更新。更换密钥要先用旧密钥发布一个内含新公钥的版本。

试验更新流程时，用 `GITXIUM_UPDATE_TRIAL=yes GITXIUM_UPDATE_BASE=http://127.0.0.1:端口 GITXIUM_UPDATE_KEY=试验公钥` 编译一旧一新两个版本，用 `scripts/update_manifest.sh` 签名新版本的目录并在本机提供下载。这两个地址和公钥只在编译时生效，打包脚本在没有 `GITXIUM_UPDATE_TRIAL` 时拒绝带着它们打包。

## 图标

修改 `assets/icon/icon.svg` 后在 macOS 上运行 `assets/icon/generate.sh`（需要 ImageMagick），一并提交生成的文件。

## 许可

提交的内容按 [Apache-2.0](LICENSE) 授权。
