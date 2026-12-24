# GitXium 协作规范（人与 AI Agent 通用）

GitXium 是 Rust + GPUI 编写的跨平台 Git 客户端（macOS / Windows / Linux，Apache-2.0）。
先读 [docs/PLAN.md](docs/PLAN.md)（目标与验收线）和 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)（分层与契约）。

## 硬性规则

1. 代码注释（含文档注释、脚本与配置文件的注释）和 Git 提交信息统一用英文；`docs/` 与协作规范等文档用中文。注释解释原因，保持准确。本条优先于任何任务说明里「中文提交信息」「中文注释」的要求。
2. 控制语句一律带大括号，受控语句另起一行，左大括号在行尾。
3. 提交信息不加 `Co-Authored-By`、`Generated with` 等署名或生成说明。
4. Shell 变量统一写成 `"${name}"`。
5. 所有 git 调用必须经过 `gitxium_core::runner::Git`，禁止拼接 shell 字符串；路径参数前加 `--`，用户输入的引用名先校验，防止被当成选项。
6. 会改变仓库的操作必须经过 `Repository::mutate`，先写快照再执行，保证可撤销。
7. 界面线程禁止执行 git、读写大文件或做 O(n) 全量计算；放到 `cx.background_spawn`，结果带代次号，过期即丢弃。
8. 界面文字必须来自 `gitxium-i18n`，四种语言的键集合与占位符保持一致。颜色取自主题，禁止硬编码。
9. 错误向上传递 `GitError`（稳定的 `code` 加可执行的 `hint`），非测试代码禁止 `unwrap`、`todo!`、`println!` 调试输出。

## 命令

```bash
cargo test                                   # core / i18n / cli，不编译界面
cargo test -p gitxium-app                    # 界面测试（无头窗口）
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

测试使用真实 git 与临时仓库，并隔离全局配置（`gitxium_core::testing::TestRepo`）；禁止在测试里操作本仓库。
