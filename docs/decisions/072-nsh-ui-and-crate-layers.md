# 072：UI 迁移到 nsh（纯 Rust）与 crate 分层调整

状态：已接受（2026-12-08）

## 背景

项目原 UI 基于 `gpui-pre`：`base` 持有主题/通用组件，`local`/`recording`/
`connections` 各自带视图，`app` 只做外壳。UI 框架类型随之散落在领域 crate，
组件测试依赖 GPUI 的实体系统。

本次要求把 UI 改为 [Native Shell（nsh）](https://nsh.dev) 的纯 Rust 路径：
应用用 Rust 组件与信号描述界面，不引入 TSX/QuickJS；界面由 nsh 在各平台用
系统原生视图渲染。nsh 的架构分三层（`nsh-core` 原语、`nsh-base` 无样式
基础组件、应用自己的组件库），这正好要求我们重新划一次 crate 边界。

## 决策

### 1. UI 框架只出现在两个 crate

```
app -> ui -> nsh-core / nsh-base / base
app -> base / terminal / local / recording / session / connections
```

- 新增 `crates/ui`（`zhimaterm-ui`）：应用设计系统与通用组件（主题 token、
  按钮、卡片、表单行、弹层外壳）。它只依赖 `zhimaterm-base` 与 nsh，
  不认识任何业务类型。
- `crates/app`（`zhimaterm-app`）：外壳、终端、侧栏、设置、连接与所有业务
  视图；nsh 的组件、信号与平台入口只在这里出现。
- `base` / `terminal` / `local` / `recording` / `session` / `connections`
  不依赖 nsh，也不再提供 UI 视图。原先住在 `local::probe_panel`、
  `recording::HistoryModal`、`connections::connect::view` 与
  `forward_form` 的界面搬进 `app`；`base::ui`、`base::theme` 的进程状态与
  `base::font` 的字体解析退出基础层。

依赖方向仍由 Cargo 依赖图强制；这是 ADR-007 的第十四次修订。

### 2. 终端：worker 仍是唯一状态所有者

nsh 自带 `Terminal` 组件（原生文本绘制、选择、输入法与按键编码），但它的
默认 emulator 会另建一份 VT 状态。为保证「终端状态只在 worker 内产生」的
ADR-003 约束，UI 采用 nsh 的 `TerminalEmulator` 接缝：

- worker 继续解析字节、维护网格/回滚/选区/搜索/查询应答，按帧发送只读
  `TerminalSnapshot`；
- `crates/app/src/terminal.rs` 实现 `SnapshotEmulator`：把快照逐行转换成
  nsh 的样式行，供 nsh 的虚拟列表绘制；
- nsh 编码出的按键字节经新增的 `Session::write` 原样写回 PTY。worker 的
  终端模型仍解析同一份输出，因此标题、工作目录、回滚记录与搜索高亮不受
  影响；
- 鼠标按下/拖动/松开与滚轮经 `Session::mouse` 回到 worker，选区、程序鼠标
  上报与备用屏滚轮仍由 worker 的 `dispatch_mouse` 裁决；
- 搜索、主题、选区高亮与输入模式（bracketed paste、DECCKM）随快照同步。

已知缺口：nsh 0.8 的 Terminal 自行完成按键编码，worker 的 Kitty CSI u、
Option-as-Alt 与焦点上报编码暂未接管；这不改变 worker 对终端网格、选区与
重连状态的所有权，但输入语义需后续在适配层补回（见 `docs/context/todo.md`）。

这样既复用了 nsh 的视图、输入法与可访问性，又没有把 VT 状态复制到 UI 线程。

### 3. 主题与布局

- 内置主题仍是 `base::theme` 的纯数据；`zhimaterm-ui::theme` 是进程内当前
  主题的唯一写入方，并把 `UiTokens` 映射为 nsh 的 shadcn token（终端默认
  前景/背景、字体、面板色）。
- 顶栏用 nsh 的 `TitleBarStyle::Hidden` 自绘：窗口拖拽、原生窗口按钮占位
  （`title_bar()`）与控件区由平台提供；`app` 不再直接调用 AppKit。
- 侧栏宽度、标签内分屏使用 nsh 的 `h_resizable` / `v_resizable`，拖动与
  尺寸状态归框架；持久化仍只记本地格的拓扑（ADR-037）。

### 4. 依赖与构建

- nsh 依赖固定为 `0.8.1`；平台后端按目标平台选择
  `nsh-platform-{macos,linux,windows}`，只开 `term`/`svg` 所需 feature。
- 运行时入口是 `platform::run_app(Root::of::<App>())`；同时提供根目录
  `nsh.json`，供 `nsh run`/`nsh package` 使用。
- UI 侧异步仍用 nsh 的 `spawn`/`set_timeout`；会话 worker 仍是独立线程，
  事件泵在引擎线程把快照写进信号。

## 修订记录

- 2026-12-09（第二次）：nsh 基线从 0.8.1 升到 0.9.0（§4「依赖与构建」的版本随动）。
  迁移点：剪贴板 API 更名（`set_clipboard` → `set_clipboard_text`）；nsh 无头测试
  起拒绝穿透交互遮罩的按压（ERR_NSH_TEST_COVERED），app 冒烟改为先收主题下拉再按
  「设置」。0.9 新增的 OpenType 特性设置解除了「后果」中特性串无法送入渲染的限制，
  接线属后续批次。
- 2026-12-10（核实更正）：上一条「解除了限制」只对普通文本元素成立——nsh-core
  0.9 暴露 `FontFeatureSettings` 与 `.font_feature_settings()`，但 nsh-base 的
  `Terminal` 组件 props（0.9.0 `term/mod.rs`）只有 font_family/font_size/
  line_height，没有特性字段，**终端网格文本仍接不进特性串**。ADR-059 的目标是
  终端编码连字，接线继续后置，等上游 `Terminal` 暴露特性入口；普通文本（界面
  字体）不在 ADR-059 语义内，不接。
- 2026-12-09：本 ADR 记录的「已知缺口」中，终端输入编码、字体/Shell/编辑
  器下拉、WSL 恢复、SFTP 重命名/覆盖/目录传输、运行中转发、块元素几何、
  链接、光标、回看标记与 Kitty 图像近似层已由 ADR-073 补齐；界面字体与
  界面字号（只缩放文字）已生效，OpenType 特性、块光标文字反相与严格图像
  层序等仍受 nsh 0.8 能力限制，以 ADR-073 为准。

## 后果

- 领域 crate 的测试不再需要 GPUI 的 `test-support`，UI 测试集中在
  `zhimaterm-ui` 与 `zhimaterm-app`。
- 终端使用 nsh 的文本渲染：Kitty 图像层、块元素几何绘制等依赖自定义
  canvas 的能力暂未迁移；它们保留在 worker 快照里，后续可用原生组件或
  canvas 接回。
- 设置中的 OpenType 字体特性（ADR-059）保存在配置里，但 nsh 0.8 的文本
  样式不暴露特性串，暂未送入渲染；字号/家族已生效。
- 表单、连接、设置等视图从领域 crate 搬入 `app`，领域 crate 的公开面只保留
  数据与决策；这会让 `app` 变大，但框架依赖不再扩散。
- 跨平台仍需在 Windows/Linux 各跑一次 `cargo check --all-targets`；本 ADR
  的实机验证记录见平台验证文档。

## 备选方案

- **继续用 GPUI**：与「纯 Rust nsh UI」目标冲突，且保留框架类型散落。
- **nsh TSX 路径**：界面可用 TypeScript 热更新，但要求引入 QuickJS，与
  「纯 Rust」目标冲突。
- **让 nsh Terminal 使用自带 emulator、UI 只转发字节**：实现更短，但会把
  VT 状态复制到 UI 线程，违反 ADR-003，并失去 worker 的回滚/搜索/查询
  应答，故拒绝。
