# ADR-078：终端核心能力全面原生化

状态：已接受（2026-12-26）

## 背景

ADR-060 为 VT 入站立下「原样接入」原则并砍掉了第一轮兼容层（簇回写、DA1
对齐、应答统一），但同一批「让两个后端看起来一样」的逻辑仍在其余能力上
存活：按键 / 鼠标 / 粘贴 / 焦点编码与选区 / 搜索是共享层一份实现两后端共
用，ghostty 适配层另有 resize 回拉、历史上限钳制、同步输出切块三处自述
「与 alacritty 一致」的对齐逻辑。同一时期 nsgo（同样建在 libghostty-vt 1.0
上）展示了核心原生路径的完整形态：KeyEncoder / MouseEncoder / paste /
focus 编码、Selection gesture、Search、Formatter 复制、快照存取、压缩与
动画 tick、无载荷探针代答。

决策（仓库所有者 2026-12-26）：把「原样接入」从 VT 入站扩展到全部核心
能力——输入编码、选区、搜索、cwd、通知类 OSC、状态导出。两个后端不再被
要求表现一致，各自只用自己核心原生提供的能力。

## 决策

### 1. 胶水判定标准

一段逻辑是胶水，当且仅当它存在的理由是以下之一：让两个后端看起来一样；
在一个核心里模拟另一个核心（或别的终端）才有的能力；替核心补上核心选择
不做的事。判定依据是代码注释与 ADR 的自述，不凭猜测。凡注释里写着
「与 alacritty 一致」「换后端手感不变」「行为才与 vte 等价」的，逐条对照。

### 2. 移除清单（13 条）

| # | 逻辑 | 去向 |
|---|---|---|
| 1 | 共享按键编码含 kitty flag 1 模拟（`disambiguate_esc_codes`/`csi_u`） | ghostty 改用库 KeyEncoder；模拟删除 |
| 2 | Alt+方向键翻译成 meta（`alt_meta_equivalent`） | 删除，两后端都发标准修饰序列 |
| 3 | 共享鼠标 / 焦点 / 粘贴编码 | ghostty 改用库编码；alacritty 留最小编码 |
| 4 | alacritty `Config` 的 `kitty_keyboard: true` | 删除（它是 1 的开关） |
| 5 | 共享选区语义（「对齐 Alacritty」） | ghostty 用库 Selection gesture；alacritty 用上游 `Selection` |
| 6 | 共享搜索（智能大小写、单行匹配边界） | ghostty 字面量用库 Search、正则走应用层；alacritty 用上游 `RegexSearch` |
| 7 | `set_resize_pull_scrollback(true)` | 非 Windows 不设（取核心默认）；Windows 设 false |
| 8 | 历史上限钳制（`history_value` 钳回配置、`clamp_offset`） | 删除，上报核心原值 |
| 9 | `split_sync_chunks`（BSU/ESU 切块） | 删除，单块直写；定格帧改回调时刻抓取 |
| 10 | 跨后端一致性契约测试（`contract!`） | 改各后端原样断言 + 结构不变量 |
| 11 | OSC 7 进核心前剥离并代解析（ghostty 会话） | ghostty 走核心原生 PWD；扫描器只对 alacritty |
| 12 | 明暗应答回调恒返回 false | 按主题明暗应答，2031 开启时上报变化 |
| 13 | 文件头与注释里的对齐口径 | 改写为原样口径 |

### 3. 不是胶水、保留

各有真实契约支撑，或属于渲染模型与本仓自有协议：中性网格快照
`ViewportFrame`/`GridCell` 与 `TerminalCore` 读路径；后端 trait 接缝；
`set_theme_defaults`；ConPTY 开机标题过滤（ADR-053）；宿主侧 cwd 采样；
OSC 7577 扫描器（ADR-069）；块元素几何绘制（ADR-034）；`option_as_alt`
的字符合成（ADR-033）；滚动历史按行设限（ADR-035）；同步输出 150 ms 超时
值（kitty 协议推荐值）。

### 4. 唯一例外：alacritty 的最小编码

alacritty_terminal 0.26.0 不提供按键 / 鼠标 / 焦点 / 粘贴编码（`Event` 无
`Paste`，无编码模块），没有它默认后端无法打字。保留一份只服务 alacritty
后端的最小编码：文本键、Ctrl、Alt（ESC 前缀与 `option_as_alt`）、DECCKM、
功能键、Shift+Tab、括号粘贴、鼠标三协议、焦点。其中属于胶水的部分移除：
kitty 协议模拟（flag 1）、Alt+方向键 meta 翻译。

### 5. 显式后果（不是缺陷，验收不按回归处理）

alacritty（默认后端）：不再模拟 kitty 键盘协议（`CSI > 1 u` 后按键仍是
legacy 形态，`CSI ? u` 无应答）；Alt+←/→ 不再按词移动；选区与搜索回到上游
语义。ghostty：kitty 五 flag 与 modifyOtherKeys 生效；选区 / 复制是 Ghostty
口径；字面量搜索不区分 ASCII 大小写；历史上限是估计值（页粒度）；macOS /
Linux resize 回拉取核心默认（开）；图像存储上限 64 MiB。两后端共有：程序
开着鼠标上报时按住 Shift 拖动做本地选区不上报；URL 遇中文标点与制表符
结束；相对路径按会话当前目录识别。

### 6. 鼠标归属裁决唯一化

`Shift` 按下 → 本地手势；否则核心接管 → 上报；否则备用屏滚轮转方向键；
否则本地选区与滚动。两后端共用这条裁决规则，实现在共享层一处。

## 后果

- `input.rs` / `selection.rs` / `search.rs` 不再是两后端共用的一份实现：
  alacritty 最小编码归 alacritty 模块，ghostty 正则扩展归 ghostty 模块，
  其余删除；`TerminalModel` 只转发。
- 契约测试改口径：跨后端不再有「同一场景断言一致」的对齐测试；保留结构
  不变量（随机脚本回放后快照自洽、不越界、选区可复制）与同一场景对每
  后端按规格各自断言的参数化测试（VT 规范语义与本仓自有协议，差异用
  label 分支），被删的一致断言换成各后端原样断言或在
  [vt-support-matrix](../context/vt-support-matrix.md) 记账。
- alt-arrow-word-motion.md 的口径被本 ADR 取代，已从 `docs/context/` 移入
  `docs/archive/` 并加归档注记。

## 验证

- 每条行为变更先写会失败的测试再实现；场景映射见 bdd-core-native.md
  「场景 → 测试映射」。
- 收尾检查三项全绿；`#[cfg]` 分叉代码 Windows 本机 `cargo check
  --all-targets`；macOS / Linux 项记入 platform-verification.md。

## 修订（2026-12-26）：应用层呈现半边落地（app 角色）

决策与场景映射的应用层半边已在 app/ui/base 落地，行为口径与本文一致：

- 通知 / 进度呈现（总纲 D6）：活动标签 toast、非活动标签侧栏标记、会话行
  进度徽标与结束清除，归会话视图状态机与外壳渲染（ADR-067 修订段）。
- OSC 22 指针形状（CORE-26）的视图映射：34 个形状穷尽映射到 gpui
  `CursorStyle`，没有对应样式的回落默认箭头。
- 命令标记导航（CORE-24 / UX-39–43）的键位与分派：`⌘⌥↑/↓` 与
  `ctrl-shift-↑/↓`（ADR-072 修订段），worker 侧 `JumpMark` 滚视口。
- 临时字号缩放（UX-01–05）、最小对比度（UX-18–24）、留白底色（UX-25–31）、
  相对路径识别（UX-10–17）与拖选边缘自动滚动（CORE-12 视图半边）的落地
  修订见 ADR-072 / 022 / 064 / 055 与 features.md。

### Windows 本地会话的平台边界（2026-12-26 主会话实机补记）

Windows 本地会话走 ConPTY，它**不转发**程序输出里的 OSC 序列：PowerShell
发 OSC 9;4 / 133 / 22 / 777，文字上屏但 Progress / CommandMarks / Pointer /
Notify 四类控制事件一条都到不了应用（与 ADR-025 记录的 conhost 吞
DECSET/OSC 同源）。因此通知、进度、命令标记导航、OSC 22 指针形状在
Windows 本地会话不可用——这是宿主终端机制的平台事实，不是本仓缺陷；验收
走 SSH 会话或 macOS / Linux 本地（条目见 manual-acceptance 与
platform-verification）。alacritty 会话本就无这些事件源，不受影响。

## 修订（2026-12-27）：验收对账——Kitty 无载荷探针由核心原样应答

libghostty-vt 1.0.0 自身会对无载荷 `a=q` 探针应答：尺寸合法时回
`EINVAL: invalid data`（「完整加载后丢弃」遇到空载荷失败，不分配图像），
尺寸超核心上限或超过存储上限回 `EINVAL: dimensions too large`，未放开的
介质回 `EINVAL: unsupported medium`。实现不再做喂入侧代答与应答改写，字节
流原块直写核心、应答原样透传。原 BDD 场景 GX-01 的 `OK` 期望因此不成立，
按核心原样行为记账（见 ADR-065 2026-12-27 修订段与
bdd-scrollback-graphics GX 场景）。

## 修订（2027-01-01，ADR-081 实施修订）：纯 nsh Terminal 渲染的收窄

2026-12-26 修订中“最小对比度（UX-18–24）、留白底色（UX-25–31）已落地”的描述
不再符合当前实现：本轮终端为纯 nsh Terminal 原样渲染，nsh 0.12 没有相应公开
接缝，这两项标为 implementation-deferred，旧配置字段按未知字段忽略。SGR 下划线
变体/颜色与块光标文字反相仍保留在快照，但当前绘制降级为单下划线/普通块光标。
通知、进度、命令标记导航与 OSC 22 指针形状的呈现继续有效；Linux 主选区/中键
粘贴与系统级原生通知仍为平台待验项。
