# ADR-074：界面尺寸束与默认紧凑密度

状态：已接受（2026-12-17）

## 背景

界面尺度在 ADR-072 落地后仍是「散装语义」：`space` / `radius` / `text` 档位
存在，但控件高度靠 `CONTROL_HEIGHT = 26` 一根常量维系数值巧合（按钮自然高
25px、输入框 25px、下拉触发器 26px 靠注释对齐）；按钮变体的彩底文字色由
`readable_on()` 在渲染处现算；`px(档位)` 与 `ui_rems(档位)` 双轨并存
（`panel::menu_item` 用前者、`select` 用后者）；视图层各处 py/px/行高按
「当时的手感」取值，侧栏会话行 44px、连接/WSL 行卡 50px、Card 内边距
16/14，整体密度明显比单行控件松。产品定位是终端工具，「tiny 紧凑」应该是
规范属性而不是逐处调参的结果。

外部依据（调研 2026-12）：

- **NSH Design Guides**（normative，本仓界面规范的源头）：「a control takes
  one `size`, and the size sets its height, horizontal padding, text size,
  icon size, gap and radius together; **never set them one by one**」；密度
  是局部整体切换的档位（compact 只收 padding）；每个变体有 normal / hover /
  active 三态色；数值只是起点、关系才是规范。
- **Zed（gpui 同源）**：`DynamicSpacing::BaseXX` 按密度档手工调优三元组、
  `ButtonSize`（32/28/22/18/16）与 `TextSize`（16/14/12/10）分档、列表行
  Dense 默认贴内容行框、组件自带 preview gallery。作者显式弃用了「密度
  等比乘数（0.75/1.25）」方案。
- **主流设计系统**（Primer / Fluent / Carbon / JetBrains IntUI / Cloudscape
  / Equinor EDS / Identity Forge 等）：控件高度谱系 24/28/32/40 配
  12/14/16px 字；行高成文公式 `minHeight = 字行框 + 2×竖向内边距`；
  「密度是模式，不是缩放因子」——可缩的是间距/高度/行高，不可缩的是字号
  下限、图标、焦点环与命中区（WCAG 2.2 最低 24px）；密度与字号正交。

## 决策

### 1. `ui::size::ControlSize`：单行控件的尺寸束

一档尺寸是编译期常量束，同时给定高度、内边距、行高、字号、图标、部件间距
与圆角；组件与视图消费束而不是各自挑数：

| 档 | 高度 | paddingX/Y | 行高 | 字号 | 图标 | gap | 圆角 | 用途 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `XS` | 20 | 4 / 2 | 14 | META(11) | 10 | 4 | BADGE(3) | 行内动作、行按钮、密集列表内小钮 |
| `SM`（默认） | 24 | 6 / 3 | 16 | BODY(12) | 12 | 4 | CONTROL(4) | 按钮、输入框、下拉触发器、菜单动作 |
| `MD` | 28 | 8 / 5 | 16 | BODY(12) | 14 | 6 | CONTROL(4) | 主表单与大空间里的显眼动作 |

- **束自洽公式**（测试守护）：`height = line_height + 2×pad_y + 2×border`。
  带 1px 边框的控件自然高度即 `height`；需要严格等高的单行控件（输入框、
  下拉触发器）用 `control_height` 显式声明。`CONTROL_HEIGHT` 常量废除，
  等高契约由「同 size 必等高」承担。
- `XS` 的 20px 命中区只允许出现在密集列表行内（行本身 ≥24px 兜底）；
  独立工具条按钮一律 `SM`（WCAG 2.2 最低命中区）。
- `StyledControlSize` 在 `ui::Div` 与 `Stateful<Div>` 上提供
  `control_size`（内边距/行高/字号/圆角）与 `control_height` 两个入口。

### 2. 默认密度 = SM（tiny 是出厂属性，不是可选乘数）

- 不做全局密度乘数：调研三方（NSH/Zed/主流 DS）一致认为密度是「换语义
  映射」，等比缩放会把字号也缩掉（可读性失守）；Radix 的 `scaling` 是唯一
  反例且连字号一起缩。
- 「宽松档」天然存在：调用方把默认 `SM` 换 `MD` 即全局变松，无需新机制。
  **束本身就是密度机制**，本 ADR 只规定出厂默认是紧凑端。
- 字号不进密度：`text` 四档（10/11/12/14）不变，配对写死
  （XS↔META、SM/MD↔BODY）。界面字号设置继续作为无障碍放大通道，与密度
  正交；它同时缩放束的全部几何（`ui_rems` 单点）。

### 3. 行密度表（列表行不是控件，单独一族）

| 行类型 | 公式 | 新值 | 旧值 |
| --- | --- | --- | --- |
| 单行行（探针/SFTP 文件行） | 行框 15 + 2×py2 | ≈19–20px | 不变（已最紧） |
| 侧栏会话行（**保留恒两行语义**） | 2×行框14 + 2×py4 + mb1 | ≈37px | ≈44px |
| 连接/WSL 行卡（双行） | 主行+副行+gap2 + 2×py6 | ≈42px | ≈50/45px |
| Card 模态 chrome | PX 12 / PY 12、header/actions py 8、content gap 8 | 内容区 +8px | 16/14、py 12、gap 10 |

侧栏「恒两行」是产品语义（列表行高节奏稳定），收紧的是行框（15→14，
标题行距 1.17×）与内边距，不改行为。

### 4. 彩底文字 token 化（变体三态语义）

`UiTokens` 新增 `fg_on_accent / fg_on_success / fg_on_warn / fg_on_danger`
（值 = `readable_on(对应彩底)`，由推导算法与手调基准各自产生，
`default_ui_fg_on_matches_readable_on` 测试锁死）。业务代码不再调用
`readable_on()` 现算彩底文字色；「同一底色语义在所有页面同色」成为
token 层的可审计事实。`danger_text`（面板底上的红字）语义不变。

### 5. 双轨清理与档位纪律收编

- `px(space::*)` / `px(radius::*)`（`panel::menu_item` / `row_action` /
  `segmented` / `key_badge` / `menu` / `toast` / `card` / `dialog` 等基座）
  统一改为 `ui_rems(档位)`：界面字号非默认值时几何与文字同步缩放。
- `theme_picker` 的主题入口 `.h(px(ACTION_ENTRY_HEIGHT))` 修复为
  `ui_rems(...)`——根字号 ≠12 时与侧栏会话入口失配的隐性 bug。
- `forward` 系 `ui_rems(10.)` 归位 `text::CAPTION`。
- `menu::ITEM_HEIGHT` 估算值 27→23（与条目实际高度一致）。
- 顶栏（34px、caption 按钮）、终端网格、hairline、status_chip 的 5/1
  内边距等物理/平台例外**维持不变**，登记在 `ui-guidelines` 例外清单。

## 后果

- 默认观感：单行控件 26→24px、侧栏行 44→37px、行卡 50→42px、模态内容区
  +8px 高度；文字字号不变，可读性无损失。
- `select.rs` 的「下拉与输入框等高」渲染测试继续通过（量的是布局结果），
  是束落地正确性的行为级验证。
- 按钮骨架的 `control_size(SM)` 让主/次/危险按钮、输入框、下拉触发器共享
  同一束：未来调密度只改 `size.rs` 三档常量（+ 束自洽测试同步），视图层
  无需跟改。
- 视图层仍有存量裸 px（`wsl_page`/`form`/`terminal_view` 等）——ADR-072
  的机械迁移欠账按屏继续，不属于本 ADR；本次只收编了行卡家族、Card
  chrome、侧栏、设置 pane、提示块等「最松」的位置。

## 验证

- `zhimaterm-ui::size` 束自洽测试（公式/档位引用/递增/基准几何）；
- `zhimaterm-base::theme` 的 `default_ui_fg_on_matches_readable_on` 与
  `accent_filled_controls_keep_text_contrast_across_themes`（token 直接
  对承载底断言 4.5:1，每套主题）；
- `select::tests::select_and_single_line_input_render_equal_heights`
  （等高契约的行为级验证，随 CONTROL_HEIGHT→SM 迁移继续有效）；
- `cargo fmt`、`cargo clippy --workspace --all-targets`、
  `cargo test --workspace` 全绿；
- debug 构建实机：gallery 浅深两主题对照，主窗 / 连接页 / 设置页 /
  WSL 页 / SFTP 目视验收，640×320 最小窗口下设置页可用。

## 修订（2026-12-31，ADR-081）：尺寸束迁到 nsh token

XS 20 / SM 24 / MD 28、字号与密度正交、组件的 padding 归组件等语义不变。
gpui `ControlSize` 类型及其像素实现退役，`crates/ui` 把同一尺寸束映射为
nsh-ui 的 `control-height`、`text-control`、spacing/radius 等 token；页面
继续只选语义档位。终端网格文字仍用显式 px，不参与界面缩放。

## 修订（2027-01-02）：会话行改为单行中间省略

侧栏会话行仍保持固定约 44px 的行高节奏（42px 行面 + 2px 间距），但标题从
旧「恒两行」改为单行：超长时保留首尾、从中间省略，悬停 tooltip 仍给完整
标题。行密度档位与行卡几何不变，上文「保留恒两行语义」由本修订取代。
