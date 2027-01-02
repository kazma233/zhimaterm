# 平台验证现状

> 2026-12-23 注：本页保留历史验证批次记录（批次里出现过的跳板机、SOCKS/远程转发、连接期密码询问、
> LANG 状态等已随 ADR-076 退役）；当前功能范围以 [features.md](features.md) 与
> [ADR-076](../decisions/076-downgrade-scope-and-connection-concessions.md) 为准。

状态：临时事实记录（验证节奏），平台口径本身见 README——Windows、Linux、macOS
均为目标平台、一等公民。

## nsh 三平台验证矩阵（ADR-081 验收门禁，当前未完成）

必须分别验证 nsh 原生后端；gpui 时期的构建、启动或人工记录不能替代
下列任一格。新增的 `crates/app/tests/nsh_boundary.rs` 只是不依赖 GUI/PTY 的
静态边界门禁，不能据此宣称平台可用。

| 平台 | `cargo check --all-targets` | `cargo test --workspace` | `task install` + 启动 | 人工交互验收 | nsh 结论 |
|---|---|---|---|---|---|
| macOS 14+ | unverified | unverified | unverified | unverified | unverified |
| Windows 10 1809+ | unverified | unverified | unverified | unverified | unverified |
| Linux GTK 4.14+ | unverified | unverified | unverified | unverified | unverified |

矩阵只在对应平台实际完成并留下命令、版本与结果后改为 verified；部分完成时保留
逐格状态，不把未跑项合并成“全平台通过”。人工步骤见
[`manual-acceptance.md`](manual-acceptance.md) 的「nsh 迁移人工验收」小节。

## 现状（更新至 2026-12-01）

- **Windows**：在 Windows 平台上验证，日常构建与 e2e 均在此完成。2026-10-22 首次全量
  `cargo test`（此前只有 `cargo check --all-targets`）：312 passed / 36
  ignored / 5 failed——5 个失败是既有的 settings fixture Unix 路径假设
  （master 基线同样失败，已记 todo 技术债），非回归。同日补齐并实机验证：
  PEB 读取（cwd/argv，`peb::` 测试对照 GetCommandLineW）、probe 端口归属
  （`own_listening_sockets_appear_in_the_sample`：GetExtendedTcpTable 参数序
  与字节序实证）、`cargo check --all-targets` + `cargo fmt --check` 通过。
- **Linux**：在 Linux 平台（Fedora）验证，2026-10-18 完成 Linux 首次全量
  `cargo check --all-targets`（此前 WSL 批次代码只验证过 Windows，翻车记录见
  ADR-021 附记）。`cargo test` 与 perf 套件在 Linux 的运行记录仍缺
  （unverified）。
- **macOS**：真机到位（Apple Silicon），2026-10-19 首次构建 + `cargo test`。
  首查即暴露三处，全部修复后测试全绿（218+5）：
  - edition 2024 硬错误：`extern "C"` 块须写 `unsafe extern "C"`（probe/macos.rs）。
  - libc 0.2.190 把 apple 分支 `openpty` 的 winsize 参数 `*const`→`*mut`
    （openpty 会写回实际生效尺寸），改传 `&mut ws`；Linux 各分支签名未动，
    glibc/musl/uclibc 已用最小 crate 交叉 `cargo check` 验证兼容。
  - ADR-028 unverified 项 **libproc 结构体布局实机爆雷**：手写的
    `ProcBsdInfo`/`ProcTaskInfo` 与 sys/proc_info.h 不符（72/136、56/96 字节，
    漏 rfu_1、pbi_name、start_tv 是 u64 等），`proc_pidinfo` 返回值永不等于
    手写大小 → 进程表恒空 → 面板报「Shell 进程已不存在」而 shell 实际存活。
    修复：删手写结构体与 `extern "C"` 声明，改用 libc 导出的 `proc_bsdinfo`/
    `proc_taskinfo`、flavor 常量与 `proc_*` 函数（手写 FFI 契约整块归零）；顺带补
    `ListeningSocket` 的 `PartialEq`（macos.rs 测试的
    `assert_eq!` 需要它——意味着探针的测试代码此前从未在任何平台编译过，
    是 `cargo check` 不编译 `#[cfg(test)]` 的盲区实证）。
  - probe 模块（ADR-028）此前在 Linux 的交叉 check（2026-10-18）抓的是
    Windows 侧类型错误；libproc 布局错误类型检查抓不到（布局是运行期契约），
    只有实机运行暴露。
  - 同日新增 argv 采集实机验证通过：sysctl `KERN_PROCARGS2` 取全量 argv +
    解释器脚本名恢复（跑 `pi` 的 node 进程显示 pi），probe 测试 13 项全绿，
    含自身 argv 读取与 shebang 脚本端到端（名字显示脚本而非解释器 sh）两例；
    命令行口径与同类工具用 sysinfo `cmd()` 取到的结果一致（同一系统接口）。
  - 2026-10-21：全量 `cargo test` **285 passed / 31 ignored**（忽略项是需要外部
    sshd 的 SSH e2e），`cargo check --all-targets`、`cargo fmt --check` 通过；
    覆盖 ADR-035~040（布局持久化、重启恢复、全彩回滚）。

### 2026-11-21（Windows）：ghostty 后端实机验证 + 三内核探针对照

- 重建后实机跑 `scripts/term-style-probe.ps1`（Windows 探针），computer-use
  截图逐节验证三内核：alacritty / termwiz（退役前最后构建）逐码点漂移
  一致，ghostty 簇口径表 B 全对齐、标尺落格 vs16/skin/zwj = 3/3/3，
  SGR 21 分歧（alacritty 取消粗体 vs termwiz 双下划线 vs ghostty 双下划线）
  活体确认；SGR 4:0–4:5、256 色、真彩渐变、DEC 图形三内核全过。
- 退役 termwiz 后（枚举收窄 alacritty/ghostty），Windows 实机
  `cargo build` + 全量 `cargo test --workspace` 全绿；带 BOM 的
  settings.json 实机复验（设置不再回退，ghostty 簇口径正常加载）。
- 口径：这是 ghostty 后端 **Windows 真实使用验证的第一批记录**（ADR-060
  步骤 2 的 Windows 半边）；Linux 半边与「切默认」决策仍待办（todo.md）。

### 2026-11-30（Windows）：kitty 图像协议实机验收（ADR-065）

- debug 构建、ghostty 后端、SSH 会话（WSL `dev` 分发版），computer-use 驱动；
  `chafa`/`timg` 本机未装，以自写的协议发射器替代。结论与缺口见 ADR-065
  修订段，剩余待验见 `manual-acceptance.md`。
- 画面级通过：RGB 直传 160×100 色块（四色 + 白边）色彩/位置/尺寸正确；缺省
  动作回 `OK` 且不显示；60 行输出推出视口后消失、回看原位重绘；vim 备用屏
  隔离、退出恢复；top 全屏正常；三帧动图停在首帧，放置代数稳定，最小化还原
  后仍在；alacritty 后端发图序列静默忽略。
- 模型层通过（2026-12-01 已入库为契约测试）：z=-1 → BelowText，
  z=1/z=0 → AboveText；源矩形裁剪；同图多放置共享位图；`d=A` 清空；256 KB
  分块 RGB 续传（`kitty_layers_and_multiple_placements_share_pixels`、
  `kitty_source_rectangle_reaches_the_placement`、
  `kitty_chunked_transmission_completes_the_image`）。契约测试
  `kitty_images_follow_transmit_scroll_delete` 通过。
- 暴露的缺口：新会话不显示图像且 `CSI 14t` 不应答（启动路径不设格像素）、
  PNG 直传 `EINVAL`（解码钩子未接）、本地/WSL 会话的发图序列被系统自带
  conhost 吞掉（探针：`ESC _ G` 计数 0，同流文本正常；2026-12-01 收窄为
  conhost，不是 ConPTY 机制）。前两处当日修复（ADR-065 修订段 1/2），
  Windows 限制记账（修订段 3/6）。
- 修复后复验：真实 SSH 会话走生产启动路径（`AwaitLayout` + 首帧几何，此后
  不 resize），RGB 与 PNG 直传均进入快照（运行路径为临时验证；启动几何与
  PNG 解码现由 `startup_geometry_reaches_the_core_before_any_resize` 与
  `kitty_png_transmission_decodes_to_rgba` 守住）；画面级复验待做
  （`manual-acceptance.md`）。
- 人工验收载荷入库：`scripts/kitty-image-probe.py`（能力探测 + 11 个展示项）。
  其输出经 ghostty 后端模型级校验——各项的放置、层、裁剪、备用屏隔离、删除
  都与脚本打印的「预期」一致（模型层场景现已入库为契约测试，见上）；stdin
  应答读取在 WSL 的真实 pty 里用模拟终端验证（应答 OK / 不应答 / PNG 报错
  三种）。
- 同批收尾检查：`cargo fmt` 通过、clippy（含 bindgen-tool 目标）0 warning；
  `cargo test --workspace` 除 `session_e2e` 3 例既有失败外全绿（根因见
  todo.md 平台验证；12-01 复跑为 6 例，见下）。
- 2026-12-01 收尾复跑（Windows）：`cargo fmt --all --check` 通过、
  `cargo clippy --workspace --all-targets` 与 bindgen-tool 目标 0 warning；
  `zhimaterm-terminal` lib 171 passed / 1 ignored；`zhimaterm-session` lib
  102 passed / 6 failed / 38 ignored，6 例均为本地 PowerShell e2e（清单与
  复跑记录见 `manual-acceptance.md`/`todo.md`）。收尾修正了绘制裁剪、光标
  层序、读取失败重试、PNG 解码限额与绑定生成标准；三层 z 序、源矩形、同图
  多放置、分块与 `d=A` 已补契约测试。

### 2026-10-23 之后的批次（2026-10-30 补记，证据为提交记录）

- **2026-10-24（Windows + WSL tester）**：SSH 转发/跳板/认证叠加 e2e 全量复验，
  docker 形态 **9/9 通过**（含 WSL 直连形态下失败的 jump+转发用例闭环）；同轮
  修复 wrong_password 用例 bug、转发用例读超时与 runbook 滞后（记录见
  `../archive/ssh-e2e-wsl-tester-verification.md`，含 SOCKS5 与运行中增删的验证）。
- **2026-10-27~29 批次**（ADR-044~048、连接期密码询问全链路、当时 gpui-pre 0.3.10
  升级、views()/transcript/reconnect 系列重构）：该批次记录「单测 372、门控
  SSH e2e 26 全绿」；探针结束进程 macOS 已实机验收
  （`manual-acceptance.md` 2026-10-28 小节）。
- Windows/Linux 在上述批次**无实机验证记录**（unverified）：Windows 侧编译门控
  未验证；当时升级 gpui-pre 后需 Rust ≥1.98 的工具链前提也未在两端复核。

### 2026-12-24（ADR-077，SSH 栈迁移到 russh）

- **Windows 实机**：`cargo fmt --check`、`cargo clippy --workspace --all-targets`
  （0 warning）、`cargo test --workspace` 全绿；门控 SSH e2e 13 项全绿（WSL 内 sshd，
  `127.0.0.1:2222/2223`）；性能验收 `--release` 7 项全绿。数字见
  [ADR-077](../decisions/077-ssh-stack-russh.md) 的验证记录。
- **macOS / Linux 仍未实机验证（unverified）**：本机无这两端的构建环境，交叉
  `cargo check --target x86_64-unknown-linux-gnu` 因缺交叉 gcc 跑不通。按 ADR-029
  的档位口径，本轮新增的平台差异只有 agent 发现路径（`cfg(unix)`/`cfg(windows)`
  变体函数）与转发监听 socket 的 `SO_REUSEADDR` 分支——两处都只在对应平台编译，
  Windows 侧看不到；macOS/Linux 首次实机构建时必须先过这两处。

## 待办

已聚合至 `todo.md`（2026-10-21，唯一入口）。

## 纪律

改 `#[cfg]` 分叉的代码，双平台 `cargo check --all-targets` 通过才算完
（ADR-021 附记的教训）；键位表改动跑 `bindings_have_no_duplicate_keystroke`。

### 2026-12-26（ADR-078，终端核心能力原生化）

- **Windows 实机**：`cargo fmt --all -- --check`、`cargo clippy --workspace
  --all-targets`（0 warning）、`cargo test --workspace` 全绿（663 通过 /
  0 失败 / 29 忽略）；`cargo check --workspace --all-targets` 本平台全绿；
  `cargo clippy -p ghostty-vt-sys --all-targets --features bindgen-tool` 全绿。
- **待其他平台验证（unverified，macOS / Linux）**：
  1. `RESIZE_PULL_SCROLLBACK` 非 Windows 取核心默认（开）——本仓在
     Windows 显式设 false，非 Windows 分支是「不设置即默认」，需要
     macOS / Linux 实机确认增高窗口回拉历史的手感（CORE-27/28 交叉）。
  2. `option_as_alt` 走库选项（`GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT`，
     CORE-04）：编码结果与库单测对齐依赖 macOS 实键（⌥+b = meta+b）。
  3. shared memory 图像介质（GX-06 非 Windows 档）：库声明支持，实机
     `timg`/`chafa` 的 file / temp / shm 三介质显示验证。
  4. ghostty 后端的动画播放（GX-04）与动图帧率——Windows 上 conhost 不转发
     APC，且 SSH 通道已随 ADR-079 移除，需在 macOS / Linux 本地会话验收。
  5. 终端字体簇宽度 / 表格对齐在 ghostty 后端的既有验证（ADR-060 步骤 2）
     继续积累。


### 2026-12-26（ADR-078 应用层批次）待平台验证

Windows 本机已过 `cargo check --all-targets` 与三项门禁；以下留待对应平台：

> 状态（2027-01-01，[ADR-081 实施修订](../decisions/081-nsh-ui-rewrite.md)）：当前纯 nsh Terminal 不提供
> `minimum_contrast` 与 `padding_color`，以下对应视觉项为
> implementation-deferred / not applicable to current implementation；其它
> 键位、toast、进度与指针项仍需平台验证。

- macOS：`cmd-=` / `cmd--` / `cmd-0` / `cmd-alt-up` / `cmd-alt-down` 五条新
  键位的实际到达与参考表显示；通知 toast、侧栏通知标记与会话行进度的
  观感；留白延伸与最小对比度的渲染（implementation-deferred，不适用于当前
  实现）；`Ctrl` 无关，无 Shift+符号键的到达形态问题。
- Linux：非 macOS 键位的**到达形态**——当时 gpui 的 Linux 后端同样「Shift 只对
  大写字母保留」，`ctrl-shift-=` 预期以 `ctrl-+` 到达（与 Windows 同口径），
  需一次实机确认（含 GNOME/Wayland 的 Ctrl+Shift 与输入法切换热键冲突）；
  留白延伸、对比度（implementation-deferred，不适用于当前实现）、toast、
  进度、指针形状的实机冒烟。nsh 迁移后按新平台后端复验。
- 人工清单见 `manual-acceptance.md`「终端外观与核心事件呈现」小节。

### 2026-12-26（Windows 本地会话不转发程序侧 OSC，ADR-078 呈现能力边界）

- **平台事实（2026-12-26 主会话实机实验）**：Windows 本地会话走 ConPTY，
  它不转发程序输出里的 OSC 序列——PowerShell 发 OSC 9;4 / 133 / 22 / 777，
  文字上屏但 Progress / CommandMarks / Pointer / Notify 四类控制事件一条
  都到不了应用（与 ADR-025 记录的 conhost 吞 DECSET/OSC 同源）。后果：
  通知、进度、命令标记导航、OSC 22 指针形状在 **Windows 本地会话不可用**，
  不是应用缺陷；macOS / Linux 本地会话不受影响（原 SSH 通道已随 ADR-079 移除）。
- 验证方式：ghostty 后端 + macOS / Linux 本地会话里 `printf` 发对应序列逐条核对呈现；
  Windows 本地会话同一序列确认「文字上屏、无事件、界面无变化」。
- 待复核：ConPTY 未来版本若开始转发（对照 microsoft/terminal 上游），本条
  按新构建复验后删除。

### 2026-12-27（评审修复：非 Windows 探针转义与 shell 语法）

评审修复会话改了 `session_e2e.rs` 的 `#[cfg(not(windows))]` 分支：4 处彩色探针
的单反斜杠 `\033`（Rust 里被词法成 NUL+`33`，不是 ESC）还原为双反斜杠
`\\033`；2 条只写
PowerShell 语法的裸测试（alacritty 跳标记、悬停相对路径）补了 bash 变体。
Windows 上这些分支不编译，本机只能验证 `cargo check --all-targets`；
macOS / Linux 需实跑这 6 条 e2e 确认探针可达（彩色输出、滚轮回看、悬停
链接回报），跑法见 `runbooks/perf-acceptance.md` 的本地口径（SSH 门控半边已随 ADR-079 删除）。


### 2026-12-28（ADR-079：移除 SSH/SFTP 后的跨平台验证）

SSH/SFTP 整体移除（ADR-079）。Windows 实机：`cargo fmt` / `cargo clippy
--workspace --all-targets` 零警告、`cargo test --workspace` 全绿（671 通过）。
待 macOS / Linux 复验：`cargo check --all-targets` 各一次（session 传输的
cfg(unix) 分叉面已随 forward/socket2 删除，本地 PTY 分支未动）；本地 PTY 的
e2e 与性能验收按 runbooks/perf-acceptance.md 的本地口径复跑。此前依赖 SSH
通道的 Windows 验收项（kitty 图像、OSC 事件四类）口径已改为「Windows 不支持，
只在 macOS/Linux 验收」，不再需要 SSH 通道。
