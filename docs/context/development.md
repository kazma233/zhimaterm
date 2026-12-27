# 开发指南

构建、运行、测试与代码结构（自 README 移入）。README 只保留产品功能介绍；
功能行为细节见 [features.md](features.md)，模块边界的决策依据见
[ADR-007](../decisions/007-module-boundaries.md)。

## 构建与运行

- 开发运行：`cargo run --bin zhimaterm`——启动可交互的本地终端（左侧栏多会话，支持的全部交互见功能行为说明）。
- 安装到当前用户：`task install`（先构建 release，再按平台做桌面集成：Linux 装进 `~/.local`、macOS 组装 .app 到 `~/Applications`、Windows 注册开始菜单）；卸载 `task uninstall`。
- 构建依赖：ghostty 终端后端（[ADR-051](../decisions/051-ghostty-vt-backend.md)）经仓内
  `ffi/ghostty-vt-sys`（workspace 成员）用 Zig 编译 vendored 的 libghostty-vt，需要 Zig 0.17.x
  （PATH 或 `ZIG` 环境变量，自行安装）；首次构建联网下载 `GHOSTTY.lock` 固定的源码包
  （sha256 校验），离线构建设 `GHOSTTY_SOURCE_DIR` 指向本地 Ghostty 源码树。FFI 绑定
  预生成提交，构建只需要 Zig；再生成与更新 pin 见
  [runbooks/ghostty-bindings](../runbooks/ghostty-bindings.md)。运行时验证：
  macOS 实测（ADR-051 时代）+ Windows 实机（2026-11-21，探针三内核对照 +
  日常使用，见 platform-verification）；Linux 待验证（ADR-060 步骤 2）。
- 另一项构建期原生依赖是 SSH 栈的密码学：vendored aws-lc-sys 走 cc 构建器编译 C，
  Windows 上需要 MSVC C++ 生成工具；x64 还需要 NASM（或设
  `AWS_LC_SYS_PREBUILT_NASM=1` 用 crate 内的预编译汇编对象，见
  [ADR-077](../decisions/077-ssh-stack-russh.md)）。**不需要 CMake**（只在强制
  `AWS_LC_SYS_CMAKE_BUILDER=1`、bindgen / FIPS 或 `NO_ASM` 时才走 cmake 构建器）。
  不再需要 OpenSSL 与 Perl。

## 依赖选择与构建约束

manifest 保持纯声明，不写选型说明；新增或更换依赖时同步本节。依赖方向本身
由 Cargo 依赖图强制（见上节“模块划分”与 ADR-007 修订十四）。

### 版本与工具链

- 全仓 `rust-version = "1.98"` 是编译期下限；官方 gpui 0.3.0 不承诺 MSRV、只跟 stable，1.98 未在本轮复验。
- 开发工具链由 `rust-toolchain.toml` 指定 `stable` 通道，默认随 `rustup update`
  跟进；`rust-version` 仍是“最低能用什么构建”。换 stable 大版本时先在本机验证
  `cargo test --workspace` 全绿。
- 需要可复现的 crate 用精确 pin：`gpui =0.3.0`、`gpui_platform =0.3.0`、
  `serde =1.0.229`、`serde_json =1.0.151`、`russh =0.67.1`、`russh-sftp =4.0.0`、
  `tokio =1.55.0`、`tokio-util =0.7.20`、`windows-sys =0.61.2`、
  `windows-registry =0.6.1`。
- debug 构建不覆盖依赖的优化级别：全部依赖使用 Cargo 默认 `opt-level = 0`。
  之前为 debug 下 gpui 的 DirectWrite 整形开销加过 `[profile.dev.package."*"]
  opt-level = 2`，现按默认构建保留可诊断性与更短的增量编译；若 cat 满屏场景
  的卡顿复现，按 [ADR-008](../decisions/008-terminal-grid-immediate-rendering.md)
  的排障方法重新测量后再决定，不再默认开启。

### 各 crate 的依赖归属与理由

- `zhimaterm-base`
  - `anyhow`：配置路径的错误链；`chrono`/`log`：diagnostics 的运行日志与
    panic 报告（ADR-068）；`serde`/`serde_json`：配置解析与序列化。
  - 无异步运行时与系统调用依赖：随 SSH 栈迁移，原先服务 poll 的唤醒管道
    （`wake`）连同 `smol`、Unix `libc` 一起删除（ADR-077）。
- `zhimaterm-ui`
  - `zhimaterm-base`：主题纯数据与输入语义类型。
  - `gpui`：通用组件、浮层栈、文本输入与进程级主题状态；gpui 只允许出现
    在本 crate 与 app（ADR-007 修订十四）。
  - `log`：组件告警；`unicode-segmentation`：输入框文本边界；dev `gpui`
    （`test-support`）开组件实体测试。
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
- `zhimaterm-recording`
  - `chrono`：任务的结束时刻；本 crate 只有数据模型，零 UI 框架依赖
    （ADR-007 修订十四）。
- `zhimaterm-session`
  - `zhimaterm-base`/`zhimaterm-terminal`/`zhimaterm-local`：配置路径、终端模型与本地传输。
  - `russh`（默认 feature，含 `aws-lc-rs` 与 `flate2`）与 `russh-sftp`
    （`raw-string`）：SSH/SFTP 传输（ADR-004/077）。纯 Rust 协议栈 + vendored
    aws-lc-sys 做密码学（Windows 要 MSVC C++ 工具链，x64 还要 NASM 或
    `AWS_LC_SYS_PREBUILT_NASM=1`；不需要 CMake），不再需要 OpenSSL 与 Perl
    （ADR-006 修订）。遗留算法默认关闭（3DES/RC4/DSA/sha1 MAC 等），ed25519 与
    RSA（sha2）可用。
  - `tokio`（`rt`/`net`/`time`/`io-util`/`sync`/`macros`）与 `tokio-util`（`rt`）：
    只在每个 SSH 会话的 pump 线程内驱动 russh 与传输任务，不是应用运行时
    （ADR-001 修订）；UI 与 worker 仍用 `smol`。`macros` 是本 crate 自己用的
    （`select!`）：不能靠上游 feature 传递，否则 russh 收紧 feature 时失败点会落在
    业务代码里。
  - `smol`：worker/UI 的通道与等待；`anyhow`：错误链；`chrono`/`serde_json`：
    回滚格式；`log`：会话生命周期与 worker panic 的进程日志（ADR-068）；
    `base64`/`hex`/`sha2`/`getrandom`：Agent 会话记录的 token 与 MAC（ADR-069）；
    `fs2`：hook 状态文件锁。
  - Unix `socket2`：本地转发监听 socket 在 bind 前设 `SO_REUSEADDR`（手动重连/
    下次连接同端口重建不被 TIME_WAIT 挡住；Windows 不设，避免端口劫持）。
  - dev `gpui`（`test-support`）。
- `zhimaterm-connections`
  - `keyring`（`apple-native`、`windows-native`、`sync-secret-service`）：
    OS 安全凭据存储；`uuid` v4：保存连接的条目 id（ADR-018 修订，凭据按 id
    挂钥匙串，条目身份不参与）。
  - `zhimaterm-base`：配置路径；`zhimaterm-session`：连接目标与会话类型；
    `zhimaterm-ui`：表单控件与按键桥。
  - `serde`/`serde_json`：`connections.json`；`anyhow`：错误链；`gpui`：表单
    与模态渲染。
  - dev `gpui`（`test-support`）：连接表单的实体级单测。
- app（`zhimaterm-app`）
  - 内部 crate：`zhimaterm-base`/`terminal`/`local`/`recording`/`session`/
    `connections`/`ui`（外壳与视图）。
  - `gpui` + `gpui_platform`（`font-kit`、`runtime_shaders`、`wayland`、`x11`）：
    桌面 UI 与窗口平台；`serde`/`serde_json`：设置与工作区；`anyhow`：
    错误链；`log`：启动/退出与视图错误的进程日志（ADR-068）；
    `chrono`/`regex`/`unicode-segmentation`/`unicode-width`：视图层
    的时间、搜索与文本边界；`image`/`smallvec`：kitty 图像纹理与网格渲染
    （ADR-065）。
  - macOS `objc2` 三件套：窗口几何恢复时用 AppKit 类方法实测标准标题栏高度
    （外框→内容区换算）。
  - Windows `rfd`：WSL 安装位置的原生目录选择对话框（ADR-056）。
  - build-dependency `winresource`：Windows 资源段（图标）。
  - dev `gpui`（`test-support`）：设置表单的实体级单测。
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
  **依赖真实 PTY/sshd 的重量级用例集中在 [`crates/session/src/tests/`](../../crates/session/src/tests/)**，全部 `#[ignore]` 门控：
  - 会话端到端：`cargo test -p zhimaterm-session --lib "tests::session_e2e::ssh" -- --ignored --test-threads=1`（先按 [runbooks/ssh-e2e](../runbooks/ssh-e2e.md) 起 sshd）。
  - WSL 会话端到端：`ZHIMATERM_WSL_DISTRO=<分发版名> cargo test -p zhimaterm-session --lib wsl_session -- --ignored`（Windows cmd 用 `set ZHIMATERM_WSL_DISTRO=...` 前缀；验证进入指定分发版、落在 Linux home、退出即收，ADR-021）。
  - 性能验收：见 [runbooks/perf-acceptance](../runbooks/perf-acceptance.md)（必须 `--release`）。
- 录制流回归：`crates/terminal/src/replay.rs` 按真实读取节奏回放字节流，检查我们自己那层的不变量（快照的段宽自洽、连续快照一致、回看不越界、选区可复制）。默认跑文件内的确定性语料；外部录制（例如 `alacritty_terminal` 自带的 `tests/ref/*/alacritty.recording`）用：

  ```
  ZHIMATERM_RECORDING_DIR=<目录> cargo test -p zhimaterm-terminal --lib replays_external_recordings -- --ignored --nocapture
  ```

  实测：45 段真实录制（956 KB）全部通过，用时约 168 ms。

## 模块划分

见 ADR-007（2026-12-10 修订十四）：强制的分层边界落在 workspace crate，app crate 只装
外壳与视图；根 Cargo.toml 是纯 workspace（无根级 src/）。依赖只允许自上而下，跨 crate 的反向引用由 Cargo 依赖图直接拒绝。

### crate 总览

```
crates/base         zhimaterm-base         基础层（纯数据与语义，零 UI 框架依赖）
crates/ui           zhimaterm-ui           界面层基础（gpui 只允许出现在本 crate 与 app）
crates/terminal     zhimaterm-terminal     终端模型（零 gpui 直接引用）
crates/local        zhimaterm-local        本地终端域（PTY/Shell/WSL/探针）
crates/recording    zhimaterm-recording    会话留痕域（任务/操作历史）
crates/session      zhimaterm-session      会话域：内核、传输（SSH 协议/SFTP）、重量级测试
crates/connections  zhimaterm-connections  SSH 连接管理域（不实现 SSH 协议）
crates/app          zhimaterm-app          外壳与视图（workspace 唯一 bin，bin 名 zhimaterm）
```

依赖边：`app → connections → session → terminal → base`、`app/connections →
ui → base`；`session → local`（只依赖 base，机制保持叶子地位）；`recording`
是只被 app 消费的叶域（操作记录模型）。gpui 只出现在 `ui` 与 `app`；
`connections` 的表单实体保留 gpui（记录在案的例外，ADR-007 修订十四）。
app 另可用全部 crate。SSH 协议本体（russh 会话、认证、pump）在
`zhimaterm-session` 的 `transport::ssh`，连接的表单/保存/钥匙串在
`zhimaterm-connections`。

### 基础层（`crates/base/src/`）

```
config_paths.rs            应用配置目录（主机密钥记录与保存的连接都在这里）
diagnostics/                进程诊断（ADR-068，架构口径 ADR-075）：全进程唯一的日志管线
  mod.rs                    对外入口：init / init_at / set_target_level 与诊断目录句柄
  filter.rs                 级别 × 通道的过滤：ZHIMATERM_LOG 指令、按 target 前缀匹配、运行时覆盖
  logger.rs                 落盘与行格式：逐条 flush、大小上限、线程列与 span 链
  span.rs                   线程本地 span 栈，及 crate 根的 span! / event! 宏
  panic.rs                  panic hook 与报告：span 快照、backtrace、日志尾部
  files.rs                  诊断文件的命名与保留
input.rs                   终端输入语义的纯数据类型：KeyInput、鼠标手势、滚轮方向；
                           gpui 事件桥与快捷键表在 zhimaterm-ui::keys（ADR-007 修订十四）
cwd_uri.rs                 OSC 7 / 核心 PWD 的当前目录 URI 解析（ADR-070/078）：file URI
                           与绝对路径 → 绝对目录，Windows 盘符 / UNC 折算；alacritty
                           扫描器与 ghostty 核心回调两处共用
theme/                     配色方案、内置主题表与 UI token 推导的纯数据（ADR-022）；
                           零 gpui——进程级主题状态（init/current/tokens/set_theme）
                           在 zhimaterm-ui::theme
  mod.rs                   ColorScheme / Theme / UiTokens 数据与主题系统入口
  builtins.rs              内置主题表：编译期静态数据，不支持用户自定义
  derive.rs                界面 token 推导：终端配色方案按同一算法生成界面配色
  contrast.rs              最小对比度调整（UX-18–24，ADR-078）：前景色朝黑/白端移动到
                           刚好达标，纯函数，渲染与单测共用
```

### 界面层基础（`crates/ui/src/`，ADR-007 修订十四）

```
theme.rs                   进程级主题状态（gpui Global）：init/current/tokens/set_theme，
                           主题纯数据的 UI 侧门面；set_theme 是唯一写入方
font.rs                    字体领域：等宽候选实测、回退链、格尺寸测量（CellMetrics）与默认字号
icon.rs                    16×16 单色 SVG 图标集（ADR-072）：GUI 不再用文字字形或 emoji 当图标
keys.rs                    gpui 事件 → 终端输入的桥：key_input/mouse_button/滚轮换算，
                           应用快捷键表（actions、SHORTCUTS、keymap 绑定与设置页参考表同源）
lib.rs                     设计尺度：text 字号档（caption/meta/body/title）、space 间距档、
                           radius 圆角档、ui_rems、焦点环与浮层落影、human_bytes/human_rate
input/                     文本输入组件：调色板、表单行助手（field）与模块组装；core.rs 编辑核心，ime.rs IME 状态机
overlay.rs                 统一浮层栈：全窗口模态唯一归属，栈序即 z 序（ADR-043/044）
dialog.rs                  通用确认/输入/密码对话框（ADR-044/048）
card.rs / panel.rs / menu.rs / select.rs   卡片四区、模态遮罩与按钮、右键菜单、收起式下拉；panel 另有说明按钮（标签/标题后的 ⓘ）
tooltip.rs                 统一外观的 tooltip：短文案 tip 与限宽换行的长说明 note（悬停逻辑用 gpui 内置，自身拦截点击不穿透）
toast.rs                   窗口级回执 toast：队列、去重、到期与根层渲染
canvas.rs                  组件底座：鼠标监听、输入法处理器、bounds 记录
scrollbar/                 滚动条
motion.rs                  动效 token（ADR-072）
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
bin/pty_probe.rs           Windows ConPTY e2e 探针（ADR-025）
```

（探针面板视图在 `crates/app/src/views/probe_panel.rs`，ADR-007 修订十四。）

### 会话留痕域（`crates/recording/src/`）

```
history.rs                 任务/操作的数据模型（ADR-044）；操作记录实体归终端视图
                           （ADR-044 追加 2026-11-13 再修订），SFTP 任务的进度/终态由写入方折算
                           成本域投影类型；模态视图在 `crates/app/src/views/history.rs`
                           （ADR-007 修订十四）
```

### 会话域（`crates/session/src/`）

```
lib.rs                     会话协议：命令/事件、目标（本地/SSH）、句柄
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
osc7.rs                    OSC 7 cwd 上报：接线扫描骨架，只装给 alacritty 本地会话
                           （受 PowerShell cwd 集成设置门控）；file URI 解析共用
                           zhimaterm_base::cwd_uri（ADR-070/078）
scrollback.rs              本地格回滚持久化（ADR-039/040，ADR-078 后双格式并存）：alacritty
                           版本化 JSONL 与旧格式回退，ghostty 核心二进制快照（lib 版本
                           护栏读 GHOSTTY.lock 的 version，缺行 panic）；同编号两种文件
                           互斥、解析侧都认，文件命名契约单点
sftp.rs                    SFTP 契约：SftpHandle 命令句柄、任务事件流、远端条目与远端路径（RemotePath）
transport/                 传输后端：本地 PTY、SSH pump 线程、本地端口转发、远端监控
transport/ssh/             SSH 传输（russh，ADR-004 修订拆分 / ADR-077）：连接装配与跨文件共享的
                           连接原语（mod.rs）、russh 回调适配与客户端配置（auth/mod.rs）、
                           known_hosts 比对与落盘（auth/host_trust.rs）、认证编排
                           （auth/login.rs）、SFTP 子系统（sftp.rs）、pump 线程（pump.rs）
transport/local.rs         本地 PTY 传输（默认/用户指定 Shell 与 WSL 分发版的子进程命令）
transport/sftp_task.rs     SFTP 任务引擎（单文件上传/下载状态机、驱动层与 RemoteFs 抽象，ADR-076/077）
transport/sftp_temp.rs     传输临时文件策略（新文件上传/本地下载的提交与清理）
transport/sftp_error.rs    SFTP 错误文案：协议状态码/io 错误 → 用户可读中文原因短语
transport/forward.rs       本地端口转发：监听任务与双向搬运（ADR-011/076）
transport/monitor.rs       远端监控采集：exec 通道脚本、计数器差值（CPU/内存/磁盘/网速）
transport/test_stub.rs     传输层单测共用的内存远端桩与本地临时文件（仅测试）
tests/support.rs           会话测试共享驱动层：spawn/wait/type_line 的唯一实现
tests/session_e2e.rs       会话端到端：输入、选区、查询应答、SSH/SFTP 全链路（门控）
tests/perf_acceptance.rs   阶段 4 性能与资源验收（门控，见 runbooks/perf-acceptance.md）
```

### SSH 连接管理域（`crates/connections/src/`）

```
connect/                   SSH 连接表单与列表弹窗（ADR-026/048），按变更轴拆子模块（ADR-007 修订四）：
  mod.rs                   表单状态机与共享类型（ConnectForm、开关/段枚举、Field、FormError）
  parse.rs                 文本解析：端口、目标串 `[user@]host[:port]`、字段合并、`~` 展开
  target.rs                保存的连接 → 会话目标（列表直连路径）
  auth.rs                  认证装配（form_auth）与保存计划 SavePlan
  forward.rs               本地转发规则草稿、编辑动作与规则行渲染（ADR-011/076）
  view.rs                  连接弹窗：列表模态与编辑模态（浮层栈两层、顶部 3 tab、标题行删除菜单）渲染与 ModalView 接入（ADR-073/076）
  tests.rs                 单元测试与夹具
connections.rs             保存的连接与每条连接的行为设置：按条目 id 读写与原子落盘（不含口令，ADR-048 修订/073）
keychain.rs                OS 安全凭据存储：凭据按条目 id 挂钥匙串（ADR-018 修订）
lib.rs                     crate 根：模块声明与对外 re-export
```

### 外壳与视图（`crates/app/src/`）

```
settings/                  外观与终端设置：读写、校验、原子落盘；form.rs 是设置表单与设置模态
                           （左栏分类导航 + 右栏当前分类，ADR-071）
workspace.rs               工作区持久化：窗口几何与本地布局树（ADR-037/039）
views/                     有业务归属的渲染件（消费领域数据画界面，不定义业务规则）
views/icons.rs             内嵌单色 SVG 图标（侧栏入口、顶栏全局入口共用）
views/theme_picker.rs      主题选择器（ADR-027/057）：窗口顶栏右区入口与向下弹出的锚定浮层
views/title_bar.rs         窗口顶栏的平台部分（ADR-057）：macOS/Linux/Windows 自绘标题栏
views/grid.rs              渲染细节：实测格尺寸、命中测试、run 渲染、侧边栏与浮层
views/terminal_view.rs     单会话视图：会话句柄、画面帧、输入与鼠标手势、IME、搜索条（ADR-015）
views/panes.rs             标签内分屏（ADR-014）：二分嵌套布局树、比例与分割条、格区域渲染
views/sftp_panel.rs        SFTP 段内容：目录浏览、操作与确认弹窗、进行中任务区与历史入口（ADR-005/067）
views/run_panel.rs         左栏运行段：SSH 指标竖向排列、迷你曲线、转发摘要（ADR-067）
views/probe_panel.rs       本地进程探针面板（ADR-028/067）：运行段的进程树与 LISTEN 端口
views/session_notice.rs    网格下方阻塞提示块：连接/信任/结束/Agent 恢复（ADR-067/069/076）
views/history.rs           操作记录模态（ADR-044/066）：只读渲染 zhimaterm-recording 的模型
views/gallery.rs           调试构建的界面组件 gallery（ADR-072）：按钮/图标/状态集中展示
views/wsl_page.rs          WSL 管理页与模态（ADR-056，仅 Windows）：分发版列表、行操作、
                           新增/分发版设置子模态、wsl.exe 编排；页面实体自持状态，
                           外壳只注入「开会话」回调
views/session_state.rs     会话视图归约：控制事件 × 视图状态 → 效果清单（纯数据与纯决策）
views/terminal_keys.rs     会话视图的按键裁决：keydown 守卫链与死会话裸键的纯决策
views/shell.rs             外壳框架部件：侧栏容器、会话行/列表、关闭确认模态（ADR-067 后无底栏）
app/                       应用外壳（ADR-007 修订八按变更轴拆目录）：
  mod.rs                   状态结构、构造、Tab/拖拽类型、浮层薄转发与共享小工具
  sessions.rs              会话/标签/格的创建、分割、激活、关闭、回收与拖拽排序
  workspace_io.rs          工作区快照、恢复、防抖落盘与孤儿回滚/Agent 记录清理
  modals.rs                连接/设置/快捷键/重命名/连接前口令对话框与动作回调装配
  keys.rs                  裸键分发与侧栏菜单的捕获阶段按键
  render.rs                Render 实现、侧栏行/入口、格区域与锚定浮层渲染装配
main.rs                    入口：开窗、应用菜单（⌘Q 退出）与退出策略
```

多会话边界：每个标签持有分屏布局树（`panes`），每格是一个独立的 `TerminalView` 实体，
各自持有 worker、画面帧、焦点与输入法处理器；`app` 只保存标签列表、当前下标与格的映射，
不接触任何终端状态。所以"在 A 会话里输入不影响 B"是由结构保证的，
并由 `sessions_keep_independent_state` 用例覆盖。

边界约定：终端状态只在 worker 内产生与变更，UI 只消费画面帧；`zhimaterm_base::input`
与 `views::grid` 都不持有会话，`app` 只做两者的转接。**字节级输入编码在 worker**：方向键、Home/End 依赖 `APP_CURSOR`，
焦点上报依赖 `FOCUS_IN_OUT`，鼠标上报依赖 `MOUSE_REPORT_*`/`SGR_MOUSE`，模式只有 worker 持有
（见 ADR-003 增补）。UI 侧只保留快捷键绑定与需要视图几何的换算（像素→格）：
退出、会话、复制/粘贴在 `zhimaterm_ui::keys::app_key_bindings` 声明为 keymap 绑定，命中即派发 action
到挂载点（应用根元素或会话视图），按键因此不会进入会话视图的编码路径——新增应用级快捷键
不需要改动会话视图。
鼠标手势也是"只上报不判定"：UI 送上按下/移动/松开/滚轮与格坐标，由 worker 决定它变成
程序的上报、本地选区还是滚动。

## 日志约定

日志只走 `log` 门面，全进程唯一的 logger 在 `zhimaterm_base::diagnostics`；级别语义、通道（target）命名、
过滤指令、span 与隐私边界见 [ADR-075](../decisions/075-logging-architecture-and-trace.md)，排查步骤见
[runbooks/crash-diagnostics](../runbooks/crash-diagnostics.md)。新增日志时：

- 自有代码写显式 target：`zhimaterm_<域>`；事件名用 `名词.动词`，字段 `key=value` 追加。
- 结构化事件用 `zhimaterm_base::event!(target, name, 字段…)`；需要「进出成对 + 嵌套上下文」的动作用
  `zhimaterm_base::span!(target, name, 字段…)`，守卫绑定到变量、不跨 `.await` 持有，只放在人的动作速率的路径上。
- 外壳与界面层的编排动作走编排追踪通道 `diagnostics::TRACE_TARGET`（app 内经 `app::trace` 的宏）。
- 不记终端输出、命令、标题、cwd、私钥路径与任何凭据——私钥路径任何级别不落盘，
  密码与私钥内容同此；主机名、端口与用户名可以出现，
  `session.spawn` 带它们做多会话归因（ADR-068 §5 修订、ADR-002 修订、
  ADR-075 修订段）；周期性路径只在有事可做时打点。

后续实现必须以需求规格和已接受 ADR 为准；与实现不一致时，应先更新对应文档或新增 ADR，再修改行为。
