# 架构

```text
gitxium-app (GPUI)      gitxium-cli (命令行 + MCP)
        └──────────┬──────────┘
             gitxium-core ── 系统 git
             gitxium-i18n（界面文案）
```

## 关键决策

**D1 界面用 GPUI（gpui-kit）**：GPU 直绘、无 WebView，虚拟列表、编辑器、diff、无头 UI 测试齐备，三平台同一份代码。

**D2 只用系统 git，不引入 libgit2 / gix**：钩子、凭据、签名、LFS、稀疏检出、部分克隆、reftable 的行为与终端完全一致。
性能靠流式读取（`git log -z` 边读边显示）、`cat-file --batch` 常驻进程和内存索引。代价是要求已安装 git ≥ 2.30，缺失时界面给安装引导。

**D3 全操作可撤销**：`Repository::mutate` 在执行前记录快照：HEAD、全部本地引用、索引树、工作区树（含未跟踪文件，遵守 ignore），
对象由 `refs/gitxium/snapshots/<id>` 保活，元数据写在 `<git-common-dir>/gitxium/journal.jsonl`。撤销本身也是一次 mutate，因此可以重做。
推送等影响远端的操作只能恢复本地，界面与接口必须明说。

**D4 CLI、MCP、界面共用 core**：任何能力先进 core，再由三个入口暴露。

**D5 风险分级**：`Safe`（只读或新增）、`Caution`（改写本地，可撤销）、`Danger`（影响远端或无法完全撤销）。
MCP / CLI 对 Danger 操作要求显式确认参数，缺少时返回预览。

**D6 界面命令只登记一次**：`gitxium-app/src/actions/registry.rs` 登记每个命令的编号、名称、作用范围、对象种类、可用条件和默认按键；
菜单栏、右键菜单、命令面板、按钮和快捷键都从这里取。对象用完整引用名、提交号或路径表示，不用行号；执行前重新检查对象还在、条件还满足。
新命令加在这里即可出现在各入口；按键改绑在 `actions/keymap.rs`，用户的改动存在设置的 `keymap`。

## core 模块归属

| 文件 | 内容 | 归属 |
| --- | --- | --- |
| error / runner / model / repo / testing | 契约与基础 | 主会话 |
| history / graph / status / diff / blame / watch | 读取 | read 会话 |
| index / commit / refs / remote / stash / integrate / conflict / worktree / journal / safety | 写入 | write 会话 |
| rescue / bisect / storage / worktree::overview | 救援与诊断：先读取和预览，写入同样经过 `mutate` | rescue 会话 |
| ai | 模型接入 | agent 会话 |

修改 `model.rs` 只允许新增字段或类型；签名变化要在提交信息里写明。

## 线程模型

core 全部是同步阻塞 API，`Repository: Clone + Send + Sync`。长任务接收 `Cancel` 与进度回调。界面在后台执行器调用。
