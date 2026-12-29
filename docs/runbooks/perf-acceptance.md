# 性能与资源验收

对应 `../context/requirements.md` §6（初始性能验收提案）与 §8（验收证据-性能测试）。测试代码在
`crates/session/src/tests/perf_acceptance.rs`（重量级测试集中目录，与各模块内联的单测分开），全部
`#[ignore]` 门控，普通 `cargo test --workspace` 不受影响。

> **ADR-079（2026-12-28）收缩口径**：SSH/SFTP 已整体移除，SSH 类门控用例（SSH 会话并发、
> 1 GiB 传输交互性、黑洞连接单任务超时、SFTP 吞吐）与 sshd 环境一并删除。现行验收只剩
> 本地项：8 个本地会话并发、大网格与历史、刷屏输入 P95、100 个本地会话无残留、resize
> 突发收敛。SSH 时期的历史实测数字、根因修复记录与门控环境已移入
> [archive/ssh-era-perf-acceptance.md](../archive/ssh-era-perf-acceptance.md)，不再可复现。

## 1. 验收环境

| 项 | 值 |
|---|---|
| 机型 / 芯片 | Mac mini（Apple M4，10 核） |
| 内存 | 16 GB |
| 系统 | macOS 27.0.1（Darwin 27.0.0 arm64） |
| 工具链 | rustc / cargo 1.99.1（本表测量时版本；当前工具链为 stable，见 rust-toolchain.toml） |
| 构建档 | `--release`（见下文「为什么必须 release」） |

## 2. 复现命令

```bash
# 跑全部本地性能验收（须 --test-threads=1，用例间共享环境）
ZHIMATERM_PERF=1 \
  cargo test -p zhimaterm-session --lib perf_ --release -- --ignored --nocapture --test-threads=1
# 单跑某项：把 perf_ 换成用例名，如 perf_input_p95_under_flood
```

环境变量门控：全部用例需要 `ZHIMATERM_PERF=1`（没有时打印跳过原因）。
所有实测数字经 `eprintln!` 输出，`--nocapture` 可见。

终端后端：不设置即 alacritty（应用默认后端，历史数字的可比口径）；
`ZHIMATERM_PERF_BACKEND=ghostty` 让整套换到 ghostty 后端（ADR-078 后两后端的解析、
物化与资源回收各是一套实现，两个都要跑；值写错直接报错）：

```bash
ZHIMATERM_PERF=1 ZHIMATERM_PERF_BACKEND=ghostty \
  cargo test -p zhimaterm-session --lib perf_ --release -- --ignored --nocapture --test-threads=1
```

Windows 原生跑法（cmd，本地项直接可跑）：

```cmd
set ZHIMATERM_PERF=1
cargo test -p zhimaterm-session --lib perf_ -- --ignored --nocapture --test-threads=1
```

平台口径差异：本地会话默认 shell 是 PowerShell，标记命令用字面量 `echo`（不依赖
PATH 里碰巧存在的 Git printf.exe）；刷屏负载是 PowerShell 版（`[Console]::Write`
原位重绘 + `ReadKey($true)` 无回显读键做应用层回显，负载形状与 POSIX 版一致）；
残留对照的「子进程数」用 Toolhelp32 快照按父进程过滤、「fd 数」用进程内核句柄
总数替代（泄漏断言语义不变）。Windows 下 debug 构建也能跑通全套（VT 解析吞吐
足够，见 3.3 的 Windows 实测），数字口径仍以 release 为准。

**为什么必须 release**：debug 构建下 VT 解析吞吐不足 10 MiB/s，回显字节被压在输出积压
后面永远出不了帧——那是构建配置问题，不是被测语义。功能回归（`cargo test -p zhimaterm-session --lib`，不带 `--ignored`）仍在 debug 下全绿。

**已知偏离（测速方法限制，非产品行为）**：`perf_input_p95_under_flood` 的刷屏是「原位
重绘」而不是滚动输出（字节速率、VT 解析负载与滚动刷屏相同）。原因见该用例文档注释：
10 MiB/s 的滚动输出每 50ms 推进约 2600 行，回显字符在网格里只存活约 1ms，低于 8ms 帧
间隔，任何画面帧都捕捉不到回显，逐键延迟无从测量；且内核回显会被刷屏光标处的后续字节
立刻覆盖，因此回显由刷屏循环自己完成（`stty raw -echo` + 块间非阻塞读 + 定位写）。
被测路径（按键 → 核心命令队列 → PTY 回写 → 解析 → 帧）与真实刷屏完全一致。

## 3. 各项方法与实测数字

现行本地口径的最近一次复跑记录见 §6。

### 3.1 8 会话并发（`perf_eight_sessions_run_concurrently`）

方法：同时 spawn 8 个本地会话，各自跑一条 echo 标记命令并等到输出，确认 8 个全部存活后逐个 close 并等退出事件。

### 3.2 大网格与历史（`perf_large_grid_and_history`）

方法：`TerminalModel::with_backend(…, 200, 80, DEFAULT_SCROLLING_HISTORY)`，灌 12,000 行（超过默认历史上限），
断言快照列数 200、行数 80、history ≥ 10,000（ghostty 按 ≥ 9,500 判定），且最新行可见、最早行已进入历史。

### 3.3 刷屏下的输入延迟（`perf_input_p95_under_flood`）

方法：单会话按构造输出约 10 MiB/s（54 重绘块 × 400 拍，实测 ≥10 MiB/s 即满足「持续输出 10 MiB/s」前提），
期间发送 200 次按键，逐次计时「`key()` 返回 → 回显字符出现在画面帧」，统计分位数。

「UI 事件队列不无界增长」由结构保证（命令 256 / 帧 1 / 控制 8 全部有界通道），未单独计量。

### 3.4 100 会话无残留（`perf_hundred_sessions_leave_nothing_behind`）

方法：循环 100 次「spawn → 跑标记命令 → close → 等退出事件」。前后对照子进程数（Unix：`pgrep -P <self>`；Windows：Toolhelp32
快照按父进程过滤）与文件描述符数（Linux `/proc/self/fd`，macOS `/dev/fd`；Windows
以进程内核句柄总数替代），容差 ±5。基线采样先等前序用例的拆卸退场稳定（连续两次
计数不变），串行连跑时前一个用例的 shell/ConPTY 宿主退出途中会被误算成泄漏。

### 3.5 resize 突发收敛（`perf_resize_burst_applies_at_trailing_edge`，ADR-052）

方法：本地会话 200×50、滚动历史 50,000 行，灌满后突发 240 条 Resize
（列数 190..=203 循环、末条 205 为唯一终值），计量「末条命令 → 终尺寸画面帧」。
未节流实现里每条命令各做一次全量 reflow（O(历史 × 列)）+ ioctl/SIGWINCH，
240 条在命令队列里串行应用；尾沿节流（50ms 静默期）后一串中间尺寸只在首尾
各应用一次。标记用 `$?` 展开（命令回显帧是字面 `$?`，输出帧是展开值），
等待谓词只认后者，避免命令回显提前命中。上限 300ms。

## 4. 人工交互验收清单（无法自动化，待人工执行）

以下行为依赖真实 GUI、输入法与用户确认流程，验收时按下表逐项人工操作并勾选。
环境：`cargo run --release` 打开 ZhimaTerm，用本地会话验收。

| # | 项目 | 操作步骤 | 预期 | 状态 |
|---|---|---|---|---|
| 1 | CJK 宽字符 | 本地会话执行 `echo 中文宽度测试；printf '中文ab\n'` | 宽字符占两格且不与半角错位、不截半；光标位置正确；滚动回看不错行 | 已验收（2026-10-22 用户实机，通过） |
| 2 | 组合字符与 Emoji | 执行 `printf 'e\u0301 \xf0\x9f\x98\x80\n'`（é 与 😀） | 组合字符叠在前一字格上；Emoji 占两格不花屏 | 已验收（2026-10-22 用户实机，通过） |
| 3 | 输入法（IME） | 切到中文输入法，在提示符输入拼音、选字、上屏；再用英文输入法混打 | 组屏期间不上屏内容；上屏后文本按原样进入行缓冲；退格按字删除 | 已验收（2026-10-22 用户实机，通过） |
| 4 | 鼠标协议 | 本地会话跑 `vim`/`htop`（开启鼠标上报）滚轮、点击、拖动；退出后回到 shell 再拖选 | 程序内滚轮/点击上报给程序（vim 滚屏、htop 选中）；退出后拖选变成本地选区，指针形状随程序切换（箭头/文本） | 待复验（原 SSH 会话步骤已随 ADR-079 删除） |
| 5 | 复制粘贴 | 拖选含中文与颜色的一段输出 → Cmd-C → 粘贴到本会话与另一会话/其他应用；程序开启 bracketed paste 时（`vim` 内）粘贴多行 | 复制内容与屏幕一致（含宽字符边界）；粘贴进 vim 不触发自动缩进错乱（bracketed paste 生效）；粘贴内容不含 ESC 序列 | 已验收（2026-10-22 用户实机，通过） |
| 6 | 多标签与状态隔离 | 开 2 个本地标签，各自跑 `top` 刷屏，来回切换、关掉其中一个 | 各自画面/滚动位置独立；关闭一个不影响另一个；关闭的标签无残留输出 | 已验收（2026-10-22 用户实机，通过） |

## 5. 与 §8 证据要求的对照

- §8「性能测试：按第 6 节固定输入数据和目标环境执行，并记录结果」：本文档第 3 节。
- §8「人工交互验收」：第 4 节清单，验收时逐项勾选。

## 6. ADR-079 后的复跑状态（2026-12-28）

- 现行可跑项为 §3.1（8 本地会话）、§3.2、§3.3、§3.4（100 本地会话）、§3.5 与两后端口径，
  按 §2 的本地命令运行。
- ADR-079 之后的本地项复跑数字待记录。
