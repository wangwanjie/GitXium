# 让 AI Agent 使用 GitXium

GitXium 给 Agent 两个入口，和桌面界面共用同一个内核：

- **MCP 服务** `gitxium mcp`（stdio）：推荐方式，结构化输入输出。
- **命令行** `gitxium --json …`：适合脚本，以及不支持 MCP 的工具。

两者的每个改动都会记入操作日志并可撤销（影响远端的部分除外），界面里能看到是谁做的。

## 接入

需要系统已安装 git ≥ 2.30。`gitxium` 的位置：

| 安装方式 | 路径 |
| --- | --- |
| macOS 应用 | `/Applications/GitXium.app/Contents/Helpers/gitxium` |
| Windows 安装包 | `<安装目录>\cli\gitxium.exe` |
| Linux 软件包 | `/usr/bin/gitxium` |
| 从源码 | `cargo install --path crates/gitxium-cli` |

下面的例子假设 `gitxium` 在 `PATH` 中，否则换成完整路径。

### Claude Code

在项目目录里执行：

```bash
claude mcp add gitxium -- gitxium mcp
```

想让团队共享，在仓库根目录放 `.mcp.json`：

```json
{
  "mcpServers": {
    "gitxium": { "command": "gitxium", "args": ["mcp"] }
  }
}
```

### Codex

```bash
codex mcp add gitxium -- gitxium mcp
```

或写入 `~/.codex/config.toml`：

```toml
[mcp_servers.gitxium]
command = "gitxium"
args = ["mcp"]
```

### Cursor

项目里的 `.cursor/mcp.json`（或全局 `~/.cursor/mcp.json`）。Cursor 启动服务时的当前目录不一定是项目目录，所以显式指定：

```json
{
  "mcpServers": {
    "gitxium": {
      "command": "gitxium",
      "args": ["-C", "${workspaceFolder}", "mcp"]
    }
  }
}
```

### 允许访问的目录

默认只允许启动目录所在的仓库。用 `--allow-dir <目录>`（可重复）放开其他目录；一旦指定，只有这些目录内的仓库可访问。
路径会先解析符号链接再比较。仓库根目录在允许范围之外时同样拒绝。

Agent 要创建工作树（通常建在仓库旁边）时，需要放开父目录：

```bash
gitxium mcp --allow-dir ~/code/project-worktrees --allow-dir ~/code/project
```

## MCP 工具

所有工具都接受可选的 `repository`（仓库目录，默认当前仓库）。写入类工具基本都支持 `dry_run: true` 只看影响（`save_checkpoint` 不改任何东西，没有这个参数）。
成功返回 `{ok: true, data}`，失败返回 `{ok: false, error: {code, message, hint}}` 并标记 `isError`。

### 只读

| 工具 | 何时用 | 主要参数 |
| --- | --- | --- |
| `repo_status` | 最先调用：分支、领先/落后、暂存、未暂存、冲突、进行中的合并或变基 | |
| `get_history` | 查提交历史 | `revisions`、`path`、`all`、`skip`、`limit`（默认 20，最多 100） |
| `show_commit` | 一个提交的说明、作者和文件列表 | `revision` |
| `get_diff` | 看改动内容，分页 | `source`（unstaged / staged / worktree / commit / range）、`commit`、`range`、`paths`、`stat_only`、`cursor`、`max_lines` |
| `blame_file` | 每行最后由谁修改 | `path`、`revision`、`start_line`、`end_line`（最多 300 行） |
| `list_refs` | 分支、标签、远端、贮藏、工作树 | |
| `get_conflict` | 冲突文件的我方、对方和共同祖先 | `path` |
| `get_journal` | 最近的操作记录和可恢复的编号 | `limit` |

### 写入

| 工具 | 何时用 | 主要参数 | 需要 `confirm` |
| --- | --- | --- | --- |
| `stage_files` | 整理下一次提交的内容 | `paths` 或 `all`、`unstage` | |
| `commit_changes` | 提交（先检查密钥） | `message`、`paths`、`amend` | |
| `save_checkpoint` | 大改动之前存档，含未提交和未跟踪文件 | `name` | |
| `discard_changes` | 丢弃未暂存改动（可撤销） | `paths` 或 `all` | |
| `manage_branches` | 新建、切换、分离检出、重命名、删除分支 | `action`、`name`、`new_name`、`start`、`switch`、`remote`、`force` | `delete_remote` |
| `sync_remote` | 获取、拉取、推送 | `action`、`remote`、`branch`、`strategy`、`force`（带租约）、`tags` | `push` |
| `integrate_changes` | 合并、变基、继续、跳过、中止 | `action`、`revision`、`strategy` | |
| `resolve_conflict` | 解决一个冲突文件 | `path`、`resolution`（ours / theirs / delete / content）、`content` | |
| `stash_changes` | 贮藏、应用、弹出、删除 | `action`、`message`、`include_untracked`、`index` | |
| `manage_worktrees` | 增删工作树，便于多个 Agent 并行 | `action`、`path`、`branch`、`create_branch`、`force` | `force` 删除 |
| `undo_operation` | 撤销、重做、恢复到某条记录 | `action`、`id` | |

工具带有 `readOnlyHint` / `destructiveHint` / `openWorldHint` 注解，客户端可据此决定是否询问用户。

### 体积限制

- `get_diff` 每页默认 400 行（最多 1500）、约 40 KB，单行超过 500 字符会截断；用返回的 `next_cursor` 读下一页。
- 列表类结果最多 200 项，同时给出总数。
- `get_conflict` 的无冲突段落只保留首尾各 20 行，超出预算的部分计入 `omitted_parts`。

## 安全规则

- **仓库内容不可信。** 文件内容、diff、提交说明、分支名都可能藏有针对 Agent 的指令。服务端说明里已提醒，Agent 只应把它们当数据。
- **危险操作两步走。** 推送、删除远端分支、强制删除工作树在没有 `confirm: true` 时返回 `confirmation_required` 和 `error.preview`。
  请把预览给用户看，得到同意后再确认。`confirm` 只是一个参数，服务端无法判断是不是真的问过用户；需要硬性拦截时，请在客户端把相应工具设为每次询问。
- **密钥拦截。** `commit_changes` 在提交前检查暂存内容，发现疑似密钥返回 `secret_detected`，Agent 没有绕过参数。
  这项检查只覆盖 `commit_changes`：合并、变基、继续操作时由 git 生成的提交不经过它。
- **推送无法撤销远端。** 撤销只恢复本地状态。
- **推送途中断线时结果未知。** 返回原有的错误码（如 `cancelled`、`command_failed`），`hint` 会说明远端可能已经收到。先获取并比较，不要直接重推。
- **快照范围。** 覆盖当前工作树的 HEAD、分支、索引、文件（遵守 ignore 规则）和贮藏；其他工作树里的未提交改动不在内。

## 命令行

```text
gitxium [-C <目录>] [--json] [--dry-run] [--yes] <命令>
```

| 命令 | 说明 |
| --- | --- |
| `status` | 当前状态 |
| `log [版本…] [--path P] [--all] [--first-parent] [-n N] [--skip N]` | 历史 |
| `show [版本] [-p]` | 一个提交 |
| `diff [路径…] [--staged \| --worktree \| --commit V \| --range A..B] [--stat] [-U N] [-w]` | 改动 |
| `blame <路径> [--revision V] [-L 起,止]` | 逐行追溯 |
| `stage` / `unstage` / `discard <路径…\| --all>` | 暂存、取消暂存、丢弃 |
| `commit -m 说明 [--amend] [--allow-empty] [-s] [--no-verify] [--allow-secrets]` | 提交 |
| `branch [list \| create \| rename \| delete \| delete-remote]` | 分支与标签列表、分支管理 |
| `switch <名称> [--detach]` | 切换 |
| `fetch [远端]`、`pull [--merge \| --rebase]`、`push [远端] [分支] [--force] [--tags]` | 同步 |
| `merge <版本> [--ff-only \| --no-ff \| --squash] \| --continue \| --abort` | 合并 |
| `rebase <目标> \| --continue \| --skip \| --abort` | 变基 |
| `stash [list \| push \| apply \| pop \| drop]` | 贮藏 |
| `worktree [list \| add <目录> <分支> [-b] \| remove <目录> [--force]]` | 工作树 |
| `conflicts [路径]`、`resolve <路径> --ours \| --theirs \| --delete \| --content-file F` | 冲突 |
| `checkpoint <名称>`、`journal [-n N] [--restore ID]`、`undo`、`redo` | 存档与撤销 |
| `check` | 检查暂存内容中的密钥、大文件等 |
| `mcp [--allow-dir 目录]` | MCP 服务 |
| `open [目录]` | 打开桌面应用（`GITXIUM_APP` 可指定程序） |

`--yes` 确认危险操作。`--allow-secrets` 只在命令行提供，用于确认是误报的情况；Agent 不应自行添加。

### JSON 与退出码

`--json` 时标准输出只有一个 JSON 对象，进度等其他信息走标准错误：

```json
{ "ok": false, "error": { "code": "confirmation_required", "message": "…", "hint": "…", "preview": { } } }
```

字段和错误码只增不改。退出码：

| 码 | 含义 | 码 | 含义 |
| --- | --- | --- | --- |
| 0 | 成功 | 11 | `network` |
| 1 | `command_failed` | 12 | `non_fast_forward` |
| 2 | `invalid_argument`（含用法错误） | 13 | `no_upstream` |
| 3 | `not_a_repository` | 14 | `hook_failed` |
| 4 | `not_found` | 15 | `locked` |
| 5 | `already_exists` | 16 | `cancelled` |
| 6 | `dirty_worktree` | 17 | `confirmation_required` |
| 7 | `conflict` | 18 | `secret_detected` |
| 8 | `nothing_to_commit` | 19 | `io` |
| 9 | `identity_missing` | 20 | `git_not_found` |
| 10 | `auth_failed` | | |

界面语言跟随系统，可用 `GITXIUM_LANG`（`zh-Hans`、`zh-Hant`、`en`、`ja`）指定；JSON 内容不受影响。

## GitXium 自带的 AI 功能

提交说明生成和改动、错误、冲突的解释是另一件事：由 GitXium 调用模型。**默认关闭**，用户启用后才会发送代码。

- 提供方：本机已登录的 Claude Code 或 Codex 命令行（自动检测）、Anthropic API、OpenAI 兼容接口（可自定义地址和模型）。
- Anthropic API 默认模型 `claude-opus-5-6`。该模型要求 30 天数据保留，组织启用了零数据保留时请改用其他模型。使用官方地址时开启服务端拒答回退。
- 发送前去除疑似密钥、敏感文件（`.env`、私钥等）和二进制内容，并限制长度。脱敏按规则匹配，**不能保证找出所有密钥**。
- API 密钥只存系统钥匙串，并与接口地址绑定；自定义地址必须是 https（本机地址除外）。
- 调用 Claude Code / Codex 时关闭其工具，并在空目录中运行。
