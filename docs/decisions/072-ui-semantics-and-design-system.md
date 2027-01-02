# ADR-072：界面语义基座与设计规范

状态：已接受（2026-12-10）

## 背景

对照 NSH 的设计与编码指南，界面层的主要缺口不在主题或分层，而在“语义控件”：
按钮、复选框、下拉、行内动作都通过 `ui::panel::clickable` 手搭，只有鼠标路径；
键盘焦点落在文本输入和少数列表上，图标仍混用文字字符与 emoji，指针一律用
手型，macOS 应用菜单只保留了退出。终端应用不能把 NSH 的规则原样照搬（Tab 属
于 PTY、终端网格不是普通文字），但“行为归基础组件、表现归 `ui` 层、状态与
焦点是结构”这条主线适用。

## 决策

### 1. `clickable` 同时是键盘语义基座

- `ui::panel::clickable(tokens, id, on_click)` 统一声明 `focusable()`、
  `tab_stop(true)` 与键盘焦点环（`focus_visible`，只在键盘导航时出现）；
- GPUI 在元素聚焦时原生把 Enter/Space 映射成同一次 click，鼠标与键盘因此走
  同一个回调；
- 鼠标按下在捕获阶段 `prevent_default`：点击工具栏/侧栏按钮不把输入焦点从
  终端拿走。键盘焦点通过模态的 Tab 环或读屏的 Focus 动作到达；
- `clickable_named` 仍要求调用方给动作名称（读屏念“刷新”而不是“↻”）；行、
  复选框、标签页等复合控件在基座上追加自己的 role 与状态；
- 焦点环画成 1px 内嵌强调色（`ui::focus_ring`），不改布局；外描边在紧凑控件
  里会被祖先裁剪。

### 2. 图标是 SVG，不是字形

- 新增 `ui::icon`：16×16 描边 SVG，渲染成 alpha mask 后按 `text_color` 染色，
  尺寸走 `ui_rems`；
- 下拉箭头、勾选、刷新、铃铛、关闭、窗口控制按钮、圆点选中标记全部换成
  图标/几何；键位徽章里的 `⏎`、`esc` 是快捷键文本，不属于图标；
- Windows 标题栏继续用 Segoe MDL2 Assets（系统原生 caption 字体），这是明确
  记录的平台例外。

### 3. 光标语义

- `CLICKABLE`（手型光标）改名为 `LINK_CURSOR`，只给会离开应用上下文的 URL、
  文件路径与 Email；
- 按钮、菜单项、下拉行、列表行使用平台默认光标。

### 4. 桌面应用菜单

macOS 用 `Menu::set_application_menu` 的 GPUI 等价物补齐「关于 / 设置… / 服务 /
退出、文件、编辑、显示、帮助」。菜单项与 keymap 绑定同一个 action，GPUI 从
keymap 取快捷键显示；编辑菜单复用文本输入的撤销/重做/剪切/拷贝/粘贴/全选动作，
终端持焦时拷贝/粘贴落到与 ⌘C/⌘V 相同的实现。Windows/Linux 继续走自绘顶栏 +
keymap（ADR-057）。

### 5. 尺度与状态 token

- `ui::space` / `ui::radius` 提供有限档位；新代码与本次改动使用档位，存量
  字面量按屏逐步迁移，终端网格、hairline、像素级几何是记录在案的例外；
- `UiTokens` 增加 `bg_pressed`（按下态比 hover 深一档）；焦点环使用
  `border_focus`；
- `ui::motion` 落下 NSH 要求的时长/缩放 token；弹层动画尚未接入，清单见
  `docs/context/ui-guidelines.md`；
- `ModalView::title` 返回 `SharedString`，跨帧持有的标题不再每帧分配。

## 后果

- 按钮/复选框/下拉/菜单项第一次具备键盘焦点、读屏名称与焦点可见状态；鼠标
  点击行为不变，且不再改变终端焦点。
- 图标不再随字体缺字或 emoji 字体变化，浅色/深色主题下统一染色。
- macOS 用户可以从菜单发现全部命令；菜单与设置页快捷键参考表同源。
- 设置页的复选框、下拉触发器与终端后端单选进入模态 Tab 环，Enter 按焦点
  分派（展开下拉 / 切换开关 / 落值 / 重置本页 / 打开目录），不再一律应用表单；
- SFTP 文件列表改用 `uniform_list` 只渲染可见行，行标识改用完整路径；右键
  菜单的下载/重命名增加 D/R 键盘等价入口。

- 调试构建的「帮助 → 界面组件（调试）」提供组件 gallery，展示按钮、图标、
  开关与分段控件的常用状态（`views::gallery`）。

- 仍待补齐：弹层动效的实际接入（token 与清单已落地）、功能视图里存量
  字面量到 `ui::space` / `ui::radius` 的机械迁移。这些按独立改动推进，
  不得用“已经语义化”掩盖。

## 验证

- `ui::panel::tests::a_button_is_a_tab_stop_and_enter_activates_it`：Tab 能落到
  按钮，Enter 触发与鼠标相同的回调；
- `ui::panel::tests::a_mouse_click_activates_without_stealing_focus`：鼠标点击
  触发回调且不改变焦点；
- `cargo fmt`、`cargo clippy --workspace --all-targets`、`cargo test --workspace`
  全绿。

## 修订（2026-12-16）：组件 gallery 增加顶栏调试入口

「帮助 → 界面组件（调试）」只在 macOS 存在——Windows/Linux 没有系统菜单栏，
gallery 在这两处没有派发路径，打不开。顶栏右区在 debug 构建下增加一枚
「界面组件」按钮（`gallery-entry`，三平台一致），作为跨平台的评审入口；
macOS 的帮助菜单项保留。

## 修订（2026-12-17）：模态卡片高度统一为跟内容走、封顶后内容区滚动

模态卡片此前各自为政：WSL 两个模态手写 `min_h` 像素下限、操作记录列表
自带 320px 内部封顶。下限会让内容少的模态出现成片留白，收编为 `ui::card`
的统一行为：卡片高度默认跟内容走（无下限），内容把卡片撑开，超过八成五
视高封顶后超出部分在内容区滚动，header/footer/actions 恒可见。定高或多
定边界的模态在 `build()` 之后写 `h`/`min_h`/`max_h` 显式覆盖（连接弹窗的
既有调校不受影响）；设置模态保留定高八成窗高（ADR-071）——左栏切分类时
卡片不跳，是「跟内容走」之外的刻意例外。

## 修订（2026-12-26，ADR-078 D7）：终端键位新增五条与「通知」图标

`SHORTCUTS` 表新增五条终端级键位（keymap 与设置页参考表照旧由表派生，
全部不写 PTY）：

| 动作 | macOS | 非 macOS（绑定 / 参考表显示） |
|---|---|---|
| 放大字号（本格临时） | `cmd-=` | `ctrl-+` / `Ctrl+Shift+=` |
| 缩小字号（本格临时） | `cmd--` | `ctrl-_` / `Ctrl+Shift+-` |
| 复位字号（回到跟随设置） | `cmd-0` | `ctrl-)` / `Ctrl+Shift+0` |
| 上一个提示符 | `cmd-alt-up` | `ctrl-shift-up` / `Ctrl+Shift+Up` |
| 下一个提示符 | `cmd-alt-down` | `ctrl-shift-down` / `Ctrl+Shift+Down` |

非 macOS 的符号键**绑定**写的是**到达形态**：gpui 的 Windows/Linux 约定「Shift 只
对大写字母保留」，Shift+符号键到达时键名已是上档字符且 shift 修饰被摘除
（Shift+= 到达为 `+`、Shift+- 为 `_`、Shift+0 为 `)`），按 `ctrl-shift-=`
拼写的绑定永远匹配不上。**参考表显示**的则是物理按键形态（`Ctrl+Shift+=` /
`Ctrl+Shift+-` / `Ctrl+Shift+0`，`ShortcutSpec::other_display` 覆盖）：用户按的
是这三个物理键，显示到达形态（`Ctrl++` / `Ctrl+)`）反而认不出是哪组键。
方向键组合不受该约定影响，`ctrl-shift-up` / `ctrl-shift-down`
按原拼写匹配、按原样显示。选 `ctrl-shift` 系的动机同既有表：单独 Ctrl+`=`/`-`/`0` 是
终端控制字符（0x1D / 0x1F / ^@），必须留给前台程序。临时字号是每个格自己的
状态（ADR-078 UX-01–04），提示符导航是 worker 侧滚视口（UX-39–43）。

图标新增「通知」气泡（`ui::icon::message`，16×16 描边 SVG，随主题染色）：
后台会话通知的侧栏行标记，与响铃铃铛并列（ADR-067 修订段）。OSC 22 指针
形状（CORE-26）到 gpui `CursorStyle` 的映射归会话视图：有 CSS 对应的形状
一一对应，gpui 没有的形状回落默认箭头，穷尽匹配由编译器守住。

## 修订（2026-12-31，ADR-081）：语义规则保留，GPUI 实现退役

- 本文的控件语义、键盘焦点、SVG 图标、链接光标、菜单/键位同源、减少动态
  效果与无障碍要求继续有效。
- `clickable`、gpui Global/keymap/canvas、`UiTokens` 的 gpui 消费方式与
  gpui `CursorStyle` 映射退役；改用 nsh-base/nsh-ui 的语义元素、nsh keymap
  与 `zhimaterm-ui` 的 token 桥。OSC 22 指针形状映射到 nsh 的对应 cursor/
  pointer 能力，缺形状仍回落默认箭头。
- 具体接缝与验收见 [ADR-081](081-nsh-ui-rewrite.md)。

## 修订（2027-01-01，ADR-081）：弹层动效接入与主题面板

- 菜单、popover 与 Dialog 的开合动效由 nsh 组件接管；app 不再等待自绘
  `SLOW`/`BASE` 过渡。居中式桌面 Dialog 显式使用 `ModalAnimation::Fade`，
  不使用 nsh 默认的自底向上 `Slide`。
- reduce-motion 归 nsh 组件的动效策略处理，app 不自造一套绕过它的入场动画；
  终端网格仍不参与装饰动效。
- 顶栏主题入口打开右上角固定主题面板；面板行内容左对齐，点击即切换并保持
  打开。上文「弹层动画尚未接入」与旧主题下拉动效描述按历史保留，由本修订取代。
