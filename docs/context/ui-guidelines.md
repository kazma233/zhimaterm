# 界面规范（UI Guidelines）

本文件是 ZhimaTerm 界面改动的评审口径，参考 NSH 设计/编码指南并收敛到本仓的
GPUI 与终端场景。规范不规定视觉风格，规定“无论长什么样都必须成立”的规则。
新增或修改界面前先读本文件与 [ADR-072](../decisions/072-ui-semantics-and-design-system.md)、
[ADR-074](../decisions/074-ui-size-bundles-and-compact-density.md)。

## 分层与归属

- 表现层统一在 `crates/ui`：按钮、输入、下拉、菜单、对话框、卡片、
  图标、浮层。功能视图只组合这些件与布局原语，不重写外观与交互状态。
- 行为归基座：点击语义、焦点、键盘、关闭、无障碍角色在 `ui` 里一次性实现；
  功能代码不手写 `on_mouse_down` 判定，也不用可按压的 view 手搭按钮。
- 终端网格、块元素几何、IME、会话状态机是终端领域特例，不受本文件的普通
  控件规则约束（见 ADR-003/008/034/051）。

## 控件与状态

- 按钮是 `ui::panel::clickable` / `clickable_named` / `primary_button` /
  `secondary_button` / `secondary_button_danger` / `danger_button`；纯图标按钮
  必须有动作名称。
- 每个可按控件有：静止、hover、按下（`bg_pressed`）、键盘焦点（`focus_visible`
  内嵌环）、禁用；选中/打开是持久状态，与 hover 区分。
- 主按钮只留给决策区的默认提交；破坏性操作使用 danger 变体并写清对象与后果：
  不可恢复的销毁用红底 `danger_button`，成批或可恢复的销毁用描边配危险文字的
  `secondary_button_danger`，行内低调动作用 `row_action(danger: true)`。
- 状态标签 chip 用 `ui::panel::status_chip`（四种 `StatusTone`），不散写
  底色小块。
- 下拉、菜单、对话框、toast、tooltip 使用 `ui` 里的对应物种，不临时用
  `Popover`/绝对定位视图仿制。

## 图标与光标

- 图标一律用 `ui::icon` 的 SVG（16×16 viewBox，尺寸 `ui_rems`）；不用
  `▾ ✕ ✓ ↻ ● 🔔` 等文字字形或 emoji。键位徽章的 `⏎`、`esc` 是快捷键文本，
  不属于图标；Windows caption 的 Segoe MDL2 是平台例外。
- 控件使用平台默认光标；只有外部 URL、文件路径、Email 用 `LINK_CURSOR`
  手型光标。菜单项、标签页、按钮、行都不要手型。

## 尺度

- 间距、圆角、字号从 `ui::space`、`ui::radius`、`ui_rems` 的档位取；功能代码
  不新增孤立字面量。hairline、终端格宽、平台窗口 inset、像素级对齐是记录在案
  的物理例外。
- **单行控件一律走 `ui::size::ControlSize` 束**（ADR-074）：`XS` 20 / `SM` 24
  （默认）/ `MD` 28 三档，高度、内边距、行高、字号、图标、gap、圆角由同一
  档同时给定，不逐个挑数；需要严格等高的单行控件（输入框、下拉触发器）显式
  `control_height`。控件内边距随 `ui_rems` 缩放；终端网格文字用显式 px，
  不参与界面缩放。
- 字号不进密度：`text` 四档与束的配对是 XS↔META、SM/MD↔BODY；界面字号设置
  是无障碍放大通道，与密度正交。`XS` 档只用在有行兜底的行内位置，独立
  工具条按钮一律 `SM`。
- 圆角档位：小部件 < 控件 < 浮层/表面；嵌套表面按“内圆角 ≈ 外圆角 − 间距”
  处理。
- 间距的语义关系（NSH spatial grammar 的紧凑变体）：`XXS`=视觉修正、
  `XS`=同控件部件间、`SM`=紧密相关部件/行内件、`MD`=同组控件间、
  `LG`=内容组/模态 inset、`XL`=同区组间、`XXL`=section 间；垂直节奏表达
  分组（标题↔说明 `XS`，说明↔下一组 ≥`MD`）。组件的 padding 归组件、
  组件间的 gap 归父级，不双重 padding。
- **例外登记**（记录在案的物理/平台值，改动需重新论证）：顶栏 34px 与
  Windows caption 按钮（窗口 chrome 不随 rem）、CSD 缩放命中带 8px、
  macOS 红绿灯留位 78px、终端网格几何与 `TERMINAL_GRID_PADDING`、
  hairline（1px 线）、`status_chip` 的 5/1 内边距（紧贴文字的最小填充
  比例）、卡片圆角与 `Card::title` 的 13px 设计值（卡标题独立语义）。

## 键盘与无障碍

- 模态内 Tab 按视觉顺序移动；按钮、复选框、下拉、单选都要进入焦点环，
  Enter/Space 激活，Esc 关闭最上层浮层，关闭后焦点回到触发者。
- 主窗口不抢终端的裸 Tab；界面命令通过 keymap、应用菜单和明确的聚焦快捷键
  （如 `⌘⇧E`）到达。
- 纯图标控件必须有动作名称；状态（选中、展开、勾选、禁用）要暴露给读屏，
  不能只靠颜色。
- 鼠标点击按钮不改变终端焦点（`clickable` 已内置）；新增控件不要绕过基座。

## 菜单与命令

- 每个 keymap 命令应能在 macOS 应用菜单中找到，菜单项与快捷键调用同一个
  action；GPUI 从 keymap 取快捷键显示。
- 菜单项名称、快捷键与设置页快捷键参考表保持一致；暂时不可用的项置灰而不
  隐藏（需要状态相关菜单时重建菜单）。

## 动效

- 默认安静。时长 token 在 `ui::motion`（`INSTANT` 120ms / `FAST` 180ms /
  `BASE` 240ms / `SLOW` 360ms / `SLOWER` 500ms），按下缩放 0.97（图标 0.95）。
- 需要解释变化时只用这些 token，并接入 `cx.reduce_motion()`；终端网格更新、
  密集数据与流式输出不参与装饰动效。
- 新增屏幕在 PR 里写一行动效清单；没有动效的项写“无动效”并说明理由。

当前清单（后续接入弹层动画时按屏幕补充）：

| 变化 | 当前处理 |
| --- | --- |
| 按钮 hover / 按下 | 颜色即时切换；按下用 `bg_pressed`（无过渡） |
| 菜单 / popover / 对话框打开关闭 | 瞬时；后续统一用 `SLOW` 进入、`BASE` 离开 |
| toast | 瞬时；后续从所属边缘滑入 |
| 选中背景移动（侧栏/标签） | 无动效，直接换底色 |
| 终端网格更新、光标闪烁 | 无动效（内容驱动，闪烁由终端状态控制） |
| 减少动态效果 | 所有界面变化立即完成；终端网格不受影响 |

## Gallery

调试构建的顶栏「界面组件」按钮（macOS 另有帮助菜单项）打开 `views::gallery`：
按钮变体、状态标签、图标集、开关与分段控件的状态集中展示。新增或修改 `ui`
组件时先在这里看浅色/深色下的 variant 与状态，再给功能使用。

## 评审清单

- 只用键盘能完成任务；焦点可见，浮层关闭后回归。
- 每个控件有角色与名称；状态不只靠颜色。
- 没有 raw hex/RGB、文字图标、手型按钮光标、孤立间距/圆角值。
- 浅色/深色、更大界面字号、最小窗口下可用。
- 空、加载、错误、取消路径都设计过。
