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

**D3a 少启动进程**：在 Windows 上启动一个 git 约需 70 毫秒，所以同一件事尽量一次问完，已知的值往下传。`src/processes.rs` 的测试限制常用操作的进程数，超出即失败。

- 快照提交、对象和引用由一次 `git fast-import` 写成。它还会启动一个 `unpack-objects` 子进程，不计入上面的数字。
- `journal::known` 记下每个工作树最近一份快照依据的内容（`<git-dir>/gitxium/known.json`，只在日志锁内读写）。下一份快照只沿用**内容仍然相同**的部分：
  引用与贮藏逐项比较，索引比较长度和末尾校验和，都不看时间；并且先确认那份快照的引用还在，它的对象才算存在。
  拿不准（reftable、关闭了索引校验和、数量过多、格式不认识）就照常问 git。工作区每次都重新扫描，不沿用。
- `journal::files` 直接读索引（第 2–4 版）、松散与打包引用和贮藏日志。分离索引、稀疏索引、reftable 一律交给 git。
- 快照提交的父提交里，远端分支和标签的那些集中在一个共享提交（`known::Tips`）之下，否则 `fast-import` 每次都要逐个读取成千上万个提交。
  只有它的父提交全部仍被当前引用需要时才沿用，因此不会替旧记录多留对象；它的编号记在 `journal.jsonl` 的 `tips`，清理时不当作用户的提交。
- 只在一把锁之内有效的值（如过滤器选项）不写入文件，也不带到下一次操作。

**D3b 读取可以重来一次**：Git 在后台整理时，正在读取的对象可能刚好换了位置（`Could not read <id>`、`Failed to traverse parents`）。`runner` 对未标记 `writes()` 的命令重试一次，
前提是还没有把任何输出交出去；历史列表自己判断，只收集、未交出的提交不算。写入从不重试。对象真的丢失时错误文字相同，第二次仍会失败并照常报告。

**D3c 其他工作树的分支在那里移动**：操作记录按工作树分开，快照只含本工作树的文件。`branches::pull` 因此先把本工作树的改动记成一条，
再逐个打开签出了其他分支的工作树，在干净时连同文件更新，各记一条、各自撤销。从这里直接移动那些分支会让那边的文件与分支不符。

**D3d 只留在本机的改动**：用 `skip-worktree` 标记。快照记录的是磁盘上的字节，所以内容和标记都能撤销。`Repository::mutate` 在每次操作外包了一层 `local_files::around`：
Git 因这类文件拒绝时改报 `local_files_in_the_way`；用 `setting_local_files_aside` 得到的句柄会先把内容复制到 `<git-dir>/gitxium/local`、还原索引版本、执行操作，再用 `git merge-file` 合入新内容并放回，全程只有一条操作记录。
放不回去的内容（冲突、当前版本没有该文件、另有改动）留在那里并列为等待，每次操作结束后重试。这部分不在当时的快照里，但在执行前的那一份里。
稀疏检出占用同一个标记，Git 会自动清除已存在文件的标记，因此两者不能同时使用。

**D4 CLI、MCP、界面共用 core**：任何能力先进 core，再由三个入口暴露。

**D5 风险分级**：`Safe`（只读或新增）、`Caution`（改写本地，可撤销）、`Danger`（影响远端或无法完全撤销）。
MCP / CLI 对 Danger 操作要求显式确认参数，缺少时返回预览。
预览带 `plan_id`：core 的 `fingerprint` 记录它依赖的状态，执行时经 `Repository::with_execution` 在日志锁内、写入前复核，变化就返回 `stale_plan`。撤销和恢复另外由 `impact` 在同一把锁内比较。权限、批准和请求去重只在 CLI crate 的 `execute` 这一条路径上处理，新操作实现 `step::Step` 即可接入，不必再改 `ops` 的各个分支；结果未知的推送由 core 的 `sync` 记录和核对，桌面与 Agent 共用。

**D6 界面命令只登记一次**：`gitxium-app/src/actions/registry.rs` 登记每个命令的编号、名称、作用范围、对象种类、可用条件和默认按键；
菜单栏、右键菜单、命令面板、按钮和快捷键都从这里取。对象用完整引用名、提交号或路径表示，不用行号；执行前重新检查对象还在、条件还满足。
新命令加在这里即可出现在各入口。

按键的来源依次是：用户自己的键（设置的 `keymap`）、所选方案（设置的 `key_scheme`）、登记表里的默认键。`actions/keymap.rs` 按这个顺序解析并绑定；
`actions/schemes.rs` 每个方案一张表，只写与登记表不同的命令，新增方案就是新增一张表并列入 `ALL`。用户的键与方案撞车时用户优先，快捷键一览写明被占用的键。
`schemes` 的测试在三个系统上检查每个方案有没有重复、保留或会打出字符的键，并逐条列出冲突的命令。

**D7 内置终端独立成 crate**：`gitxium-terminal` 封装 `alacritty_terminal`（Apache-2.0），不依赖界面，可单独测试和跨平台检查。
终端由用户操作，不经过 `runner::Git`，也不写操作记录；改动由文件监视刷新。会话属于 `RepoState`，标签页换窗口时照常运行。
结束会话时先向其中所有进程发 SIGHUP，0.8 秒后仍未退出的 shell 和前台程序强制结束；shell 一退出就立即回收，不留僵尸进程。
用 `nohup` 特意留下的后台程序不强制结束。退出应用时 `shutdown_all` 会等待所有会话结束。分屏里每个屏各是一个会话，规则相同。

- **界面侧**：`terminal`（标签、屏和 shell 的状态，属于仓库）、`terminal/layout`（分屏位置，纯数据）、`views/terminal`（面板、标签栏、单个屏、链接）。
  终端显示在页面下方或占满标签页（`Shown`），两者切换不影响 shell。作为终端打开的项目走 `Shell::open_terminals`，可一次传入多个路径；
  历史要等有人看仓库时才读（`RepoState::want_history`），状态和引用照常在后台读取。
- **变窄时的提示符**：shell 重画提示符时按原来的行数回退，不知道占满一行的分隔线已被折成两行。`prompt::cut_rules` 因此在变窄之前，
  把行编辑器（括号粘贴模式）光标上方紧邻的满行截到新宽度，由 shell 重画；普通输出照常折行。
- **输出一律不可信**：没有结尾的控制串在进入解析器之前截断，一个字符上过多的组合符号也在那里丢弃（`guard`）；标题去掉控制字符并限长；程序的提问只用数字回答，且每秒有上限；
  标题、响铃和写剪贴板合并成一条消息（`News`），输出再多也不会堆积。程序不能读剪贴板，写入要在设置里允许。
  链接只认 http、https 和确实存在的文件，按住 Cmd / Ctrl 时先显示目标再打开，点击时若已被输出换成别的链接则只显示；Windows 上只查看带盘符的路径，不访问网络共享；文件只交给编辑器，不交给系统启动。
- **不占用界面线程**：绘制用的是一份屏幕副本，绘制时不持锁；搜索、复制和给很长的历史换宽度都通过 `Background` 在后台进行。
- **环境变量**：GitXium 给 git 的登录信息只设在那个子进程上。应用启动时另外清掉从 git 钩子或命令行继承来的 `GIT_DIR` 等变量和令牌（`main::forget_inherited`）。

**D8 外部输入只负责「看」**：`gitxium://` 由 `core::link` 严格解析，只含文件夹和提交号；没用过的仓库先询问，也不提供新建。
第二次启动经 `instance` 把请求交给已有进程：锁文件判断唯一性，本机端口加只有本人可读的密钥传递内容。

**D9 自定义操作不经过 shell**：`core::custom` 逐个传递参数；会改动仓库的操作放进 `mutate`，因此可以撤销，运行期间会占用操作日志锁。
仓库共享的操作在 `.gitxium/actions.json`，信任记录的是定义与其引用的仓库内文件的指纹，执行前重新计算；脚本再调用的其他脚本不在指纹内。

**D10 更新只信签名，不信来源**：每个发布带有 `update.json`（版本、各安装包的大小和 SHA-256、历次版本的更新说明；0.2.1 及更早的清单没有说明）和它的 minisign 签名，私钥只在维护者本机，公钥编译进应用。
`core::update` 验签、比较版本（只升不降）、下载并核对；`core::update::install` 按安装方式替换：

| 安装方式 | 做法 |
| --- | --- |
| macOS 应用 | 挂载 DMG，复制到应用旁边，验证代码签名和开发者，再用改名交换 |
| Windows 安装程序 | 静默运行新的安装程序；它先确认取得权限，再等 GitXium 退出，装好后重新启动它 |
| Windows 便携包、AppImage | 在旁边解包，用改名逐个替换；中途失败全部还原 |
| deb | 经 `pkexec` 调用 `apt-get install`，由系统询问密码 |

替换前的准备都在旁边完成，失败不影响当前版本；换下的旧版本在下次启动时删除。源码构建、其他打包方式和没有写权限的位置只提示并打开下载页。
界面侧是 `updates`（状态与定时）和 `views/updates`（对话框与通知），退出前走 `closing` 的同一次检查，因此不会打断进行中的操作。

**D11 合并只有一个模型，文本是唯一事实**：结果编辑器里的文字就是合并结果；选择某一侧只是替换那一段，输入直接改文字，哪些还没决定由 `merge::Draft` 从文字读回。
因此选择和输入可以任意穿插，共用一份撤销记录。一次决定很多段时只产生一次编辑，撤销时按整段文字找回当时的位置。

- 按行比较先用两侧都只出现一次的行定位，只比较它们之间的部分，再交给 `imara-diff`；耗时接近线性，没有平方级的最坏情况。
- 只有一侧改动的段自动采用；相邻的改动算冲突，与 Git 一致。没有共同祖先的两个文件，结果从右侧开始。
- 单行超过 20 KB、超过 50 万行、大于 32 MB 或不能无损写回的文件不逐行合并，只提供整体替换。超过 1 万行的文本不做语法着色。
- 一次删掉跨多处冲突的文字后，各段的位置可能丢失。这不等于都已决定：`Draft::undecided` 此时返回 `None`，输入停顿后在后台重新查找；
  仍找不到时，保存前先查残留标记，再由用户确认按现状保存。有冲突的合并在保存前一律检查标记。
- 仓库里的符号链接按链接本身的文字合并，不写它指向的文件；路径经上级链接离开仓库时拒绝。`git difftool` 交来的临时副本不能作为保存位置，`/dev/null` 表示没有文件。
- 同一处冲突只有一个合并窗口。打开后在冲突页继续写的内容不会随窗口保存而删除。
- 保存前核对磁盘内容是否仍是打开窗口时（或上次保存后）的版本，变了就停下。仓库里的文件经 `mutate`，可以撤销；仓库外和被忽略的文件不能，界面会说明。
- 作为 `git mergetool` 启动时是独立进程（`--merge`），只有保存且没有未决定的冲突才以 0 退出。

**D12 记住的解决办法不进快照**：`rerere` 的数据在共享 git 目录的 `rr-cache` 里，快照不含它，但含本次操作的 `MERGE_RR` 和 Git 配置。因此撤销合并后再合并，Git 仍会填入上次的办法；撤销「开启」会还原设置。

- 只在操作继续或提交时才学习（`Repository::learn_resolutions`），所以在那之前撤回的决定不会留下记录；与已记住的不同的决定会替换旧的。
- 需要知道 Git 会填入什么时，在临时目录里用原始的三方内容重做一遍冲突，不动仓库的文件和 `MERGE_RR`。
- `runner` 固定关闭 `rerere.autoUpdate`：填入的内容必须由人确认，文件在此之前仍算冲突。

## core 模块归属

| 文件 | 内容 | 归属 |
| --- | --- | --- |
| error / runner / model / repo / testing | 契约与基础 | 主会话 |
| history / search / graph / status / diff / blame / content / tree / compare / watch | 读取 | read 会话 |
| index / commit / refs / remote / stash / integrate / conflict / worktree / journal / safety | 写入 | write 会话 |
| view / encoding / bytes | 供阅读的差异：带上未改动的行、识别编码、两侧的原始字节；`FileView::diff` 始终是默认选项的块，暂存以它为准 | diff 会话 |
| browse | 浏览一个版本：与任一父提交或合并本身对比、要标出的行、函数和类型是谁写的 | 主会话 |
| edit | 就地编辑工作目录里的文件：按内容摘要核对，保存经过 `mutate` | diff 会话 |
| pairs | 任意两个文件、文本或文件夹的对比，不需要仓库；`Transfer` 让一侧的文件变得与另一侧相同，先核对再执行 | diff 会话 |
| merge | 文本合并的唯一模型：`lines` 按行比较，`plan` 把两个或三个版本切成段，`draft` 在编辑时跟踪每段在结果里的位置；三者不碰界面和磁盘 | merge 会话 |
| merge::{files, tool} | 读取版本、判断哪些只能整体替换、核对后保存；把 GitXium 写进 Git 的合并和对比工具设置 | merge 会话 |
| disk | 整体替换一个文件：旁边写好再改名，保留权限；有多个硬链接或属于别人时原地写，失败则还原 | merge 会话 |
| rescue / bisect / storage / worktree::overview | 救援与诊断：先读取和预览，写入同样经过 `mutate` | rescue 会话 |
| conflict::{words, sides, reopen, tool} | 按词合并、两侧原文定位、重新打开已解决的冲突、外部合并工具（在临时副本上运行） | commit-merge 会话 |
| conflict::{memory, lock_file} | 记住冲突的解决办法（Git 的 `rerere`）；认出由包管理器生成的锁文件及其重新生成命令，只显示、不运行 | merge-traps 会话 |
| taken_back / missing | 合并或变基时因还原而会漏掉的内容，以及先撤回还原再合并；一个分支比另一个缺少的提交（拣选过的算已有，被还原的算缺少） | merge-traps 会话 |
| prediction / topology / rework | 冲突预测（临时对象库）、保留合并拓扑的变基、不经过 rebase 的单提交改写 | commit-merge 会话 |
| signing / convention / mailbox | 签名与密钥、提交说明约定、`git am` 导入 | commit-merge 会话 |
| impact | 会拿走内容的操作：先算影响，再按状态标识执行 | write 会话 |
| rewrite / topology / edit_commit / rebuild | 整理历史、保留合并的整理、拆分与并入较早的提交；`rebuild` 在临时索引和临时对象库里做出新提交，核对后才移动分支 | write 会话 |
| fixes | 改正未推送的提交：移到其他分支（`moving`）、改作者（`author`）、去掉文件（`file`）；身份提醒（`notice`）和服务器拒绝的文件（`refusal`）。新提交都由 `rebuild` 做出，移动分支时用两路 `read-tree` 带上未提交的改动 | write 会话 |
| publish / sync | 推送计划、分步同步、结果未知的推送 | write 会话 |
| branches::absorbed | 按内容识别压缩合并和变基合并的分支：先比文件名和模式，相同的才逐行比较；所有分支共用约 5 个进程，只看主分支最近 1 万个提交，拿不准就不报 | write 会话 |
| carry | 带着改动切换分支：一起带过去（冲突进入冲突页），或作为带标记的贮藏留在原分支；中途失败自动撤回 | write 会话 |
| rewritten | 从远端跟踪分支的引用日志看出它被改写，分清自己的提交，移到新版本 | write 会话 |
| branches / autofetch | 多个分支、标签一起处理（清理、批量推送 / 获取 / 删除；`branches::pull` 批量快进），后台静默获取与退避 | write 会话 |
| cloning / sparse / submodule / lfs | 部分克隆、稀疏检出、子模块、LFS；只看不改的部分不依赖 `git-lfs` | write 会话 |
| flow | Git Flow，键名与 git-flow 命令行相同；完成到哪一步从仓库推算，不靠计数 | write 会话 |
| maintenance / worktree::manage | 仓库维护（不动快照和引用日志）；工作树移动、锁定、修复、清理和带上忽略内容 | write 会话 |
| handover | 任务交接：汇总、留言（`gitxium/handover.jsonl`）、按文件或块接收；步骤来自 `journal::steps` | agent 会话 |
| recap | 工作回顾（`gather` 逐个仓库读取自己的提交，`Recap::assemble` 合并去重）、时间段（`recap::period`）、版本说明与上一个标签（`recap::release`）、排成 Markdown 或纯文本（`recap::text`，文案由调用方经 `Labels` 提供） | recap 会话 |
| projects / tools / custom / link | 多仓库概览与只快进更新、外部程序、自定义操作、`gitxium://` 链接 | desktop 会话 |
| sourcetree | 读取其他客户端留在本机的书签和账号清单（macOS 的归档 plist、Windows 的 XML 与 JSON）；文件按不可信处理，限制大小、深度和数量；从不读取、保存或显示令牌，也不打开它的凭据文件 | home 会话 |
| local_files / untrack / phantom / lock | 只留在本机的改动、停止跟踪、只有换行符或权限不同的改动、残留的锁（按进程、所在目录和时间判断，看不清就说明，不替用户决定） | local-files 会话 |
| ai | 模型接入；`ai/explain` 先生成可预览的 `Question`，发送的就是它 | agent 会话 |
| hosting | 托管平台：识别与网页地址（`address`、`web_only`）、自托管服务器的识别（`detect`）、账号（`account`）、请求（`http`）、各平台接口、写操作（`write`）、检出（`checkout`） | hosting 会话 |
| facts | 仓库的格式和影响 Git 行为的配置，供诊断包使用；不含名称、路径和地址 | 主会话 |
| ssh / proxy / diagnose | SSH 密钥、按远端的代理（存在 Git 配置里）、连接失败的原因与对应设置 | hosting 会话 |
| annotate | 差异批注，存在 `<git-dir>/gitxium/annotations.json` | hosting 会话 |
| update | 应用自身的在线更新：验签、下载（`update`）和按安装方式替换（`update::install`） | 主会话 |
| preferences | 用户的 Git 全局配置（身份、默认分支、签名）；不属于任何仓库，没有快照和撤销 | 主会话 |
| config | 配置目录，桌面与命令行共用 | hosting 会话 |
| library / instance | 首页的分组与仓库（`library::shelf` 是可发给别的进程的改动），以及单实例与进程间交接 | 主会话 |

修改 `model.rs` 只允许新增字段或类型；签名变化要在提交信息里写明。

## 线程模型

core 全部是同步阻塞 API，`Repository: Clone + Send + Sync`。长任务接收 `Cancel` 与进度回调。界面在后台执行器调用。

界面线程不做与引用或提交总数成正比的工作：

- `RepoState::load` 读到与原来相同的内容时保留原来的 `Arc`，视图用指针判断有没有变化，没变就不重算。
- `state/ref_index`：引用按完整名排序，用 `find`、`contains`、`of_kind` 查，不要遍历全部引用。
- `views/sidebar/listing`：侧栏的行在后台生成；新的请求替换旧任务，过期的结果不会显示。
- `state/oddities`：看不出差别的改动在状态读完后另行检查，行数一增一减相等的文件才看内容，数量和大小有上限；没有可疑文件时不启动进程。
- 历史从哪些提交开始（`RepoState::tips`）没有变化时不重读。大块的旧数据用 `state::discard` 在后台释放。
- 用户发起的操作用高优先级在后台运行，排在各项读取之前。操作期间监视到的变化先记下，操作结束时一起刷新，最多推迟 3 秒（`RepoState::notice`）。
- 同一仓库的改动一次一个：`RepoState::changing` 给出正在进行的那个，`Command::waits_for` 让其他会改仓库的命令先等它，并说明在等什么。
  提交前的检查用 `hold` / `release` 占位。暂存、保存文件等标了 `.meanwhile()` 的命令不受限，照旧排队；传输（`long`）期间本地操作也可以发起并排队。
- `Repository::mutate` 执行前若 `index.lock` 被别的程序占用，最多等 5 秒；超过 60 秒没动过的锁视为残留，直接交给 git 报告。
- `foreground`（仅 `driver` 功能）：记录界面线程被占用的时间，用法见 [PERFORMANCE.md](PERFORMANCE.md)。

## 托管平台

- 识别远端所在平台的顺序：已登录的账号、域名与路径、`servers.json` 里记住的结果、提交说明里 GitLab 写的 `See merge request 项目!编号`（项目须与远端一致）。`Repository::hosted` 只做到这里，不联网。
- `Repository::find_hosted` 在排在最前的远端仍未识别时，再匿名询问服务器（只发 GET、不带令牌、每次最多 5 秒），认出后写入 `servers.json`。服务器没有回答时，才按 `/scm/` 路径和 `.gitlab-ci.yml` 推断，推断不保存。
- 令牌只在系统钥匙串里，按「平台@地址@账号」存放；`accounts.json` 只有地址和账号名。`Token` 的调试输出是 `***`，平台返回的文字先去掉令牌和控制字符再进入错误信息。
- 请求带超时、取消、大小上限；重定向只在同一服务内跟随，且只限读取。限流后到期前不再发请求。
- 写操作分两步：`Client::preview` 只读并给出 `state`，`Client::perform` 重新核对 `state` 后只发一次。连接中断或平台报 5xx 时返回 `outcome_unknown`，绝不自动重发。
- 给 Git 的登录信息走环境变量（`GIT_CONFIG_*`），不进参数和文件；只对账号所在地址生效。
- CLI 和 MCP 的平台写操作不走 `execute`：它们没有仓库日志可记，计划号是预览 `state` 的摘要，不支持 `request_id`。权限、确认和 `--strict` 的批准仍在同一处判断。账号、令牌、SSH 密钥、代理和 AI 解释不向 MCP 开放。

## 窗口、标签页与归属（gitxium-app）

- `windows`：全局窗口表，记录每个窗口显示哪些工作树。打开、定位、移动标签页都从这里走；一个工作树只有一个标签页，按规范化路径识别。
- 后台任务结束后不直接使用发起时的窗口：对话框用 `windows::present`（仓库不在前面就等它回到前面），通知用 `windows::tell`，
  其他后续步骤用 `windows::in_window_of`。它们按仓库找到当前窗口，标签页已关闭则什么也不做。命令里不要再写 `window.spawn(...)` 后弹确认框。
- `RepoState` 与窗口无关，移动标签页时原样带走；视图属于窗口，移动后重建，用户的选择和文字经 `views/luggage` 传过去。
  没保存的冲突结果和就地编辑放在 `RepoState`（`conflict_drafts`、`file_drafts`），因此不必进 `Luggage`，但同样要计入 `Workspace::at_stake`。
  新增「只存在于视图里」的内容时，要同时放进 `Luggage` 和 `Workspace::at_stake`。
- `shell/arranging`：标签页顺序与固定；`shell/dragging`：拖动，只负责算出落点，移动仍由 `windows::move_tab` 完成。
- `instance`（在 core 里）：每个配置目录只有一个运行中的应用。第一个进程锁住 `instance.lock`（进程结束时由系统释放，崩溃后不会残留）；
  后来的进程把绝对路径写进只有本人能进入的 `inbox/`，由界面线程触发接收，文件被取走就算收到。不开端口，请求里只有要打开的文件夹，
  与命令行走同一条 `Shell::open_all`。从外部打开文件夹都经过 `windows::open_requested`。
  持有这把锁的一方也拥有 `settings.json`：命令行和 MCP 改首页列表（`library::Edit`）时，拿得到锁就直接改文件里的那两项，其余内容原样保留；
  拿不到就把改动放进 `inbox/`（扩展名 `arrange`，旧版本不认识也就不会误取），由应用改内存、保存、再写回执。任何一方都不会用旧内容覆盖另一方。
- `views/pair_window`：任意对比的独立窗口，不在窗口表里，不进会话文件，也没有要在关闭前询问的内容。
- `views/selection`：列表的多选（点选、切换、范围、键盘、全选和反选），按对象标识记录，同一对象出现在两处也只算一次；看不见的行自动取消。首页、改动列表和提交详情共用，新列表也用它。
- `views/diff_lines`：差异里的行选择（点选、增减、范围、拖选），包括不相邻的行；差异面板和 PR 差异共用，新的差异视图也用它。
- `views/home/list` 的 `MENU` 是首页仓库菜单的命令列表；命令用 `object.projects()` 取得一个或多个仓库，加上 `.many(…)` 才会出现在多选菜单里。
- `views/home/list`：整页是一个只排版可见行的列表；`rebuild` 只在筛选或设置变化时重新整理行，绘制时不再遍历全部仓库。
- `views/home/recap`：工作回顾，打开时占用首页列表的位置。每读完一个仓库就在后台重新整理一次行；选项存在设置的 `recap`，命令行也读取其中的邮箱。`views/release_notes` 是版本说明对话框，从标签、命令和比较页打开。
- `views/home/sourcetree`：预览并导入 `core::sourcetree` 读到的内容，由 `Library::adopt` 一次写入，已有的条目不动；账号交给 `connections::suggest`，填好地址等待令牌，登录成功才保存。
- `views/merge_window`：合并窗口，状态在 `state/merging`。它经 `windows::register_apart` 登记，关闭窗口、退出和更新前由 `closing` 一并询问。
  冲突页和它共用 `state/result_text`（结果编辑器、选择与撤销）和 `views/side_texts`（空行对齐、联动滚动）；不要各写一份。
- `overview`：首页各仓库的状态，最多同时询问 3 个；`core::library`：分组、收藏、别名、备注和顺序，存在设置里。
- `views/settings_dialog`：设置页。`pages` 列出每一类有哪些设置，`parts` 是行、分组和控件，`preview` 用真实的差异控件做预览。
  新增设置时加进 `pages` 对应的分组，并在 `pages::copy` 里带上，否则「恢复默认」会漏掉它；没有接上行为的设置不要放进来。
  暂存按块的序号定位，所以上下文行数只改变显示，不能传给 git。
- `views/trouble`：「遇到麻烦？」。每种情况只是一段说明加一个已有的命令，能不能用由命令自己的条件决定；顶部的提示来自 `RepoState` 已读到的状态，只有锁文件和提交身份另外在后台查一次。新增补救类功能时，在 `GROUPS` 里加一行，文案写进 `trouble.json`。
- `crash`：崩溃报告只写到配置目录的 `crashes/`，消息里引用的内容、登录信息和用户目录都会去掉；原生崩溃（段错误等）不在记录范围内。
- `diagnostics`：诊断包，只在用户要求时生成，保存前全部显示，不上传。设置按名单挑选（`TOLD`、`COUNTED`），没列入的不会带出；新增设置若对排查有用且不含个人信息，再加进名单。
  错误由 `diagnostics::note` 记在内存里（最近 30 条），写进诊断包时才经 `scrub` 清理：只留 Git 和 GitXium 自己的话，引用、路径、地址、已知的引用名和人名都去掉，钩子和服务器的输出整行不留。
  仓库部分来自 `core::facts` 和 `RepoState` 里的数量；`facts` 只读固定名单里的 Git 配置，值不在已知取值里就只写「已设置」。
- `session`：窗口与标签页的会话文件；`closing`：关闭标签页、窗口和退出前的统一检查。
