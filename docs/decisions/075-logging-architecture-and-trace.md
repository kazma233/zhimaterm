# ADR-075：日志架构与编排追踪

- 状态：已接受
- 日期：2026-12-18
- 关联：[ADR-068](068-crash-diagnostics.md)（进程诊断日志与 panic 报告，本文修订其级别控制与行格式）、[ADR-044](044-overlay-stack-and-modal-view.md)（浮层栈与回壳更新）、[ADR-007](007-module-boundaries.md)（诊断归 base）、[ADR-002](002-ssh-and-sftp-safety.md)（凭据与日志边界）、[ADR-071](071-settings-section-navigation.md)（设置分类）

## 背景

ADR-068 落了「每次运行一份应用日志 + panic 报告」，但管线只有最简形态，排障时反复卡在同一类缺口上：

1. **只有一个全局级别**。`ZHIMATERM_LOG` 对所有 target 一视同仁：要看自己代码的 debug，就得连 gpui / alacritty_terminal / wgpu 的 debug 一起收；反过来想单独留一组面包屑也没有入口。
2. **日志行没有身份**。行里不带线程；全部会话 worker 同名 `zhimaterm-session`，多开会话时 `session.failed` 说不清是哪一个。
3. **事件是扁平字符串，没有上下文**。重入类 panic（gpui「cannot update X while it is already being updated」）的现场只有守卫消息与调用栈：release 只有行号表，闭包与异步状态机的帧对不上业务动作名，报告里看不出「外壳当时正在做什么」。两份排障记录（死会话裸键失焦、叠放模态滚动失效）都是靠临时打印与对照实验定位的，缺的正是「谁在什么时候动了外壳」的序列。
4. **覆盖不均**。会话建立与失败有日志，会话正常退出、自动重连决策、跳板桥与端口转发的失败、回滚落盘失败、钥匙串读取失败没有任何诊断痕迹（插入点见 §10）。

门面现状：全仓与全部直接依赖（gpui、alacritty_terminal、wgpu 系）都只说 `log`；`tracing` 仅作为 Linux 平台依赖链的间接依赖存在，无代码使用。

## 决策

### 1. 单门面、单管线

日志只走 `log` 门面，全进程唯一的 logger 在 `zhimaterm_base::diagnostics`：自有代码与依赖的记录经同一条管线过滤、加上下文、落盘。

不引入 `tracing`：生态的标准答案是它，但本仓的依赖全部只发 `log` 记录，采用它意味着第二门面、`tracing-log` 桥接与约十个新 crate；而本仓需要的三件事——按 target 过滤、运行时改过滤、带嵌套上下文的 span——在现有管线上以数百行即可闭合。调用点只有三十余处，日后真要迁移也是机械替换。

### 2. 两个正交的轴：级别与通道

- **级别**回答「多严重」，用 `log` 的五档，语义固定如下（新增日志先对号入座）：

  | 级别 | 语义 | 量级要求 | 例 |
  |---|---|---|---|
  | error | 操作失败且用户可见或功能受损，需要人跟进 | 一次故障一条 | 会话建立失败、worker panic、网格绘制失败 |
  | warn | 发生了降级、回退或重试，功能仍可用 | 同上 | 字体回退、hook 门控写失败、Agent 记录写失败 |
  | info | 生命周期事实：进程、会话、设置的起止 | 人的操作速率，一次动作至多几条 | app.start / exit、session.spawn / exit |
  | debug | 排障细节，默认不落盘 | 诊断动作速率 | 连接分阶段、重连决策、转发事件、编排追踪 |
  | trace | 逐帧 / 逐字节级，目前无调用点 | — | — |

- **通道**回答「哪一类信息」，即 target。自有代码用 `zhimaterm_<域>`（`zhimaterm_app` / `zhimaterm_session` / `zhimaterm_terminal` / `zhimaterm_local` / `zhimaterm_ui` / `zhimaterm_diagnostics`），按信息种类而非所属 crate 划分的通道另起名（`zhimaterm_trace`）；依赖保持上游 target（`gpui`、`alacritty_terminal`、`ghostty`）。
- 事件名用 `名词.动词`（点分）或单个名词短语，字段一律 `key=value` 追加在后面，与既有写法一致。

### 3. 过滤：启动看环境，运行时按通道改

`ZHIMATERM_LOG` 沿用环境变量惯例，支持逗号分隔的多条指令：

```
[级别][,target=级别]...
ZHIMATERM_LOG=info
ZHIMATERM_LOG=debug
ZHIMATERM_LOG=info,zhimaterm_session=debug,zhimaterm_trace=debug
```

- 裸级别是其余 target 的默认；`target=级别` 按 `::` 路径段前缀匹配（`zhimaterm_ui` 同时命中 `zhimaterm_ui::font`），多条命中取最长。
- 非法级别按 `info`（ADR-068 口径不变），但生效后写一条 warn 指名是哪条指令、按什么生效——配置写错不该静默。
- 每份日志开头写一条生效的过滤配置（默认级别与全部指令），事后看文件就知道当时放了什么进来。
- 运行时可对单个 target 覆盖（`diagnostics::set_target_level`）：`Some(级别)` 盖过环境指令，`None` 撤掉覆盖、回落到环境指令。全局 max level 随之同步。

### 4. 日志行带线程与 span 上下文

一行一条记录不变，列扩展为：

```
<本地时间带时区> <级别> [<线程>] <target>: <span 链>: <消息>
```

- 线程：线程名，无名线程用进程内递增的 `#<序号>`；每个线程只解析一次。
- span 链：当前线程在途 span 自外向内 `名字{字段}`，用 ` › ` 连接；没有在途 span 时省略这一段。一行自带完整上下文，单独 grep 或只看 panic 报告的尾部一百行也能归因。

### 5. span：上下文恒在，详略受控

`zhimaterm_base::span!(target, name, 字段…)` 返回 RAII 守卫：

- **创建即入栈，不看开关**：线程本地的 span 栈恒随真实调用嵌套，栈里的帧是 §4 的上下文来源，也是 §6 的 panic 快照来源。成本是一次 TLS 压栈与一次小字符串分配，所以 span 只放在人的动作速率的路径上。
- **进出两行受级别过滤**：`→ name 字段` 与 `← name elapsed=…` 以 debug 级写到 target，通道没放开时不落盘；展开中退出的 span，结束行带 `(panicking)`。
- 守卫 `!Send`，不得跨 `.await` 持有——挂起期间帧仍留在栈里，同线程其他任务的行会被戴上错误的上下文。跨挂起的阶段用事件在边界分别打点。
- 退出按创建逆序；内层未结束就退出外层（`mem::forget` 之类）时一并出栈，不留悬空帧。每帧带身份：外层先退出后，迟到的旧守卫只认自己的帧，不动同一位置上的新帧。

### 6. panic 报告带 span 快照

panic hook 在展开前读取本线程的 span 栈，报告新增 `spans:` 段（自外向内，带进入至今的时长）。与 §5 合起来：**追踪开关关着，报告也写得出「外壳当时正在做什么」**。hook 仍不经过 logger 的锁。

### 7. 编排追踪通道 `zhimaterm_trace`

外壳与界面层的编排动作在入口打 span、在关键分叉打事件，统一走 `zhimaterm_trace`：

- span：回壳更新 `update_app`、标签激活 `activate`、开会话 `open_session`、分屏 `split`、关格 `close_pane`、关会话 `close_session`、工作区恢复 `restore_workspace`、设置应用 `apply_settings`；
- 事件：侧栏点击 `sidebar_click`、拖拽换位 `drop_session`、对话框应答 `dialog_answer`、WSL 管理页的呼出与选发行、入栈钩子 `overlay_on_open_hook`、自动重连发起 `reconnect_start`；浮层栈的入栈 / 出栈 / 推迟动作由 `ui::overlay` 的原语自带（`overlay_open` / `overlay_close` / `overlay_deferred_action`）。

约定：

- 字段只取结构值：下标、计数、布尔、枚举名、会话编号。不取标题、cwd、主机、用户、命令、终端内容（ADR-068 §5、ADR-002）。
- 周期性路径只在有事可做时打点：会话回收每 250ms 一拍，空拍不写，收到结束态才以 `reap{ended=N}` 起一个 span。
- 通道默认关（debug 级，默认级别 info 放不进来）。两个入口等价：设置「诊断」页的开关（默认关，应用即生效，启动按保存值预置）或 `ZHIMATERM_LOG=debug` / `zhimaterm_trace=debug`。开关每次切换写一条 info（`trace_log.set_enabled`），事后能圈出排查窗口；设置值没动的「应用」不重复写。

### 8. 会话身份用「会话编号」

会话 worker 线程入口挂根 span `session{number=N}`（N 即会话编号 `SessionConfig::number`：外壳的累计计数，回滚文件与工作区叶用它落盘，重连沿用），线程上的全部日志——含依赖库的——自带这个上下文；`session.spawn` 与新增的 `session.exit` 带 `number=`、结果（`ok` / `failed` / `panic`）与存活时长。线程名保持 `zhimaterm-session` 不变：部分平台对线程名有长度截断，不靠它承载身份。

### 9. 落盘与保留不变，不引入缓冲与后台写线程

沿用 ADR-068 §2 / §4：每次运行一份、逐条写后 flush、单文件 8 MiB 封顶、app 与 panic 各留最近 20 份、失败只停写。原生 abort 不给进程收尾机会，内存环形缓冲与后台写线程都会丢最后一段；而 info 量级下同步写的成本可以忽略。verbose 通道靠 §7 的量级约定约束，不靠缓冲。

### 10. 已知缺口（本文只记账，补齐落地见修订段）

按盘点，下列状态变化曾无诊断痕迹；均已按同日修订段补齐，字段守 §7 的白名单：

- SSH 连接分阶段（TCP / 握手 / 主机信任 / 认证尝试 / 通道 / PTY / shell）只在最终失败时有一条扁平的 anyhow 链（`transport/ssh/mod.rs` 的 `open`、`auth.rs` 的 `authenticate`）——已补：`ssh_open` 全程 span + 各阶段事件；`session.failed` 的错误链不再带私钥路径（主机、端口与用户名按口径保留，见修订段）。
- 自动重连的全部决策（退避、看门狗、耗尽、取消）无日志，规划器在界面侧驱动（`views/session_state.rs`）——已补：决策事件落在规划器自身（`reconnect.rs`，`zhimaterm_trace` 通道）。
- 跳板桥循环失败全是静默 `return`（`transport/jump.rs` 的 `bridge_loop`）；转发事件在 `transport/forward.rs` 的 `report` 汇成单点，一行 debug 即可覆盖；远端监控失败只进 UI——已补：`jump.bridge_exit` 按出口原因、`forward.report` 漏斗、`ssh.monitor_failed`。
- 回滚落盘失败静默退避（`worker.rs` 里 `scrollback::persist` 的两处调用）；钥匙串读取失败与「没存过密码」不可区分（`keychain::load` 的三处调用点）——已补：`scrollback.persist_failed`（连续失败只告警一次）、`keychain.load_failed`。

## 后果

- 重入类 panic 的报告自带「正在进行的编排动作」，默认配置即可定位；非崩溃类的状态错乱与卡顿，开追踪通道可拿到完整序列。
- 多会话、多线程的日志可归因；依赖噪声与自有细节可分别控制。
- 每条日志行多了线程与 span 链两段，行更长；解析日志的脚本需要按新格式对齐（仓内无此类脚本）。
- span 恒入栈意味着 UI 线程上的用户动作路径多一次小分配；按约定不放在逐帧路径上。
- 新增日志有明确的级别、通道与字段口径可依。

## 验证

- 单测：指令解析与前缀匹配、运行时覆盖与全局级别同步、行格式（线程列、span 链）、span 栈的嵌套 / 逆序退出 / 乱序截断 / 快照、panic 报告的 `spans:` 段。
- 集成测试：独立进程里在 span 内 panic，报告含 `spans:` 与 span 名；运行时开关通道后文件里的行随之出现 / 消失。
- 手工冒烟：开「诊断」开关后切标签、开关格、开浮层，日志出现成对的 `→` / `←` 与带链的事件；关掉后只剩常规行，panic 报告仍有 `spans:` 段。
- 跨平台：Windows 与 macOS 各过一遍 `cargo check --all-targets`；线程名截断不影响上下文（§8）。

## 修订（2026-12-18，同日第二次）：传输层补点、隐私口径与诊断页目录入口

§10 记账的缺口全部补齐，并按用户口径定稿隐私边界（同日按用户指示再调整：
主机名放开，见下）：

- **隐私（定稿口径，同日两轮调整后）**：**私钥路径**（目标与跳板两份）任何级别
  都不落盘；密码与私钥内容同此（它们从不进错误链，`SshAuth` 的 `Debug` 已隐藏）。
  **主机名、端口与用户名可以出现**——连接失败要说得清连的是谁、以谁的身份，
  多会话日志也要能归因到目标（`session.spawn` 带 `host=` / `port=` / `user=`）。
  落点两层：错误链的构造点不内插凭据路径（私钥失败原因只说「私钥」；known_hosts
  的**路径**插值仍剥离——路径是常量，io 错误文本足够定位）；`session.failed` 与
  `session.worker_panic` 在会话收口处按值抹除一次，兜住第三方文本里可能夹带的
  同路径。认证域事件带方法与失败原因（libssh2 的报错为静态文本，不含身份与
  路径，已核对 vendored 源码）。指纹与算法是公开标识，日志可留；
  `[ADR-002](002-ssh-and-sftp-safety.md)` 与 [ADR-068](068-crash-diagnostics.md)
  §5 的边界随之收紧。
- **传输层补点**（target `zhimaterm_session`，事件与字段不取认证身份值）：
  连接全程 `ssh_open` / `tcp` / `trust` / `auth` 四个 span；阶段事件
  `ssh.handshake_done`、`ssh.tcp_connected`（含第几次尝试）、`ssh.tcp_attempt_rejected`、
  `ssh.host_trust`（outcome + 指纹）、`ssh.auth_methods`、`ssh.auth_attempt`（方法 + 结果）、
  `ssh.auth_ok`、`ssh.channel_open`、`ssh.pty_ready`、`ssh.lang_applied`、`ssh.shell_started`；
  运行期 `ssh.pump_started`、`ssh.monitor_failed`、`ssh.agent_forward_failed`、
  `ssh.session_finished`、`jump.bridge_exit`（按出口原因）、`forward.report` 漏斗、
  `sftp.task_finished`（只记种类，不记带路径的终态消息）、`sftp.command_failed`
  （请求-响应型操作失败，按操作名 + 错误文本）；worker 侧
  `scrollback.persist_failed`（连续失败只告警一次）、`reader.join_timeout`、
  `control.event_dropped`；钥匙串 `keychain.load_failed`（`zhimaterm_connections`）。
  应用侧失败同样留痕：`settings.save_failed` / `workspace.save_failed`（warn，
  应用已生效但没存上）与 `agent_hooks.installed` / `uninstalled`（info，带工具与
  配置路径）及安装失败 warn。
  自动重连决策落在规划器（`reconnect.rs`，`zhimaterm_trace`）：`reconnect_eligible`、
  `reconnect_scheduled`（第几次、退避多久）、`reconnect_ineligible`、`reconnect_exhausted`、
  `reconnect_watchdog`、`reconnect_cancelled`、`reconnect_manual`。
- **诊断页目录入口**：诊断页照「会话记录」页的目录行加「诊断目录」，点击用系统
  文件管理器打开（目录不存在先建再开），「把日志发出来」从此有了起点。

会话编号随传输层装配传进 SSH 的 pump 线程与跳板桥线程：两条线程在入口挂同一根
`session{number=N}`（§8），线程上的事件与依赖库日志同样可归因到会话。worker 线程
之外仍未挂 span 的只剩不产生日志的线程（PTY 读线程、子进程收尾线程、SOCKS 握手
线程——它们不发日志，span 对它们没有落点）。

## 修订（2026-12-18，同日第三次）：设置开关显示名改为「排查日志」

设置里该开关的显示名从「编排追踪日志」改为「排查日志」：「编排」「追踪」是
机制术语，读设置的人无从知道它是干什么的、什么时候该开——对用户的真实意义
是「出问题时打开，重现一次，发日志」。机制口径全部不变：通道仍是
`zhimaterm_trace`，「编排动作」仍是文档与日志行里的机制叫法（同「Agent
hooks → AI」的口径：只改设置显示名，不改术语层）。入口在设置「基本」页
（ADR-071 其六：诊断不再单独成栏，本 ADR 原文的「诊断」页即指那里）。

## 修订（2026-12-23，ADR-076）：日志事件随降级收缩

- 自动重连退役，规划器相关日志事件（`reconnect_eligible` / `reconnect_scheduled` /
  `reconnect_ineligible` / `reconnect_exhausted` / `reconnect_watchdog` /
  `reconnect_cancelled` / `reconnect_manual`）不再产生；保留手动重连的
  `reconnect_start` 界面追踪事件。
- 跳板桥退役，删除 `jump.bridge_exit` 埋点与跳板桥线程名；SSH 分阶段 span
  （`ssh_open` / `tcp` / `trust` / `auth`）、`ssh.*`、`forward.report` 与本地转发失败
  日志保留。隐私边界中「私钥路径（目标与跳板两份）」收缩为仅目标私钥路径；秘密/口令
  仍不落盘，主机名/端口/用户名仍允许出现。

## 修订（2026-12-24，[ADR-077](077-ssh-stack-russh.md)）：失败原因文本换源

- 认证与 SFTP 失败原因的文本改来自 russh / russh-sftp 的错误类型：仍是协议层静态
  文本与服务端回的错误消息，私钥路径照旧不进错误链（读不到私钥只报 io 错误文本）。
- 会话根 span 仍挂在 pump 线程入口；pump 线程上的 tokio 任务（russh 会话循环、SFTP、
  转发中继）都在这条线程上被驱动，它们的日志同样带 `session{number=N}`。
- 事件面随换栈调整（正文清单以本节为准）：新增 `sftp.ready`（子系统建立）、
  `sftp.mkdir_mode_rejected`（服务端拒绝设置目录权限，目录已按默认权限建成）、
  `forward.open_failed`（单条转发连接开通道失败）与
  `ssh.auth_methods_query_failed`（服务端方法列表查询失败，退回「都试一遍」）；
  `ssh.agent_forward_failed`、`jump.bridge_exit`（ADR-076 退役）与 `ssh.lang_applied`
  （LANG 不再等回执、不报状态，ADR-076）已不存在。
- **连接期不再挂跨 `.await` 的阶段 span**（§5 的规则在换栈后重新落实）：`ssh_open` 与
  `auth` 两个 span 撤销，改为在阶段边界打事件——`ssh.open_attempt`（每次尝试连接）、
  `ssh.open_awaiting_trust`（等待用户确认主机密钥）、`ssh.handshake_done`、
  `ssh.auth_methods`、`ssh.auth_attempt`、`ssh.auth_ok`、`ssh.channel_open`、
  `ssh.pty_ready`、`ssh.shell_started`。回调侧的两条改结构化事件：
  `ssh.disconnect_received`（`reason_code`）与 `ssh.transport_ended`
  （`keepalive_timeout`、`error`）。`tcp` 与 `trust` 两个短 span 保留：它们只包一次
  系统调用或一次纯计算，不跨挂起点。
- 阶段身份因此由事件序列表达：一次连接尝试可见「发起 → （可能）等信任 → 握手完成 →
  认证方法 → 各次尝试 → 成功/失败」，不再需要一条横跨整个阶段的 span 链。
