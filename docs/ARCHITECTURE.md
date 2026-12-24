# 架构

```text
gitxium-app (GPUI)      gitxium-cli (命令行 + MCP)
        └──────────┬──────────┘
             gitxium-core ── 系统 git
             gitxium-terminal（伪终端与屏幕，仅界面使用）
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

**D7 内置终端独立成 crate**：`gitxium-terminal` 封装 `alacritty_terminal`（Apache-2.0），不依赖界面，可单独测试和跨平台检查。
终端由用户操作，不经过 `runner::Git`，也不写操作记录；改动由文件监视刷新。会话属于 `RepoState`，标签页换窗口时照常运行。
结束会话时先向其中所有进程发 SIGHUP，0.8 秒后仍未退出的 shell 和前台程序强制结束；shell 一退出就立即回收，不留僵尸进程。
用 `nohup` 特意留下的后台程序不强制结束。退出应用时 `shutdown_all` 会等待所有会话结束。

**D8 外部输入只负责「看」**：`gitxium://` 由 `core::link` 严格解析，只含文件夹和提交号；没用过的仓库先询问，也不提供新建。
第二次启动经 `instance` 把请求交给已有进程：锁文件判断唯一性，本机端口加只有本人可读的密钥传递内容。

**D9 自定义操作不经过 shell**：`core::custom` 逐个传递参数；会改动仓库的操作放进 `mutate`，因此可以撤销，运行期间会占用操作日志锁。
仓库共享的操作在 `.gitxium/actions.json`，信任记录的是定义与其引用的仓库内文件的指纹，执行前重新计算；脚本再调用的其他脚本不在指纹内。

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
| ai | 模型接入 | agent 会话 |
| projects / tools / custom / link | 多仓库概览与只快进更新、外部程序、自定义操作、`gitxium://` 链接 | desktop 会话 |

修改 `model.rs` 只允许新增字段或类型；签名变化要在提交信息里写明。

## 线程模型

core 全部是同步阻塞 API，`Repository: Clone + Send + Sync`。长任务接收 `Cancel` 与进度回调。界面在后台执行器调用。

## 窗口、标签页与归属（gitxium-app）

- `windows`：全局窗口表，记录每个窗口显示哪些工作树。打开、定位、移动标签页都从这里走；一个工作树只有一个标签页，按规范化路径识别。
- 后台任务结束后不直接使用发起时的窗口：对话框用 `windows::present`（仓库不在前面就等它回到前面），通知用 `windows::tell`，
  其他后续步骤用 `windows::in_window_of`。它们按仓库找到当前窗口，标签页已关闭则什么也不做。命令里不要再写 `window.spawn(...)` 后弹确认框。
- `RepoState` 与窗口无关，移动标签页时原样带走；视图属于窗口，移动后重建，用户的选择和文字经 `views/luggage` 传过去。
  新增「只存在于视图里」的内容时，要同时放进 `Luggage` 和 `Workspace::at_stake`。
- `overview`：首页各仓库的状态，最多同时询问 3 个；`library`：分组、收藏、别名、备注和顺序，存在设置里。
- `crash`：崩溃报告只写到配置目录的 `crashes/`，消息里引用的内容、登录信息和用户目录都会去掉；原生崩溃（段错误等）不在记录范围内。
- `session`：窗口与标签页的会话文件；`closing`：关闭标签页、窗口和退出前的统一检查。
