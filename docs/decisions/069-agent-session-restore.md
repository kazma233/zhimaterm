# ADR-069：Agent 会话恢复与 OSC 7577

状态：已接受（2026-12-04）。扩展 ADR-037/039 的本地格重启恢复：布局与
回滚之外，再恢复**前台 Agent 的会话**，但仍是新 shell + Agent 自己的
resume 语义，不做进程常驻。

## 背景

编码 Agent（Pi、Claude Code、Codex、Grok、OpenCode 等）都把会话保存在
自己的目录里，并提供 `--resume` / `--session` 一类恢复入口。终端重启后
用户要自己记 session id、目录和启动参数，体验断档。

两条约束决定了方案：

- 不能常驻 PTY（ADR-037 的边界），也不能解析整个 Agent transcript（格式
  是各家内部实现，随版本变化）。
- 恢复等于执行外部命令，requirements §7 明确「重启后不自动执行 Shell
  命令」，所以默认必须由用户确认。

2026-11-27 Pi 1.7.0 原生接入 **OSC 7577 Program Resume Protocol**：程序在
`OSC7577_TOKEN` 存在时，自己上报恢复 argv、cwd、pid 与 MAC。这是目前唯一
稳定、带鉴权、跨 Agent 的契约；其余工具还没有原生支持，先用会话文件/
hooks 作为过渡通道（hooks 的显式安装与卸载见后续 ADR 修订/实现）。

## 决策

### 1. 通用通道：OSC 7577

- 每个本地宿主 PTY 生成一条新的 CSPRNG token（43 字符 URL-safe base64），
  只写进 PTY 首个进程环境的 `OSC7577_TOKEN`；WSL/SSH 不设置，避免跨边界
  伪造恢复命令。
- 扫描器在 worker 的 `absorb()` 里、VT 核心之前增量解析并**剥掉** 7577
  序列；必须支持任意 read 分片、BEL/ST 两种结尾、2048 字节上限。两个 VT
  后端因此行为一致，不需要改 alacritty/ghostty 适配层。
- 先验 MAC（SHA-256(body + ":" + token)），再验时间窗（±60 秒）、pid 是
  shell 后代、argv/cwd 格式与长度；MAC 失败不触碰旧记录，MAC 通过但字段
  非法不建立记录。
- 同一 pid 的报告时间必须单调，防旧报告覆盖新会话。

### 2. 记录：按会话编号私有落盘

- 路径 `<config>/agent-sessions/<number>.json`，与会话编号（ADR-039，永
  不复用）绑定；`workspace.json` schema 不变，恢复时按叶的 `number` 取。
- 字段：`version`、`tool`、`session_id`、`cwd`、`resume_argv`、
  `captured_at`、`pid`（运行期 clear 归属）。
- Unix 0600 原子写；Windows 依赖用户配置目录 ACL。记录可能包含启动参数，
  不写进日志、不打印 token。
- 生命周期：接受报告/切换会话立即覆盖；程序 `clear`、用户「忽略」、设置
  关闭时删除；应用退出不删；关格留下的孤儿由启动清理收走。

### 3. 恢复：提示后执行，不自动

- 恢复布局时若记录存在且 cwd 仍存在：shell 从记录 cwd 启动，网格下方
  内联提示「恢复上次的 Agent 会话 · 工具 · cwd · id」。
- 用户点「恢复」后，视图只把记录交给 worker；worker 用白名单折算固定模板
  （M1 的模板范围见 2026-12-05 修订），写成 PTY 输入。M1 不执行带额外限制
  参数的原始 argv——那会丢失工具限制、放大权限；带自定义参数的记录只展示
  原因，不提供自动恢复。
- 用户点「忽略」删除记录；不恢复时不自动换目录、不静默启动别的会话。
- 设置「重启后提示恢复 Agent 会话」默认开：只记录元数据，恢复仍要确认；
  关掉时停止记录并清空目录。

### 4. 过渡通道（后续）

Claude Code/Codex/Grok/OpenCode 目前可用的 session id 来源不同（hooks
`session_id`、`session_index`/rollout、`GROK_SESSION_ID`、OpenCode plugin
或 SQLite）。这些只作为**零配置兜底**；精确 hooks 必须由用户在设置页
显式点击安装，应用不得主动写配置、自动更新或静默改装，且必须支持卸载与
冲突检测。具体安装契约另行实现。

### 5. 边界

- 仅本地宿主格。SSH 的会话在远端，WSL 的进程与环境在子系统，tmux/screen
  可能过滤未知 OSC 且会复用宿主环境变量；都不在 M1 范围。
- 不恢复旧进程、不恢复 transcript、不恢复 Agent 内部工具状态；只恢复
  Agent CLI 自己支持的会话。
- 不把 `--continue`/`--last` 当恢复命令：多格同 cwd 会串会话。

## 后果

- Pi 1.7+ 开箱即用：重启后点一次「恢复」回到原会话；不点则保持普通 shell。
- 其他 Agent 在接入 7577 前需要后续适配器；在此之前只能靠会话文件或
  用户显式安装 hooks，且可能降级为「不恢复」。
- 记录文件是明文（0600）：只含 session id、cwd 与启动参数，不含对话正文；
  关闭开关即清空。
- 关掉/崩溃时最后一条记录可能保留，下次启动会再次提示；用户忽略后删除。

## 验证

- `cargo test -p zhimaterm-session program_resume`：规范测试向量（Neovim/
  lazygit）、错误 MAC、过期时间、非法 cwd/argv、分片、BEL/ST、超长丢弃。
- `cargo test -p zhimaterm-session agent`：记录命名、模板白名单、私有文件
  读写与旧字段兼容。
- `cargo test -p zhimaterm-session agent_resume`：非本会话进程树的 pid 被
  拒绝、同一 pid 时间单调、`captured_at` 取接受时间、运行中开关记录。
- `cargo test -p zhimaterm-app workspace`：按编号取记录、孤儿清理、设置关闭
  清空；恢复时优先记录 cwd。
- 手工：Pi 1.7 问答后退出应用 → 重启 → 提示 → 恢复 → 原会话继续；Pi
  正常退出后记录消失；带 `-t` 限制的 Pi 不提供自动恢复。
- 三平台收尾：`cargo fmt` + `cargo clippy --workspace --all-targets` +
  `cargo test --workspace`。

## 修订（2026-12-05）：白名单范围、子进程环境变量与记录时间

- **白名单覆盖五种基础恢复形式**，不止 Pi：`pi --session <id>`、
  `claude --resume <id>`、`codex resume <id>`、`grok --resume <id>`、
  `opencode --session <id>`。记录只由工具自报的 argv 生成，模板必须与自报
  argv 完全一致才会执行，终端不凭猜测拼命令。除 Pi 外的四种目前不发
  7577，模板处于休眠，待其原生接入后自动生效。
- 本地宿主 PTY 的首个进程环境除 `OSC7577_TOKEN` 外还带 `ZHIMATERM_PANE_ID`：
  该格的会话编号，与记录文件名 `<number>.json` 是同一个数。它是 §4 所述
  hook 契约把事件关联回格的预留键；契约落地之前终端自身不读取它。
- `captured_at` 是终端接受报告的本地时间，不是程序自报的 `time`（后者只
  用于时间窗与单调性校验）。

## 修订（2026-12-05）：hook 过渡通道落地与恢复边界

- **hook 不写 `agent-sessions`**：Claude Code/Codex/Grok/OpenCode 的 hook
  只写 `<config>/agent-hooks/<number>.json`（`set`/`clear`，私有原子写）。
  7577 记录由 worker 独占；hook 状态由 helper 与应用共用一把跨进程锁
  `<config>/agent-hooks/.lock`，运行期的 set/clear、忽略、清空与总开关都在
  锁内，避免旧 `SessionEnd` 删掉新 `SessionStart`，也避免关闭开关后在清理
  之后写回；启动孤儿清理发生在任何 Agent 启动之前。
  `ZHIMATERM_PANE_ID` 之外，本地宿主 PTY 还注入 `ZHIMATERM_AGENT_HOOKS=1`；
  helper 在锁内检查 `<config>/agent-hooks/enabled`，运行中关掉设置后旧进程
  也写不进。
- **hook 配置必须显式安装，检测只作提示**：设置页逐工具提供“安装/修复 /
  卸载”，CLI 为 `agent-hooks install|uninstall|status [--tool <id>]`。应用
  启动/升级不自动改写工具配置；配置文件解析失败或形态不属于本应用时拒绝
  写入/删除。Claude/Codex/Grok 合并 JSON（Grok 的独立文件也合并，不覆盖
  用户条目），OpenCode 写 `plugins/zhimaterm-agent.js`（server 共享时按格
  归属只能尽力而为）。
- **ownership 用显式标记**：helper 命令带 `--owner zhimaterm`；Claude 的
  exec form 按 `args` 精确匹配，Codex/Grok 按 command 结构匹配，不用
  `contains("agent-hook")`。早场安装留下的无 `--owner` 精确旧形状会在
  安装/卸载时迁移，避免双份 handler。卸载无匹配时不重写用户文件；OpenCode
  plugin 不是本应用生成的形态时拒绝覆盖或删除。
- **hook 恢复使用基础模板**：hook 输入只有 session id/cwd，没有启动参数；
  M2 不读取进程树，因此恢复命令仍为 `claude --resume <id>` 等基础形式，
  设置页明确提示“可能丢失自定义启动参数”。业界（cmux 的基础 resume、tty7
  的原 flags 回放、herdr-agent-resume/herdr-wake 的 flag 重建）并不统一；
  本仓选择先保证可恢复和不执行任意命令。后续若改为读取 argv，必须先定义
  allowlist、安全 quoting 与“读不到就不提供一键恢复”的降级口径。
- **恢复选择**：7577 与 hook 都按 `captured_at` 取最新，时间相同才让 7577
  优先（它有 token/MAC/pid 校验）。最新记录即使 `simple_resume_command()`
  为 `None` 也展示“自定义参数，手动恢复”，不回退到更旧的可恢复会话。
  当选中的 7577 记录不晚于 hook 时，应用清掉过期 hook 兜底，避免 Pi 正常
  退出后旧 Claude 提示回魂。hook 的 Clear 不要求 cwd 仍存在；Set 才要求
  绝对且存在的目录。
- **卸载/关闭**：卸载 hooks 只清 hook 状态，不删 Pi 的 7577 记录；关闭设置
  清 hook 状态并撤下 UI 提示；7577 worker 在关闭后不再接受 Set 报告。总开关
  写入失败必须在设置页报错，不能只写日志。
- **OpenCode 可靠性**：plugin 的 `spawn` 挂 `error`/stdin error 监听；
  `session.deleted` 无 cwd 也发 Clear；`session.updated` 按 (session, cwd)
  去重。共享 server 的格归属仍按尽力而为验收。
- **外部配置权限**：安装/卸载保留原文件 mode；新文件按 0600 创建；符号
  链接写穿目标，不把 dotfiles 链接替换成普通文件。
- 实测记录见 `docs/context/agent-hooks-experiment.md`；WSL/SSH 仍不注入
  hook 环境，Agent 恢复与 WSL cwd 均不在本修订范围。

## 修订（2026-12-05，ADR-071）：hooks 安装区独立成「Agent hooks」页

hook 过渡通道落地时，安装区住在设置表单的「会话记录」节：每个工具一行
「工具：状态 · 路径」加恒在的「安装/修复」「卸载」两个按钮，注意事项合成
一段说明。设置模态改左右分栏（ADR-071）后，Agent 会话恢复开关与安装区独立
成第五类「Agent hooks」，页面按状态先行：每个工具一张行卡片，彩色状态标签
（已安装绿 / 未安装灰 / 部分安装黄 / 配置冲突红），动作按状态出现——未安装
只给「安装」，已安装只给「卸载」，部分安装与配置冲突给「修复」「卸载」；
本机没检测到的工具标「未检测到」，Codex 的信任提示写在它自己那一行。
「显式安装、检测只作提示、只动本应用条目」与 CLI 形态不变；页面设计见
ADR-071 第 8 节。

## 修订（2026-12-06，ADR-071 修订）：页面说明改为悬停展示

Agent hooks 页铺开的说明段收进说明按钮：装 hook 的作用与「可能丢失自定义
启动参数」的提示在页面标题后的 ⓘ 里，「只添加本应用条目」的边界与「未检测到」
的含义在「工具」后的 ⓘ 里——第 4 节要求设置页明确提示该限制，口径不变，
只是不再占页面行数。Codex 装好前的信任提示是按状态出现的待办，仍写在它
自己那一行。
