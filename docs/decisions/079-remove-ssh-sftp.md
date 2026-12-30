# ADR-079：移除 SSH/SFTP，聚焦本地终端

状态：已接受（2026-12-28）

## 背景

产品方向调整（仓库所有者 2026-12-28 决策）：ZhimaTerm 收缩为纯本地终端
（Windows 含 WSL 分发版会话），移除 SSH 远程终端、SFTP、SSH 端口转发、
远端监控与 SSH 连接管理（连接表单、保存连接、钥匙串）。SSH 域此前已经历
多轮收缩（跳板机 ADR-020、远程/动态转发 ADR-038、自动重连 ADR-013、目录
树传输 ADR-076），剩余面的维护成本——russh + aws-lc-sys 构建链、Windows
构建的 NASM/MSVC C++ 门槛、两套传输语义并存——与其在产品中的占比不再
匹配，故整体移除而不是继续收缩。

## 决策

### 1. 删除范围（域级整删）

- `crates/connections` 整 crate：连接表单状态机（`connect/`）、保存连接
  与 `connections.json` 持久化（`connections.rs`）、OS 钥匙串
  （`keychain.rs`）、转发规则草稿（`forward_draft.rs`）。
- `crates/recording` 整 crate：唯一写入方是 SFTP 操作历史（ADR-066 退役
  输出日志后无第二个消费方，ADR-007 修订十三），SFTP 删除后即死码。
- `session` 的 SSH/SFTP 传输面：`transport/ssh/`（pump、认证素材叠加、
  受管 known_hosts）、`sftp.rs` 命令契约、`sftp_task.rs`/`sftp_temp.rs`/
  `sftp_error.rs`、`forward.rs`（本地端口转发）、`monitor.rs`（远端监控），
  及 e2e/perf 中的 SSH 门控用例。
- app 的 SSH/SFTP UI 面：`views/sftp_panel.rs`、`views/history.rs`、
  连接模态编排、侧栏 SFTP 段与 SSH 入口、SSH 资源监控/转发摘要渲染、
  死会话 `R` 手动重连、主机密钥确认 UI、macOS 菜单 SFTP 项与
  `ToggleSftp` 快捷键。
- ui 的密码输入特性：`Dialog::secret` 与输入框 `secret_stored`/reveal
  （唯一调用方随 connections 删除）。

### 2. 保留并简化

worker 内核、`transport/local`、scrollback、OSC 扫描、program_resume
（OSC 7577）、Agent 恢复域原样保留。`SessionTarget` 收敛为 `Local` 单
变体（WSL 仍是本地格语义，ADR-021）；kitty 图像介质门控随之恒全开。

### 3. 依赖收缩

russh、russh-sftp、tokio、tokio-util、socket2(unix)、keyring、uuid 出仓。
sha2/base64/hex/getrandom **保留**——它们服务本地 OSC 7577 恢复协议与
回滚快照，不是 SSH 专属。Windows 构建从此不再需要 NASM 与 MSVC C++
生成工具。

### 4. 行为口径收缩

keepalive、主机密钥两段式确认、连接前密码框、SSH 资源监控与转发摘要、
SFTP 段与 `⌘⇧S` 全部移除；左侧栏回到「会话 / 运行」两段（2026-12-29
ADR-080 再修订：左栏收为纯会话列表，运行信息回到右侧停靠面板）；死会话（shell
退出）直接关闭，无重连概念。关闭确认只剩本地口径：备用屏全屏程序与
PTY 前台子程序。

### 5. Windows 平台边界重述

Windows 不支持 kitty 图像：本地与 WSL 会话的系统 conhost 不转发 APC
（ADR-065 修订段 3/6），此前该平台唯一可用通道（SSH 会话直连核心）随本
ADR 移除。ADR-078 的「Windows 验收走 SSH 会话」口径失效，通知 / 进度 /
命令标记 / 指针形状与 kitty 图像的验收在 macOS / Linux 进行。

### 6. 遗留数据不迁移不清理

`connections.json` 与受管 `known_hosts` 留在配置目录（删除后无人读取，
循 ADR-066「既有文件不主动清理」先例）；OS 钥匙串中 service=`zhimaterm`
的凭据条目无法枚举删除（keyring 无枚举 API，条目 id 列表恰在被删的
connections.json 里），由用户自行清理。

### 7. 被取代的决策

002（SSH 信任凭据与 SFTP 安全）、004（SSH 传输层接缝）、005（SFTP 子系
统与生命周期）、010（认证素材叠加）、011（端口转发）、013（keepalive 与
重连）、018（钥匙串）、019（下发 LANG）、026（连接表单深化）、048（连接
弹窗列表）、073（SSH 连接行为设置）、076（降级与让步）、077（russh 栈）
的 SSH/SFTP 决策面整体失效（006/012/020/038 此前已退役）；031 的
「ZhimaTerm 是 SSH 客户端」口径句失效。

## 后果

- workspace crate 成员 8 → 6（connections、recording 出仓）；依赖边
  `app → connections → session` 与 `app → recording` 消失，现行图为
  `app → session → terminal → base`、`app → ui → base`、`session → local`
  （ADR-007 修订十七）。
- **crate 结构不合并**：剩余 6 crate 各自拥有独立关注点（base 语义、
  terminal 模型、local 本地机制、session 会话内核、ui 界面基础、app 外
  壳）；session 与 local 的分界（会话内核 vs PTY 机制）仍有真实契约支撑
  （worker 与终端语义的独立可测性、本地机制叶子地位），合并只省 manifest
  不省复杂度。
- 性能验收收缩为本地口径（8 并发本地会话、刷屏 P95、resize；SFTP 传输
  与黑洞代理项删除，requirements §6）。
- 界面删除不引入占位空态：侧栏 SFTP 段、SSH 新建入口、相关快捷键一并
  撤除，不留「已下线」提示。

## 验证

- 收尾检查三项全绿（fmt / clippy / test）；Windows 实机
  `cargo check --all-targets`；macOS / Linux 项记入
  platform-verification.md。
- 需求规格同步修订：§5/§6 整节删除，§1–§4、§7–§10 局部改写（随后重编号为 §1–§8）。
