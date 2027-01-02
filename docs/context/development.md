# 开发指南

构建、运行、测试与代码结构（自 README 移入）。README 只保留产品功能介绍；
功能行为细节见 [features.md](features.md)，模块边界的决策依据见
[ADR-007](../decisions/007-module-boundaries.md)。

> 架构说明：当前桌面 UI 为 nsh 0.12 + nsh-ui 0.3
> （[ADR-081](../decisions/081-nsh-ui-rewrite.md)）。`app`/`ui` 依赖 nsh，
> 领域 crate 保持零 UI 框架依赖；依赖方向由 Cargo 依赖图与
> `crates/app/tests/nsh_boundary.rs` 的 cargo metadata 静态门禁共同约束。实施接缝见
> [nsh 界面层技术设计](nsh-ui-rewrite-design.md)，验收见
> [BDD](bdd-nsh-ui.md)；仓库不保留第二套 UI 框架。

## 构建与运行

- 开发运行：`cargo run --bin zhimaterm`——启动可交互的本地终端（左侧栏多会话，支持的全部交互见功能行为说明）。
- 安装到当前用户：`task install`（`nsh package` 按当前平台打包到 `.nsh/out`，再按平台安装：Linux 装进 `~/.local`、macOS 复制 `.app` 到 `~/Applications` 并重签、Windows 安装产物目录并注册开始菜单）；单独打包用 `task package`，卸载 `task uninstall`。
- 打包依赖：nsh 0.12 CLI（`nsh package` 负责 cargo 构建与各平台产物；Taskfile 不再直接执行 `cargo build --release`）。
- 构建依赖：ghostty 终端后端（[ADR-051](../decisions/051-ghostty-vt-backend.md)）经仓内
  `ffi/ghostty-vt-sys`（workspace 成员）用 Zig 编译 vendored 的 libghostty-vt，需要 Zig 0.17.x
  （PATH 或 `ZIG` 环境变量，自行安装）；首次构建联网下载 `GHOSTTY.lock` 固定的源码包
  （sha256 校验），离线构建设 `GHOSTTY_SOURCE_DIR` 指向本地 Ghostty 源码树。FFI 绑定
  预生成提交，构建只需要 Zig；再生成与更新 pin 见
  [runbooks/ghostty-bindings](../runbooks/ghostty-bindings.md)。运行时验证：
  macOS 实测（ADR-051 时代）+ Windows 实机（2026-11-21，探针三内核对照 +
  日常使用，见 platform-verification）；Linux 待验证（ADR-060 步骤 2）。
- 桌面平台基线：macOS 14+、Windows 10 1809+、Linux GTK 4.14+（ADR-081）；
  Linux 构建机需安装 GTK/Pango 开发包。三平台安装与人工验收状态见
  [platform-verification](platform-verification.md)。

## 依赖选择与构建约束

manifest 保持纯声明，不写选型说明；新增或更换依赖时同步本节。依赖方向本身
由 Cargo 依赖图强制（见“模块划分”、ADR-007 与 ADR-081）。

### 版本与工具链

- 全仓 `rust-version = "1.98"` 是编译期下限。
- 开发工具链由 `rust-toolchain.toml` 指定 `stable` 通道，默认随 `rustup update`
  跟进；`rust-version` 仍是“最低能用什么构建”。换 stable 大版本时先在本机验证
  `cargo test --workspace` 全绿。
- UI 框架按一组精确 pin：`nsh-core =0.12.0`、`nsh-base =0.12.0`、三平台
  `nsh-platform-{macos,windows,linux} =0.12.0`；dev 依赖
  `nsh-testing`/`nsh-engine =0.12.0`。`nsh-ui` 固定官方 `v0.3.0` tag
  （registry 发布后切回精确版本）。整组一起升级，`nsh_boundary` 测试校验
  版本集合与领域 crate 边界。
- 其余需要可复现的 crate 用精确 pin：`serde =1.0.229`、`serde_json =1.0.151`、
  `windows-sys =0.61.2`、`windows-registry =0.6.1`。
- debug 构建不覆盖依赖的优化级别：全部依赖使用 Cargo 默认 `opt-level = 0`，
  保留可诊断性与较短的增量编译；若 cat 满屏场景的卡顿复现，先按
  [ADR-008](../decisions/008-terminal-grid-immediate-rendering.md) 的排障方法
  重新测量，再决定是否只对具体依赖调档。

### 各 crate 的依赖归属与理由

- `zhimaterm-base`
  - `anyhow`：配置路径的错误链；`chrono`/`log`：diagnostics 的运行日志与
    panic 报告（ADR-068）；`serde`/`serde_json`：配置解析与序列化。
  - 零 UI 框架、零异步运行时、零系统调用依赖；字体值对象、格式化与输入语义
    也保持纯数据。
- `zhimaterm-ui`
  - `zhimaterm-base`：主题纯数据、字体默认值与共享语义类型。
  - `nsh-core`/`nsh-base`/`nsh-ui`：设计 token 映射、nsh 语义控件与产品包装
    组件。nsh 只允许出现在本 crate 与 app（ADR-007/081）。
  - `fontdb`：枚举系统字体家族，等宽判定仍由 nsh 文本度量复核；`log`：组件
    告警；`unicode-segmentation`：文本边界工具。
- `zhimaterm-terminal`
  - `zhimaterm-base`：输入语义的纯数据类型。
  - `alacritty_terminal`：VT 状态与序列解析（ADR-001），默认后端。
  - `ghostty-vt-sys`：vendored libghostty-vt 的仓内薄绑定（ADR-051），簇宽度
    口径的后端（ADR-060）。构建需要 Zig 0.17.x（PATH 或 `ZIG`），首次联网下载
    `GHOSTTY.lock` 固定的源码包（sha256 校验），离线构建用 `GHOSTTY_SOURCE_DIR`；
    绑定预生成提交，日常构建不需要 bindgen/libclang。
  - `regex`：搜索；`serde`/`serde_json`：转录格式；`smol`：回放与异步等待；
    `log`：libghostty-vt 核心日志转发（ADR-068）；`image`（仅 `png`）：kitty
    图像 PNG 解码钩子（ADR-065）。
- `zhimaterm-local`
  - `zhimaterm-base`：基础纯数据类型；`anyhow`：错误链；`smol`：探针的事件通道。
  - Unix `libc`：PTY 与 cwd 采集。
  - Windows `windows-registry`：WSL 分发版枚举（ADR-021）；`windows-sys` 的
    Console/ToolHelp/PEB 等 feature：ConPTY 调用、进程探针，同时服务
    `pty_probe` 探针二进制（`src/bin/`）。
- `zhimaterm-session`
  - `zhimaterm-base`/`zhimaterm-terminal`/`zhimaterm-local`：配置路径、终端模型与本地传输。
  - `smol`：worker/UI 的通道与等待；`anyhow`：错误链；`chrono`/`serde`/
    `serde_json`：回滚格式；`log`：会话生命周期与 worker panic 的进程日志（ADR-068）；
    `base64`/`hex`/`sha2`/`getrandom`：Agent 会话记录的 token 与 MAC（ADR-069）；
    `fs2`：hook 状态文件锁。
  - Windows dev `windows-sys`：性能验收数子进程与句柄。
- app（`zhimaterm-app`）
  - 内部 crate：`zhimaterm-base`/`terminal`/`local`/`session`/`ui`（外壳与视图）。
  - `nsh-core`/`nsh-base`：根组件、应用菜单、keymap、终端与视图；nsh-ui 组件
    经 `zhimaterm-ui` 包装；三平台各自接入
    `nsh-platform-macos`/`windows`/`linux` 原生后端。
    `serde`/`serde_json`：设置与工作区；`anyhow`：
    错误链；`log`：启动/退出与视图错误的进程日志（ADR-068）；
    `chrono`/`regex`/`unicode-segmentation`/`unicode-width`：视图层
    的时间、搜索与文本边界；`image`/`smallvec`：kitty 图像纹理与网格渲染
    （ADR-065）。
  - macOS `objc2` 三件套：AppKit 窗口集成依赖；窗口几何仍以 nsh 平台为唯一
    所有者。WSL 安装位置的目录选择由 nsh 原生文件选择器承接（ADR-056）。
  - dev `nsh-engine`/`nsh-testing`：无窗口的 headless 布局、焦点与交互测试。
- `ffi/ghostty-vt-sys`
  - `links = "ghostty-vt"`：全仓唯一拥有 libghostty-vt 的构建与链接（ADR-051）。
  - build-dependencies `flate2`/`sha2`/`tar`：解包与校验 pin 源码包。
  - `ureq` 3 走系统 TLS 栈（macOS/Windows `NativeTls`，其余 `rustls` +
    `platform-verifier`）：不给构建机引入 OpenSSL 依赖，根证书用平台系统根。
  - `bindgen`/`heck` 是 `bindgen-tool` feature 的可选依赖：只在更新 pin 或
    头文件口径时手动跑 `gen-bindings`，见
    [runbooks/ghostty-bindings](../runbooks/ghostty-bindings.md)。

## 测试与验证

- **收尾检查（改了代码就跑）**：`cargo fmt` → `cargo clippy --workspace --all-targets` →
  `cargo test --workspace`，三项全绿才算改完。clippy 对本仓代码要求 0 warning；`--all-targets` 不能省，
  否则 `#[cfg(test)]` 里的代码不参与编译与 lint。改了 `#[cfg]` 分支的代码，还需在对应
  平台上过一遍 `cargo check --all-targets`。
- 测试分层：小型单元测试随模块内联（`#[cfg(test)] mod tests`，不需要外部环境，根目录用 `cargo test --workspace` 直接跑）；
  **依赖真实 PTY/WSL 的重量级用例集中在 [`crates/session/src/tests/`](../../crates/session/src/tests/)**，全部 `#[ignore]` 门控。
  - WSL 会话端到端：`ZHIMATERM_WSL_DISTRO=<分发版名> cargo test -p zhimaterm-session --lib wsl_session -- --ignored`（Windows cmd 用 `set ZHIMATERM_WSL_DISTRO=...` 前缀；验证进入指定分发版、落在 Linux home、退出即收，ADR-021）。
  - 性能验收：见 [runbooks/perf-acceptance](../runbooks/perf-acceptance.md)（必须 `--release`）。
- UI 集成测试：`crates/app/tests/` 使用 `nsh-engine`/`nsh-testing` 的无窗口驱动，
  覆盖根组件挂载与主题切换（`app.rs`）、ADR-081 静态边界（`nsh_boundary.rs`）、
  分屏焦点（`pane_focus.rs`）、运行面板（`run_panel.rs`）、侧栏过滤/菜单/拖拽
  （`sidebar_parity.rs`）与模态/下拉布局（`ui_regression.rs`）。单文件用
  `cargo test -p zhimaterm-app --test <name>`，全套用
  `cargo test -p zhimaterm-app`。
- 录制流回归：`crates/terminal/src/replay.rs` 按真实读取节奏回放字节流，检查我们自己那层的不变量（快照的段宽自洽、连续快照一致、回看不越界、选区可复制）。默认跑文件内的确定性语料；外部录制（例如 `alacritty_terminal` 自带的 `tests/ref/*/alacritty.recording`）用：

  ```
  ZHIMATERM_RECORDING_DIR=<目录> cargo test -p zhimaterm-terminal --lib replays_external_recordings -- --ignored --nocapture
  ```

  实测：45 段真实录制（956 KB）全部通过，用时约 168 ms。

## 模块划分

见 ADR-007（ADR-081 修订）：强制的分层边界落在 workspace crate，app crate
只装外壳与视图；根 Cargo.toml 是纯 workspace（无根级 src/）。依赖只允许
自上而下，跨 crate 的反向引用由 Cargo 依赖图直接拒绝。

### crate 总览

```
crates/base         zhimaterm-base         基础层（纯数据与语义，零 UI 框架依赖）
crates/ui           zhimaterm-ui           设计系统与 nsh 组件包装（nsh 只在此 crate 与 app）
crates/terminal     zhimaterm-terminal     终端模型（零 UI 框架依赖）
crates/local        zhimaterm-local        本地终端域（PTY/Shell/WSL/探针）
crates/session      zhimaterm-session      会话域：内核、本地传输、Agent 恢复、重量级测试
crates/app          zhimaterm-app          外壳与视图（唯一产品 bin，bin 名 zhimaterm；
                                           crates/local 另有 zhimaterm-pty-probe 开发探针）
```

依赖边：`app → ui → nsh-core / nsh-base / nsh-ui + base`；
`app → session / terminal / local / base`；`session → terminal / local / base`；
`terminal → base`；`local → base`。nsh 类型只出现在 `ui` 与 `app`，领域 crate
零 UI 框架依赖；平台后端只由 app 接入。

### 基础层（`crates/base/src/`）

```
config_paths.rs            应用配置目录（设置、工作区与回滚记录的落点）
cwd_uri.rs                 OSC 7 / 核心 PWD 的当前目录 URI 解析（ADR-070/078）：file URI
                           与绝对路径 → 绝对目录，Windows 盘符 / UNC 折算；alacritty
                           扫描器与 ghostty 核心回调两处共用
diagnostics/                进程诊断（ADR-068，架构口径 ADR-075）：全进程唯一的日志管线
  mod.rs                    对外入口：init / init_at / set_target_level 与诊断目录句柄
  filter.rs                 级别 × 通道的过滤：ZHIMATERM_LOG 指令、按 target 前缀匹配、运行时覆盖
  logger.rs                 落盘与行格式：逐条 flush、大小上限、线程列与 span 链
  span.rs                   线程本地 span 栈，及 crate 根的 span! / event! 宏
  panic.rs                  panic hook 与报告：span 快照、backtrace、日志尾部
  files.rs                  诊断文件的命名与保留
font.rs                    跨层共享的字体值：默认字号、UI 字体、终端等宽候选与行高；
                           解析、测量和渲染归 UI 层
format.rs                  字节数与速率展示的纯函数
input.rs                   终端输入语义的纯数据类型（KeyInput、鼠标手势、滚轮方向）、
                           SHORTCUTS 唯一表与平台键位串换算；不含 UI 框架事件类型
theme/                     配色方案、内置主题表与 UI token 推导的纯数据（ADR-022）；
                           进程级 nsh 主题投影在 zhimaterm-ui::theme
  mod.rs                   ColorScheme / Theme / UiTokens 数据与主题系统入口
  builtins.rs              内置主题表：编译期静态数据，不支持用户自定义
  derive.rs                界面 token 推导：终端配色方案按同一算法生成界面配色
  contrast.rs              最小对比度调整（UX-18–24，ADR-078）：前景色朝黑/白端移动到
                           刚好达标，纯函数；当前 nsh 渲染未接入，仅保留测试模型
                           （[ADR-081 实施修订](../decisions/081-nsh-ui-rewrite.md)）
```

### 界面层基础（`crates/ui/src/`，ADR-007/081）

```
lib.rs                     公共模块与 widgets re-export
fonts.rs                   系统字体家族枚举与等宽步进复核，结果进程内缓存
icons.rs                   应用通用单色 SVG 图标；`currentColor` 随主题文字色
scale.rs                   字号、间距、圆角、控件/行高、动效与焦点环的唯一语义来源
theme.rs                   base::theme::UiTokens → nsh Tokens/全局 signal 的唯一桥；
                           apply 是主题切换唯一写入方
widgets.rs                 按钮、徽章、卡片、弹层、表单行、tooltip、toast、模态底座等
                           product 包装；可交互控件使用 nsh-base 语义元素
```

### 终端模型（`crates/terminal/src/`）

```
lib.rs                     终端模型：VT 状态、滚动、选区、run 快照
backend/                   终端核心后端：中性契约与共享数据面（ADR-050/051/078）
  mod.rs                   中性契约（TerminalCore/GridView trait）、鼠标归属裁决、
                           ViewportFrame/GridCell 与 display_cells/content_cells 遍历
  alacritty.rs             alacritty 核心：快照适配与最小编码（ADR-078 §4）
  ghostty/                 ghostty 核心适配（ADR-051，ADR-078 修订）：
    mod.rs                 桥接与事件翻译：advance 原块直写 + VtEvent 排空成中性请求、
                           调色板差分刷新、按渲染态脏行增量物化视口（RN-01）
    vt.rs                  libghostty-vt C API 的仓内薄封装：unsafe 止步于此，回调协议
    encode.rs              按键/粘贴/焦点/鼠标编码桥：键名 → 物理键码映射，协议位由库同步
    selection.rs           核心 Selection gesture 的调用参数拼装与坐标折算（选区状态在核心）
    search.rs              搜索：字面量走库 Search，正则是本模块的应用层扩展
contract.rs                后端测试：跨后端只留结构不变量，能力面按各后端原样断言（ADR-078）
transcript.rs              行转录的格式编解码与逻辑行装配（回滚持久化）
colors.rs                  VT 颜色 → RGB 与颜色查询
replay.rs                  录制流回归
```

### 本地终端域（`crates/local/src/`）

```
shells.rs                  系统 Shell 候选列表（/etc/shells 或 PATH 探测，ADR-036）
editors.rs                 文本编辑器档位与发现链（ADR-055）：系统默认 / VS Code / Zed / 自定义
pty/                       自研本地 PTY（ADR-025）：ConPTY/openpty、MSVCRT 引用与退出唤醒
cwd.rs                     本地 shell 工作目录采集（Linux /proc、macOS lsof，ADR-039）
cwd_integration.rs         PowerShell cwd 集成脚本（ADR-070）：prompt 包装、OSC 7、幂等写入
peb.rs                     Windows 跨进程读 PEB：他人 cwd 与完整 argv（#[cfg(windows)]）
wsl.rs                     WSL 分发版枚举与启动命令（ADR-021）；管理命令层（ADR-056）：
                           安装/卸载/设默认/终止/关停 WSL/更新、--manage 系列（稀疏/resize/
                           移动/默认用户）、在线候选解析与 /etc/wsl.conf 读写合并、
                           UTF-16LE 输出解码；纯同步子进程包装 + 纯解析，无线程调度
probe/                     本地进程探针（ADR-028）：三平台采集与结束进程、树构建/过滤/端口合并
bin/pty_probe.rs           Windows ConPTY e2e 探针（ADR-025），构建产物 zhimaterm-pty-probe
```

（运行面板视图在 `crates/app/src/sidebar.rs`，进程详情模态在
`crates/app/src/modals/misc.rs`；local 只提供采集与结束进程机制。）

### 会话域（`crates/session/src/`）

```
lib.rs                     会话协议：命令/事件、目标（本地 Shell，含 WSL）、句柄
worker.rs                  会话 worker：与后端无关的循环、终端模型与回收；输出空闲压缩
                           批与 kitty 动画 tick 是回滚写回、cwd 采样之外的两个唤醒源；
                           会话选项（SessionOptions：明暗、⌥ 语义、kitty 图像介质、
                           链接目录）由 worker 唯一持有，快照门换入重建模型后一次重装
agent.rs                   Agent 会话恢复记录（ADR-069）：私有文件、命名契约、恢复模板白名单
agent_hook.rs              Agent hook 状态与 helper（ADR-069 修订）：typed 事件、跨进程锁、总开关
agent_hook_install.rs      Agent hook 显式安装/卸载（ADR-069 修订）：逐工具、Claude/Codex/Grok 合并、OpenCode plugin
record_file.rs             编号记录文件的公共读写：命名契约、BOM 容忍、私有原子写与删除
program_resume.rs          OSC 7577 程序恢复报告：接线扫描骨架，MAC/时间/argv/cwd 校验（ADR-069）
osc.rs                     OSC 增量扫描骨架：按前缀剥序列、跨分片保留半截前缀、超长丢弃（7577 与 7 共用）
osc7.rs                    OSC 7 cwd 上报：接线扫描骨架，只装给 alacritty 会话
                           （受 PowerShell cwd 集成设置门控）；file URI 解析共用
                           zhimaterm_base::cwd_uri（ADR-070/078）
scrollback.rs              本地格回滚持久化（ADR-039/040，ADR-078 后双格式并存）：alacritty
                           版本化 JSONL 与旧格式回退，ghostty 核心二进制快照（lib 版本
                           护栏读 GHOSTTY.lock 的 version，缺行 panic）；同编号两种文件
                           互斥、解析侧都认，文件命名契约单点
transport/                 传输层：本地 PTY 传输（SSH/SFTP/转发/监控已随 ADR-079 移除）
transport/local.rs         本地 PTY 传输（默认/用户指定 Shell 与 WSL 分发版的子进程命令）
tests/support.rs           会话测试共享驱动层：spawn/wait/type_line 的唯一实现
tests/session_e2e.rs       会话端到端：输入、选区、查询应答等全链路（WSL 用例门控）
tests/perf_acceptance.rs   阶段 4 性能与资源验收（门控，见 runbooks/perf-acceptance.md）
```

### 外壳与视图（`crates/app/src/`）

```
lib.rs                     nsh 根组件 App 与跨视图动作装配；应用菜单与 keymap
                           在此注册（ADR-072）
state.rs                   AppState / Tab / SessionEntry / 事件泵 / 设置域：标签、分屏、
                           会话命令句柄、只读帧、模态与界面 signal 的唯一创建处
shell.rs                   Shell 外壳：顶栏、侧栏、终端区、搜索条与模态层；
                           侧栏/运行面板宽度与分屏尺寸的计算归这里
sidebar.rs                 左侧栏会话列表与右侧运行面板；过滤、新建入口、拖拽、
                           进程树与 LISTEN 端口展示
title_bar.rs               nsh 隐藏系统标题栏 + 应用自绘顶栏（ADR-057/072）
panes.rs                   标签内二分嵌套布局树：分割、关闭、焦点与持久化投影；
                           区域渲染使用 nsh 可调面板
terminal.rs                TerminalPane 与 TerminalEmulator 适配：快照→nsh 文本 run、
                           搜索条、透明交互层、选区和块元素/图像叠加层
terminal_geometry.rs       块元素与制表线几何表：码点→格内矩形/灰度
terminal_input.rs          nsh 输入接管表：哪些键需要转成 KeyInput 交给 worker 编码
icons.rs                   复用 `assets/icons` 单色 SVG；品牌图保持原色
ui_theme.rs                设置字体/主题名 → `zhimaterm_ui::theme::apply` 的适配
workspace.rs               标签与分屏布局持久化（ADR-037）；窗口几何归 nsh 平台
settings/mod.rs            设置读写、校验、原子落盘与 Store 冻结边界
modals/mod.rs              模态分发与共享遮罩/表单 helper；模态只读外壳状态，动作回 AppState
  settings.rs              设置模态：分类导航、字体/Shell/编辑器/后端/Agent hooks
  wsl.rs                   WSL 管理弹窗（仅 Windows，ADR-056）：列表/安装/分发版设置
  misc.rs                  快捷键表、主题面板、进程详情、重命名与关闭确认
main.rs                   入口：Agent hook CLI 分流、诊断初始化、nsh 平台 run_app
```

多会话边界：每个标签持有 `PaneTree`，每个叶是一份独立 `SessionEntry`（worker
命令句柄、只读帧、状态与 nsh Terminal 组件引用）。`AppState` 只保存标签列表、
当前焦点格与这些句柄，不持有 VT 状态；因此“在 A 会话里输入不影响 B”由结构
保证，并由 `sessions_keep_independent_state` 覆盖。

边界约定：终端状态只在 worker 内产生与变更，UI 只消费画面帧；`zhimaterm_base::input`
与 `app::terminal_input` 都不持有会话，`app` 只做两者的转接。**字节级输入编码在 worker**：方向键、Home/End 依赖 `APP_CURSOR`，
焦点上报依赖 `FOCUS_IN_OUT`，鼠标上报依赖 `MOUSE_REPORT_*`/`SGR_MOUSE`，模式只有 worker 持有
（见 ADR-003 增补）。UI 侧只保留快捷键绑定与需要视图几何的换算（像素→格）：
应用快捷键唯一表在 `zhimaterm_base::input::SHORTCUTS`；`app::lib` 注册应用菜单，
`terminal_input` 保证这些组合不进入终端编码路径。需要视图几何的折算
（像素→格）留在终端视图，新增应用级快捷键不需要改动 worker。
鼠标手势也是“只上报不判定”：UI 送上按下/移动/松开/滚轮与格坐标，由 worker 决定它变成
程序的上报、本地选区还是滚动。

## 日志约定

日志只走 `log` 门面，全进程唯一的 logger 在 `zhimaterm_base::diagnostics`；级别语义、通道（target）命名、
过滤指令、span 与隐私边界见 [ADR-075](../decisions/075-logging-architecture-and-trace.md)，排查步骤见
[runbooks/crash-diagnostics](../runbooks/crash-diagnostics.md)。新增日志时：

- 自有代码写显式 target：`zhimaterm_<域>`；事件名用 `名词.动词`，字段 `key=value` 追加。
- 结构化事件用 `zhimaterm_base::event!(target, name, 字段…)`；需要「进出成对 + 嵌套上下文」的动作用
  `zhimaterm_base::span!(target, name, 字段…)`，守卫绑定到变量、不跨 `.await` 持有，只放在人的动作速率的路径上。
- 不记终端输出、命令、标题、cwd 与任何凭据；周期性路径只在有事可做时打点。

后续实现必须以需求规格和已接受 ADR 为准；与实现不一致时，应先更新对应文档或新增 ADR，再修改行为。
