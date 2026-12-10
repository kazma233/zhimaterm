# 开发指南

构建、运行、测试与代码结构（自 README 移入）。README 只保留产品功能介绍；
功能行为细节见 [features.md](features.md)，模块边界的决策依据见
[ADR-007](../decisions/007-module-boundaries.md)。

## 构建与运行

- 开发运行：`cargo run --bin zhimaterm`——启动 nsh 桌面后端（左侧栏多会话，支持的全部交互见功能行为说明）。根目录 `nsh.json` 供 `nsh run`/`nsh package` 使用；CLI 版本需与 `Cargo.toml` 的 nsh 0.9.0 一致。
- 安装到当前用户：`task install`（先构建 release，再按平台做桌面集成：Linux 装进 `~/.local`、macOS 组装 .app 到 `~/Applications`、Windows 注册开始菜单）；卸载 `task uninstall`。
- `cargo run -p zhimaterm-session --bin zhimaterm-ssh-sftp-probe`：验证单条 SSH session 中非阻塞 Shell 与 SFTP 的交替推进。该命令只使用 SSH Agent，且要求显式设置 `ZHIMATERM_SSH_ADDR`、`ZHIMATERM_SSH_USER` 和 `ZHIMATERM_SSH_HOST_KEY_SHA256`。不会读取、保存或打印密码、私钥或 `known_hosts`。
- 构建依赖：ghostty 终端后端（[ADR-051](../decisions/051-ghostty-vt-backend.md)）经仓内
  `ffi/ghostty-vt-sys`（workspace 成员）用 Zig 编译 vendored 的 libghostty-vt，需要 Zig 0.17.x
  （PATH 或 `ZIG` 环境变量，自行安装）；首次构建联网下载 `GHOSTTY.lock` 固定的源码包
  （sha256 校验），离线构建设 `GHOSTTY_SOURCE_DIR` 指向本地 Ghostty 源码树。FFI 绑定
  预生成提交，构建只需要 Zig；再生成与更新 pin 见
  [runbooks/ghostty-bindings](../runbooks/ghostty-bindings.md)。运行时验证：
  macOS 实测（ADR-051 时代）+ Windows 实机（2026-11-21，探针三内核对照 +
  日常使用，见 platform-verification）；Linux 待验证（ADR-060 步骤 2）。

## 依赖选择与构建约束

manifest 保持纯声明，不写选型说明；新增或更换依赖时同步本节。依赖方向本身
由 Cargo 依赖图强制（见上节“模块划分”与 ADR-007 修订八）。

### 版本与工具链

- 全仓 `rust-version = "1.98"`：nsh 0.9.0 的最低要求是 1.97，本仓保持 1.98。
- 开发工具链由 `rust-toolchain.toml` 固定为具体版本（`1.99.1`），不用 `stable`：
  stable 会随上游漂移，本地、CI 与发布产物不再是同一行为基线。换版本时先在
  本机验证 `cargo test` 全绿。工具链决定“用什么构建”，`rust-version` 决定
  “最低能用什么构建”，两者职责不同。
- 需要可复现的 crate 用精确 pin：`nsh-core`/`nsh-base`/`nsh-platform-*`/
  `nsh-testing`/`nsh-engine` `=0.9.0`、`serde =1.0.230`、`serde_json =1.0.151`、
  `ssh2 =0.9.6`、`libssh2-sys =0.3.3`、`windows-sys =0.61.2`、
  `windows-registry =0.6.1`。（serde 旧 pin 1.0.229 已被上游 yanked，2026-12
  起落到 1.0.230；换 pin 前先确认目标版本未被 yank。）
- `[profile.dev.package."*"]` 把依赖开到 opt-level 2：nsh 的文本整形、
  ghostty-vt 与 SSH 依赖在 debug 下不优化会拖慢首屏与满屏输出；应用代码
  保持可调试。

### 各 crate 的依赖归属与理由

- `zhimaterm-base`
  - 零 UI 框架：`anyhow`：配置路径的错误链；`chrono`/`log`：diagnostics 的
    运行日志与 panic 报告（ADR-068）；`smol`：`wake::WakingSender` 的通道。
  - Unix `libc`：唤醒管道的自管道。
- `zhimaterm-terminal`
  - `alacritty_terminal`：VT 状态与序列解析（ADR-001），默认后端。
  - `ghostty-vt-sys`：vendored libghostty-vt 的仓内薄绑定（ADR-051），簇宽度
    口径的后端（ADR-060）。构建需要 Zig 0.17.x（PATH 或 `ZIG`），首次联网下载
    `GHOSTTY.lock` 固定的源码包（sha256 校验），离线构建用 `GHOSTTY_SOURCE_DIR`；
    绑定预生成提交，日常构建不需要 bindgen/libclang。
  - `regex`：搜索；`serde`/`serde_json`：转录格式；`smol`：回放与异步等待；
    `log`：libghostty-vt 核心日志转发（ADR-068）。
- `zhimaterm-local`
  - `anyhow`：错误链；`smol`：探针的事件通道。
  - Unix `libc`：PTY 与 cwd 采集。
  - Windows `windows-registry`：WSL 分发版枚举（ADR-021）；`windows-sys` 的
    Console/ToolHelp/PEB 等 feature：ConPTY 调用、进程探针，同时服务
    `pty_probe` 探针二进制（`src/bin/`）。
- `zhimaterm-recording`
  - 零 UI 框架；`chrono`：任务的结束时刻；`zhimaterm-base`：主题 token。
- `zhimaterm-session`
  - `ssh2`（`vendored-openssl`、`openssl-on-win32`）与 `libssh2-sys`：SSH
    传输（ADR-004）；与探针同一版本。
  - `smol`：通道与等待；`anyhow`：错误链；`chrono`/`serde_json`：回滚格式；
    `log`：会话生命周期与 worker panic 的进程日志（ADR-068）。
  - Unix `libc`：`poll.rs` 的多路等待；`socket2`：监听 socket 在 bind 前设
    `SO_REUSEADDR`（ADR-038，运行中删规则后同端口重建不被 TIME_WAIT 挡住；
    Windows 不设，避免端口劫持）。
  - `src/bin/ssh_sftp_probe.rs` 探针归本 crate，按 `#[path]` 复用
    `poll.rs` 并直接链接 `ssh2`/`libssh2-sys`。
- `zhimaterm-connections`
  - `keyring`（`apple-native`、`windows-native`、`sync-secret-service`）：
    OS 安全凭据存储；`uuid` v4：保存连接的条目 id（ADR-018 修订，凭据按 id
    挂钥匙串，条目身份不参与）。
  - `serde`/`serde_json`：`connections.json`；`anyhow`：错误链；零 UI 框架。
- `zhimaterm-ui`
  - `nsh-core`/`nsh-base`：nsh 原语与无样式基础组件；`zhimaterm-base`：
    内置主题与 `UiTokens`；`log`：主题映射失败诊断。
  - 只放设计系统与通用组件，不认识任何业务类型（ADR-072）。
- app（`zhimaterm-app`）
  - `nsh-core`/`nsh-base` + 平台后端：桌面 UI、组件、信号与窗口；`zhimaterm-ui`：
    应用设计系统；`serde`/`serde_json`：设置与工作区；`anyhow`：错误链；
    `log`：启动/退出与视图错误的进程日志（ADR-068）。
  - build-dependency `winresource`：Windows 资源段（图标）。
  - dev `nsh-testing`：无窗口 UI 测试入口。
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
  `cargo test`，三项全绿才算改完。clippy 对本仓代码要求 0 warning；`--all-targets` 不能省，
  否则 `#[cfg(test)]` 里的代码不参与编译与 lint。改了 `#[cfg]` 分支的代码，还需在对应
  平台上过一遍 `cargo check --all-targets`。
- 测试分层：小型单元测试随模块内联（`#[cfg(test)] mod tests`，不需要外部环境，`cargo test` 直接跑）；
  **依赖真实 PTY/sshd 的重量级用例集中在 [`crates/session/src/tests/`](../../crates/session/src/tests/)**，全部 `#[ignore]` 门控：
  - 会话端到端：`cargo test -p zhimaterm-session --lib "tests::session_e2e::ssh" -- --ignored --test-threads=1`（先按 [runbooks/ssh-e2e](../runbooks/ssh-e2e.md) 起 sshd）。
  - WSL 会话端到端：`set ZHIMATERM_WSL_DISTRO=<分发版名> && cargo test wsl_session -- --ignored`（验证进入指定分发版、落在 Linux home、退出即收，ADR-021）。
  - 性能验收：见 [runbooks/perf-acceptance](../runbooks/perf-acceptance.md)（必须 `--release`）。
- 录制流回归：`crates/terminal/src/replay.rs` 按真实读取节奏回放字节流，检查我们自己那层的不变量（快照的段宽自洽、连续快照一致、回看不越界、选区可复制）。默认跑文件内的确定性语料；外部录制（例如 `alacritty_terminal` 自带的 `tests/ref/*/alacritty.recording`）用：

  ```
  ZHIMATERM_RECORDING_DIR=<目录> cargo test -p zhimaterm-terminal --lib replays_external_recordings -- --ignored --nocapture
  ```

  实测：45 段真实录制（956 KB）全部通过，用时约 168 ms。

## 模块划分

见 ADR-007（2026-11-12 修订十一）：强制的分层边界落在 workspace crate，app crate 只装
外壳与视图；根 Cargo.toml 是纯 workspace（无根级 src/）。依赖只允许自上而下，跨 crate 的反向引用由 Cargo 依赖图直接拒绝。

### crate 总览

```
crates/base         zhimaterm-base         叶子与基础层
crates/terminal     zhimaterm-terminal     终端模型（零 UI 框架依赖）
crates/local        zhimaterm-local        本地终端域（PTY/Shell/WSL/探针）
crates/recording    zhimaterm-recording    会话留痕域（任务/操作历史）
crates/session      zhimaterm-session      会话域：内核、传输（SSH 协议/SFTP）、重量级测试与探针
crates/connections  zhimaterm-connections  SSH 连接管理域（不实现 SSH 协议）
crates/ui           zhimaterm-ui           界面层：nsh 设计系统与通用组件（ADR-072）
crates/app          zhimaterm-app          外壳与全部业务视图（workspace 唯一 bin，bin 名 zhimaterm）
```

依赖边：`app → ui → nsh + base`；`app → connections → session → terminal → base`；
`session → local`（只依赖 base，机制保持叶子地位）；`recording` 是只被 app
消费的叶域（操作记录模型）；领域 crate 全部零 UI 框架（ADR-072）。SSH 协议本体（libssh2 会话、认证、pump）在
`zhimaterm-session` 的 `transport::ssh`，连接的表单/保存/钥匙串在
`zhimaterm-connections`。

### 基础层（`crates/base/src/`）

```
config_paths.rs            应用配置目录（主机密钥记录与保存的连接都在这里）
diagnostics.rs             进程诊断：按次运行文件日志、panic hook 与崩溃报告（ADR-068）
font.rs                    字体配置：默认字号、行高比例与候选家族（不测量、不解析字体）
format.rs                  字节数/速率展示的两种口径（KB 指标档与 KiB 文件档），纯函数
input.rs                   跨层输入语义：KeyInput、鼠标手势、快捷键声明（无框架类型）
wake.rs                    唤醒管道：WakeupHandle/WakeupRead/wakeup_pair 与 WakingSender；
                           std+libc 自包含，SFTP 与会话传输共用（断开 sftp → session 反向边）
theme/                     配色方案、内置主题表与 UI token 推导（纯数据，ADR-022/072）
```

### 界面层（`crates/ui/src/`）

```
fonts.rs                   系统字体家族枚举（fontdb）与等宽实测候选
icons.rs                   通用单色 SVG（勾、帮助等）
scale.rs                   设计尺度：字号角色、圆角、间距、控件尺寸、动效 token
theme.rs                   当前主题状态与 nsh token 映射（唯一写入方）
widgets.rs                 按钮、卡片、表单行、弹层外壳、状态点等通用组件
```

### 终端模型（`crates/terminal/src/`）

```
lib.rs                     终端模型：VT 状态、滚动、选区、run 快照
backend/                   终端核心后端：中性契约（TerminalCore trait）与各实现（ADR-050/051）
selection.rs               选区语义：词/行/块选与复制文本（共享层，后端无关）
search.rs                  搜索语义：逐行正则、智能大小写、方向导航（共享层，后端无关）
contract.rs                后端契约测试：同一行为场景跑全部后端（含 resize 差分）
transcript.rs              行转录的格式编解码与逻辑行装配（回滚持久化）
colors.rs                  VT 颜色 → RGB 与颜色查询
input.rs                   输入编码：按键/粘贴/焦点/鼠标手势 → 终端字节（kitty/xterm 口径）
replay.rs                  录制流回归
```

### 本地终端域（`crates/local/src/`）

```
shells.rs                  系统 Shell 候选列表（/etc/shells 或 PATH 探测，ADR-036）
pty/                       自研本地 PTY（ADR-025）：ConPTY/openpty、MSVCRT 引用与退出唤醒
cwd.rs                     本地 shell 工作目录采集（Linux /proc、macOS lsof，ADR-039）
cwd_integration.rs         PowerShell cwd 集成脚本（ADR-070）：prompt 包装、OSC 7、幂等写入
peb.rs                     Windows 跨进程读 PEB：他人 cwd 与完整 argv（#[cfg(windows)]）
wsl.rs                     WSL 分发版枚举与启动命令（ADR-021）；管理命令层（ADR-056）：
                           安装/卸载/设默认/终止/全部关闭/更新、--manage 系列（稀疏/resize/
                           移动/默认用户）、在线候选解析与 /etc/wsl.conf 读写合并、
                           UTF-16LE 输出解码；纯同步子进程包装 + 纯解析，无线程调度
probe/                     本地进程探针（ADR-028）：三平台采集与结束进程、树构建/过滤/端口合并
bin/pty_probe.rs           Windows ConPTY e2e 探针（ADR-025）
```

### 会话留痕域（`crates/recording/src/`）

```
history.rs                 任务/操作的数据模型（ADR-044）；视图在 `crates/app`。
                           SFTP 任务的进度/终态由写入方折算成本域投影类型
```

### 会话域（`crates/session/src/`）

```
lib.rs                     会话协议：命令/事件、目标（本地/SSH）、句柄
worker.rs                  会话 worker：与后端无关的循环、终端模型与回收
agent.rs                   Agent 会话恢复记录（ADR-069）：私有文件、命名契约、恢复模板白名单
agent_hook.rs              Agent hook 状态与 helper（ADR-069 修订）：typed 事件、跨进程锁、总开关
agent_hook_install.rs      Agent hook 显式安装/卸载（ADR-069 修订）：逐工具、Claude/Codex/Grok 合并、OpenCode plugin
record_file.rs             编号记录文件的公共读写：命名契约、BOM 容忍、私有原子写与删除
program_resume.rs          OSC 7577 程序恢复报告：接线扫描骨架，MAC/时间/argv/cwd 校验（ADR-069）
osc.rs                     OSC 增量扫描骨架：按前缀剥序列、跨分片保留半截前缀、超长丢弃（7577 与 7 共用）
osc7.rs                    OSC 7 cwd 上报：接线扫描骨架，file URI 解析为绝对目录（ADR-070）
reconnect.rs               重连计划（ADR-013 修订）的纯状态机
scrollback.rs              本地格回滚持久化：版本化 JSONL 与旧格式回退、文件命名契约（ADR-039/040）
sftp.rs                    SFTP 契约：SftpHandle 命令句柄、任务事件流、远端条目模型
transport/                 传输后端：本地 PTY、SSH 多路复用 pump、跳板桥、端口转发、agent 转发、远端监控
transport/ssh/             SSH 传输（libssh2，ADR-004 修订拆分）：连接装配、认证、pump
transport/local.rs         本地 PTY 传输（默认/用户指定 Shell 与 WSL 分发版的子进程命令）
transport/jump.rs          跳板机回环桥（ADR-020）
transport/sftp_task.rs     SFTP 任务引擎（上传/下载/递归删除状态机 + RemoteFs 抽象）
transport/forward.rs       端口转发：非阻塞监听、SOCKS5 握手、通道↔socket 桥接（ADR-011/038）
transport/agent_forward.rs agent 转发：libssh2 回调的 FFI 与裸通道包装（ADR-012）
transport/monitor.rs       远端监控采集：exec 通道脚本、计数器差值（CPU/内存/磁盘/网速）
transport/poll.rs          SSH 跨平台等待原语：fd+poll（Unix）/ RawSocket+WSAPoll（Windows）；
                           保持 std+libc 自包含，探针二进制按 `#[path]` 复用
tests/support.rs           会话测试共享驱动层：spawn/wait/type_line 的唯一实现
tests/session_e2e.rs       会话端到端：输入、选区、查询应答、SSH/SFTP 全链路（门控）
tests/perf_acceptance.rs   阶段 4 性能与资源验收（门控，见 runbooks/perf-acceptance.md）
bin/ssh_sftp_probe.rs      SSH/SFTP 非阻塞探针（诊断工具，按 `#[path]` 复用 poll.rs）
```

### SSH 连接管理域（`crates/connections/src/`）

```
connect/                   连接准备（ADR-026/048）：
  mod.rs                   共享类型（Field、FormError）与模块入口
  parse.rs                 文本解析：目标串 `[user@]host[:port]`、端口、`~` 展开
  target.rs                保存的连接 → 会话目标（列表直连路径）
connections.rs             保存的连接：按条目 id 读写与原子落盘（不含口令，ADR-048 修订）
forward_rules.rs           运行中转发纯逻辑：端口校验、规则投影、SavedForward 回写
keychain.rs                OS 安全凭据存储：凭据按条目 id 挂钥匙串（ADR-018 修订）
lib.rs                     crate 根：模块声明与对外 re-export
```

表单、连接模态与转发表单渲染在 `crates/app`（ADR-072）。

### 外壳与视图（`crates/app/src/`）

```
lib.rs                     nsh 应用根：建立 AppState、声明主窗口、应用级快捷键
main.rs                    平台入口：诊断、Agent hook CLI 分流与 nsh run_app
state.rs                   外壳状态：标签/分屏、会话事件泵、设置/连接域、主题推送
panes.rs                   标签内分屏树（ADR-014）：分割、关闭、焦点与持久化投影
shell.rs                   顶栏 + 侧栏 + 终端区 + 搜索条 + 主题浮层 + 模态层
terminal.rs                nsh Terminal 的 SnapshotEmulator 适配、几何/图像/链接/光标/回看覆盖层
terminal_geometry.rs       块元素与制表线的格内几何表（ADR-034）
terminal_input.rs          终端按键接管表：nsh 编不对的键转成 KeyInput 交给 worker
icons.rs                   `assets/icons` 单色 SVG 的 include 入口（currentColor 随主题）
sidebar.rs                 会话 / 运行 / SFTP 三段与本地 SFTP 浏览
title_bar.rs               自绘窗口顶栏（隐藏系统标题栏，ADR-057）
modals/                    模态层按域拆分的子模块（分发与共享 helper 在 mod.rs）：
                           settings/ 连接/ WSL/ SFTP/ 转发表单/ 快捷键·主题·历史·确认
settings/                  设置模型、校验与原子落盘（界面在 modals/settings.rs）
workspace.rs               工作区持久化：本地标签与分屏布局（ADR-037/039）
ui_theme.rs                设置字体/主题名 → `zhimaterm-ui` 的适配
```

### 界面层（`crates/ui/src/`）

```
fonts.rs                   系统字体家族枚举（fontdb）与等宽实测候选
icons.rs                   通用单色 SVG（勾、帮助等）
scale.rs                   设计尺度：字号角色、圆角、间距、控件尺寸、动效 token
theme.rs                   当前主题状态与 nsh token 映射（唯一写入方）
widgets.rs                 按钮/图标、分段、行面、卡片与浮层、复选框、空态、
                           键值行、分隔线、Select 弹层外观等通用组件
```

多会话边界：每个标签持有分屏布局树（`panes`），每格是一个独立的会话句柄与画面帧；
`app` 只保存标签、当前格与事件泵，不接触任何终端状态。终端状态只在 worker 内产生与变更，
UI 只消费 `TerminalSnapshot`；nsh `Terminal` 通过 `SnapshotEmulator` 读取快照，
输入字节经 `Session::write` 回到 worker（ADR-072）。

边界约定：字节级输入编码在 worker：方向键、Home/End 依赖 `APP_CURSOR`，焦点上报依赖
`FOCUS_IN_OUT`，鼠标上报依赖 `MOUSE_REPORT_*`/`SGR_MOUSE`，模式只有 worker 持有
（见 ADR-003）。纯文本与 IME 仍由 nsh 的隐藏输入发送；nsh 编不对的键（Kitty CSI u、
Option-as-Alt、修饰编辑键）由 `terminal_input` 的表转成 `KeyInput` 交给 worker，
焦点按窗口/格/搜索/模态的边沿事件上报（ADR-073）。UI 只保留快捷键绑定与需要视图
几何的换算（像素→格、滚轮行数、块元素/图像叠加坐标）。

后续实现必须以需求规格和已接受 ADR 为准；与实现不一致时，应先更新对应文档或新增 ADR，再修改行为。
