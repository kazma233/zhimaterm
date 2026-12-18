# 崩溃与诊断日志排查

适用：应用窗口直接消失、无响应，或用户回传崩溃日志需要定位。先按本文收集工件，再决定是 Rust panic 还是原生崩溃。

## 文件位置

诊断目录：`<config_dir>/diagnostics/`

| 平台 | 路径 |
|---|---|
| macOS | `~/Library/Application Support/Zhimaterm/diagnostics/` |
| Windows | `%APPDATA%\Zhimaterm\diagnostics\` |
| Linux | `${XDG_CONFIG_HOME:-~/.config}/zhimaterm/diagnostics/` |

`ZHIMATERM_CONFIG_DIR` 可重定向整个配置目录（测试/便携运行），诊断目录随之移动。

文件分两类：

- `app-*.log`：每次运行一份，含启动/退出、会话生命周期、错误与告警。默认 `info` 级别，不记录终端输出与命令。
- `panic-*.log`：Rust panic 时由 hook 直接写出，含 payload、源码 location、崩溃时刻的 span 栈、完整 backtrace 与 app 日志最后 100 行。

`panic-*.log` 出现不代表进程一定退出：session worker 的 panic 会被 `catch_unwind` 接住并变成会话失败事件，但报告仍会留下。

app 日志里 target 为 `ghostty` 的记录来自 libghostty-vt 核心；原生 abort 前的最后一条 error/warn 往往在这里。release 核心只发 info 及以上，debug 级消息在核心编译期被裁掉。

## 读日志行

一行一条记录（ADR-075 §4）：

```
<本地时间带时区> <级别> [<线程>] <target>: <span 链>: <消息>
2026-12-18T10:00:01.001+08:00 DEBUG [main                ] zhimaterm_trace: activate{from=0 index=2 focus_terminal=true}: …
2026-12-18T10:01:03.500+08:00 ERROR [zhimaterm-session   ] zhimaterm_session: session{number=7}: session.failed error=…
```

- 线程：`main` 是界面线程；`zhimaterm-session` 是会话 worker，`zhimaterm-pty-reader` / `zhimaterm-ssh-pump` / `zhimaterm-jump-bridge` 是它们的子线程；`#<序号>` 是无名线程。
- span 链：当前线程在途的动作，自外向内用 ` › ` 连接，没有在途动作时省略。每一行自带上下文，不必回翻。
- 会话归因：会话 worker 线程上的行都带 `session{number=N}`，`session.spawn` / `session.exit` 两行也带 `number=N`；N 是会话编号，重连沿用，界面侧的 `open_session` / `split` / `reconnect_start` 报的是同一个值。

## 第一轮判读

1. 有最新的 `panic-*.log`：先看 `spans:` 段——崩溃时刻本线程正在进行的动作，自外向内，带进入时长与调用点；重入类 panic（`cannot update … while it is already being updated`）在这里直接读得出「外壳当时在做什么」。再按 `location=` 定位源码，`thread=` 区分主线程、GPUI 任务或 `zhimaterm-session`。
2. 没有 `panic-*.log`，但窗口直接消失：按下面的「原生崩溃工件」收集 `.ips` / 事件日志 / core dump。
3. 两者都没有：更像 Rust panic 正常退出码 101（release GUI 无 stderr），或进程被系统/用户结束。先确认诊断目录是否可写、`ZHIMATERM_LOG` 是否被设为 `off`。

`spans: (none)` 表示崩溃发生在任何编排动作之外。这一段不依赖排查日志开关：开关关着也写。

## 过滤级别

级别由 `ZHIMATERM_LOG` 控制（ADR-075 §3），支持逗号分隔的多条指令：

```
ZHIMATERM_LOG=info                                      # 全局一个级别：off / error / warn / info / debug / trace
ZHIMATERM_LOG=info,zhimaterm_session=debug              # 只放开一个通道
ZHIMATERM_LOG=info,zhimaterm_session=debug,zhimaterm_trace=debug
```

- `target=级别` 只作用于该 target 及其 `::` 下的路径；裸级别是其余 target 的默认。
- 写坏的指令按 `info` 生效，日志开头有一条 warn 指名；`diagnostics.filter` 那行是这次运行实际生效的配置。

需要更详细的面包屑时，在复现前设置：

```sh
# macOS/Linux
ZHIMATERM_LOG=debug ./zhimaterm
```

Windows PowerShell：

```powershell
$env:ZHIMATERM_LOG = "debug"
.\zhimaterm.exe
```

debug 级别可能包含更多依赖内部信息，但不包含终端内容；回传前仍需人工检查。只想看自己代码的细节、不要依赖库的噪声时用 `info,zhimaterm_session=debug,zhimaterm_trace=debug`。

## 排查日志

闪退之外的状态错乱（焦点落错、模态关不掉、标签意外关闭）与卡顿，需要「谁在什么时候动了外壳」的完整序列。两个入口任选：

- 设置 → 基本 → 「排查日志」，应用即生效，不用重启；复现完再关掉。每次切换在日志里留一行 `trace_log.set_enabled`，可据此圈出排查窗口。同一页的「诊断目录」目录行点开就是日志所在地（见开头的诊断目录），复现完直接从那里拿文件。
- 复现前设 `ZHIMATERM_LOG=zhimaterm_trace=debug`。

打开后 `zhimaterm_trace` 通道逐条写出编排动作的进出与事件：

```
zhimaterm_trace: sidebar_click index=2
zhimaterm_trace: → activate from=0 index=2 focus_terminal=true
zhimaterm_trace: activate{from=0 index=2 focus_terminal=true}: …内部事件…
zhimaterm_trace: ← activate elapsed=1.8ms
```

`→` 与 `←` 成对出现；`elapsed` 异常大的 span 是卡顿的嫌疑点，带 `(panicking)` 的 `←` 说明是在展开中退出的。事件只记结构值（下标、计数、布尔、会话编号），不含标题、目录、主机与终端内容。定时回收只在真有会话结束时才打点（`reap{ended=N}`），空拍不写。

会话侧的决策与阶段也在日志里各有落点（ADR-075 修订段）：自动重连的裁决与
编排追踪同一通道（`reconnect_scheduled` / `reconnect_watchdog` / `reconnect_exhausted` /
`reconnect_cancelled` / `reconnect_manual`）；SSH 连接分阶段、跳板桥出口与转发事件走
`zhimaterm_session` 通道（`ssh_open` / `tcp` / `trust` / `auth` 四个 span 与 `ssh.*`、
`jump.bridge_exit`、`forward.report` 事件），按连接全程 span 的退出行可回答「时间
花在哪个阶段」。它们是 debug 级，默认不落盘；要时连 `zhimaterm_session=debug` 一起放行。

## 原生崩溃工件

### Windows

事件查看器 → Windows 日志 → 应用程序，筛选来源 `Application Error`（事件 1000）与 `Windows Error Reporting`（1001）：

```powershell
Get-WinEvent -FilterHashtable @{LogName='Application'; Id=1000,1001} -MaxEvents 100 |
  Where-Object { $_.Message -match 'zhimaterm' } |
  Select-Object TimeCreated, Id, Message | Format-List
```

重点记录 `Faulting module name` 与 `Exception code`：

| 异常码 | 方向 |
|---|---|
| `0xc0000005` | 访问冲突；看 faulting module 是 GPU 驱动、字体还是 zhimaterm |
| `0xc00000fd` | 栈溢出 |
| `0xc0000409` | fail-fast，常见于 abort/运行时终止 |
| `0x80000003` | 断点/assert |
| `0xe06d7363` | C++ 异常 |

需要 dump 时在当前用户注册 `LocalDumps`（`DumpType=1` 为 mini，`2` 为 full）：

```powershell
$key = "HKCU:\Software\Microsoft\Windows\Windows Error Reporting\LocalDumps\zhimaterm.exe"
New-Item -Path $key -Force | Out-Null
New-ItemProperty -Path $key -Name DumpFolder -PropertyType ExpandString -Value "$env:LOCALAPPDATA\Zhimaterm\crashes" -Force | Out-Null
New-ItemProperty -Path $key -Name DumpType -PropertyType DWord -Value 1 -Force | Out-Null
New-ItemProperty -Path $key -Name DumpCount -PropertyType DWord -Value 10 -Force | Out-Null
```

临时抓取也可用 Sysinternals `procdump -ma -i`。dump 分析：WinDbg/cdb（`.ecxr; k; !analyze -v`）或 `minidump-stackwalk`；需要匹配版本的 PDB。

### macOS

ReportCrash 自动写 `.ips`：

```sh
ls -lt ~/Library/Logs/DiagnosticReports | grep -i zhimaterm | head
ls -lt /Library/Logs/DiagnosticReports | grep -i zhimaterm | head
```

也可以用 Console.app → 崩溃报告。重点看 `exception` / `termination`、`faultingThread` 的前 10 帧，以及最上面的镜像名（`zhimaterm`、`Metal`、`IOAccelerator`、`CoreText` 等）。

统一日志可补充应用侧输出：

```sh
log show --last 1h --predicate 'process == "zhimaterm"'
```

符号化需要匹配版本的 dSYM/未 strip 二进制；`atos -o zhimaterm -arch <arch> -l <load address>` 或 `symbolicatecrash`。

### Linux

```sh
coredumpctl list zhimaterm
coredumpctl info <pid>
coredumpctl gdb <pid>
```

没有 systemd-coredump 时检查 `/proc/sys/kernel/core_pattern`，并确认 `ulimit -c unlimited`。Flatpak/AppImage 沙箱可能关闭 core dump，先用直接运行的二进制复现。

## 符号与版本

- release 使用 `debug = "line-tables-only"`；panic location 不依赖符号，backtrace 与 dump 需要匹配的调试文件。
- Windows 保留 `zhimaterm.pdb`，macOS 保留 dSYM 或未 strip 的二进制；按版本/提交归档，不要只留安装包。
- 没有匹配调试文件时，backtrace 仍可看到函数名和 offset；原生 dump 只能看模块与偏移，定位价值大幅下降。

## 回传前检查

- 不要回传真实密码、私钥、token；`app-*.log` 不应包含这些内容，panic payload 需要人工看一眼。
- 私钥路径与密码按口径任何级别不落盘（ADR-075 修订段）；主机名、端口与用户名
  会出现在日志里（连接目标与失败原因需要它们）。`app-*.log` 里出现私钥路径
  属于缺陷；backtrace 与崩溃工件里的构建路径不受此口径约束，贴出前按需处理。
- 优先提供：`panic-*.log`、最新的 `app-*.log`、对应版本的 PDB/dSYM、OS 崩溃工件（`.ips`/事件 1000/core dump 摘要）。
