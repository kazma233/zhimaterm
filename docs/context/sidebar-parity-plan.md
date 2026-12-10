# 侧栏与 GPUI 基线差距的同步方案（含 BDD 测试方案）

状态：提案（2026-12-09）。基线 = `D:\projects\zhimaterm`（GPUI 原分支 worktree）；
本仓 = `D:\projects\zhimaterm-nsh`（nsh 0.8.1）。口径依据 ADR-023/027/028/037/047/
053/057 及修订、061、067、072、073。实现前先按 AGENTS.md 约定把本方案的定案
回写 ADR（073 修订或新增），再动代码。

## 背景

ADR-072 迁移后侧栏三段骨架一致（会话/运行/SFTP、340 默认宽、240–560 范围、
过滤规则、重命名语义、关闭确认条件、拖拽落点换算），但逐项对照发现若干 GPUI
基线行为丢失或形态改变。用户口径：**全部同步回 nsh 版本**。本文是差距清单、
实现批次与 BDD 测试方案；完成后逐项回填 todo.md / manual-acceptance.md。

### 对上轮口头分析的两处修正

1. 「GPUI 激活不落盘」有误：GPUI `activate_with_focus` 调 `layout_changed`
   （defer 合并、同帧多次变化只写一次盘）。nsh 每次 activate 同步写盘。差异
   只是**写盘合并**，不是「是否落盘」——降级为批次 A6。
2. 「响铃清除时机」补充核实：GPUI 清铃有两路——激活标签清该标签**全部格**
   （sessions.rs `activate_with_focus`），点击格自身也清（terminal_view
   `handle_mouse_down` → `clear_bell`）。

## 差距总表

| 批次 | 项 | 内容 | 优先级 | 落点 | 验证 |
|---|---|---|---|---|---|
| A1 | 来源副行撤除 | 行回单标题、最多两行省略（ADR-057 修订口径） | P1 | app/sidebar.rs | L2 |
| A2 | `~` 缩写恢复 | 移植 `home_abbrev`（逐组件、Windows 大小写不敏感） | P1 | app/state.rs | L1 |
| A3 | 空态文案统一 | 「无匹配会话」横排 + 清空搜索；删「还没有会话」 | P2 | app/sidebar.rs | L2 |
| A4 | 行 tooltip | 完整标题悬停提示 | P2 | app/sidebar.rs | L3 |
| A5 | WSL 入口 SVG | local.svg + accent 染色替代文字 "W"（仅 Windows） | P2 | app/sidebar.rs | L2 |
| A6 | 落盘合并 | 同帧多次变化合并一次写盘（对齐 GPUI defer 语义） | P3 | app/state.rs | L1 |
| B | 响铃告警 | bell_pending 字段、行首 🔔、两路清铃 | P0 | app/state.rs、sidebar.rs、terminal.rs | L1+L2 |
| C1 | 点击行焦点移交 | 点击行后焦点进聚焦格终端（覆盖 nsh「按下聚焦触发者」默认） | P0 | app/state.rs、terminal.rs | L2+L3 |
| C2 | ⌘⇧E 聚焦列表 | 切会话段并把焦点交给会话列表 | P0 | app/lib.rs、sidebar.rs | L2 |
| C3 | 列表键盘导航 | ↑↓ 循环切会话（焦点留列表）、Home/End、Enter/Esc 回终端 | P0 | app/sidebar.rs | L2 |
| D | 右键锚定菜单 | 指针处弹「重命名」菜单、遮罩盖全窗、互斥口径 | P1 | app/sidebar.rs | L2 |
| E | 拖拽视觉反馈 | 落点行 bg_drag 高亮 + 指针处幻影（标题、行宽） | P1 | app/sidebar.rs、state.rs | L2 |
| F1 | segment 徽标位 | segment 组件加 6px warn 圆点参数 | P1 | ui/widgets.rs | L1 |
| F2 | 运行段徽点 | 聚焦格任一转发规则失败或 agent 转发失败时点亮 | P1 | app/sidebar.rs | L1+L3 |
| F3 | SFTP 段徽点 | 聚焦格 SessionHistory has_fresh 点亮、开历史即灭 | P1 | app/sidebar.rs | L2 |
| G1 | SSH 迷你曲线 | CPU/MEM 30 槽（2s×30）环形缓冲 + 通栏曲线 | P2 | app/state.rs、sidebar.rs | L1+e2e |
| G2 | NET 单行 | 上下行合并一行 | P2 | app/sidebar.rs | L3 |
| G3 | 运行段空态双行 | GPUI 全套双行空态文案（标题+说明） | P2 | app/sidebar.rs | L1 |
| H | SFTP 键盘与焦点 | 进段焦点交列表、↑↓/Enter/Backspace/Delete/Esc、空态三态 | P2 | app/sidebar.rs、state.rs | L1+e2e |

不属本方案但相关（已在 todo.md 跟踪）：连接表单离线转发规则编辑、SSH 独立
端口详情浮层。本方案不含终端区右键（ADR-063 已废止）。

## 批次详单

### 批次 A：会话行与列表基础口径

- **A1 来源副行撤除**：`session_row` 删掉 `entry.source` 副行，行内块回到
  GPUI 形态——单标题、显式两行高（2×行高）、`line_clamp(2)`、超长末行省略、
  单行垂直居中。过滤仍只看标题（现状已对齐）。已结束会话仍暗色。
- **A2 `~` 缩写恢复**：把 GPUI `sidebar_cwd`/`home_abbrev`/`path_parts_equal`
  移植进 `app/state.rs`（或 base），`Tab::title()` 的 cwd 分支改走它；原
  「cwd == home 整路径相等才缩 ~」的特判删除。GPUI 单测
  （`terminal_view_tests` 的 home_abbrev 组）一并移植。
- **A3 空态文案**：过滤无匹配 → 「无匹配会话」+「清空搜索」横排一行（GPUI
  render.rs 形态）；删除「还没有会话」分支（两侧关掉最后标签都会自动开本地
  会话，该态不可达）。
- **A4 行 tooltip**：行挂 `.tooltip(text(完整标题))`，与 ✕ 的 tooltip 同机制。
- **A5 WSL 入口**：`wsl_button` 改用 `header_icon_svg(icons::LOCAL, "WSL 管理")`
  并把元素文字色设为 accent（`header_icon_svg` 用 currentColor 跟随文字色）。
- **A6 落盘合并**：`save_workspace` 的调用方（activate/move_tab/rename/close…）
  改为统一「请求落盘」入口，同帧多次请求只写一次（参照 GPUI
  `layout_save_scheduled` 的 defer 合并）。失败仍进 `workspace_error`。

### 批次 B：响铃告警

- `SessionEntry` 增 `bell_pending: Signal<bool>`；`ControlEvent::Bell => {}`
  改为置位。`Tab::has_bell()` 聚合全部格（任一格 pending 即亮）。
- 行首标题前渲染 🔔（flex_none、warn 语义色、emoji 恒彩色不做染色）。
- 清铃两路：① `activate(tab)` 清该标签全部格；② 点击某格终端（terminal.rs
  现有 press 处理处）清该格。语义=「看过即清」。
- worker 链路已通（`TermRequest::Bell` → `ControlEvent::Bell`），只动 app 层。

### 批次 C：点击焦点与键盘导航（ADR-061）

- **C1**：`activate(tab_id)` 后显式把焦点交聚焦格终端——spawn next_frame 后
  `TerminalApi::focus()`（复用 terminal.rs 保焦 effect 的既有模式）。nsh 在
  Windows/Linux 按下即把焦点给被按的行（nsh-core `press_leaves_focus` 仅
  Apple 平台为 true），必须在激活路径上覆盖。已结束的格不接收焦点（GPUI
  同口径：死会话不收字）。
- **C2**：`bind_shortcuts` 的 `cmd-shift-e` 从「仅切段」改为「切段 + 聚焦
  会话列表」。列表容器 `focusable(true)`；按 2026-12-06 修订不画焦点边框
  （选中行高亮已给落点）。
- **C3**：列表持焦时：`↑/↓` 循环切换活动会话且焦点留列表（下次方向键不落进
  shell）；`Home/End` 跳首尾；`Enter/Esc` 把焦点交回聚焦格终端。仅一个会话
  时 ↑↓ 不动。模态或锚定浮层在场时不裁决。焦点目标在 `AppState` 提供
  （`focus_session_list()` / `focus_active_terminal()`），sidebar 持有列表
  节点句柄。

### 批次 D：右键锚定菜单（ADR-023/047/027）

- `on_context_menu` 不再直接开 RenameTabModal：记录（tab_id, 指针坐标）到
  `AppState::sidebar_menu: Signal<Option<…>>`，应用根部渲染锚定浮层——
  菜单卡片（单项「重命名」）+ 全窗遮罩（点遮罩只收菜单）。
- 互斥：开菜单收其他锚定浮层（主题/字体下拉）；开任何模态收菜单；Esc 收。
- 右键不切标签、不夺焦点、不起拖拽（平台层右键只发 ContextMenu，行为保持，
  测试守住）。选中「重命名」→ 打开现有 `RenameTabModal`。

### 批次 E：拖拽排序视觉反馈

- `TabDragState` 增加当前指针位置（`on_responder_move` 的 page 坐标）。
- 落点高亮：`target_index != start_index` 的目标行背景 `bg_drag`（渲染时按
  行下标比对 `tab_drag`）。
- 幻影：应用根部 overlay 在指针处渲染被拖会话标题，宽度取被拖行当前渲染宽
  （grant 事件或节点查询；GPUI 教训——无宽度约束会缩成内容宽）。不武装
  长按、不遮 ✕ 的点击。
- 松手换位、落盘、拖回原位不落盘、过滤按可见序换算——现有逻辑保持。

### 批次 F：段徽标

- `ui/widgets.rs` 的 `segment` 加可选徽标参数（6px 圆点、warn 色、flex_none），
  既有调用方（连接表单等）不受影响。
- 运行段：`active_tab` 聚焦格 `forward_rules` 任一 `failed.is_some()` 或
  `forward_agent_error.is_some()` 即亮（与转发浮层开合无关，GPUI 口径）。
- SFTP 段：`active_entry` 的 `SessionHistory.has_fresh()` 亮；打开历史模态
  `mark_seen` 灭（已接线 modals.rs）；模态开着期间新落条目，关闭后仍亮
  （域模型已有该语义，直接消费）。

### 批次 G：运行段监控对齐

- **G1**：`SessionEntry` 增 CPU/MEM 环形历史（容量 30，监控事件到达即推进；
  重连清空）。SSH 运行段 CPU/MEM 改为「数值一行 + 曲线另起一行通栏」
  （GPUI `percent_block` 形态，按值域 2%–98% 归一、负载色）。
- **G2**：NET 合并单行「↓x KiB/s ↑x KiB/s」。
- **G3**：空态全部双行化（标题 + 说明）：没有活动会话/打开或切换一个会话后
  再看运行信息；连接中/连接完成后开始接收监控样本；会话已结束/运行信息随
  连接停止；WSL 会话没有运行面板/进程树在 Linux 子系统里，宿主侧枚举不到；
  进程探针准备中/PTY 就绪后开始采样；远端监控不可用 + 原因。
- 本地进程详情/结束进程已是 GPUI probe_panel 的回迁，不动。

### 批次 H：SFTP 段键盘导航与焦点（ADR-061 §2）

- 进入 SFTP 段把焦点交给文件列表（SSH 会话且通道就绪时）；`Esc` 切回会话段
  并把焦点还给终端。
- 列表键盘：`↑/↓` 移动选中（`compact_row` 的 selected 接真实选中信号，
  选中项滚入视口——nsh 0.8 无 scroll_to_item 则按选中行 bounds 与容器可视
  区自行换算滚动）、`Home/End` 首尾、`Enter/→` 目录进目录、`Backspace/←`
  上级、`Delete` 走删除确认、`Esc` 见上。
- 空态三态化：SFTP 已关闭/会话已结束；SFTP 尚未就绪/连接建立后显示远端文件；
  当前会话没有 SFTP/SFTP 只随 SSH 会话提供。
- 模态或锚定浮层在场时列表键不裁决。
- 选中移动抽成纯函数（GPUI sftp_panel 的 `next_selection` 及其单测移植）。

## test_id 约定（批次前置）

新增：`session-row:{tab_id}`、`session-row-bell:{tab_id}`、
`segment-sessions` / `segment-run` / `segment-sftp`、`segment-run-badge`、
`segment-sftp-badge`、`session-list`、`sidebar-context-menu`、
`sidebar-drag-ghost`、`run-panel`、`run-cpu-curve` / `run-mem-curve`、
`sftp-list`、`sftp-empty`。已有：`sidebar`、`terminal-pane`。

## BDD 测试方案

三层：

- **L1 纯逻辑单测**：模块内联 `#[cfg(test)]`，不需要 UI。守判定规则与换算。
- **L2 无头 UI 场景**：`crates/app/tests/sidebar_parity.rs`，用
  `nsh_testing::Headless` 挂真实 App 根 + 本地 PTY（环境隔离照抄
  tests/app.rs：临时 `ZHIMATERM_CONFIG_DIR`，不触真实凭据）。交互用
  `press/press_key/hover/drag_and_hold+drop_held/right_click`，断言用
  `screen().texts()/shows()/matches()/count()/layout()/span_style()/
  commands()`（Focus 命令流向断焦点）与 bounds 断顺序。
- **L3 人工验收**：焦点手感、IME 与侧栏焦点交互、真 SSH 监控曲线、WSL、
  tooltip 悬停时序等合成输入覆盖不到的部分，步骤追加进
  manual-acceptance.md。
- **e2e（门控）**：涉真 sshd 的场景（SFTP 文件列表键盘、SSH 曲线）用
  `ZHIMATERM_SSH_*` 门控，跑法见 docs/runbooks/ssh-e2e.md；无环境自动跳过。

Feature 语法：假如（Given）/当（When）/那么（Then）。每个场景标注层级。

---

### Feature 1：会话行展示（批次 A）

```gherkin
功能: 会话行只承载标题本身（ADR-057 修订）

场景: 不再显示来源副行                        [L2]
  假如 应用启动且有一个本地会话
  当  会话行渲染完成
  那么 行内只有标题文本（cwd）
  而且 行内不存在「本地Shell」副行文本
  而且 行测试节点 session-row:{id} 存在且高度为两行标题的设计值

场景: 长标题两行省略                          [L2]
  假如 有一个用户改名为 60+ 字符的会话
  当  行渲染完成
  那么 行高度不随文本长度增长（等于两行高的设计值）

场景: 过滤无匹配的占位                        [L2]
  假如 侧栏有 2 个会话
  当  在搜索框输入 "zz"
  那么 显示「无匹配会话」与「清空搜索」
  而且 不显示「还没有会话」

场景: 清空搜索恢复列表                        [L2]
  假如 过滤无匹配的占位正在显示
  当  点击「清空搜索」
  那么 搜索框为空且会话行全部可见

场景: home 子树缩写为 ~                       [L1]
  假如 home 为 C:\Users\tester（Windows）
  当  cwd 分别为 C:\Users\tester、C:\Users\tester\Desktop、
      C:\Users\tester2\x、D:\work
  那么 标题分别为 ~、~\Desktop、C:\Users\tester2\x、D:\work
  而且 组件比较大小写不敏感（c:\users\tester 等价 home）

场景: Unix 形态缩写                           [L1]
  假如 home 为 /Users/tester
  当  cwd 为 /Users/tester/Desktop
  那么 标题为 ~/Desktop

场景: 标题链兜底顺序                          [L1]
  假如 会话依次获得 用户改名 / display_name / OSC 标题 / cwd / 来源
  当  逐层设置与移除
  那么 标题总是取最高优先层的现值，空 OSC 标题不覆盖 cwd

场景: WSL 入口为 SVG 图标（仅 Windows）       [L2]
  假如 应用在 Windows 启动
  当  渲染侧栏头部
  那么 存在无障碍标签为「WSL 管理」的图标入口
  而且 该入口不是文字 "W"
```

### Feature 2：响铃告警（批次 B）

```gherkin
功能: 终端 BEL 在侧栏行点亮、看过即清

场景: BEL 点亮活动行                          [L2]
  假如 有一个活动本地会话且终端持焦
  当  在终端执行输出 BEL 的命令（如 echo -e "\a" / Write-Host "`a"）
  那么 该行出现 🔔 图标（session-row-bell:{id}）

场景: 非活动标签响铃不误伤当前行              [L2]
  假如 有标签 A（活动）与标签 B
  当  切到 A 后让 B 所在会话输出 BEL
  那么 B 行点亮 🔔 且 A 行无 🔔

场景: 激活标签清全部格的铃                    [L2]
  假如 标签 B 响铃点亮
  当  点击 B 行（或 ⌘⇧] 循环到 B）
  那么 B 行 🔔 消失

场景: 点击格自身清该格的铃                    [L2]
  假如 活动标签分屏为格 1、格 2，格 1 响铃点亮
  当  点击格 2 的终端
  那么 行仍亮（格 1 未看）
  当  点击格 1 的终端
  那么 行 🔔 消失

场景: 铃不进状态文案                          [L1]
  假如 会话收到 ControlEvent::Bell
  那么 仅 bell_pending 置位，状态文本不变

场景: 聚合口径                                [L1]
  假如 标签内多格
  那么 has_bell = 任一格 pending；全部清零后才为 false
```

### Feature 3：点击焦点与键盘导航（批次 C，ADR-061）

```gherkin
功能: 会话列表的指针与键盘路径

场景: 点击行焦点进终端                        [L2]
  假如 有两个会话且终端 A 持焦
  当  点击行 B
  那么 活动标签变为 B
  而且 screen().commands() 出现指向 B 终端节点的 Focus
  而且 随后输入的普通键进入 B 的 shell（L3 真机复核）

场景: 已结束的会话点击不收焦                  [L2]
  假如 行 B 的会话已结束
  当  点击行 B
  那么 活动标签变为 B 但不向其终端发 Focus

场景: 右键不切标签不夺焦点                    [L2]
  假如 活动标签为 A，列表未持焦
  当  右键行 B
  那么 活动标签仍为 A
  而且 本轮无指向行 B 或其终端的 Focus 命令

场景: ⌘⇧E 切段并聚焦列表                     [L2]
  假如 侧栏当前在运行段
  当  按 cmd-shift-e（Windows ctrl-shift-e）
  那么 侧栏切回会话段
  而且 焦点落在会话列表（Focus 指向 session-list）

场景: ↑↓ 切会话且焦点留列表                  [L2]
  假如 列表持焦且有 3 个会话，活动为第 1 行
  当  按 ↓
  那么 活动会话变为第 2 行（选中样式移动）
  而且 焦点仍在列表（无指向终端的 Focus）
  当  再按 ↑ 两次
  那么 活动会话循环回第 3 行（列表首尾循环）

场景: Home/End 跳首尾                        [L2]
  假如 列表持焦
  当  按 End
  那么 活动会话为最后一行
  当  按 Home
  那么 活动会话为第一行

场景: Enter/Esc 回终端                       [L2]
  假如 列表持焦
  当  按 Enter（或 Esc）
  那么 焦点交给活动格终端（Focus 指向 terminal-pane 内终端节点）

场景: 单会话不循环                            [L2]
  假如 只有一个会话且列表持焦
  当  按 ↑ 或 ↓
  那么 活动会话不变

场景: 模态在场不裁决                          [L2]
  假如 RenameTabModal 打开
  当  按 ↓
  那么 活动会话不变、焦点不被列表接收
```

### Feature 4：右键锚定菜单（批次 D）

```gherkin
功能: 会话行右键弹出重命名菜单（ADR-023/047）

场景: 菜单在指针处出现                        [L2]
  假如 有两个会话
  当  右键行 B（nsh-testing right_click）
  那么 出现 sidebar-context-menu，含「重命名」一项
  而且 菜单 bounds 在指针坐标附近（容差断言）
  而且 活动标签仍为 A

场景: 选中重命名打开模态                      [L2]
  假如 右键菜单开着
  当  点击「重命名」
  那么 菜单关闭
  而且 RenameTabModal 打开且输入框预填当前名字
  而且 留空确认后标题恢复自动标题

场景: 遮罩只收菜单                            [L2]
  假如 右键菜单开着
  当  点击菜单外任意处（如终端区）
  那么 菜单关闭、无其他副作用（不开会话、不切标签、终端不收这次按下）

场景: Esc 收菜单                              [L2]
  假如 右键菜单开着
  当  按 Esc
  那么 菜单关闭

场景: 与其他浮层互斥                          [L2]
  假如 右键菜单开着
  当  打开主题下拉（或按 ⌘, 开设置）
  那么 右键菜单先收（锚定浮层互斥 / 模态开则菜单收）

场景: 菜单开着不起拖拽                        [L2]
  假如 右键菜单开着
  当  立即在行上按下并移动
  那么 不产生 tab_drag、顺序不变
```

### Feature 5：拖拽排序视觉反馈（批次 E）

```gherkin
功能: 会话行拖拽排序有落点与幻影反馈

场景: 落点行高亮                              [L2]
  假如 有 3 个会话
  当  drag_and_hold 行 1 向下 88px（两行）
  那么 第 3 行（目标行）背景为 bg_drag
  而且 第 1 行自身不高亮
  当  drop_held
  那么 高亮消失且顺序变为 [3,2,1]（按 bounds.y 断言）

场景: 幻影跟随指针                            [L2]
  假如 正在拖拽行 1
  那么 存在 sidebar-drag-ghost，文本为行 1 标题
  而且 幻影宽度等于被拖行的当前宽度
  当  指针继续下移
  那么 幻影位置随指针更新

场景: 拖回原位不落盘                          [L2]
  假如 有 3 个会话，记录工作区文件内容
  当  drag_and_hold 行 1 向上 4px（未过 slop）后 drop
  那么 顺序不变、工作区文件内容不变

场景: 过滤列表按可见序换算                    [L2]
  假如 5 个会话、过滤后可见 3 行（原序 1,3,5）
  当  拖可见第 1 行到可见末行并松手
  那么 全量顺序中 1 移到 5 之后，3 不变位

场景: 拖拽中断清状态                          [L2]
  假如 正在拖拽
  当  拖拽被 responder terminate（如拖出窗口）
  那么 tab_drag 清空、无高亮无幻影、顺序不变
```

### Feature 6：段徽标（批次 F）

```gherkin
功能: 段上的小圆点只报「需要看的事」

场景: 徽点判定纯逻辑                          [L1]
  假如 聚焦格的转发规则状态组合（无规则/有成功/任一失败/agent 失败）
  那么 运行段徽点仅在「任一失败或 agent 失败」时为 true，与浮层开合无关

场景: SFTP 未读点亮                           [L2]
  假如 活动 SSH 会话完成一次 SFTP 上传（on_pick_paths 注入）
  那么 SFTP 段出现徽点（segment-sftp-badge）

场景: 打开历史清点                            [L2]
  假如 SFTP 段徽点亮着
  当  点击「操作记录」打开历史模态
  那么 徽点熄灭（mark_seen）

场景: 开历史期间新操作重新点亮                [L1]
  假如 历史模态开着（已 mark_seen）
  当  新的任务条目 record 进历史
  那么 has_fresh 重新为 true（关闭模态后徽点亮着是对的）

场景: 徽点跟随聚焦格                          [L1]
  假如 标签内格 1 有失败转发、格 2 无
  那么 徽点只随聚焦格判定，切聚焦即跟随
```

### Feature 7：运行段监控（批次 G）

```gherkin
功能: SSH 资源监控的曲线与空态

场景: 曲线缓冲容量与推进                      [L1]
  假如 监控事件按拍到达 35 次
  那么 CPU/MEM 历史各保留最近 30 拍
  而且 重连（代数更替）后缓冲清空

场景: 曲线值域归一                            [L1]
  假如 历史在 2%–98% 间波动
  那么 柱高按值域归一，空缓冲渲染为空态而非 0 高柱

场景: NET 单行                                [L1]
  假如 样本含上下行速率
  那么 渲染为一行「↓… ↑…」而非两行

场景: 空态文案表                              [L1]
  假如 运行段处于 无活动会话/连接中/已结束/WSL/探针准备中/监控不可用
  那么 分别渲染对应的双行文案（标题+说明），文案与 GPUI 基线逐字一致

场景: 真连接曲线可见                          [e2e]
  假如 ZHIMATERM_SSH_* 指向测试 sshd
  当  连接并切到运行段，等待 ≥3 拍
  那么 run-cpu-curve / run-mem-curve 存在且高度随样本变化
```

### Feature 8：SFTP 键盘导航与焦点（批次 H）

```gherkin
功能: SFTP 文件列表的键盘路径（ADR-061 §2）

场景: 选中移动纯逻辑                          [L1]
  假如 列表 N 项、当前选中 i（含空列表/首/尾边界）
  当  ↑↓/Home/End
  那么 选中按 GPUI next_selection 规则移动并夹取

场景: 进段焦点交列表                          [e2e]
  假如 活动 SSH 会话 SFTP 通道就绪
  当  切到 SFTP 段
  那么 焦点落在 sftp-list
  而且 列表第一项被选中

场景: ↑↓ 选中并滚入视口                      [e2e]
  假如 列表项数超过可视区
  当  按 ↓ 到可视区外的一项
  那么 该项滚入可视区（bounds 与容器可视区相交）

场景: Enter/→ 进目录，Backspace/← 上级       [e2e]
  假如 选中一个目录
  当  按 Enter（或 →）
  那么 路径进入该目录
  当  按 Backspace（或 ←）
  那么 回到上级目录

场景: Delete 走确认                           [e2e]
  假如 选中一个文件
  当  按 Delete
  那么 出现删除确认卡而不是直接删除

场景: Esc 切回会话段并还焦点                  [e2e]
  假如 SFTP 段持焦
  当  按 Esc
  那么 侧栏切回会话段
  而且 焦点回到聚焦格终端

场景: 空态三态                                [L2]
  假如 活动会话分别为 本地会话 / 连接中的 SSH / 刚断开的 SSH
  当  切到 SFTP 段
  那么 分别显示「当前会话没有 SFTP」+「SFTP 只随 SSH 会话提供」、
      「SFTP 尚未就绪」+「连接建立后显示远端文件」、「SFTP 已关闭」+
      「会话已结束」
```

### 场景→API 对应速查（写 L2 时用）

| 交互 | nsh-testing API | 断言 |
|---|---|---|
| 点行/按钮 | `press(selector)` | `shows/matches/count` |
| 右键行 | `right_click(selector)` | `layout("sidebar-context-menu")` bounds |
| 拖拽 | `drag_and_hold(selector, by, ..)` + `drop_held()` | 中途 `layout_nodes` 高亮/幻影，松手后顺序 |
| 按键 | `press_key("down"/"home"/"cmd-shift-e")` | `commands()` 里的 Focus 流向 |
| 等待 | `wait_for(text)` / `run_for` / `fast_forward` | 文本出现/计时器推进 |
| 文件选择 | `on_pick_paths(...)` | SFTP 上传/下载路径 |
| 隔离环境 | 临时 `ZHIMATERM_CONFIG_DIR` | 工作区文件断言直读该目录 |

## 实施顺序与门禁

1. 前置：test_id 约定落进现有视图（不改行为，纯标注）。
2. 批次顺序：B（响铃）→ C（焦点与键盘）→ A（行口径）→ D（右键）→ E（拖拽
   视觉）→ F（徽标）→ G（曲线与空态）→ H（SFTP 键盘）。P0 先行走通 C1 的
   焦点移交机制，B/D/E/H 都依赖「谁能要焦点」这套辅助。
3. 每批收尾：`cargo fmt` → `cargo clippy --workspace --all-targets` →
   `cargo test --workspace` 全绿；涉 `#[cfg]`（WSL 入口、🔔、曲线）在
   Windows/Linux 各跑一次 `cargo check --all-targets`。
4. 文档收口：定案回写 ADR-073 修订段（或新增「侧栏对齐批次」ADR）；本文件
   逐项标记完成；todo.md 增补对应条目；L3 场景抄送 manual-acceptance.md；
   行为口径同步 features.md。

## 明确不做 / 后置

- 连接表单的离线转发规则编辑（todo.md 已跟踪，非侧栏本体）。
- SSH 独立端口详情浮层（入口在终端格浮层，另行排期）。
- GPUI 会话行 `aria_selected` 等无障碍细节若 nsh `accessibility_state`
  已覆盖则顺带对齐，不单列场景。
