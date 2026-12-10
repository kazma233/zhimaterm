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
- `panic-*.log`：Rust panic 时由 hook 直接写出，含 payload、源码 location、完整 backtrace 与 app 日志最后 100 行。

`panic-*.log` 出现不代表进程一定退出：session worker 的 panic 会被 `catch_unwind` 接住并变成会话失败事件，但报告仍会留下。

app 日志里 target 为 `ghostty` 的记录来自 libghostty-vt 核心；原生 abort 前的最后一条 error/warn 往往在这里。release 核心只发 info 及以上，debug 级消息在核心编译期被裁掉。

## 第一轮判读

1. 有最新的 `panic-*.log`：按 `location=` 定位源码；`thread=` 区分主线程、nsh 引擎任务或 `zhimaterm-session` worker。
2. 没有 `panic-*.log`，但窗口直接消失：按下面的「原生崩溃工件」收集 `.ips` / 事件日志 / core dump。
3. 两者都没有：更像 Rust panic 正常退出码 101（release GUI 无 stderr），或进程被系统/用户结束。先确认诊断目录是否可写、`ZHIMATERM_LOG` 是否被设为 `off`。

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

debug 级别可能包含更多依赖内部信息，但不包含终端内容；回传前仍需人工检查。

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
- 主机名、用户名、路径可能出现在日志与 backtrace 中；按需脱敏后再贴出。
- 优先提供：`panic-*.log`、最新的 `app-*.log`、对应版本的 PDB/dSYM、OS 崩溃工件（`.ips`/事件 1000/core dump 摘要）。
