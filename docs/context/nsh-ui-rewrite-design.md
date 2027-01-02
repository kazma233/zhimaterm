# 技术设计：nsh 0.12 界面层重写与 GPUI 移除

状态：设计基线（2026-12-31，对应 ADR-081；2027-01-01 增补主题面板与模态动效）

本文是 ADR-081 的实施设计。行为验收见
[BDD：nsh UI 与 GPUI 移除](bdd-nsh-ui.md)；产品行为仍以
[需求规格](requirements.md) 与已接受 ADR 为准。

## 1. 目标与边界

### 1.1 目标

- 用 NSH 原生桌面后端替换 gpui/gpui_platform，最终从 workspace 依赖图、
  代码、测试与打包链路中彻底移除 GPUI。
- `nsh/base` 拥有通用控件的可复用行为、焦点和无障碍结构；`nsh-ui` 拥有
  默认视觉与 token；`crates/ui` 继续拥有 ZhimaTerm 的设计系统与产品包装。
- 保留现有终端 worker 所有权、双 VT 后端、选区/搜索/鼠标/按键编码语义、
  多标签分屏、设置、WSL、探针、工作区恢复与现有视觉密度。
- 把 nsh 0.12 API 与现有产品行为之间的差异集中到 app 的终端适配层和
  `zhimaterm-ui` 的组件包装层，不扩散到领域 crate。

### 1.2 非目标

- 不迁移到 NSH 的移动端、Web、TUI，也不引入 TSX/QuickJS。
- 不在本轮重写 `terminal`、`local`、`session`、`base` 的领域逻辑。
- 不恢复 SSH/SFTP，不重做 ADR-079 已删除的连接域。
- 不把 nsh-base 的内部实现 fork 进仓库；只有在 0.12 的公开接缝无法满足
  BDD 门槛时才另行立项。
- 不保留 gpui 作为“仅终端”或“仅某平台”的第二套 UI 栈。

## 2. 基线与版本

### 2.1 依赖

| 依赖 | 版本 | 所有者 | 用途 |
|---|---|---|---|
| `nsh-core` | `=0.12.0` | app/ui | 元素、信号、布局、窗口、菜单、Canvas、输入基础 |
| `nsh-base` | `=0.12.0`，启用 `term` | app/ui | 无样式行为组件、Terminal、TitleBar、Dialog/Menu 行为 |
| `nsh-platform-macos` | `=0.12.0`，`default-features=false`，按需 `term/svg` | app | macOS AppKit 窗口与文本/输入 |
| `nsh-platform-windows` | `=0.12.0`，`default-features=false`，按需 `term/svg` | app | Win32/Direct2D/DirectWrite 窗口 |
| `nsh-platform-linux` | `=0.12.0`，`default-features=false`，按需 `term/svg` | app | GTK 4/Pango 窗口 |
| `nsh-ui` | `v0.3.0` 官方 tag | ui | 官方样式组件、运行时 ThemeScope 与 foundation token |
| `nsh-testing` / `nsh-engine` | `=0.12.0` | app dev | headless UI 测试与布局/输入驱动 |

精确 pin 是仓库的可复现策略。crates.io 当前尚无 0.3.0，因此 `nsh-ui` 先按
官方 `v0.3.0` tag 固定；registry 发布后切回精确版本。`nsh-ui` 0.3.x 与
0.12.x 的升级必须整组验证，不能只升其中一个 crate。

### 2.2 支持平台

| 平台 | 最低要求 | 备注 |
|---|---|---|
| macOS | 14+ | `nsh.json` `macos.infoPlist` 声明下限，nsh package 生成 Info.plist |
| Windows | 10 1809+ | ConPTY 与现有本地终端能力不变 |
| Linux | GTK 4.14+ | 构建机同时需要 GTK/Pango 开发包 |

平台下限是 ADR-081 的明确产品取舍，不改回兼容层。启动时如果系统低于
支持范围，由平台后端失败并进入现有诊断日志；不静默降级到其他 UI 框架。

## 3. 分层与模块

### 3.1 目标依赖图

```text
app -> ui / nsh-core / nsh-base / nsh-platform-{macos,linux,windows} / base
app -> terminal / local / session
ui -> nsh-ui / nsh-core / nsh-base / base
session -> terminal / local / base
terminal -> base
local -> base
base: 零 UI 框架依赖的叶子
```

只有 `app` 与 `ui` 可以依赖 nsh。领域 crate 不认识 nsh 的组件、signal、
element、window 或 menu 类型。

### 3.2 `crates/ui`

当前实现：

```text
lib.rs             尺度、文本、间距、圆角语义与公共 re-export
theme.rs           base::theme::UiTokens -> ScopeTokens/ThemeScope 的唯一桥
scale.rs           ADR-074 语义档位与 nsh-ui/基础控件 token 的映射
fonts.rs           系统字体候选、等宽实测与 fallback
icons.rs           通用图标资产；业务图标仍在 app
widgets.rs         app 实际使用的 nsh-ui/nsh-base 薄包装与产品变体
assets/icons/      通用 SVG
```

不保留 gpui 输入核心、下拉、浮层、toast、tooltip、滚动条与 canvas 的
重复实现；对应能力使用 nsh-base/nsh-ui。

### 3.3 `crates/app`

保留现有领域边界，新增/重组：

```text
lib.rs                     nsh 根组件 App、应用菜单与快捷键装配
main.rs                    hook CLI、诊断日志、平台 run_app
state.rs / shell.rs        外壳状态（标签/分屏/事件泵/设置）与视图装配
terminal*.rs               终端视图、nsh 输入接管与块元素几何
sidebar.rs / title_bar.rs  侧栏、顶栏
panes.rs / icons.rs        分屏树、SVG 入口
modals/ / settings/        设置、WSL、快捷键、主题、进程详情与确认模态
workspace.rs / ui_theme.rs 布局持久化与设置→nsh 主题适配
```

终端适配代码全部在 app；worker 与 `TerminalSnapshot` 接口留在原 crate。

## 4. 设计系统与 nsh 组件

### 4.1 组件策略

- 通用控件优先使用 `nsh-ui`：Button、Input、Field、Select、Combobox、
  Checkbox、Switch、RadioGroup、NumberInput、Tabs、Dialog、AlertDialog、
  DropdownMenu、ContextMenu、Popover、Tooltip、HoverCard、Toast、
  ScrollArea、DataTable、Table、Tree、ResizablePanelGroup、Kbd 等。
- app 视图只 import `zhimaterm_ui` 暴露的产品控件；`nsh_ui` 的原始类型只
  出现在 `crates/ui` 内。这样把 pre-alpha 组件库的 API 变动隔离在薄包装层。
- 产品专属组合（会话行、运行进程行、WSL 状态、探针详情、主题色板）仍住
  `crates/ui` 或 app 的业务视图；不把 nsh-ui 当业务模型。
- 不手写菜单、下拉、对话框、浮层定位、焦点转移和 Esc/外部点击关闭；这些
  行为归 nsh-base/nsh-ui。

### 4.2 主题桥

主题唯一数据源仍是 `zhimaterm_base::theme::UiTokens`。`nsh` 侧只在根组件
提供一个 `ThemeScope`，把 token 投影为 nsh-ui 语义名：

| ZhimaTerm token | nsh-ui 语义 |
|---|---|
| `bg_root` | `background` |
| `bg_panel` / `bg_focus` | `card` / `popover` |
| `bg_row` / `bg_hover` | `secondary` / `accent` |
| `fg` / `fg_secondary` / `fg_muted` | `foreground` / `muted-foreground` |
| `border_default` / `border_control` | `border` / `input` |
| `border_focus` | `ring` |
| `bg_accent` / `fg_on_accent` | `primary` / `primary-foreground` |
| `bg_danger` / `fg_on_danger` | `destructive` / `destructive-foreground` |
| `success`、`warn` 及对应前景 | `success`、`warning` 及前景 |
| `overlay` / `shadow_popover` | `overlay` / `shadow` |

非 nsh-ui 标准名的 token（搜索高亮、输入选区、滚动条、终端底色、行悬停
等）通过 `ScopeTokens::set` 暴露为本应用命名空间；页面仍不得写 raw hex/
RGB。主题切换时 ScopeTokens 换代并触发依赖绑定更新；worker 的终端
ColorScheme 仍走现有推送路径。

### 4.3 尺寸与密度

保留 ADR-074 的语义，不保留 gpui `ControlSize` 的可见类型：

| ZhimaTerm 档位 | 语义高度 | nsh-ui 映射来源 |
|---|---:|---|
| XS | 20 | `control-height=28` 后的 XS 档 |
| SM（默认） | 24 | 同上的 SM 档 |
| MD | 28 | 同上的 MD 档 |
| 行高/紧凑行 | 现有规则 | nsh-ui Row/Item 的自定义组件 token |

`control-height=28`、`text-control=12`、`spacing=4` 作为起点；圆角、
文本四档和产品专属 token 按实际读取的 nsh-ui token 名逐项映射。尺寸、
字号与主题桥分别由 `crates/ui/src/scale.rs` 和 `theme.rs` 唯一持有，页面
不逐个挑数值。终端网格文字仍用显式 px，不受界面字号缩放。

### 4.4 字体、图标与快捷键

- 界面字体与终端字体仍由设置提供，候选、fallback、等宽判定和度量改走
  nsh 文本引擎；`FontConfig` 的语义保留。
- nsh-core 0.12 的文本样式支持 OpenType feature settings，但 nsh-base
  Terminal 0.12 的公开 props 没有直接暴露字体特性。此点列为终端 spike
  门禁：必须找到父样式继承、上游接缝或 app Canvas 渲染路径；不能静默丢弃
  用户保存的连字/特性设置。
- 通用图标使用 SVG（`zhimaterm_ui::widgets::icon` / `zhimaterm_ui::icons`
  或 nsh `svg`）；业务图标继续放 `app/assets/icons`。禁止文字字形与 emoji
  图标。Windows caption 系统符号是既有记录例外。
- `SHORTCUTS` 表仍是快捷键唯一来源：macOS 应用菜单、nsh keymap、设置页
  参考表从同一表派生。nsh 键位串使用 `+`，显示串保持现有平台写法。

### 4.5 焦点与无障碍

- 每个控件使用 nsh 语义元素/role 和名称；纯图标按钮必须有 accessibility
  label。
- 键盘焦点可见，模态 Tab 顺序与视觉顺序一致，Esc 关闭最上层，关闭后焦点
  回到触发者。该行为由 nsh 组件负责，app 只维护业务页面状态。
- 鼠标点击按钮、菜单、侧栏行不得把键盘焦点从终端拿走；若 nsh 默认 pointer
  press 会聚焦控件，包装层必须显式阻止/恢复。此点为 BDD 门禁。

## 5. 应用状态与响应式

### 5.1 状态所有者

根 `App` 组件创建一次应用 store，提供 context：

```text
AppStore
  tabs / panes / focused pane
  settings store / theme / ui font state
  modal view state / anchors
  workspace io state
  terminal registry by (tab_id, pane_id)
```

稳定标识使用领域 id：标签 id、`PaneId`、会话编号。signal 不放在虚拟列表
行内，行状态以 id 为键保存；列表/表格用 nsh List/Table/DataTable 的
virtualization，而不是为每行建立长期组件。

### 5.2 组件边界

- 有持久生命周期、独立 signal/effect/timer/key binding 的区域使用
  `#[component]`：App、TerminalPane、运行面板、WSL 页面、设置页、探针面板。
- 仅从数据派生展示内容的片段使用普通函数/`view()`，不为每个视觉片段创建
  生命周期。
- 跨更新保存的 UI 文本优先 `SharedString`；临时编辑缓冲区再用 `String`。

### 5.3 会话事件泵

每个会话一个由根/会话组件 owner 管理的泵：

1. 从 `SessionEvents` 连续 drain 事件，不逐帧排队。
2. 最新 `Frame` 替换共享快照，旧帧丢弃；控制事件按现有语义归约。
3. 一次 UI batch 内只 bump 一次 revision。
4. `TerminalPane` 的 effect 读 revision，更新 nsh Terminal 的 emulator
   视图并触发一次空写/刷新，不每帧创建组件。
5. 关闭 pane/tab 时移除 registry 项并取消 timer/任务；worker 生命周期按
   现有 close 路径结束。

性能门槛仍是 200×80、10 MiB/s 时输入 P95 ≤ 50 ms、UI 队列不无界增长。

## 6. 窗口、标题栏、菜单与工作区

### 6.1 窗口

- `main.rs` 在 hook CLI 分流和诊断初始化之后调用对应平台的 `run_app`，
  根为 `Root::of::<App>()`。
- `nsh.json` 声明窗口标题、默认 1280×720、最小 640×320 与隐藏系统标题栏
  （`titleBar: { style: "hidden", height: 34 }`）。
- 标题栏使用 `nsh_base::title_bar`，由 NSH 计算 macOS 红绿灯、Windows
  caption、GTK 按钮的让位与拖动区；内容仍由本应用负责。
- 应用菜单用 nsh desktop menu API；Windows/Linux 不因 NSH 默认菜单栏而
  改变现有产品外观，必要时关闭常显菜单栏但仍保留 F10/Alt 可达性。

### 6.2 几何持久化

窗口几何归 NSH 平台恢复；应用不再写 `SavedWindow` 的矩形。旧
`workspace.json` 里的 `window` 字段按当前 serde 默认兼容读取后忽略，后续
版本删除；布局里的标签/分屏比例仍由应用持久化。这样避免平台恢复与应用
写入互相覆盖。

### 6.3 外壳

- 侧栏：nsh List + app 会话行；搜索输入用 ui Input；行内主操作 + 菜单，
  不做 hover-only 工具栏。
- 分屏：优先 nsh-ui `ResizablePanelGroup`；保留 `PaneTree` 的纯布局、
  比例、焦点和持久化模型，通过受控 sizes/onResize 同步。分隔条只在没有
  可用受控尺寸时才回退到 app 自绘，并需记录原因。
- 运行面板：右侧可停靠，面板开合/宽度/采样谓词保留 ADR-080；列表/进程树
  用 nsh List/Tree/ScrollArea。
- toast/通知：活动终端走 nsh-ui Toast/Toaster；后台仍只标侧栏行。

## 7. 终端设计

### 7.1 所有权

```text
PTY/VT worker (唯一真源)
  -> TerminalSnapshot（不可变可见帧）
  -> SnapshotEmulator -> nsh Terminal（文本/字体/IME）
  -> app overlays（选区、搜索、块元素、图像、光标、链接、留白）
  -> InteractionSurface -> SessionCommand -> worker
```

worker 继续拥有终端模式、选区、搜索、scrollback、query reply 和 PTY 字节。
nsh Terminal 不成为第二状态机。

> 实施修订（2027-01-01，[ADR-081](../decisions/081-nsh-ui-rewrite.md)）：本轮按“纯 nsh Terminal 原样渲染”落地，
> 本节保留设计原型。最小对比度、`padding_color` 与 Powerline/prompt 留白延伸
> 为 implementation-deferred；SGR 下划线变体/颜色与块光标文字反相受 nsh 公开
> API 限制，当前降级。以下“留白/下划线不变”的描述按此修订收窄。

### 7.2 SnapshotEmulator

- 实现 `nsh_base::TerminalEmulator` 的只读快照 emulator。
- `feed`/`resize` 不解析 VT；worker 负责输出和尺寸。
- `line_count` 只报告当前快照的可见行，不把 10k scrollback 交给 nsh List；
  历史滚动由 worker 的 `display_offset` 与现有 Mouse/Scroll 命令产生。
- `line(index)` 从 `TerminalRun` 映射为 nsh `TerminalLine/Run`：文本、颜色、
  粗体/斜体、删除线、隐藏文本；下划线目前只能投影为单个 bool。选区、光标、
  块元素与链接由 app 叠加层绘制；快照保留的变体/颜色与块光标反相数据暂不能
  由 nsh 表达（ADR-081 实施修订）。
- 快照 revision 更新后通过受控的空写/刷新调用推动 nsh 列表重读；刷新
  频率跟 UI batch，不跟 worker 帧数。

### 7.3 交互层

Terminal 上方铺一层透明 `TerminalInteractionSurface`：

- 接收 pointer press/move/up、wheel（含像素累积）、Shift 旁路、链接悬停；
- 将语义鼠标手势/选区拖拽/滚轮交给 worker；
- pointer press 通过 Terminal ref 请求键盘焦点；
- 焦点进入/离开、窗口激活变化按现有 focus encode 路径上报；
- 键盘粘贴快捷键从 nsh clipboard 读取文本，交 worker 编码，不直接插入
  nsh 隐藏输入；
- 该层对无障碍隐藏，终端名称由 Terminal 的 accessibility label 提供。

nsh Terminal 自身不接收终端内容的 pointer/selection；否则会出现两套选区
与程序鼠标语义。

### 7.4 输入路由

| 输入 | 路径 | 字节所有者 |
|---|---|---|
| 纯文本、IME 提交 | nsh 隐藏输入 -> `TerminalEvent::Data` -> worker 原样写 | worker 写 PTY；文本语义来自 nsh |
| Ctrl/Alt/Shift+功能键、Insert、修饰 Enter/Backspace/Esc、空格组合 | app keymap 旁路 -> `KeyInput` -> worker `encode_key` | worker |
| 方向键/Home/End/Tab 等 nsh 已正确编码的键 | nsh Data -> worker 原样写 | worker 写 PTY；编码一致性需测试 |
| 鼠标/滚轮/选区拖拽 | InteractionSurface -> `MouseGesture`/`DragSelection` | worker |
| 粘贴 | app 剪贴板读取 -> worker `encode_paste` | worker |
| 焦点上报 | app focus/window active -> worker encode | worker |

旁路表必须以现有 `crates/app` 的 terminal input 语义与
`docs/context/key-encoding.md` 建表；只接管 nsh 编码错误或模式相关编码，
纯文本与 IME 不重复接管。每个接管键必须有“nsh 输出 vs worker 输出”的
一致性用例；同一组合不能既被 nsh 发送又被 app 发送。

### 7.5 resize

- nsh Terminal 的 cols/rows 布局回调与 app 的字体度量合成
  `GridGeometry { columns, lines, cell_width, cell_height }`。
- 只以完整几何去重；纯字体像素变化也必须下发。
- worker 顺序更新 VT 和 PTY，不在 UI 侧独立写 PTY。
- 活动/非活动标签沿用现有预推格几何路径；非活动标签不因不渲染而丢 resize。

### 7.6 绘制层

从下到上建议：

1. Terminal 背景/行文本（nsh Terminal）；
2. BelowBackground/BelowText 图像（app image overlay，raw RGBA）；
3. 块元素、制表线（app canvas 几何层）；留白延伸 implementation-deferred；
4. terminal text（若 nsh 无法按层插入，用 Canvas 渲染器方案）；
5. AboveText 图像、链接下划线、搜索高亮、选区高亮、回看标记；
6. 光标（根据 `cursor_cell`/`cursor_shape`/`cursor_color`/blink 绘制）；
7. 透明交互层。

现有 `grid.rs` 的可复用部分不是 gpui paint 调用，而是：
- `GridGeometry`、`cell_at`、命中测试；
- `block_geometry` 表、6px 留白几何、Powerline/全块判定（背景延伸 deferred）；
- 选区/搜索/光标/链接的几何规则；
- 图像 placement 与层序。

### 7.7 终端能力门禁

| 能力 | 0.12 首选接缝 | 验收要求 |
|---|---|---|
| 文本/颜色/宽字符/字形整形 | nsh Terminal | 同屏文本、颜色、宽字符与 emoji 回退可读；grid 不漂移 |
| IME | nsh 隐藏输入 | 组合文本在光标处显示，提交只发一次 |
| 用户字体与 OpenType 特性 | 待 spike | 连字、ss01/calt 等已保存设置必须生效；找不到公开接缝则转 Canvas |
| 选区复制 | worker + overlay | CORE BDD 的选区/软换行口径不变 |
| 鼠标上报与 Shift 旁路 | worker + overlay | 程序鼠标字节来自 worker；本地选区不被 nsh 抢走 |
| scrollback | worker offset | 滚轮/回看/标记/自动滚动语义不变；nsh 不维护第二 offset |
| 块元素/6px 留白几何 | app canvas overlay | 无字形缝；现有块几何测试保留；留白背景延伸 implementation-deferred |
| kitty 图像 | app image overlay | ghostty 的层序、裁剪、缓存与 64 MiB 预算保持；Windows 仍无图像 |
| 搜索/链接/光标 | worker + overlay | 高亮、链接 bool 下划线、指针形状、DECSCUSR 形状/闪烁保留；下划线变体/颜色与块光标文字反相受 API 限制降级 |
| 性能 | nsh virtual list | 200×80 + 10 MiB/s 达标，UI 队列有界 |

如果前三项（字体特性、IME、选区/鼠标所有权）无法通过公开接缝满足，终端
渲染器切换为 app 内 nsh Canvas 实现；两者共享同一快照、交互层和 BDD，
不改变领域层。

## 8. 业务视图迁移

### 8.1 设置

- 保留 `settings` 的 Store、Values、校验与草稿/应用语义。
- 视图改为 nsh-ui Field/Input/Select/Switch/Checkbox/RadioGroup/
  NumberInput/Tabs/ScrollArea；分类导航与“只应用变更、失败不关闭”不变。
- 字体候选来自 nsh 文本引擎；特性串仍按 ADR-059 解析并交给终端字体栈。
- 快捷键参考表继续从 `SHORTCUTS` 生成。

### 8.2 WSL

- Windows only 页面保留现有领域命令与状态；视图使用 nsh-ui Dialog/Select/
  Input/Switch/AlertDialog/DropdownMenu。
- 目录选择使用 nsh 文件选择器；不新增平台专用 dialog 依赖。
- 列表行、默认 tag、运行中 chip、版本摘要、`⋯` 菜单与 Esc 退层规则不变。
- 标题行右侧 `⋯` 菜单承载更新/关停/强制关停与版本摘要；底部只保留
  「新增 WSL」「刷新列表」「关闭」。行主体打开分发版设置，行尾显式给出
  「连接」与「默认」，终止/删除收在分发版设置页，避免行内堆叠小按钮。
- 分发版设置内，终止在动作区（仅运行中）；删除在「管理操作」组末尾并走
  危险确认。底栏中间显示进行中/待确认/结果；刷新按钮保持「刷新列表」文案
  并在忙碌时禁用。

### 8.3 探针与运行面板

- 保留 `local::probe` 采样、`ProbeHandle`、前台进程探针和 ADR-080 激活谓词。
- 视图用 nsh List/Tree/ScrollArea 与 Dialog；详情/确认仍是 app 业务状态。
- 收起面板销毁面板视图并停采样；展开只启动聚焦格。

### 8.4 模态与浮层

- 模态“打开哪一个”是 app 业务状态；组件内部打开/关闭、焦点和 Esc 由 nsh
  拥有。
- 桌面端居中式 Dialog 显式使用 `ModalAnimation::Fade`；nsh 默认的
  `Slide` 是自底向上，语感属于 bottom sheet，不用于桌面模态。
- 顶栏主题色板打开右上角固定主题面板；不是锚定下拉。面板按字母序、行内容
  左对齐，点击项立即切换并保持面板打开，`Esc`/点外部关闭。
- 下拉/菜单/提示等锚定浮层由 nsh Popover/Menu 管理；app 只保留“哪个对象
  被确认/编辑”。
- 浮层打开时应用级快捷键的抑制保持现有规则；不继承 gpui overlay stack。
  应用可为顶层 Esc 守卫保留受控 open 镜像（如 `wsl_menu_open`），但弹层交互、
  焦点与键盘仍归 nsh 组件。

## 9. 测试设计

### 9.1 分层

- 纯逻辑：设置校验、工作区 schema、PaneTree、终端几何/块表、输入旁路表、
  WSL 命令参数、探针格式。继续普通 `#[test]`。
- 组件/视图：`nsh-testing`/`nsh-engine` headless，按 test id 断言可见文本、
  layout bounds、焦点、输入文本、菜单/对话框层级。禁止新 `#[gpui::test]`。
- 终端：`SnapshotEmulator` 与 worker 的真实命令/字节做契约测试；视觉叠加层
  的几何用 headless/screenshot 或纯函数断言。
- 集成：真实本地 PTY（门控）验证启动、输入、resize、退出、恢复、关闭。
- 性能：现有 perf runbook 复跑，新增 UI batch/队列指标。

### 9.2 测试身份

- 控件/视图的 test id 使用稳定领域 id 命名空间，如
  `session-${id}-rename`、`settings-terminal-font`、`run-panel-detail`。
- 可插入/重排数据不使用翻译文案或可变索引做 key。
- 每个 BDD 场景在 `bdd-nsh-ui.md` 的“场景 → 测试映射”落名；测试改名时
  同一提交更新映射。

### 9.3 跨平台

- 当前 Windows 跑全量单测与 `cargo check --all-targets`。
- macOS/Linux 至少完成 `cargo check --all-targets` 与指定 headless 测试，
  并在 `platform-verification.md` 记录实机/未验证项。
- 人工验收覆盖 IME、宽字符、鼠标/Shift、选区、图片、系统菜单、标题栏、
  字体特性、最少窗口与三平台安装包。

## 10. 实施顺序与门禁

### 阶段 0：文档与依赖

- 落 ADR-081、本文与 BDD；更新需求/UI 指南/索引/平台口径。
- 新增 nsh 依赖，移除 gpui 依赖前先证明 workspace 无混合运行需要。
- 门禁：文档链接有效；旧 nsh 分支不引入；依赖 pin 与平台下限明确。

### 阶段 1：nsh 骨架与终端 spike

- 新增 `nsh.json`、`lib.rs`、平台 `run_app`、隐藏标题栏、基础主题 Scope。
- 完成单会话 `TerminalPane`：SnapshotEmulator、InteractionSurface、输入旁路、
  resize、IME、selection/copy、鼠标、scrollback、搜索、块/图像/光标 overlay。
- 门禁：`NSH-13` 至终端性能场景通过；字体特性/IME/鼠标所有权有结论。
  不达标时在阶段 1 内切到 nsh Canvas 渲染器，不带病进入全应用迁移。

### 阶段 2：设计系统与外壳

- 重建 `crates/ui` 主题/尺寸/字体/图标/快捷键/包装组件。
- 完成 App、TitleBar、Sidebar、Tabs/Panes、RunPanel、Modal/Toast 的 nsh
  组件化。
- 门禁：窗口/标题栏/菜单/焦点/尺寸/主题切换可用；多会话、分屏、持久化
  与运行面板场景通过。

### 阶段 3：业务视图

- 迁移设置、WSL、探针、主题选择、快捷键、Gallery。
- 删除 gpui 输入、浮层、对话框、菜单、toast、tooltip、滚动条、canvas 与测试。
- 门禁：现有设置/WSL/探针/命令标记/通知/图片行为不回退。

### 阶段 4：收尾

- 删除 `gpui`/`gpui_platform` 依赖和全部 gpui 引用；更新 AGENTS、开发指南、
  UI 指南、THIRD_PARTY_NOTICES、`nsh.json` 打包元数据与平台验证记录。
- 跑三项门禁、三平台 check 与人工验收，完成最终 diff 审查。

## 11. 删除清单

完成时必须确认以下面全部消失或只剩历史文档说明：

- Cargo：`gpui`、`gpui_platform`、gpui `test-support`、gpui 直接依赖边。
- `crates/ui`：gpui TextInput/text core、select、overlay、dialog/menu/toast/
  tooltip/scrollbar/panel 的 gpui 实现、gpui canvas、gpui keys。
- `crates/app`：gpui Render/Entity/Window/FocusHandle、gpui test、立即模式
  `GridPainter`、gpui 标题栏/窗口控制、自建 overlay stack。
- 测试：`#[gpui::test]`、`TestAppContext`、`VisualTestContext`。
- 文档/构建：AGENTS、development、ui-guidelines、requirements、Taskfile/
  CI、`.gitignore` 中 active 的 gpui 流程；历史 ADR 只保留正确修订标记。

## 12. 待验证风险

| 风险 | 证据/影响 | 决策门 |
|---|---|---|
| nsh Terminal 不暴露字体特性 | 0.12 core 有 FontFeatureSettings，Terminal props 未直接暴露；连字设置可能失效 | 继承/上游/Canvas 任一方案必须让已保存特性生效 |
| nsh Terminal 自带鼠标/选区与 worker 冲突 | Terminal 内部有 selectable/mouse；必须由覆盖层阻断 pointer | Move/selection/Shift 全通过 worker |
| nsh Terminal 不支持图像/块/精确光标层序 | 需要 app overlay；当前 grid 几何已可复用 | BDD 图像层/光标/块场景全过 |
| nsh-ui pre-alpha API 漂移 | 组件与 token 名可能小版本变化 | 只经 `crates/ui` 包装 + 精确 pin |
| nsh 平台恢复与应用写窗口几何重叠 | 双写会导致启动位置回跳 | nsh 单一所有者；旧字段忽略 |
| nsh 默认 pointer focus 抢终端焦点 | ADR-072 回归风险 | headless press 后终端焦点仍在 |
| macOS 14+/GTK 4.14+ 支持面收窄 | 这是已接受产品取舍 | 发布说明与验证记录明确 |
| 终端 10 MiB/s 性能 | nsh virtual list + interaction overlay 的新开销 | 性能门禁；不达标先优化/切 Canvas |

## 13. 完成定义

ADR-081 的实施完成必须同时满足：

1. 目标依赖图中没有任何 gpui；领域 crate 没有 nsh。
2. BDD `NSH-*` 场景全部通过或有仓库所有者书面接受的偏离。
3. 现有 CORE/UX/RS/GX 行为在 nsh 终端接缝下保持；不得因换 UI 框架回退
   终端编码、选区、搜索、图像或恢复语义。
4. `cargo fmt`、`cargo clippy --workspace --all-targets`、
   `cargo test --workspace` 全绿；三平台 check 与人工验收完成。
5. `task install` 在三平台至少各验证一次；平台下限、第三方许可、AGENTS 与
   UI 指南同步。
