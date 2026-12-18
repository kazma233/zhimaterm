# ADR-068：进程诊断日志与 panic 报告

- 状态：已接受
- 日期：2026-12-03
- 关联：[ADR-002](002-ssh-and-sftp-safety.md)（凭据与日志边界）、[ADR-066](066-retire-session-output-log.md)（会话输出日志退役）、[ADR-007](007-module-boundaries.md)（模块边界）

## 背景

崩溃在 macOS 与 Windows、Alacritty 与 Ghostty 后端上都出现过，而且表现为窗口直接消失：

- release 的 Windows 构建是 GUI 子系统，panic 只写 stderr，用户看不到；macOS 从 Finder 启动同样没有可见的 stderr。
- panic 如果发生在 GPUI 窗口过程、ObjC 回调或 `extern "C"` 边界，会直接 abort，但 panic hook 仍会在展开前执行——前提是进程装了 hook。
- 项目此前没有初始化 `log` logger。gpui 与 alacritty_terminal 的 `log::*`、GPUI release 下 `debug_panic!` 的 `log::error!` 全部被丢弃。
- session worker 的 `catch_unwind` 只把 panic 变成用户可见的 `Failed`，没有保留位置与 backtrace。
- libghostty-vt 已经提供进程级日志回调，但此前只安装了 PNG 解码钩子，核心的 error/warn 被静默丢弃。
- release 默认没有行号调试信息，即便拿到 backtrace 也难以定位；分发流程只复制可执行文件，不保留 PDB/dSYM。

会话输出日志已由 ADR-066 退役，本 ADR 不恢复它。这里记录的是进程诊断元数据，不记录终端输出、命令或输入。

## 决策

### 1. 诊断属于进程，不属于会话

诊断目录为 `<config_dir>/diagnostics/`：

- macOS：`~/Library/Application Support/Zhimaterm/diagnostics/`
- Windows：`%APPDATA%\Zhimaterm\diagnostics\`
- Linux：`${XDG_CONFIG_HOME:-~/.config}/zhimaterm/diagnostics/`
- `ZHIMATERM_CONFIG_DIR` 仍可用于测试或便携运行重定向。

不放在 ADR-066 遗留的 `logs/` 下：那里是用户数据，应用启动不扫描、不清理；诊断日志需要自己的保留策略，混在一起会让支持人员误读。

### 2. 每次运行写独立 app 日志

- 文件名：`app-<yyyyMMdd-HHmmss>-<pid>-<millis>.log`。每次运行一个文件，避免多开与跨进程轮转冲突。
- 一行一条记录：本地时间带时区、级别、target、消息。多行消息的续行缩进，保持单条记录可从行首识别。
- 级别由 `ZHIMATERM_LOG` 控制：`off` / `error` / `warn` / `info` / `debug` / `trace`，默认 `info`；非法值按 `info`。
- 每条记录写入后立即 flush。原生 abort 不会给进程收尾机会，缓冲会丢掉最后一段上下文。
- 单文件上限 8 MiB；达到上限写一条截断标记后停写。app 与 panic 文件各保留最近 20 份，启动时按文件名（含时间戳）清理最旧的。
- debug 构建同时镜像到 stderr，保持 `cargo run` 的可见性；release 只写文件。

### 3. panic hook 写独立报告

- `main` 在平台初始化之前安装 hook。panic 报告文件名：`panic-<yyyyMMdd-HHmmss>-<pid>-<millis>.log`。
- 报告包含：时间、应用名与版本、OS/arch、pid、线程名与 id、panic payload、源码 location、app 日志路径、`Backtrace::force_capture()` 的完整栈，以及应用日志最后 100 行。
- hook 直接打开崩溃文件写入，不经过 logger 的锁。panic 可能正发生在日志路径内部，此时再取 logger 锁会死锁。
- `AtomicBool` 防重入，写入失败全部忽略；写完调用默认 hook，保留开发期 stderr 输出。
- panic hook 也覆盖被 `catch_unwind` 接住的 panic（例如 session worker）；这类报告代表进程内的 Rust panic，不代表进程一定退出。

### 4. 日志失败不阻断应用

- 诊断目录优先用配置目录；创建失败退回系统临时目录；两者都不可用则不初始化，应用照常启动。
- 运行时写失败（权限、磁盘满、文件被占）只停写该 logger，不上抛、不影响 UI 与会话。
- `Diagnostics` 句柄在正常退出时 flush；GPUI 在 Windows 会话结束时也会调用 `log::logger().flush()`，两条路径都不会因为日志问题阻止退出。

### 5. 隐私边界

- 不记录：终端输出、命令文本、剪贴板内容、环境变量值、密码、私钥、口令。
- 可以记录：会话类型（local/ssh）、后端名、会话生命周期、错误结果；默认不记录 SSH 主机名与用户名，确需排障时走 debug 级别。
- `SshAuth` 的 `Debug` 已按 ADR-002 隐藏口令字段；panic payload 是任意字符串，代码不得把凭据放进 panic 消息。
- 报告默认不上传，只落在本机诊断目录；回传前由用户或维护者人工检查。

### 6. 符号与构建

- 根 `Cargo.toml` 的 release profile 设置 `debug = "line-tables-only"`。
- panic location 是编译期信息，没有调试符号也能精确到源码行；backtrace 与原生 dump 的行号依赖匹配的 PDB/dSYM。
- 发布流程按版本归档 `zhimaterm.pdb`（Windows）或 dSYM/DWARF（macOS）；安装包不需要携带，但支持侧必须能取到同一版本。

### 7. libghostty-vt 核心日志进入同一日志

- 在 `GhosttyCore::new` 里用 `Once` 安装 `SysOption::LOG`，与 PNG 解码钩子并列。
- 回调把 `ERROR/WARNING/INFO/DEBUG` 原样映射到 `log::error!/warn!/info!/debug!`，target 固定为 `ghostty`，上游 scope 拼在消息前。
- 回调可能来自任意线程，C 指针只在调用期间有效，必须立即拷成 `String`；回调本身不 panic、不阻塞。
- release 核心只发 info 及以上；debug 级消息在核心编译期被裁掉，属于上游行为。

### 8. 原生崩溃仍由操作系统工件覆盖

panic hook 抓不到段错误、C 层 `abort()`、栈溢出与 OOM。v1 不引入进程内 minidump，先依赖：

- Windows：事件查看器 Application Error 1000/1001；需要 dump 时配置 WER LocalDumps。
- macOS：`~/Library/Logs/DiagnosticReports/*.ips`。
- Linux：`coredumpctl` / `core_pattern`。

如果上线后仍出现「没有 panic 文件但窗口消失」的崩溃，再按 [runbooks/crash-diagnostics](../runbooks/crash-diagnostics.md) 收集原生工件，并单独评估 `crash-handler`/minidump 方案。

## 后果

- 下一次 Rust panic 会留下可定位的 `panic-*.log`；没有该文件而崩溃消失时，可以直接转向原生工件，不再靠猜。
- GPUI 与 alacritty 的静默日志、字体回退、网格绘制失败、session worker panic 开始进入运行日志。
- 诊断目录有上限，不会无限增长；日志失败不影响应用。
- 发布产物体积会增加调试信息；需要维护调试文件归档流程。
- libghostty-vt 的 error/warn/info 开始进入同一运行日志；原生 abort 前能留下 C 核心的最后上下文。

## 验证

- 单测覆盖：级别解析、日志行格式、多行缩进、文件写入、保留清理、尾部读取、panic 报告字段与文件写入。
- 集成测试：独立进程安装 hook 后触发 panic，断言 `panic-*.log` 包含 payload、location 与 backtrace。
- 核心日志：单测直接调用 `cb_log`，断言级别与 scope 被正确转发；`ghostty` 契约测试保持全绿。
- 手工冒烟：debug/release 构建启动后确认 `app-*.log` 含 `app.start`；正常退出后有 `app.exit` 或可 flush 的尾部。
- 跨平台检查：至少 Windows 与 macOS 的 `cargo check --all-targets`；路径与权限分支按 ADR-029 的平台档位验证。

## 修订（2026-12-18）：日志架构扩展（见 ADR-075）

编排追踪日志起了头之后，日志架构整体收敛到 [ADR-075](075-logging-architecture-and-trace.md)：`ZHIMATERM_LOG` 支持按 target 的多条指令，并可运行时覆盖单个 target（§3）；日志行增加线程列与 span 链（§4）；span 栈与 panic 报告的 `spans:` 段（§5 / §6）；编排追踪通道 `zhimaterm_trace` 与会话根 span（§7 / §8）。本文 §2 的「级别由 `ZHIMATERM_LOG` 控制」与「一行一条记录」两处以 ADR-075 为准；诊断目录、文件命名、逐条 flush、大小上限、保留份数与 panic 报告的其余内容不变（ADR-075 §9）。

## 修订（2026-12-18，第二次）：隐私边界定稿

§5 的隐私边界定稿（同日按用户两次指示调整：主机名与用户名先后放开）：**私钥
路径**（目标与跳板两份）**任何级别都不落盘**；密码与私钥内容同此。**主机名、
端口与用户名可以出现**——连接失败要说得清连的是谁、以谁的身份，`session.spawn`
也带它们做多会话归因。规则落在两处：错误链的构造点不内插凭据路径；会话收口处
再按值抹除一次。known_hosts 相关错误不内插路径（常量路径，io 错误文本足够）。
口径详见 ADR-075 修订段。
