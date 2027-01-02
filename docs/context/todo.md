# 聚合待办（唯一入口）

本文件聚合 zhimaterm 全部待办：功能池、人工验收、平台验证、技术债、明确不做/后置。
新待办先入此处再排期；完成的条目直接删除（细节文档如需留档自行维护，不在此重复勾选）。
建立于 2026-10-21。此前待办分散于 platform-verification、manual-acceptance、
perf-acceptance §5，现以本文件为唯一入口。

## 待人工验收（nsh 窗口）

具体步骤见 `manual-acceptance.md`（该文件全空后删除）。SSH/SFTP 相关待验收项
（连接编辑模态、主机信任、SFTP/传输口径）已随 ADR-079 移除失效：

- nsh 迁移人工验收（ADR-081，2026-12-31）：IME、宽字符、鼠标/Shift、选区、
  图像、字体特性、菜单、标题栏、最小窗口、字号缩放与运行面板 `Ctrl+/`；
  macOS/Windows/Linux 均 unverified，步骤见 `manual-acceptance.md` 同名小节。
- 窗口顶栏与侧栏动作行剩余：macOS 全套；Windows 关闭钮悬停红底与最小化；
  Linux 平台验证。
- 终端搜索条位置剩余：分屏聚焦格；正则开关与「正则无效」文案。
- 左栏剩余：toast 自动消失逐秒观察、
  本地探针切段停采样的线程级观察。
- 2026-11-17 批次剩余：Windows/Linux 连字开关与字体特性实机（字形数判据）。
- 分屏焦点描边与网格留白剩余：点击留白只聚焦、切焦点不重排、回看滚动标记、
  搜索/运行/提示块不被遮挡。
- kitty 图像协议静态图剩余：`chafa`/`timg` 实机口径；分层 z 序、裁剪矩形、
  分块大图、删除命令的画面级效果；应用内 WSL 会话只有文本；macOS/Linux 实机。
- PowerShell cwd 同步剩余：含空格路径、注册表路径不落工作区、`$PROFILE` 未改、
  关闭后新会话回 PEB 行为。
- Agent 会话恢复（ADR-069）与 Agent hooks 实际安装/重启提示/忽略/卸载：
  Pi/Claude/Codex/Grok/OpenCode 各过一遍，Codex 额外确认 `/hooks` 信任；
  同格旧 Pi + 新 Claude 的取新规则、Unix 配置 mode 保持。
- WSL 管理剩余：稀疏 VHD 开/关、调整磁盘大小、移动的真实执行；命令进行中
  禁用态；关停 WSL / 强制关停的实际执行与确认。
- 终端外观与核心事件呈现（ADR-078，2026-12-26）：临时字号缩放与标记导航
  手感、通知 toast / 侧栏标记 / 会话行进度观感、OSC 22 指针形状、相对路径
  链接打开与拖选边缘自动滚动——清单见 `manual-acceptance.md` 同名小节。
  UX-18–31 的最小对比度与留白延伸已标 implementation-deferred，不列入当前
  人工验收（ADR-081 实施修订）。

SSH/SFTP 已随 ADR-079 整体移除，相关功能与待办不再保留。

## 平台验证

- macOS 手工冒烟：键位惯例、菜单、字体回退、探针面板实机显示（libproc 修复后
  需重启应用确认；lsof unverified）。
- Linux 侧只记录过 `cargo check --all-targets`（2026-10-18），`cargo test` 与 perf
  套件在 Linux 的运行记录缺失（unverified）；含 ConPTY/PEB 等平台分叉的
  功能 Linux 侧仍缺一次同款构建与实机验证（本机 Linux 交叉 check 卡在 wayland
  系统依赖）。
- 窗口顶栏（ADR-057）：Linux 分支待一次 `cargo check --all-targets` + 实机冒烟
  （caption 按钮、Client 装饰、拖拽/双击/缩放）；Linux CSD 的阴影/圆角精修
  （`set_client_inset`/`set_client_corner_radii`）后置。
- 遗留（2026-11-16 发现，先于顶栏批次存在）：`wsl::tests::wsl2_size_reads_ext4_vhdx`
  与 `wsl1_size_sums_directory` 在 macOS 上失败（干净 main 同样失败，
  stash 对照确证；WSL 批次应只在 Windows 验证过）；`install_args` 的
  dead_code 警告已随本次补 `#[cfg(windows)]` 门。两个失败用例需要 WSL
  批次的作者在 Windows 上复核门控或修断言。
- CI 三平台 matrix：暂缓（见「明确不管/后置」）。
- ADR-060 步骤 2/3 剩余（2026-11-21）：ghostty 后端在 **Linux** 的真实使用
  验证（表格对齐、TUI、IME、长尾；Windows 已于同日实机过探针三内核
  对照，见 platform-verification）；验证通过后把默认后端从 alacritty 切到
  ghostty（切默认是单独决策，需先更新 ADR-060 再动行为）。

## nsh 迁移待验（ADR-081，2026-12-31）

- 三平台的 `cargo check --all-targets`、`cargo test --workspace`、`task install`
  与真实窗口启动均未按 nsh 基线重跑；逐格状态见 `platform-verification.md`，
  当前全部 unverified。
- nsh 接缝能力待实测：Linux 主选区与中键粘贴、系统级桌面通知、IME 逐段
  下划线、Wayland resize 后的帧调度、图像分层/裁剪与字体特性。缺能力时按
  ADR-081 判断是否另行立项，不保留第二套 UI 栈。
- 运行面板 `Ctrl+/`、最小窗口与字号缩放需要在三平台真实窗口复核；headless
  断言只覆盖布局/焦点语义，不能替代窗口系统行为。

## 功能池 P2 剩余

Zmodem（rz/sz）、GBK/编码切换、X11 转发、chmod/属主编辑、传输限速/断点续传/并行、
会话分组、密钥生成器、快捷键自定义/多窗口；另有兼容性小项：小键盘
APP_KEYPAD 编码（nsh 下是否区分小键盘尚待实测；若仍缺能力则单独决策；
自 alacritty-lessons 调研归档时移入）。
- **纯 nsh Terminal 渲染缺口（[ADR-081 实施修订](../decisions/081-nsh-ui-rewrite.md)，2027-01-01）**：
  `minimum_contrast`、`padding_color`（`background` / `extend` /
  `extend-always`）与 Powerline/prompt 留白延伸不提供；SGR 下划线
  双线/波浪/点线/虚线、下划线颜色、块光标文字反相当前降级。补齐需 nsh 公开
  接缝或新 ADR/Canvas 渲染决策。Linux 主选区/中键粘贴、系统级原生通知仍为
  平台待验项。
（手动重命名已于 2026-10-27 落地，ADR-047。）
（背景与排序见归档的 `archive/mobaxterm-gap-and-priorities.md` §3 P2。）

## 技术债

- Windows 本地与 WSL 会话不显示图像：根因是**系统自带的 conhost 不转发 APC**
  （本仓直接链 kernel32 的 `CreatePseudoConsole`），不是 ConPTY 机制的固有
  限制——OpenConsole 会转发（2026-12-01 本机实测，ADR-065 修订段 6）。产品
  现状不变（Windows 不支持，原 SSH 通道随 ADR-079 移除）。候选通路是应用自带 ConPTY 包，**是否立项
  待定**，前置条件见 ADR-065 修订段 7：拿到同时含「图像序列后复核光标」
  （microsoft/terminal #20009）与「输入方向转发 APC 应答」（#20953）的上游
  构建（后者 2026-11-30 才合并，已发布版本均不含）；用它接应用做画面级
  验证（本地 PowerShell 跑 `scripts/kitty-image-probe.py`，图后继续输出、
  滚动、TUI）；核实二进制来源与版本固定方式、许可声明、Windows 10 兼容
  下限；复核启动序列差异（DA1 查询、开机 OSC 0 标题）对既有应答与 ADR-053
  开机标题逻辑的影响；新 ADR 推翻 ADR-025「直接链 kernel32」的选择。
- **字体覆盖与 fallback**（2026-11-21 探针实测发现，决策单独处理）：主字体
  （JetBrains Mono）缺字形时无 fallback 链——块元素 `▔`(U+2594) `▁`(U+2581)
  `▏`(U+258F) 与双线制表符 `═║╔╗╚╝` 显示异常，键帽 `1️⃣`（VS16 序列）无
  emoji 字形回落、`⚠️` 呈文本样式。方向：调研 kitty/wezterm/ghostty 的
  字体 fallback 做法，给终端网格加可配置的 fallback 字体链（emoji 至少
  落 Segoe UI Emoji/平台等价物）；块元素/制表线先核对 ADR-034 几何表是否
  全覆盖（`▔▁▏` 理论上在 U+2580–259F 内，实测行为待查证是几何缺口还是
  字形路径）。关联 unverified：彩色 emoji 三平台字体回退表现。
- （2026-10-22 的 settings 测试 fixture 的 Unix 绝对路径已修，见 `settings::test_paths`；
  known_hosts 并发写条目随 SSH 移除失效，ADR-079。）

## unverified

- ~~连字（ligature）跨格成形未实测~~（2026-11-17 实测关闭：macOS CoreText
  对 calt 完全不应用，连字从不成形，见 ADR-059 已知限制段；Windows/Linux
  待实机用同一字形数判据验证）。
- 彩色 emoji 三平台字体回退表现。
- macOS lsof 实机输出（Windows 侧 lsof 对应项——GetExtendedTcpTable 参数序与
  字节序——已于 2026-10-22 用实机测试 `own_listening_sockets_appear_in_the_sample`
  验证）。

## 明确不做 / 后置 / 不管

- **已决议（2026-12-23，ADR-076；2026-12-24 随 ADR-077 复核；2026-12-28 随 ADR-079 连同 SFTP 一并移除）**：SFTP 确认覆盖上传曾正式
  接受直接截断写目标（非原子），不再要求 posix-rename 原子覆盖（russh-sftp 不经该扩展）；
  新文件上传仍走临时文件 + 不覆盖 rename 提交。该语义不再是待办或后置项。
- **不管（2026-10-21 决定）**：CI 三平台 matrix（requirements §2 的要求保留，不排期）。
- **已落地（2026-10-30，后续调整为 stable 通道）**：Rust 工具链约定
  （`rust-toolchain.toml` 指定 stable，编译期下限见 `Cargo.toml` 的 `rust-version`）
  ——原「不管」条目已按可复现构建的要求补上，CI matrix 部分仍按上面的口径不排期。
- **明确不做（2026-11-17 讨论）**：滚动历史上限按字节/内存设限。维持行数口径
  （ADR-035）：后端语义无法统一——alacritty 上游只有行数 API，ghostty 原生
  `SCROLLBACK_MAX_BYTES` 被有意留空（行数才是口径；讨论时的第三后端 termwiz
  已随 ADR-060 步骤 3 退役，结论不变）；用户可见
  单位与主流终端一致；性能验收也按行数断言。内存最坏 100k 行 150–200 MB 已写入
  设置注释。若将来真实痛点是宽窗口内存放大（内存 ≈ 列数 × 行数 × ≤72B/格），
  备选是内部派生守卫（按列数收紧有效行数上限），对用户不可见。
- **明确不做**：见 `archive/mobaxterm-gap-and-priorities.md` §3 P3（本地编辑器编辑远端文件、
  命令片段、Telnet/串口决策项、RDP/VNC/XDMCP/网络工具箱、内嵌
  X server、Mosh、背景透明未立项）。
