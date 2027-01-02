# 界面规范（UI Guidelines）

本文件是 ZhimaTerm 界面改动的评审口径，参考 NSH 0.12 设计/编码指南并收敛到本仓的
nsh 与终端场景。规范不规定视觉风格，规定“无论长什么样都必须成立”的规则。
新增或修改界面前先读本文件、[ADR-081](../decisions/081-nsh-ui-rewrite.md)、
[ADR-072](../decisions/072-ui-semantics-and-design-system.md) 与
[ADR-074](../decisions/074-ui-size-bundles-and-compact-density.md)。

## 分层与归属

- 表现层统一在 `crates/ui`：主题 token 桥、尺寸/字号档位、字体、图标、
  产品变体与 nsh-ui/nsh-base 薄包装。功能视图只组合这些件与 nsh-core 布局
  原语，不重写外观与交互状态。
- 行为归基座：点击语义、焦点、键盘、关闭、无障碍角色由 nsh-base/nsh-ui 的
  语义组件提供；功能代码不手搭菜单、对话框、浮层或可按压 view。
- 终端网格、块元素几何、IME、会话状态机是终端领域特例，不受本文件的普通
  控件规则约束（见 ADR-003/008/034/051）。

## 控件与状态

- 按钮来自 `zhimaterm_ui::widgets` 的产品包装；底层是 nsh-ui Button 或
  nsh-base 语义元素。标准动作用 `primary_button` / `secondary_button` /
  `danger_button`，带启用态的紧凑动作用 `action_button(ActionTone, ...)`。
  纯图标按钮必须有 action/accessibility 名称。
- 每个可按控件的静止、hover、按下、键盘焦点与禁用状态由 nsh 组件拥有；
  选中/打开是持久业务状态，由 app 传入。
- 主按钮只留给决策区的默认提交；破坏性操作使用 danger 变体并写清对象与后果：
  不可恢复的销毁用 `danger_button`（Destructive 实底），行内低调动作用
  `action_button(ActionTone::Danger, compact: true, ...)`，不自造红字按钮。
- 状态徽标统一用 nsh-ui Badge（`zhimaterm_ui::widgets::badge`）；不再自绘
  底色小块或文字 tag。只读状态指示可用 SVG 图标（如 WSL 名称后的默认星标/
  运行圆点），但必须带 tooltip 与读屏名称。
- 下拉、菜单、对话框、toast、tooltip 使用 nsh-ui/nsh-base 的对应物种，
  不临时用 View/绝对定位仿制。

## 图标与光标

- 图标一律用 `zhimaterm_ui::widgets::icon` / `zhimaterm_ui::icons` 或 nsh
  `svg` 的 SVG（16×16 viewBox，按语义尺寸）；不用
  `▾ ✕ ✓ ↻ ● 🔔` 等文字字形或 emoji。键位徽章的 `⏎`、`esc` 是快捷键文本，
  不属于图标。窗口 caption 由 nsh 平台绘制；应用不再使用 Segoe MDL2 等
  caption 字体做图标。
- 控件使用平台默认光标；只有外部 URL、文件路径、Email 用链接手型光标。
  菜单项、标签页、按钮、行都不要手型。

## 尺度

- 间距、圆角、字号从 `zhimaterm_ui::scale` 的档位取；功能代码不新增孤立
  字面量。hairline、终端格宽、平台窗口 inset、像素级对齐是记录在案的物理例外。
- **单行控件一律走 `crates/ui` 的尺寸束**（ADR-074/081）：`XS` 20 / `SM` 24
  （默认）/ `MD` 28 三档，高度、内边距、行高、字号、图标、gap、圆角由同一
  档同时给定，不逐个挑数；映射到 nsh-ui 的 control-height/text-control 等
  token。需要严格等高的单行控件（输入框、下拉触发器）共享同一档。控件
  内边距随界面字号缩放；终端网格文字用显式 px，不参与界面缩放。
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
  hairline（1px 线）。

## 键盘与无障碍

- 模态内 Tab 按视觉顺序移动；按钮、复选框、下拉、单选都要进入焦点环，
  Enter/Space 激活，Esc 关闭最上层浮层，关闭后焦点回到触发者。
- 主窗口不抢终端的裸 Tab；界面命令通过 keymap、应用菜单和明确的聚焦快捷键
  （如 `⌘⇧E`）到达。
- 纯图标控件必须有动作名称；状态（选中、展开、勾选、禁用）要暴露给读屏，
  不能只靠颜色。
- 鼠标点击按钮不改变终端焦点；新增控件走 nsh 语义基座或 `crates/ui`
  包装，不绕过焦点契约。

## 菜单与命令

- 每个 keymap 命令应能在 macOS 应用菜单中找到，菜单项与快捷键调用同一个
  action；nsh 菜单/keymap/设置参考表从同一快捷键表派生。
- 菜单项名称、快捷键与设置页快捷键参考表保持一致；暂时不可用的项置灰而不
  隐藏（需要状态相关菜单时重建菜单）。

## 动效

- 默认安静。时长与按下缩放在 `zhimaterm_ui::scale`（`DURATION_INSTANT` 120ms /
  `DURATION_FAST` 180ms / `DURATION_BASE` 240ms / `DURATION_SLOW` 360ms；
  `PRESS_SCALE` 0.97 / `PRESS_SCALE_ICON` 0.95）。
- 需要解释变化时只用这些 token，并接入 nsh 的 reduce-motion；终端网格更新、
  密集数据与流式输出不参与装饰动效。
- 新增屏幕在 PR 里写一行动效清单；没有动效的项写“无动效”并说明理由。

当前清单：

| 变化 | 当前处理 |
| --- | --- |
| 按钮 hover / 按下 | 由 nsh-ui Button 自身状态处理；app 不自绘 |
| 菜单 / popover 打开关闭 | 由 nsh 组件自带的弹层动效处理；app 不自绘 |
| 居中式 Dialog 打开关闭 | `ModalAnimation::Fade`；不使用 nsh 默认的自底向上 `Slide` |
| toast | 瞬时；后续从所属边缘滑入 |
| 选中背景移动（侧栏/标签） | 无动效，直接换底色 |
| 终端网格更新、光标闪烁 | 无动效（内容驱动，闪烁由终端状态控制） |
| 减少动态效果 | 由 nsh 组件的 reduce-motion 处理；app 不自造入场动画；终端网格不受影响 |

## 组件评审

### 官方组件优先

- nsh-ui 已有等价组件时，`crates/ui` 只做 token、尺寸、文案和可访问性默认值，不再手写控件外观或状态：
  Button、Input、Checkbox、Toggle、Card、Alert、Kbd、Separator、Empty、DescriptionList、
  ScrollArea、Tooltip、HoverCard。
- nsh-base 继续拥有无自绘等价物或需要调用方掌握状态的语义组件：Select 的打开状态与
  trigger、Menu/ContextMenu、Resizable、TitleBar 与 Terminal。`crates/ui` 对这些组件只保留
  主题样式接线，不复制交互引擎。
- 产品专属组合仍留在 `crates/ui` 或 app：主题色板、设置导航、会话行、WSL 状态与带拖拽
  touch claim 的行。它们组合官方 Button/Toggle/Badge 等基座，不重新实现焦点、Enter/Space、
  按下反馈或无障碍角色。

GPUI 时期的调试组件 gallery 及其顶栏入口已随 ADR-081 移除，仓库
不再保留第二套组件陈列界面。新增或修改 `zhimaterm_ui` 组件时，以 nsh-ui 官方
组件状态为基线，并用 `crates/app/tests/ui_regression.rs` 或 nsh-testing 无头测试
锁定布局、焦点与状态；实机视觉验收仍按 `manual-acceptance.md` 执行。

## 评审清单

- 只用键盘能完成任务；焦点可见，浮层关闭后回归。
- 每个控件有角色与名称；状态不只靠颜色。
- 没有 raw hex/RGB、文字图标、手型按钮光标、孤立间距/圆角值。
- 浅色/深色、更大界面字号、最小窗口下可用。
- 空、加载、错误、取消路径都设计过。
