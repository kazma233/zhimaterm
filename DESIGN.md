# 设计系统

本文件是 ZhimaTerm 的界面规范，来源是 Native Shell 的[设计指南](https://nsh.dev/zh-CN/docs/design-guides/)
与[编码指南](https://nsh.dev/zh-CN/docs/coding-guides/)，以及本仓已经接受的 ADR
（尤其是 ADR-072/073/074/075）。页面、组件与主题改动先对齐这里，再写代码。

## 分层与归属

```
app -> ui -> nsh-core / nsh-base / base
app -> base / terminal / local / session / connections / recording
```

- **`crates/ui`（应用设计系统）**：主题 token、字号/间距/圆角/控件尺寸档位、
  通用图标与有样式的通用组件。它不认识业务类型。
- **`crates/app`（业务视图）**：组合 `ui` 组件、布局原语与 nsh 的行为根
  （`Terminal`、`TitleBar`、`Table`、`Select`、可调面板）。业务视图不手搭
  按钮、复选框、标签页或菜单；需要新外观时先在 `ui` 增补组件或变体。
- **`nsh/base`**：无样式的行为组件（Button、Checkbox、Tabs、Menu、Dialog…）。
  `ui` 的控件必须建在对应元素上，行为、焦点、键盘与无障碍归元素所有。

## Token

### 颜色

- 所有界面颜色来自 `zhimaterm_base::theme::UiTokens`，经
  `zhimaterm_ui::theme` 映射为 nsh 的语义 token；组件用
  `widgets::color(tokens().…)` 读取。
- 视图代码不写 hex、`rgb()`/`rgba()`、调色板类名。终端 ANSI/主题配色、
  图片像素与颜色选择器的值属于数据，不在此限。
- 语义角色：`bg_root`、`bg_panel`、`bg_row`、`bg_hover`、`bg_accent`、
  `fg`、`fg_secondary`、`fg_muted`、`fg_dim`、`border_*`、`danger*`、
  `success`、`warn`、`input_selection` 等。新增角色先进 `base::theme`，
  再在视图里使用。

### 字号

| 角色 | 设计值 | 用途 |
| --- | --- | --- |
| `text_caption()` | 10pt | keycap、徽章、极短计数；不承载阅读 |
| `text_meta()` | 11pt | metadata、次要行、紧凑控件文字 |
| `text_body()` | 12pt | 控件与页面默认文字 |
| `text_title()` | 14pt | 模态/页面标题、强调数字 |

设置中的界面字号只缩放这四档文字（`scale::set_ui_font_size`，nsh
font_scale 口径），控件框、间距与圆角保持设计值。页面不再写任意字号；
需要新档位先改 `crates/ui/src/scale.rs`。

### 圆角

圆角来自主题 token（`crates/ui/src/theme.rs` 写入 `cssVars.theme`）：

| Token | 值 | 用途 |
| --- | --- | --- |
| `radius-sm` | 3pt | 徽章、小片、菜单条目 |
| `radius` | 5pt | 按钮、输入框、行、分段 |
| `radius-lg` | 8pt | 卡片、弹层、浮层 |

组件用 `scale::radius()/radius_sm()/radius_lg()` 读取；`rounded_full()`
只用于明确的圆形与胶囊（状态点、主题色点、开关轨道）。

### 间距与尺寸

间距档位为 4pt 步长：2 / 4 / 8 / 12 / 16 / 24 / 32；紧凑位置允许 2pt
光学校正。控件尺寸：

| 档位 | 值 | 用途 |
| --- | --- | --- |
| `CONTROL_XS` | 22pt | 行内文字动作、行操作小按钮 |
| `ICON_BUTTON` | 24pt | 工具栏/标题栏图标按钮 |
| `CONTROL_SM` | 26pt | 按钮、菜单行 |
| `ICON_BUTTON_LARGE` | 28pt | 侧栏工具条图标按钮 |
| `CONTROL_MD` | 30pt | 文本输入、下拉触发器 |
| `ROW_COMPACT` | 28pt | SFTP 文件、设置导航 |
| `ROW` | 34pt | 信息行 |
| `ROW_TALL` | 42pt | 两行标题的会话行 |

除 hairline、窗口内衬、对话框宽度/高度、终端网格几何、图表栅格与位图
尺寸外，不在页面里写孤立点值。

### 动效

| Token | 值 | 用途 |
| --- | --- | --- |
| `DURATION_INSTANT` | 120ms | hover、颜色变化 |
| `DURATION_FAST` | 180ms | 按下、控件状态 |
| `DURATION_BASE` | 240ms | 选中移动、图标切换 |
| `DURATION_SLOW` | 360ms | 弹层出现 |
| `PRESS_SCALE` | 0.97 | 按钮按下 |
| `PRESS_SCALE_ICON` | 0.95 | 图标按钮按下 |

`scale::ControlMotion` 统一挂颜色/透明度/transform 过渡；减少动态效果由
nsh 的 transition 原生处理（`reduce_motion`），调用处不写 `motion-reduce`
分支。行与列表项只加深底色，不缩放；菜单/弹层出现与离开交给 nsh 的浮层
样式。

## 图标

- GUI 图标是绘制出来的单色 SVG，从不用 `?`、`✓`、`▾`、`✕`、`🔔` 等
  文字字符或 emoji：字符随字体变化、基线不齐、不跟随图标尺寸与主题色。
- 通用图标在 `crates/ui/assets/icons`，经 `zhimaterm_ui::icons` 暴露；
  业务图标在 `crates/app/assets/icons`，用 `widgets::icon(markup, size)` 渲染。
- 资产根节点使用 `currentColor`，颜色由所在控件的文字色决定；图标默认
  `accessibility_elements_hidden(true)`，语义由控件的 role/label 提供。
- 纯图标按钮必须有 `accessibilityLabel`，悬停提示只补充含义与快捷键，
  不承载键盘/触摸用户必需的信息。

## 交互状态与焦点

- 可交互控件都有 hover、按下、选中/勾选、禁用与键盘焦点状态；禁用态不
  给 hover/按下反馈。
- 键盘焦点环由 `scale::focus_ring` 画在控件外侧（2pt，主题 `ring` 色，
  1pt 间隙）；可聚焦控件必须使用语义元素（Button/Tab/Checkbox/Switch/
  MenuItem…），不用裸 view 加 `on_press`。
- 列表级键盘导航（会话列表、SFTP 列表）由容器拥有焦点与按键，行本身
  不逐行成为 Tab 停靠点；选中态用行自身表面表达。
- 分屏：点击终端内容即同步聚焦格（nsh Terminal 接住按压，焦点进入时写回
  AppState）；`⌘⌥←/→`（Windows/Linux `Ctrl+Alt+←/→`）按树序循环焦点，
  命令同时出现在「显示」应用菜单。
- Escape / Android 返回关闭最上层浮层；浮层关闭后焦点回到触发器或下一个
  逻辑目标。桌面快捷键通过 `keymap`/`on_key` 绑定，并在应用菜单里展示。

## 桌面平台

- 系统标题栏隐藏，应用自绘 34pt 顶栏（ADR-057）；顶栏背景标记窗口拖拽，
  交互子元素标记非拖拽。
- 应用菜单由 `set_application_menu` 设置，菜单项与 `keymap` 调用同一个
  命令函数；菜单随会话/分段状态重建，切换项显示勾选，不适用项置灰。
- 菜单、弹出层、工具提示共用一种主题化表面（`radius-lg`、`border`、
  `popover` 背景与 `shadow_md`）。
- 下拉弹层固定在触发器下方（关闭 nsh 在 macOS 的 cover 行为）；条目固定
  行高、文本单行截断，字体预览不改变虚拟列表的行高。

## 动效清单

每个屏幕在改动前列出状态变化与对应动效；这里是当前应用的基线清单。

| 变化 | 动效 |
| --- | --- |
| 按钮/图标按钮按下 | 缩放到 0.97（图标 0.95），180ms ease-out；颜色同步过渡 |
| 菜单/下拉/提示出现与离开 | 交给 nsh 浮层定位与过渡；不额外包 wrapper |
| 会话行、SFTP 行、进程行悬停 | 底色淡入 120ms；行高与布局不变 |
| 会话行选中 | 条目自身 accent 表面，`readable_on` 前景；无左侧竖条 |
| 侧栏分段切换 | `Tabs`/`Tab` 选中表面即时切换，120ms 颜色过渡 |
| 主题色板/主题行选中 | accent 表面 + 勾选状态；120ms 颜色过渡 |
| 搜索条打开/关闭 | 条件渲染；输入框与计数即时出现，无入场动画 |
| 模态打开/关闭 | 遮罩与卡片由应用条件渲染；Escape/遮罩关闭即时 |
| toast 出现 | 条件渲染在右下角；消息更新不闪动 |
| 终端网格内容 | 由 worker 快照驱动，不做逐帧补间；光标闪烁 500ms 开关 |
| 运行段迷你曲线 | 数据更新直接重画，不做过渡（每秒多次更新的数据） |
| 减少动态效果 | 所有 transition 立即完成；不播放额外运动 |

## 允许的字面量

以下例外必须在使用处有注释或在 ADR 中说明：

- 1pt hairline 与 2pt 焦点环；
- `nsh.json` 的窗口尺寸、标题栏高度与侧栏宽度范围；
- 终端网格内边距、单元格几何、光标与回看标记；
- 进程曲线、sparkline 等数据图形的最小尺寸；
- 对话框/面板的宽度与内容区高度；
- 位图/图标资产自身的像素尺寸。
