# ADR-081：以 nsh 0.12 重写界面层并移除 GPUI

状态：已接受（2026-12-31）

## 背景

当前界面层建在官方 gpui 0.3.0 上：`crates/ui` 自行实现输入、下拉、浮层、
对话框等通用组件，`crates/app` 用立即模式 canvas 绘制终端网格。该实现已经
积累了大量产品行为，但 UI 框架选择与 NSH 的设计/编码指南不一致，且终端
网格、文本输入与通用控件长期存在两套自维护实现。

仓库所有者决定重新采用 NSH：以当前不含 SSH/SFTP 的 `main` 为基线，使用
nsh 0.12.0 的原生桌面后端、`nsh/base` 的行为组件与 `nsh-ui` 0.3.0 的样式
组件，彻底移除 gpui 与 `gpui_platform`。接受随之而来的平台下限：
macOS 14+、Windows 10 1809+、Linux GTK 4.14+。

旧的 `nsh` 分支使用的是 nsh 0.9.0，并且包含已随 ADR-079 删除的 SSH/SFTP
界面；它只作为终端快照适配、输入接管和 headless 测试的实现参考，不整分支
合并，也不回退到 0.9 的 API 口径。

## 决策

### 1. 版本与平台基线

- UI 框架固定为 `nsh-core = 0.12.0`、`nsh-base = 0.12.0` 与对应平台的
  `nsh-platform-{macos,linux,windows} = 0.12.0`；样式组件固定为官方 tag
  `nsh-ui v0.3.0`（crates.io 发布后再切回 registry 精确版本）。仓库继续
  使用精确 pin，升级时整组一起升。
- 桌面应用使用 NSH 原生平台后端，不以 `nsh-platform-gpui` 保留 GPUI 作为
  第二套 UI 框架。
- 支持平台下限成为产品口径：
  - macOS 14+（当前 `packaging/Info.plist` 的 10.13 必须随实施修改）；
  - Windows 10 1809+；
  - Linux GTK 4.14+。
- 允许仅实现 macOS、Linux、Windows 三个桌面目标；NSH 的其他移动/Web/TUI
  目标不属于本产品范围。

### 2. 分层与依赖边界

依赖方向变为：

```text
app -> ui -> nsh-core / nsh-base / nsh-ui / base
app -> terminal / local / session / base
session -> terminal / local / base
local -> base
terminal -> base
base: 叶子，零 UI 框架依赖
```

- UI 框架类型只允许出现在 `zhimaterm-ui` 与 `zhimaterm-app`。
- `base`、`terminal`、`local`、`session` 不依赖 nsh，也不保存 nsh 的信号、
  元素、组件或窗口类型。
- `crates/ui` 继续作为产品设计系统：主题 token 桥、字号与尺寸档位、字体、
  SVG 图标、快捷键，以及本产品使用的 nsh-ui/`nsh-base` 包装组件。
- 业务视图只组合 `zhimaterm-ui` 的控件、nsh-core 的布局原语和本域纯逻辑；
  通用控件不回到 app 手搭。App 可以使用 nsh-core 的根组件、信号、元素、
  窗口与菜单 API。

### 3. UI 表现基线

- `nsh/base` 拥有按钮、复选框、下拉、菜单、对话框、浮层、列表等可复用
  行为、焦点与无障碍结构；`nsh-ui` 拥有默认视觉、变体和设计 token。
- `crates/ui` 负责把现有 `UiTokens` 与 ADR-074 的紧凑尺寸语义映射为
  nsh-ui 运行时 token。主题仍以 `zhimaterm-base::theme` 为唯一数据源，
  nsh 侧只是投影，不建立第二份主题状态。
- ADR-072 的语义要求继续有效：键盘焦点、可见焦点环、动作名称、SVG 图标、
  链接专用手型光标、菜单/keymap 同源、减少动态效果。仅属于 gpui 的实现
  API（`clickable`、gpui keymap、gpui Global、gpui canvas 等）退役。
- ADR-074 的尺寸束语义继续有效：XS 20 / SM 24 / MD 28 与紧凑密度不因换
  框架改变。映射到 nsh-ui token 后，同排单行控件仍必须同档等高。

### 4. 终端所有权与渲染接缝

- worker 继续唯一拥有 VT 状态、scrollback、选区、搜索、命令标记、输入模式和
  最终 PTY 字节。UI 只消费不可变的 `TerminalSnapshot`。
- nsh Terminal 用于绘制屏幕行、字体整形、键盘焦点与输入法组合；应用注册
  自定义 `TerminalEmulator`，按需把快照可见行转换为 nsh 的文本 run。
- 终端交互增加应用侧透明交互层：指针、滚轮、焦点、粘贴及需要 worker 编码
  的按键由 app 转成现有语义命令，不为 nsh 再建立一套终端行为。nsh Terminal
  自带的鼠标选区/滚动不得绕过 worker。
- nsh 已正确编码的纯文本与 IME 提交文本可以经 nsh 的 `Data` 事件原样写入
  会话；其余按键必须由 app 接管并交 worker 编码。旁路表必须以
  `docs/context/key-encoding.md` 为口径，用一致性测试证明不漏字节、不双发。
- 块元素几何、搜索高亮、链接下划线、光标、回看标记与 kitty 图像继续由 app
  基于快照绘制为 nsh 叠加层；留白延伸当前 implementation-deferred（见实施
  修订）。如果 nsh Terminal 0.12 无法达到现有可观察行为或性能门槛，退路是
  app 内基于 nsh Canvas 的终端渲染器，不退回到 gpui。
- 终端 resize 必须同时包含行列与格像素尺寸；nsh 的 cols/rows 事件只作为
  其中一半输入，由 app 与字体度量合成后经现有 worker 去重/下发路径处理。

### 5. 窗口、菜单与状态所有权

- 主窗口、隐藏标题栏、原生窗口控件让位、拖动、应用菜单与 keymap 使用 nsh
  桌面 API；标题栏内容、图标与入口仍由本应用拥有。
- 窗口几何的唯一所有者改为 NSH 平台。应用不再同时写 `workspace.json` 的
  窗口矩形；旧字段按兼容策略读取/忽略后退役。标签与分屏布局仍归应用。
- 模态、菜单、下拉、toast、tooltip 的打开状态和焦点归对应 nsh 组件；应用
  只保留业务视图状态（设置页、WSL 子页、确认对象等），不再维护 gpui 风格的
  窗口级浮层栈。
- 会话事件泵由根状态拥有；帧到达后合并成一次 UI 更新，禁止为每帧建立无界
  队列或逐帧创建组件。

### 6. 测试与移除验收

- UI 测试改用 `nsh-testing`/`nsh-engine` headless，不再保留 `#[gpui::test]`。
- 保留纯逻辑单测，并把现有 BDD 场景映射到新 test id；新增本批 BDD
  `docs/context/bdd-nsh-ui.md` 作为迁移门禁。
- 完成条件包括：workspace 不再含 `gpui`、`gpui_platform` 依赖；代码、
  Cargo manifest、CI/Taskfile 与文档中不再有 active 的 gpui 路径；三平台
  `cargo check --all-targets`、`cargo fmt`、`cargo clippy --workspace
  --all-targets`、`cargo test --workspace` 全绿；人工交互验收通过。

## 被取代或修订的决策

- ADR-001 的 worker/session 所有权不变；标题中的 GPUI 运行时边界改读作
  “UI 框架无关的会话运行时边界”。
- ADR-003 的 worker/VT/快照边界不变；GPUI 视图与 UI 侧字节编码的描述由本
  ADR 的 nsh/交互层接续。
- ADR-007 的 crate 分层原则不变；依赖图中的 `gpui` 改为 nsh 三件套。
- ADR-008 的 gpui 立即模式网格绘制退役；块元素几何、命中测试与快照口径
  继任到 app 的 nsh 叠加层/终端渲染接缝。
- ADR-057 的自绘标题栏行为不变；底层由 nsh TitleBar/窗口控件接续。
- ADR-022 的配色数据、内嵌主题与点击即生效不变；主题选择器的锚定下拉/
  当前项居中/右侧圆点/专用键盘导航由 2027-01-01 实施修订改为固定主题面板。
- ADR-027 的旧 `ThemePicker` 实体与 bounds 槽归属退役；入口仍在外壳顶栏，
  面板状态改归 `Modal::Theme`。
- ADR-062 的字体/Shell/编辑器/镜像下拉滚动条不变；主题专用 anchored popover、
  居中与常驻滚动条规则退役。
- ADR-072 的语义控件与设计规则不变；`clickable`、gpui Global/keymap/canvas
  等实现层描述退役。
- ADR-074 的紧凑尺寸束不变；`ControlSize` 改为 nsh-ui token 的映射来源。

## 备选方案

- **nsh-platform-gpui 或保留 GPUI 终端渲染器**：看似降低迁移量，但会保留
  两套 UI 框架、事件循环与依赖栈，违背“彻底移除 GPUI”，拒绝。
- **继续只借 NSH 设计指南、不改框架**：无法获得 `nsh/base` 的组件行为与
  跨平台原生渲染，也继续维护 gpui 专用输入/浮层，拒绝。
- **直接合并或 cherry-pick 旧 nsh 分支**：旧分支为 0.9、含 SSH/SFTP，且缺少
  ADR-078/079/080 后的行为，拒绝。
- **fork/fork nsh-base Terminal 来一次解决全部渲染差异**：如果 0.12 的接缝
  无法满足验收，可把它作为最后手段；优先在 app 用 nsh Canvas 自绘，避免
  把上游内部复制进仓。是否 fork 需新 ADR。

## 后果

- 上线平台范围收紧到 nsh 原生后端支持的系统；安装包元数据、平台验证记录和
  用户文档必须同步。
- 通用控件与文本输入面积大幅缩小；UI 层从“自实现控件”转为“设计 token
  映射 + 薄包装 + 终端专用叠加层”。
- 终端仍有 nsh Terminal 自带 API 与 worker 自有语义之间的适配成本；本 ADR
  把该成本集中在 app 的终端适配模块，不允许扩散到领域 crate。
- `nsh-ui` 仍是 pre-alpha；采用精确 pin 与 `crates/ui` 包装隔离升级面。

## 验证

- 技术设计：`docs/context/nsh-ui-rewrite-design.md`。
- 行为验收：`docs/context/bdd-nsh-ui.md`。
- 最终门禁：`cargo fmt`、`cargo clippy --workspace --all-targets`、
  `cargo test --workspace`；三平台 `cargo check --all-targets` 与人工验收。

## 实施修订（2027-01-01）：纯 nsh Terminal 渲染边界

本轮接受“终端 + nsh Terminal 原样渲染”，边界如下：

- 终端文本仍由 nsh Terminal 原样渲染；app 只保留快照、块元素几何/图像/搜索/
  链接/光标等必要叠加。
- `minimum_contrast`、`padding_color`（`background` / `extend` /
  `extend-always`）及 Powerline/prompt 留白延伸不作为当前实现能力；旧配置字段
  按未知字段忽略。需要未来 nsh 公开接缝或新 ADR/Canvas 渲染决策，不得宣称
  已支持。
- SGR 下划线双线/波浪/点线/虚线及下划线颜色、块光标文字反相受 nsh 0.12 公开
  API 限制：`TerminalStyle` 只有单个 `underline` bool，无法表达变体或下划线
  颜色，也没有块光标文字反相接缝；snapshot 仍保留这些数据，当前绘制降级为
  单下划线/普通块光标。补齐差异需要 nsh 提供样式接缝，或另立 Canvas 渲染决策。
- Linux 主选区/中键粘贴、系统级原生通知仍是平台待验项，不计入本轮已验收
  能力；三平台构建、`task install` 与人工交互验收继续按本文验证节保持未完成。

## 实施修订（2027-01-01）：主题面板、模态动效与受控菜单镜像

- 居中式桌面 Dialog 显式使用 `ModalAnimation::Fade`；nsh 默认的 `Slide` 属于
  自底向上弹层语感，不用于桌面模态。
- 顶栏主题色板打开 `Modal::Theme` 的右上角固定主题面板；旧 `ThemePicker`
  锚定下拉与 ADR-062 主题滚动条/居中规则退役。主题行内容左对齐，点击即切换
  并保持面板打开。
- “菜单打开状态归 nsh 组件”的原则不变；应用可为顶层 Esc/模态抑制保留一个
  受控 open 镜像（如 `wsl_menu_open`），但弹层交互、焦点与键盘仍由 nsh 组件
  拥有，镜像不形成第二套菜单状态机。
- WSL 管理的行/标题菜单/底栏与分发版设置控件摆放以 ADR-056 的 2027-01-01
  修订为准。

## 实施修订（2027-01-02，[ADR-082](082-nsh-package-desktop-distribution.md)）：打包改由 nsh package 接管

- Taskfile 不再 `cargo build` 后手工组装安装包:`task package` 改为
  `nsh package`,产物落在 `.nsh/out`;`nsh.json` 成为唯一打包清单。
- macOS 14.0 下限改由 `nsh.json` 的 `macos.infoPlist.LSMinimumSystemVersion`
  声明,nsh 生成 Info.plist;`packaging/Info.plist` 退役。
