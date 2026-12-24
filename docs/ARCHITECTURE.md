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
预览带 `plan_id`：core 的 `fingerprint` 记录它依赖的状态，执行时经 `Repository::with_execution` 在日志锁内、写入前复核，变化就返回 `stale_plan`。撤销和恢复另外由 `impact` 在同一把锁内比较。权限、批准和请求去重只在 CLI crate 的 `execute` 这一条路径上处理；结果未知的推送由 core 的 `sync` 记录和核对，桌面与 Agent 共用。

**D6 界面命令只登记一次**：`gitxium-app/src/actions/registry.rs` 登记每个命令的编号、名称、作用范围、对象种类、可用条件和默认按键；
菜单栏、右键菜单、命令面板、按钮和快捷键都从这里取。对象用完整引用名、提交号或路径表示，不用行号；执行前重新检查对象还在、条件还满足。
新命令加在这里即可出现在各入口；按键改绑在 `actions/keymap.rs`，用户的改动存在设置的 `keymap`。

## core 模块归属

| 文件 | 内容 | 归属 |
| --- | --- | --- |
| error / runner / model / repo / testing | 契约与基础 | 主会话 |
| history / search / graph / status / diff / blame / content / tree / compare / watch | 读取 | read 会话 |
| index / commit / refs / remote / stash / integrate / conflict / worktree / journal / safety | 写入 | write 会话 |
| rescue / bisect / storage / worktree::overview | 救援与诊断：先读取和预览，写入同样经过 `mutate` | rescue 会话 |
| impact | 会拿走内容的操作：先算影响，再按状态标识执行 | write 会话 |
| publish / sync | 推送计划、分步同步、结果未知的推送 | write 会话 |
| handover | 任务交接：汇总、留言（`gitxium/handover.jsonl`）、按文件或块接收；步骤来自 `journal::steps` | agent 会话 |
| ai | 模型接入；`ai/explain` 先生成可预览的 `Question`，发送的就是它 | agent 会话 |
| hosting | 托管平台：识别与网页地址（`address`）、账号（`account`）、请求（`http`）、各平台接口、写操作（`write`）、检出（`checkout`） | hosting 会话 |
| ssh / proxy / diagnose | SSH 密钥、按远端的代理（存在 Git 配置里）、连接失败的原因与对应设置 | hosting 会话 |
| annotate | 差异批注，存在 `<git-dir>/gitxium/annotations.json` | hosting 会话 |
| config | 配置目录，桌面与命令行共用 | hosting 会话 |

修改 `model.rs` 只允许新增字段或类型；签名变化要在提交信息里写明。

## 线程模型

core 全部是同步阻塞 API，`Repository: Clone + Send + Sync`。长任务接收 `Cancel` 与进度回调。界面在后台执行器调用。

## 托管平台

- 令牌只在系统钥匙串里，按「平台@地址@账号」存放；`accounts.json` 只有地址和账号名。`Token` 的调试输出是 `***`，平台返回的文字先去掉令牌和控制字符再进入错误信息。
- 请求带超时、取消、大小上限；重定向只在同一服务内跟随，且只限读取。限流后到期前不再发请求。
- 写操作分两步：`Client::preview` 只读并给出 `state`，`Client::perform` 重新核对 `state` 后只发一次。连接中断或平台报 5xx 时返回 `outcome_unknown`，绝不自动重发。
- 给 Git 的登录信息走环境变量（`GIT_CONFIG_*`），不进参数和文件；只对账号所在地址生效。
- CLI 的这些命令不走 `execute`：它们没有仓库日志可记，计划号是预览 `state` 的摘要，不支持 `--request-id`。MCP 没有开放它们。

## 窗口、标签页与归属（gitxium-app）

- `windows`：全局窗口表，记录每个窗口显示哪些工作树。打开、定位、移动标签页都从这里走；一个工作树只有一个标签页，按规范化路径识别。
- 后台任务结束后不直接使用发起时的窗口：对话框用 `windows::present`（仓库不在前面就等它回到前面），通知用 `windows::tell`，
  其他后续步骤用 `windows::in_window_of`。它们按仓库找到当前窗口，标签页已关闭则什么也不做。命令里不要再写 `window.spawn(...)` 后弹确认框。
- `RepoState` 与窗口无关，移动标签页时原样带走；视图属于窗口，移动后重建，用户的选择和文字经 `views/luggage` 传过去。
  新增「只存在于视图里」的内容时，要同时放进 `Luggage` 和 `Workspace::at_stake`。
- `session`：窗口与标签页的会话文件；`closing`：关闭标签页、窗口和退出前的统一检查。
