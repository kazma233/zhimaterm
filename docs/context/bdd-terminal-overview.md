# BDD 总纲：终端核心原生化与 nsgo 终端能力吸收

参照 nsgo（`github.com/nsgo-dev/nsgo` v0.7.0 的 `base/terminal`，同样建在
libghostty-vt 上）的终端实现，把 zhimaterm 的终端层推进到 ADR-060「原样
接入」原则的完整形态，并吸收它应用层可取的行为。

ADR-060 已经为 VT 入站立下「只接入原样的 VT，不做兜底和兼容修复；上游
差异原样暴露，不入适配层抹平」，并砍掉了第一轮兼容层（簇回写、DA1 对齐、
应答统一）。本批把同一原则扩展到其余全部核心能力：输入编码、选区、搜索、
cwd、通知类 OSC、状态导出。为此需要一份新 ADR 记录这次扩义，并给受影响的
旧 ADR 加修订段（清单见「文档与 ADR 同步」）。

本文是总纲：原则、移除清单、范围、显式后果、默认决策、分工与验收门禁。
场景分三篇，编号前缀分别为 CORE、UX、RS / GX / RN：

- [bdd-core-native.md](bdd-core-native.md)：核心能力原生化与胶水移除。
- [bdd-terminal-features.md](bdd-terminal-features.md)：应用层行为吸收。
- [bdd-scrollback-graphics.md](bdd-scrollback-graphics.md)：回滚恢复、Kitty
  图像、渲染增量。

基线：zhimaterm `4b94bfc`（2026-12-26，工作树干净）。全程不建分支、不提交，
提交由仓库所有者执行。

## 原则（仓库所有者 2026-12-26 决策）

> 注记（2026-12-28）：SSH/SFTP 已随 [ADR-079](../decisions/079-remove-ssh-sftp.md) 整体移除，本文中 SSH 门控场景与「Windows 验收走 SSH 会话」的口径作废；Windows 本地 ConPTY 不转发 OSC 的平台事实不变，相关验收只能在 macOS/Linux 进行。其余场景映射仍有效。


1. **不做双核心一致**。两个后端不再被要求表现一致，各自展示自己核心原有的
   行为。
2. **胶水一律移除**。判定标准见下节。
3. **核心原生优先**。核心原生提供的能力直接用核心的；核心不提供的，该后端
   就没有（「alacritty 没有就没有了」）。
4. **唯一的例外是让默认后端还能打字的最小编码**（见 D1）。
5. 默认后端仍是 alacritty。ADR-060 步骤 3（切默认）的闸门不动。

## 胶水的判定与移除清单

一段逻辑是胶水，当且仅当它存在的理由是以下之一：让两个后端看起来一样；
在一个核心里模拟另一个核心（或别的终端）才有的能力；替核心补上核心选择
不做的事。判定依据是代码注释与 ADR 的自述，不凭猜测。凡注释里写着
「与 alacritty 一致」「换后端手感不变」「行为才与 vte 等价」的，逐条对照。

| # | 现有逻辑 | 位置 | 去向 |
|---|---|---|---|
| 1 | 共享按键编码，含 kitty 协议 flag 1 模拟（`disambiguate_esc_codes` / `csi_u`） | `crates/terminal/src/input.rs` | ghostty 改用库 KeyEncoder；模拟删除 |
| 2 | Alt+方向键翻译成 meta（`alt_meta_equivalent`，`ESC b` / `ESC f`） | `input.rs` | 删除，两后端都发标准修饰序列 |
| 3 | 共享的鼠标 / 焦点 / 粘贴编码 | `input.rs` | ghostty 改用库编码；alacritty 留最小编码 |
| 4 | alacritty `Config` 的 `kitty_keyboard: true` | `backend/alacritty.rs` | 删除（它是上面那条模拟的开关） |
| 5 | 共享选区语义（「对齐 Alacritty 的行为，换后端手感不变」） | `selection.rs` | ghostty 用库 Selection gesture；alacritty 用上游 `Selection` |
| 6 | 共享搜索（智能大小写、单行匹配边界） | `search.rs` | ghostty 字面量用库 Search、正则走应用层；alacritty 用上游 `RegexSearch` |
| 7 | `set_resize_pull_scrollback(true)` | `backend/ghostty/mod.rs` | 非 Windows 不设（取核心默认）；Windows 设 false |
| 8 | `history_value()` 钳到配置上限、`clamp_offset()` | `backend/ghostty/mod.rs` | 删除，上报核心原值 |
| 9 | `split_sync_chunks`（按 BSU / ESU 切块） | `backend/ghostty/mod.rs` | 删除，单块直写；定格帧改为回调时刻抓取 |
| 10 | 跨后端一致性契约测试（`contract!`） | `contract.rs` | 改为各后端原样断言 + 结构不变量 |
| 11 | OSC 7 进核心前剥离并代为解析（ghostty 会话） | `crates/session/src/worker.rs`、`osc7.rs` | ghostty 走核心原生 PWD；扫描器只对 alacritty |
| 12 | 明暗应答回调恒返回 `false` | `backend/ghostty/vt.rs` | 按主题明暗应答，并在 2031 开启时上报变化 |
| 13 | 文件头与注释里的对齐口径 | `backend/mod.rs`、`selection.rs`、`search.rs`、`input.rs` 文件头 | 改写为原样口径 |

**不是胶水、保留**（各有真实契约支撑，或属于渲染模型与本仓自有协议）：
中性网格快照 `ViewportFrame` / `GridCell` 与 `TerminalCore` 读路径；后端 trait
接缝；`set_theme_defaults`；ConPTY 开机标题过滤（ADR-053）；宿主侧 cwd 采样；
OSC 7577 扫描器（ADR-069）；块元素几何绘制（ADR-034）；`option_as_alt` 的
字符合成（ADR-033）；滚动历史按行设限（ADR-035）；同步输出 150 ms 超时值。

## 范围总表

| 类别 | 条目 | 场景 |
|---|---|---|
| 核心原生化 | ghostty 按键 / 鼠标 / 粘贴 / 焦点编码交给库 | CORE-01 – 10 |
| | ghostty 选区交给库 | CORE-11 – 15 |
| | 搜索归位（库 Search + 应用层正则 / 上游 `RegexSearch`） | CORE-16 – 20 |
| | ghostty 原生事件：OSC 7、通知、进度、OSC 133、明暗、OSC 22 | CORE-21 – 26 |
| | 适配层去对齐：历史上限、resize 回拉、同步输出定格 | CORE-27 – 29 |
| | 行内尺寸上报（2048）验证 | CORE-30 – 31 |
| | alacritty 只留原生 + 最小编码 | CORE-32 – 34 |
| | 共享层瘦身、契约测试改口径 | CORE-35 – 36 |
| 应用层 | Shift 旁路鼠标上报 | CORE-08 |
| | URL 在中文标点与制表符处截断 | UX-06 – 09 |
| | 相对路径识别 | UX-10 – 17 |
| | 临时字号缩放 | UX-01 – 05 |
| | 最小对比度（implementation-deferred） | UX-18 – 24 |
| | 留白延伸底色（implementation-deferred） | UX-25 – 31 |
| | 通知与进度的界面呈现 | UX-32 – 38 |
| | 命令标记导航 | UX-39 – 43 |
| 回滚与图像 | ghostty 回滚改用核心二进制快照 | RS-01 – 18 |
| | 滚动历史压缩 | RS-19 – 20 |
| | Kitty 无载荷探针（核心原样应答） | GX-01 – 03b |
| | Kitty 动画、介质、存储上限 | GX-04 – 08 |
| | 视口按脏行增量物化 | RN-01 – 03 |

**明确不做**：

- Linux 主选区与中键粘贴——gpui 时期缺少接口，曾记入 `todo.md`；nsh 平台
  后端能力仍为平台待验项（ADR-081 实施修订），不能宣称已支持。
- 右键菜单（ADR-063 已退役）、系统级桌面通知（产品口径为窗口内呈现；nsh
  后端系统级原生通知仍为平台待验项，ADR-081 实施修订）、
  IME 逐段下划线（不在本批验收项）、ConPTY 启动参数（现状更完整，不动）。
- 默认后端切换（ADR-060 步骤 3）。

## 显式后果

以下是原则的直接结果，不是缺陷，验收时不按回归处理：

**alacritty（默认后端）**

- 不再模拟 kitty 键盘协议：程序推入 `CSI > 1 u` 后按键仍是 legacy 形态，
  `CSI ? u` 查询无应答。
- Alt+←/→ 不再被翻译成按词移动。裸 bash / zsh 里的按词移动要靠用户自己的
  绑定或 shell 集成。
- 选区与搜索回到上游 `Selection` / `RegexSearch` 的语义。

**ghostty**

- kitty 键盘协议五个 flag 全部生效，`modifyOtherKeys` 生效。
- Alt+←/→ 发标准修饰序列，同上。
- 选区手感变为 Ghostty 的（词边界、边缘自动滚动、复制时拼接软换行）。
- 字面量搜索不区分 ASCII 大小写（不再是智能大小写）；匹配边界以库为准。
- 滚动历史上限是页粒度的估计值，实际保留的行数可高于也可低于配置值
  （均匀短行大流量下实测会低于配置值）。
- macOS / Linux 上增高窗口且光标在底行时，会把历史拉回视口；Windows 不会。
- 备用屏期间也写回滚；回滚文件换成二进制快照。切换当次，旧 `.log` 不会被
  ghostty 会话恢复（一次性丢上一份历史）。
- 图像存储上限从 10 MB 提到 64 MiB。

**两后端共有**

- 程序开着鼠标上报时，按住 Shift 拖动做本地选区，不上报。
- URL 遇到中文标点与制表符结束；相对路径按会话当前目录识别。
- ADR-078 原设计曾把留白默认延伸边缘格底色，并允许 `padding_color =
  background` 关闭；当前纯 nsh Terminal 不提供该设置与延伸，见
  [ADR-081 实施修订](../decisions/081-nsh-ui-rewrite.md)。

## 默认决策

以下取值在场景里已经按「默认」一栏写死。要改备选一栏的，改对应场景即可。

| # | 决策 | 默认 | 备选 |
|---|---|---|---|
| D1 | alacritty 后端的输入编码 | 保留最小编码（文本键、Ctrl、Alt、DECCKM、功能键、Shift+Tab、括号粘贴、鼠标三协议、焦点）；删掉 kitty 模拟与 Alt+方向键翻译 | 不保留——默认后端无法打字，不可行 |
| D2 | OSC 7 对 alacritty | 保留应用层扫描器。ADR-070 的 PowerShell cwd 同步依赖它，而默认后端是 alacritty | 纯度优先一并移除——默认后端上 PowerShell cwd 同步失效 |
| D3 | ghostty 的搜索 | 字面量走库；正则 / 区分大小写作为应用层扩展保留（nsgo 同款） | 全部走库，放弃正则 |
| D4 | ghostty 回滚文件 | 核心二进制快照 `<编号>.snapshot`。库自带快照 API，比 VT 文本导出完整（含模式、调色板、图像、两块屏），不需要切回主屏的技巧 | VT 文本导出 |
| D5 | ghostty 的 resize 回拉 | Windows 关；其他平台取核心默认（开） | 全平台关 |
| D6 | 通知的呈现 | 活动标签内走窗口级 toast（Info 档 2.5 秒）；非活动标签只点亮侧栏标记 | — |
| D7 | 新键位 | macOS `cmd-= / cmd-- / cmd-0 / cmd-alt-up / cmd-alt-down`；其他平台对应 `ctrl-shift-…` | — |
| D8 | 新设置默认值 | 历史设计：`minimum_contrast = 1.0`（关）、`padding_color = extend`（开）；当前纯 nsh Terminal 不提供，不作为运行口径（ADR-081 实施修订） | — |
| D9 | 图像存储上限 | 64 MiB | 维持 10 MB |
| D10 | 渲染增量 | 等价性优先；性能门槛（RN-02 / RN-03）不达标时保留全量物化，在 `todo.md` 记账 | — |

## 分工与阶段

三个 subagent，两个阶段。阶段 1 是基座，必须先完成并全绿；阶段 2 的两位
并行。

| 角色 | 阶段 | 独占写入范围 | 交付 |
|---|---|---|---|
| `core-native` | 1 | `ffi/ghostty-vt-sys/**`、`crates/terminal/**`；`crates/session` 与 `crates/app` 里仅为编译通过的最小桩；ADR-078 与核心 / 回滚 / 图像相关 ADR 修订 | CORE-01 – 36、RS 的核心能力（快照编解码、压缩、恢复整形入口）、GX-01 – 08、RN-01 – 03 |
| `session` | 2 | `crates/session/**` | RS-01 – 20 的落盘 / 恢复管线与调度；CORE / UX 里需要 worker 配合的端到端用例 |
| `app` | 2 | `crates/app/**`、`crates/ui/**`、`crates/base/**`；UI 相关文档 | UX-01 – 43；CORE 的 OSC 22 指针形状映射；UI 相关 ADR 修订与 `manual-acceptance.md`、`todo.md` |

协作规则：

- 阶段 1 允许在别人的范围里加最小桩（空实现分支、只转发的事件），并保证
  三项门禁全绿后再交棒；阶段 2 的两位把桩换成实现。
- 同一文件在同一阶段只有一个写入者。只做局部修改（Edit），不整文件覆盖；
  编辑冲突时先重读再改。`Cargo.toml` 与 `Cargo.lock` 只在确需新依赖时动，
  新依赖要单独说明理由。
- 阶段 2 并行时，对方 crate 的编译错误不是自己的问题：等一会儿重试，不要
  去改对方的文件。两边都结束后由主会话跑一次全工作区门禁做集成确认。
- 行为口径以本批 BDD 与已接受 ADR 为准。与实现冲突时先改文档再改行为。
  发现 BDD 写错或不可行，停下来在汇报里说明，不要自行改口径。

## 验收

### 门禁（每个角色交棒前自报，主会话复核）

1. `cargo fmt --all -- --check` 无差异。
2. `cargo clippy --workspace --all-targets` 0 warning。
3. `cargo test --workspace` 全绿。
4. 改了 `#[cfg]` 分叉代码的，在当前平台（Windows）跑 `cargo check
   --all-targets`；macOS / Linux 的验证项记入 `platform-verification.md`。
5. 改了 `SHORTCUTS` 表的，键位表测试通过（无重复键位）。
6. 不提交。

### 场景与测试

- 每条行为变更先写会失败的测试，再实现到通过。被删的行为，其测试随行为
  删除或改成新口径的原样断言，不保留「应该一致」的断言。
- 各篇「场景 → 测试映射」是验收清单：汇报时逐条给出场景 ID、测试名、结果
  （通过 / 未做 / 偏离及原因）。标注「人工」或「代码评审」的项照实标注。
- 快照、图像、恢复类用例用真实核心与真实临时文件，不 mock 核心库。

### 人工验收

自动化覆盖不到 nsh 窗口里的真实指针、输入法与系统集成的部分，按
`manual-acceptance.md` 的既有格式新增一节，至少包含：

- ghostty 会话：键盘协议（`cat -v` 对照）、鼠标上报与 Shift 旁路（less /
  vim / tmux）、选区手感、搜索、命令标记导航、通知与进度。
- 回滚恢复：正常重启、全屏程序中重启、文件损坏、Windows ConPTY 下重启。
- 图像：`timg` / `chafa` / `kitty +kitten icat` 的探针与显示；macOS / Linux
  本地会话（动图与静态图均在此验收；Windows 不支持，原 SSH 通道已随 ADR-079 移除）。
- 视觉：留白延伸、最小对比度 implementation-deferred，不适用于当前实现；
  字号缩放、OSC 22 指针形状仍需人工验收。
- 性能：`runbooks/perf-acceptance.md` 的本地性能用例复跑，记录数值。
- macOS / Linux 上补验：`resize` 回拉、shared memory 介质、`option_as_alt`
  走库选项。

### 文档与 ADR 同步

| 文档 | 动作 | 负责 |
|---|---|---|
| `decisions/078-…md`（新增） | 「核心能力全面原生化」：把 ADR-060 的原则扩展到输入 / 选区 / 搜索 / cwd / 通知 / 导出；记录胶水判定标准与保留清单 | `core-native` |
| ADR-050 | 修订段：契约测试不再保证换后端行为一致 | `core-native` |
| ADR-051 | 修订段：物化方式、回拉、历史上限口径；增量物化 | `core-native` |
| ADR-015 | 修订段：ghostty 匹配边界与大小写取库结果 | `core-native` |
| ADR-031 | 修订段：kitty 模拟与 Alt+方向键翻译退役 | `core-native` |
| ADR-039 / 040 / 046 / 049 | 修订段：ghostty 回滚改快照文件，两种文件并存，门控不变；文件格式（`<编号>.snapshot`、文本头 + 核心快照）、互斥清理、压缩调度口径由 `app` 角色在阶段 2 补记 | `core-native` / `app` |
| ADR-065 | 修订段：无载荷探针（核心原样应答）、动画、介质、64 MiB | `core-native` |
| ADR-070 | 修订段：设置语义收窄 | `core-native` |
| ADR-060 | 进度注记：步骤 1 补完 | `core-native` |
| ADR-022 | 修订段：最小对比度（ADR-081 实施修订后为 implementation-deferred） | `app` |
| ADR-055 | 修订段：相对路径 | `app` |
| ADR-064 | 修订段：留白颜色三档（ADR-081 实施修订后为 implementation-deferred） | `app` |
| ADR-067 | 修订段：通知 toast 与侧栏标记 | `app` |
| ADR-071 | 修订段：终端页新增 `minimum_contrast` 与 `padding_color`（ADR-081 实施修订后当前不提供） | `app` |
| ADR-072 | 修订段：五条新键位（含非 macOS 到达形态拼写）、通知图标、OSC 22 → CursorStyle 映射（验收更正：键位约定在 ADR-072，与分屏的 ADR-014 无关） | `app` |
| `context/features.md`、`key-encoding.md`、`vt-support-matrix.md`、`GLOSSARY.md`、`todo.md`、`manual-acceptance.md`、`platform-verification.md` | 按「场景 → 测试映射」末尾的去向说明改写 | 各按归属 |
| `context/manual-acceptance.md`、`platform-verification.md`、`features.md`、ADR-078 | 登记 Windows 本地会话（ConPTY）不转发 OSC 的平台边界：通知 / 进度 / 命令标记 / OSC 22 只在 macOS / Linux 本地生效（验收实测；原 SSH 通道已随 ADR-079 移除） | `app` |
| `context/alt-arrow-word-motion.md` | 移入 `archive/` 并加归档注记（口径已被 ADR-078 取代） | `core-native` |
| `docs/README.md` | 登记 ADR-078 | `core-native` |

### 汇报格式

每个角色结束时回复四段：场景覆盖表（ID、测试名、结果）；门禁输出摘要
（三项命令的最后若干行）；偏离与未做项及原因；需要主会话或仓库所有者决策
的事项。另附改动文件清单。

回退方式：所有改动都在工作树里，未提交。整体回退用 `git checkout -- .`
加清理新增文件（由仓库所有者执行）。
