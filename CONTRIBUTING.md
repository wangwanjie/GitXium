# 贡献指南

欢迎用中文或英文提交 Issue 与 Pull Request。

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

1. 在 `CHANGELOG.md` 的「未发布」下写好内容，运行 `scripts/bump_version.sh X.Y.Z`，提交。
2. 推送标签 `vX.Y.Z`。`release.yml` 生成三平台安装包和草稿发布。
3. 在 macOS 上运行 `scripts/build_dmg.sh`（签名并公证），再运行 `scripts/publish_release.sh` 替换草稿里的未签名 DMG。
4. 检查草稿、删掉发布说明中关于未签名 macOS 包的文字，然后手动发布。

macOS 签名需要团队 `X6B6C6U6QV` 的 Developer ID Application 证书、notarytool 钥匙串配置 `vanjay_mac_stapler`（可用 `--keychain-profile` 覆盖）和 `create_pretty_dmg.sh`。

## 图标

修改 `assets/icon/icon.svg` 后在 macOS 上运行 `assets/icon/generate.sh`（需要 ImageMagick），一并提交生成的文件。

## 许可

提交的内容按 [Apache-2.0](LICENSE) 授权。
