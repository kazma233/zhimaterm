# Agent hooks 实机实验（2026-12-05）

范围：Claude Code、Codex、Grok、OpenCode 的 hook 输入、安装位置与恢复入口。
实验在 Windows 上使用隔离的临时目录/项目级配置，只记录 hook 的 stdin 与
关键环境变量，没有读取或输出任何凭据。

版本：

| 工具 | 版本 |
| --- | --- |
| Claude Code | 2.1.185 |
| Codex CLI | 0.172.0 |
| Grok | 1.0.98 |
| OpenCode | 2.4.3 |
| Pi | 1.7.0 |

## 实测载荷

### Claude Code

配置：`--settings <临时 settings.json>`，`SessionStart` / `SessionEnd`
command hook；用 `claude --init-only` 触发，不调用模型。

```json
{
  "session_id": "406ff56a-adf9-4c6b-89a8-1397ca34abf2",
  "transcript_path": "C:\\Users\\tester\\.claude\\projects\\...\\406ff56a-....jsonl",
  "cwd": "C:\\...\\zhima-hook-exp",
  "hook_event_name": "SessionStart",
  "source": "startup"
}
```

结论：

- `session_id` 与 `cwd` 足够生成 `claude --resume <id>`。
- hook 没有 `pid`，也没有启动参数。
- `--init-only` 会依次触发 `SessionStart`、`SessionEnd`，适合无模型实验。

### Codex

配置：项目 `.codex/hooks.json`。项目配置未信任时 hook 不加载；
`codex exec --trust` 后才运行。非 managed hook 还需要在 Codex `/hooks`
里 review/trust（或在单次自动化里显式 `--dangerously-bypass-hook-trust`）。

```json
{
  "session_id": "01a243be-1c0b-7470-a1ee-82259a4b0c08",
  "transcript_path": null,
  "cwd": "C:\\...\\proj-codex",
  "hook_event_name": "SessionStart",
  "model": "gpt-6-sol",
  "permission_mode": "bypassPermissions",
  "source": "startup"
}
```

结论：

- `session_id` 与 `cwd` 足够生成 `codex resume <id>`。
- 同样没有 `pid`/启动 argv；`permission_mode` 只反映当前权限模式，不能
  代替完整启动参数。
- 项目 hook 的信任步骤必须在产品 UI 里说明；应用不能代替 Codex 做 review。

### Grok

配置：项目 `.grok/hooks/zhima.json`，`SessionStart` / `SessionEnd`。
`SessionEnd` 实测载荷：

```json
{
  "hookEventName": "session_end",
  "sessionId": "01a243be-4eac-7bb0-9c9c-8dee9e508b2a",
  "cwd": "C:\\...\\proj-grok",
  "workspaceRoot": "C:\\...\\proj-grok",
  "transcriptPath": "C:\\Users\\tester\\.grok\\sessions\\...",
  "permissionMode": "bypassPermissions",
  "reason": "shutdown",
  "hook_event_name": "SessionEnd",
  "session_id": "01a243be-4eac-7bb0-9c9c-8dee9e508b2a"
}
```

环境变量实测包含 `GROK_SESSION_ID`、`GROK_HOOK_EVENT`、
`GROK_WORKSPACE_ROOT`。结论：`grok --resume <id>` 所需信息齐全；Grok 合并
`~/.grok/hooks/*.json`，适合写独立文件，不碰其他 hook。

### OpenCode

OpenCode 2.4.3 的全局/项目 plugin 实际加载点是 `plugins/`（复数），且默认
导出对象需要 `{ id, setup }`；`setup(ctx)` 里通过
`ctx.event.subscribe` 收到事件。实测事件（节选）：

```json
{
  "type": "session.created",
  "location": { "directory": "C:\\...\\proj-opencode" },
  "data": { "sessionID": "ses_dbc3f7fc6ffe4iuLsbaexKu4NK" }
}
```

结论：

- plugin 是 server 侧进程，不是每格一个；`ZHIMATERM_PANE_ID` 只有在
  server 由该 TUI 启动并继承环境时才可用。多个 TUI 共享 server 时，格归属
  不可靠，因此 OpenCode 先按“尽力而为”实现，不承诺多格精确恢复。
- 需要过滤 `data.parentID`，否则子会话也会被当成可恢复会话。

## 业内做法与 argv 问题

同类工具的做法并不统一：

- **cmux**：hook 记录 session id、surface id、cwd 和一份 sanitized launch
  command；恢复时运行 `claude --resume <id>`、`codex resume <id>` 等原生
  resume 命令。它不是把完整启动命令行原样回放。
- **tty7**：明确“replay original launch flags”，恢复命令会带回原有启动
  flag（例如 `claude --dangerously-skip-permissions --resume <id>`）。
- **herdr-agent-resume**：保存 session id、folder、launch flags；只保留
  `KEEP_FLAGS` 里的安全 flag，读取 `/proc`，因此 macOS 上 flags 暂时不回来。
- **herdr-wake**：从 agent 当前规则重建 resume 命令，强调“never replays a
  cached command line”；默认恢复 permission-bypass flag，但提供
  `restore_bypass = false` 关闭。

因此“读不到启动 argv 就不提供一键恢复”不是行业统一做法；常见做法是：

1. 只恢复 session id + 基础 resume 命令（cmux 一类）；
2. 读得到 argv 时按 allowlist 回放 flag，读不到就降级（herdr-agent-resume）；
3. 明确回放原始 flag，并把绕过权限的 flag 交给用户配置（tty7/herdr-wake）。

读不到 Agent 启动 argv 的典型情况：

- hook/plugin 运行在 **共享 server/daemon**，不是该 TUI 的子进程（OpenCode
  多 TUI、Codex app-server、Claude 的 IDE/远程会话）；
- Agent 由 **wrapper/解释器** 启动（`node .../claude.js`、`npx`、版本管理器
  shim），进程名不是工具名，祖先链里找不到可识别的 agent；
- hook 进程在 **受限沙箱** 里，看不到父进程命令行（容器、Flatpak/Snap、
  平台权限/受限 PEB）；
- **远端/容器/WSL/SSH**：宿主看不到子系统或远端的进程表；
- Agent 在 hook 触发前已经退出/`exec` 掉，或进程表竞态回收；
- 平台只提供进程名、不提供 argv（例如某些 macOS 场景的 `/proc` 替代方案）。

本仓当前选择：hook 记录只保存 session id/cwd，恢复使用白名单基础模板；
设置页明确提示“可能丢失自定义启动参数”。这是**显式安装的降级通道**，
不与 7577 的精确 argv 校验等价。若以后要收紧，可增加“读得到 agent argv
且与基础形式一致才允许一键恢复”，读不到就显示“手动恢复”；这需要补
`zhimaterm-local::probe` 的父进程 argv 能力，并接受 macOS/Windows 的差异。

## 本仓落地

- 状态文件：`<config>/agent-hooks/<会话编号>.json`，与
  `<config>/agent-sessions/<编号>.json` 分开。7577 与 hook 按 `captured_at`
  取新，时间相同才让 7577 优先；最新记录即使只能手动恢复也展示，不回退到
  更旧的可恢复会话。
- 单写者：helper 与应用共用 `<config>/agent-hooks/.lock`；set/clear、忽略、
  清理与总开关在同一临界区。Clear 只按 tool + session 条件删除；Set 的 cwd
  必须是存在的绝对目录，Clear 不要求 cwd。
- helper：`zhimaterm agent-hook --tool <claude|codex|grok|opencode>`，从
  stdin 读 hook JSON，写私有状态；`SessionEnd` 只清同一工具同一 session。
- 安装：`zhimaterm agent-hooks install|uninstall|status [--tool <id>]`，设置页
  逐工具提供安装/修复与卸载；检测只作提示，未检测到也允许显式安装。只动
  带 `--owner zhimaterm` 标记的条目；早场无该标记的精确旧形状会迁移；卸载
  无匹配不重写用户文件。
- 安装形状：Claude 用 hook 的 exec form（`command` + `args`），绕开
  Windows 上 WSL/Git Bash/cmd/PowerShell 的路径差异；Codex/Grok 写 command
  字符串，Windows 上经 `powershell.exe` launcher，Unix 上 shell single-quote；
  Grok 的独立 JSON 文件与用户条目合并，不整文件覆盖。
- OpenCode plugin：`spawn` 挂 error 监听；`session.deleted` 无 cwd 也发
  Clear；`session.updated` 按 (session, cwd) 去重。
- 总开关：`<config>/agent-hooks/enabled`；设置关闭时 helper 在锁内直接退出，
  运行中的旧 Agent 也无法继续写。卸载只清 hook 状态，不删 7577 记录。
- 外部工具配置：安装/卸载保留原 mode，新文件 0600；符号链接写穿目标。
- 未实现：OpenCode 多格精确归属、hook 的启动 argv 回放、WSL/SSH。

## 复现命令

```text
cargo test -p zhimaterm-session agent_hook
cargo test -p zhimaterm-app workspace
cargo run --bin zhimaterm -- agent-hooks status
```

真实 hook 复现需要临时项目配置与 `ZHIMATERM_PANE_ID`；不要把带凭据的真实
用户配置复制进测试目录。
