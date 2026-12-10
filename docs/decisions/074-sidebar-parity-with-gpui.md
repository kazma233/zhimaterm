# ADR-074：侧栏与 GPUI 基线的对齐批次

状态：已接受（2026-12-09）

## 背景

ADR-072 迁移后，侧栏三段骨架与 GPUI 基线一致，但逐项对照
（`docs/context/sidebar-parity-plan.md`）发现一批基线行为在迁移中丢失或
形态改变：响铃告警整链路被丢弃、ADR-061 的会话列表键盘导航缺失、右键从
「指针处菜单」退化为直接开模态、拖拽排序没有视觉反馈、ADR-067 的段徽点
没有迁、来源副行违背 ADR-057 修订被加回、ADR-053 的 `~` 缩写退化、SSH
监控的迷你曲线未迁。本轮按「功能不变，UI 允许按框架特性调整」的口径
（同 ADR-073）逐项对齐。

## 决策

### 1. 会话行：单标题、🔔、tooltip、`~` 缩写

- 来源标签撤出侧栏行（ADR-057 修订口径）：行内只有一个标题块，固定两行
  高、`numberOfLines(2)`、超长末行省略、单行垂直居中。过滤仍只看标题。
- 响铃回归：`SessionEntry.bell_pending` 置位自 `ControlEvent::Bell`；行首
  标题前画 🔔（emoji 恒彩色，不做染色）。清铃两路：激活标签清该标签全部
  格；点击格自身清该格（「看过即清」）。worker 链路不变。
- 行挂完整标题 tooltip；行挂 `session-row:{id}` 测试锚点。
- `~` 缩写按 ADR-053 口径恢复：`home_abbrev` 逐组件比较（Windows 组件
  大小写不敏感），home 子树内缩写为 `~\x` / `~/x`；替换迁迁移时误写的
  「cwd == home 才缩写」特判。标题链不变：用户改名 > display_name >
  OSC 标题 > cwd（缩写）> 来源。

### 2. 焦点与键盘导航（ADR-061 全量）

- 点击会话行激活后焦点进聚焦格终端：终端格的既有自动对焦 effect 保持，
  但在**键盘导航切换会话时跳过**——列表持焦标记（`session_list_focused`，
  由列表容器 `on_focus`/`on_blur` 维护，非 focus-within）为真时 effect
  不调 `api.focus()`，方向键切换后焦点留在列表。
- `⌘⇧E`：切回会话段并把焦点交给列表容器（`ElementRef::focus`）。
- 列表持焦时：`↑/↓` 循环切换活动会话、`Home/End` 跳首尾（焦点全程留在
  列表）；`Enter/Esc` 把焦点交给聚焦格终端。实现走与终端按键接管表同一
  模式：持焦才挂 `on_key_with(OverFocused::Always)` 组件，失焦即卸载。
- 模态或锚定浮层在场时列表键不裁决（持焦标记随浮层置假）。

### 3. 右键锚定菜单（ADR-023/047/027）

右键会话行在指针处弹菜单（单项「重命名」），遮罩盖全窗：点遮罩只收菜单、
Esc 收、开任何模态收、与其他锚定浮层互斥。选中项打开既有 `RenameTabModal`。
右键不切标签、不夺焦点、不起拖拽（平台层右键只发 ContextMenu，行为不变）。
菜单与拖拽幻影共用应用根部 overlay 层，指针坐标直接落位。

### 4. 拖拽排序的视觉反馈

`TabDragState` 增加指针当前位置：拖拽中目标行画 `bg_drag` 底色（目标与
起点不同才画），指针处 overlay 渲染被拖会话标题的幻影（宽度取被拖行宽度）。
换位、落盘、过滤可见序换算、拖回原位不落盘的既有逻辑不变。

### 5. 段徽点（ADR-067 §2）

`segment` 组件加可选徽标参数（6px warn 圆点）。运行段在聚焦格任一转发
规则失败或 agent 转发失败时点亮（与转发浮层开合无关）；SFTP 段在聚焦格
`SessionHistory::has_fresh` 时点亮，打开历史模态即灭（域模型已有，UI 消费）。

### 6. 运行段：曲线、NET 单行与双行空态

- `SessionEntry` 增 CPU/MEM 环形历史（30 槽，监控事件到达即推进，重连
  换代清空）；SSH 运行段 CPU/MEM 改「数值一行 + 曲线另起一行通栏」，
  柱宽 flex 均分、开方映射高度、按 <60/<90 档位着色（GPUI `metric_sparkline`
  同款）。NET 上下行合并一行。
- 空态全部双行化（标题+说明）：没有活动会话/连接中/已结束/WSL/探针准备中/
  远端监控不可用，文案与 GPUI 基线逐字一致。

### 7. SFTP 段键盘导航与空态（ADR-061 §2）

- 进入 SFTP 段把焦点交给文件列表（通道就绪时），`Esc` 切回会话段并把焦点
  还给终端；`↑/↓` 移动选中（选中行高亮并滚入视口，`ElementRef::reveal`）、
  `Home/End` 首尾、`Enter/→` 进目录、`Backspace/←` 上级、`Delete` 走删除
  确认。选中移动抽成 `next_selection` 纯函数。
- 空态三态化：SFTP 已关闭/会话已结束；SFTP 尚未就绪/连接建立后显示远端文件；
  当前会话没有 SFTP/SFTP 只随 SSH 会话提供。
- 条目右键菜单（ADR-023 回迁）：原生菜单（`popup_menu_at`）在指针处弹出
  「下载 / 重命名 / — / 删除」，作用于右键选中的条目（右键先置键盘选中）；
  「下载」按条目类型分派——文件走「存储为」，目录选父目录后整棵下载；
  确认链路与操作按钮同源（ADR-002）。菜单接管全部条目操作后，行内不再
  重复放置 ✎/⌫/↓/⇩ 按钮，行保持「图标 + 名称 + 大小」（GPUI 基线形态）。
- 重命名/新建目录/删除确认全部收编进通用模态（`Modal::SftpRename/
  SftpMkdir/SftpDelete` + `modal_card`，与关闭会话确认同款卡片）：重命名
  预填当前名并显示源路径，新建落在当前路径，错误显示在模态内可重试；
  工具栏下的内联输入行与手搓删除 overlay 移除，`SftpViewState` 相应
  收敛（rename/delete/mkdir 草稿由模态自持，不入浏览状态）。

### 8. 落盘合并

工作区写盘统一走「请求落盘」：同帧多次请求合并为一次写（GPUI defer 语义），
失败仍进 `workspace_error`。

## 后果

- ADR-061 的两条键盘路径（会话列表、SFTP 列表）在 nsh 上补齐；`⌘⇧E` 语义
  从「切段」恢复为「切段并聚焦列表」。
- 右键与拖拽引入应用根部 overlay 层的两个浮层，与模态的互斥按渲染门控
  （模态非空即不画）。
- 焦点自动归还终端的既有 effect 增加「列表键盘导航中跳过」条件；该条件只
  影响列表持焦窗口，点击路径与启动路径不变。
- 测试：判定与换算类走模块内联单测；交互走 `nsh-testing::Headless`
  （`tests/sidebar_parity.rs`）；真 sshd 相关（曲线、SFTP 键盘）保持
  `ZHIMATERM_SSH_*` 门控；焦点手感与 tooltip 时序留人工验收。
- 已知限制：nsh 文本没有逐行 line-height 属性，两行标题块的行高取 nsh
  默认行距；`~` 缩写与历史行为在 Windows 上按组件小写比较对齐。无头驱动
  （nsh-testing）的按键派发在首次按键驱动的段切换后不再投递（stub 段即
  复现，疑似驱动/键表交互，与侧栏实现无关）：键盘流（⌘⇧E/↑↓/Enter/Esc、
  SFTP 列表键、响铃）以 `manual-acceptance.md` 的真机步骤为准。
- 顺带修复（迁移带入的存量问题，本批实施时暴露）：
  1. `AppState::sftp_view` 的信号原先在段内容的 dynamic 区域里惰性创建，
     挂在区域 owner 下——段切换销毁 owner 后二次进段拿到已销毁的信号，
     响应式内容全部死掉；现改为在应用根 owner 下创建（`Owner::run`）。
  2. SFTP 列示 effect 内对 `load_rev` 读后写形成自反馈：写入触发重跑、
     重跑再递增代号，无限重跑并刷爆 realpath/list 任务，且代号被推高后
     真实响应永远被当迟到丢弃——SSH 连接后首次点 SFTP 段即卡死。代号
     读取改为 `get_untracked()`（只用于迟到响应比对，不建立响应式依赖）。

## 备选方案

- **fork nsh 补原生 context menu / drag ghost**：能少写 app 层浮层，但为
  两个小特性背一次上游分叉，拒绝。
- **来源副行保留并修订 ADR-057**：副行信息（SSH 的 user@host）确实有用，
  但与基线行高、过滤口径、拖拽行高常量互相纠缠；本轮按基线撤除，若要加
  信息密度走单独 ADR 重新设计行形态，拒绝顺手保留。

## 验收

- 单测：标题链与 `~` 缩写、铃聚合、徽点判定、曲线容量/归一、
  `next_selection`、拖拽落点换算。
- 无头（`tests/sidebar_parity.rs`）：过滤空态与清空、右键菜单开合与重命名、
  ⌘⇧E + ↑↓ + Enter 的焦点流向、拖拽高亮与换位、SFTP 未读徽点。
- 门控 e2e 与人工验收项记入 todo.md / manual-acceptance.md。

## 修订（2026-12-10：验收收口与右键菜单机制回归）

- `tests/sidebar_parity.rs` 落地三类无头场景：过滤空态与清空、右键菜单
  开合与重命名、拖拽高亮（幻影）与换位落盘（含拖回原位）。驱动按桌面
  环境显式声明 OS；键盘流（⌘⇧E/↑↓/Enter/Esc）仍受「后果」段的无头驱动
  限制，菜单关闭用鼠标路径代替 Esc 断言。SFTP 未读徽点依赖真实 SSH 会话
  历史，保持 `ZHIMATERM_SSH_*` 门控人工验收，不在无头范围。
- §3 的右键菜单按决策口径修正：迁移时实现走的是 `popup_menu_at` 原生
  菜单，本批改回应用根部 overlay 层的「遮罩 + 指针处锚定菜单」
  （`AppState::sidebar_menu` + `sidebar-context-menu` 锚点）：遮罩盖全窗、
  点遮罩只收菜单、Esc 收、开任何模态即收（effect 互斥）、与拖拽幻影共用
  同一层。§7 的 SFTP 条目菜单维持原生 `popup_menu_at` 不变。
- 行测试锚点从固定 `session-row` 修正为 §1 口径的 `session-row:{id}`。
- 验收段声称的内联单测口径如实修正：`SessionEntry` 持有信号，构造需要
  响应式上下文，铃聚合与徽点判定无法内联构造——曲线容量截断抽成纯函数
  `push_capped` 补单测，归一/缩写/换算沿用既有测试；响铃与徽点的行为
  覆盖由无头与人工验收承担。

## 修订（2026-12-10 第二批：焦点响应式化与模态拆分）

- 格焦点切换不再重建分屏树：`TerminalPane` 删掉构建期 `focused` prop，改为
  组件内闭包订阅新增的 `AppState::focus_rev`（焦点代数）+ `active`；焦点
  上报 effect、焦点环、搜索条条件与按压守卫全部走闭包。`focus_pane` 只
  bump `focus_rev`，`layout_rev` 只承载结构变化（split/close 顺带 bump
  `focus_rev`，树内焦点隐式移动）；侧栏分段与顶栏标题补 `focus_rev` 订阅。
  nsh Terminal 的虚拟列表在切格时不再重排。
- 三条焦点交接路径（⌘⇧E 会话列表、SFTP 段、活动终端）统一为「请求代数 +
  根层 effect + 5 帧重试」：⌘⇧E 从直调 `.focus()` 改为请求信号，句柄未
  挂载不再丢失；活动终端按帧重查注册表，句柄缺失不再静默放弃。
- `modals.rs`（5.4k 行）按域拆为 `modals/{mod,settings,connect,misc,wsl,
  forward,sftp}.rs`：分发与跨域 helper（遮罩、表单行、键值行）在 mod.rs，
  各域模态 `pub(super)` 导出。
- 视觉口径收口：主题面板选中态并入全仓单选语言（bg_accent + readable_on，
  去圆点）；`text_input` 统一 h30（14 处调用点覆盖删除，与下拉触发器同
  档）；SFTP 行恢复符号链接标记（GPUI 基线 ⇱ 的 currentColor SVG）。
