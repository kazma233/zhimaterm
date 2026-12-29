# ADR-077：SSH 传输层迁移到 russh + russh-sftp

状态：已接受（2026-12-24）；已随 [ADR-079](079-remove-ssh-sftp.md) 失效（2026-12-28，russh 栈已整体移除）。取代 [ADR-004](004-ssh-session-transport.md) 的 libssh2 路线与
[ADR-006](006-windows-openssl-build.md) 的 OpenSSL 构建决策；ADR-001/002/005/007/010/011/
013/019 中与底层库绑定的机制在各自文内的修订段标注，不改写历史。

## 背景

ADR-004 把 SSH 传输层定在 `ssh2`/libssh2，ADR-006 据此否决了 russh（依据是 Tabby 2025 年
迁移后的兼容性回归）。[ADR-076](076-downgrade-scope-and-connection-concessions.md) 收缩
SSH/SFTP 范围时把「下一版底层栈选型」留作独立决策。迁移前对两条栈做过一轮核对
（2026-12-23，事实取自 crates.io、两仓提交记录、issue 正文与 OSV）：

- **能力面**：ADR-076 之后的全部需求（握手、两段式主机信任、agent / 私钥 / 键盘交互 /
  密码叠加、keepalive、压缩、`-L` 本地转发、SFTP v3 目录操作与单文件传输、取消与超时）
  在 russh 0.67.1 + russh-sftp 4.0.0 上逐项有对应 API，并且多出 posix-rename、fsync、
  协议级键盘交互与 rekey 时的主机密钥复核。
- **libssh2 路线在本仓的绕行成本**（都是换栈后直接删除的代码）：
  - `transport/poll.rs`：Windows 没有可等的 fd，手写 `WSAPoll` 声明与 socketpair 模拟；
  - 唤醒管道（`base::wake`）：poll 等不到 smol 通道，另起一根管道并把「字段顺序决定
    退出时序」写成硬约束（ADR-005）；
  - `finish_session` 必须先掐断 socket：ssh2-rs 在 drop 句柄时切回阻塞模式，无响应连接上
    收尾会挂住 pump（ADR-005 阶段 4）；
  - agent 认证手搓：`userauth_agent` 在非阻塞续传时 SIGSEGV（ADR-010）；
  - readdir 手搓：绑定层用宿主 `Path::join` 拼远端路径，Windows 会插 `\`；
  - 构建链：vendored OpenSSL 要求 Windows 装 Strawberry Perl（ADR-006）；绑定层不暴露
    posix-rename。
- **维护**：russh 仓库在 warp-tech 组织下，近 90 天约 76 次提交（Eugeny 52 次），
  2026-10-04 至 12-22 发布 12 个版本；russh-sftp 为单维护者项目，不依赖 russh，只吃
  tokio 流。OSV 上 russh 累计 35 条通告，其中约 14 条集中在 2026-04～11（含客户端相关的
  预认证 panic、无界分配与静默挂起），核对时均已修复；0.66.0 的提交另引用两条尚未公开的
  GHSA。OSV 不覆盖 libssh2 的 C 层通告，两边的数字不可直接比较。
- **已知未解问题**（见「上游已知问题与规避」）：russh #866 / #806 / #833 / #882 / #329，
  russh-sftp #118。

## 决策

### 依赖

- SSH 协议本体用 `russh =0.67.1`（默认算法集：与 OpenSSH 同宽的安全算法 + 可选遗留算法），
  SFTP 用 `russh-sftp =4.0.0`（`raw-string`：远端路径按原始字节往返，不假设 UTF-8），
  两者精确锁定（[development.md](../context/development.md)「版本与工具链」）。
- 移除 `ssh2`、`libssh2-sys` 与 vendored OpenSSL。加密后端随 russh 默认的 aws-lc-rs，
  由 `aws-lc-sys` 在构建期用自己的 cc 构建器编译 C（Windows 上需要 MSVC C++ 生成工具）；
  Windows x86-64 还需要 NASM 汇编器，或设 `AWS_LC_SYS_PREBUILT_NASM=1` 改用 crate 内的
  预编译汇编对象。不再需要 Perl、OpenSSL 源码构建与 CMake（cmake 构建器只在强制
  `AWS_LC_SYS_CMAKE_BUILDER=1`、bindgen / FIPS 或 `NO_ASM` 时才会被选到）；绑定用 crate
  预生成的版本，不需要 bindgen/libclang。

### 运行时边界

- 每个 SSH 会话仍是一条专属 pump 线程（名称不变），线程内是一个 tokio current-thread
  运行时；russh 会话、通道、SFTP 会话与全部异步任务都只在这条线程上被驱动。
- 这是 [requirements §2](../context/requirements.md)「Tokio 只允许限制在专属 worker 内」
  的落地形态：应用其余部分（worker、UI）继续用 smol，两套运行时只经 smol 通道桥接，
  tokio 上下文不出 pump 线程。不全局替换 smol。
- **运行时的创建、连接期与运行期都在 pump 线程内**。worker 只在连接期经通道代答主机密钥
  确认，然后接走传输层。
  - 这条约束是实测出来的：早先把运行时建在 worker 线程、连接完再交给 pump，结果会话
    只写得出去、永远读不回来——tokio 的 IO / 定时器驱动留在原线程，移交给 pump 之后
    定时器不再触发、socket 不再唤醒。运行时跨线程搬移不是「允许但慢」，是**直接失效**，
    因此连接期一并搬进 pump 线程。

### 会话所有权与接缝不变

- ADR-004 的传输层接缝零改动：worker 只看到 `Transport` 的读端、写端与 `Control`，以及
  连接期附带产物（`SessionExtras`）。迁移面限制在 `crates/session/src/transport/` 内。
- 会话终态仍由 pump 写入共享状态、`poll_exit` 单点提问（ADR-005 最终形态）。

### 调度模型：从轮转改为结构化并发

- 原 pump 是「非阻塞 + poll + 固定顺序轮转」：每轮手工排空命令、推进任务、读写通道、
  再等 socket。新 pump 是一个 `select!` 主循环加一组由它持有的任务（`JoinSet`）：
  shell 读、shell 写、监控、每条转发规则与每条转发连接、每个 SFTP 传输任务各是一个任务。
  SFTP 的请求-响应型命令（列目录、stat 等）仍在命令分支里就地 `await`，但各有 5 秒预算
  （一次网络往返量级）——沿用 ADR-005 的既定口径，不把慢服务器的目录命令变成主循环的
  无界阻塞。取消命令也走这条分支，所以「建立子系统」那条链路同样必须整段有上限
  （见下）。
- 终止只走一条路：主循环得出会话终态时触发取消令牌并返回，线程随即将运行时释放——
  所有任务、通道与 socket 随之释放，不再需要「先掐 socket 再 drop」的收尾规则。
  「确定性」指释放由运行时负责、不靠各任务的退出顺序；收尾里唯一的等待点是给服务端的
  告别包，它有 1 秒上限（送不出去不影响终态，socket 照常关闭）。
- 背压语义保持：pump → worker 仍是有界队列（队列满即等待），shell 读端不会无限堆积。
- 建立 SFTP 子系统的整条链路共用一份 5 秒上限（开通道 → 请求子系统 → 等回执 →
  版本协商）。只给其中几步设限会让「5 秒」实际变成「5 秒加一个无上限」，而这条等待就在
  主循环里——它卡住时取消命令也进不来。监控 exec 通道的回执等待同样在 5 秒预算内。

### 传输任务

- 任务状态机（探针 → 流 → 提交）与传输临时文件策略（GLOSSARY「传输临时文件」）不变，
  `RemoteFs` 改为异步、路径改走 `RemotePath`；内存桩单测继续守住冲突、覆盖、提交与清理
  规则，驱动层（取消、会话结束、判死、事件流关闭）也有用例。
- **每个传输任务独占自己的远端文件句柄**。原实现全会话共用一个「当前打开文件」槽，
  两个任务并发时会互相顶掉对方的句柄；新实现按任务各开各的句柄，这个隐患随之消失。
- 取消：取消通知到达后，在途的一步先给 500 ms 自然完成（健康连接上它在毫秒内结束，
  也避免无故丢弃等待中的写入）。**这一步若在宽限内走到终态，就认它的结果**——小文件
  与传输末段的提交常常落在这里，把它当成取消会报「已取消」并去删一个已经 rename 走的
  临时文件，而事实是文件已经传完。只有它没到终态时才中断并清理；清理自身再限时
  500 ms，保证「可读写时 2 秒内到终态」（requirements §8）。
- 超时：任务的单步推进连续 10 秒未完成即失败终态、不关闭会话（ADR-076 口径不变）。
  russh-sftp 自带的每请求超时只作兜底，调大到 120 秒，避免慢链路上流水线排队被误判
  （russh-sftp #118）；判死权威仍是任务级规则。

### 主机信任与认证

- 两段式主机信任不变（ADR-002/076）。校验点移到 russh 的 `check_server_key` 回调：
  russh 先验证握手签名再调用它，未通过就不会发出任何认证素材；未知或变化时该次连接
  以带外错误结束，由 worker 交 UI 确认后重新发起。
- 受管 `known_hosts` 的解析与比对不再依赖 libssh2：行格式仍是
  `{record_name} {algorithm} {base64(key)} zhimaterm`，比对规则是「同主机任一行同算法同
  密钥即匹配；有该主机的行但都不匹配即变化；一行都没有即未知」。
- 认证叠加顺序与逐项报错不变（ADR-010）。服务端方法列表改由 `authenticate_none` 的失败
  回执取得；键盘交互改为协议级 start / respond 循环，仍统一用已填口令回答每个提问，
  不向 UI 转发。私钥不再需要 `.pub` 旁车文件（russh 从私钥自身取公钥）。
- agent 发现顺序沿用既有实现：Windows 先 OpenSSH 代理的命名管道，再 Pageant；
  Unix 走 `SSH_AUTH_SOCK`。找不到 agent 仍只是失败信息里的一项。
- 连接期不挂跨 `.await` 的阶段 span（ADR-075 §5）：`ssh_open` / `auth` 两个阶段改在边界
  打事件（`ssh.open_attempt`、`ssh.open_awaiting_trust`、`ssh.handshake_done`、
  `ssh.auth_methods`、`ssh.auth_attempt`、`ssh.auth_ok` 等）。认证阶段内部有十几次 await，
  等用户答复主机密钥的时长还不可控——把守卫挂在这些点上会污染同线程其他任务的行。

### keepalive 与压缩

- keepalive 映射到 russh 的 `keepalive_interval` + `keepalive_max = 2`：连续 3 个间隔没有
  入向数据判死，与 ADR-013 的时长口径一致；判据从「socket 可读」变为 russh 自己的
  「keepalive 无应答计数」。
- 压缩开启时把 `zlib@openssh.com` 排到协商列表首位（russh 的预设不会主动协商压缩）。
- 交互式连接开启 `TCP_NODELAY`，与 OpenSSH 的交互会话一致。

### 监控通道

- 监控 exec 通道改由 pump 异步建立。原来它在连接期建立、最多占 5 秒预算才开始 pump，
  现在不再拖慢 shell 就绪；失败仍以 `MonitorEvent::Failed` 上报。

## 上游已知问题与规避

实现里按下面的约束写，规避不散落在业务代码里：

| 上游问题 | 约束 |
|---|---|
| russh #866：对端窗口为 0 时挂起的写，在通道关闭或连接结束后不醒 | 所有对通道的写都与「会话结束」令牌 `select!`——shell 写、转发中继、传输任务的写与 **resize 的 `window_change`** 都配对，后者另有 500 ms 上限 |
| russh #806：对端关闭仍有待发数据的通道后会话停止发送 | 不用 `Handle::data`，数据只经通道的 writer 路径 |
| russh #329：`channel_open_direct_tcpip` 没有内置超时 | 转发通道的打开外层套 5 秒预算 |
| russh #833：等待会话队列时被取消的写会丢窗口额度 | 取消先给在途一步宽限期（见「传输任务」） |
| russh #882：无人消费的通道会停住对端 | 与原 pump 的有界背压同构，不新增规避；记录为已知约束 |
| russh-sftp #118：慢链路上流水线请求被每请求超时误判 | 每请求超时调大，任务级 10 秒规则为权威 |

## 后果

- **构建链**：Windows 不再需要 Perl 与 OpenSSL 源码构建（ADR-006 退役）；换成 aws-lc-sys
  自带的 cc 构建器（实测：PATH 上没有 CMake 也能构建通过），x64 需要 NASM，或用
  `AWS_LC_SYS_PREBUILT_NASM=1` 改用 crate 内的预编译汇编对象（实测两条路都能过）。
  Zig 依赖不变。
- **构建耗时**（2026-12-24 实测，Windows 11 / Ryzen 7 3800X / 16 逻辑核，两边都用同一个
  `GHOSTTY_SOURCE_DIR`、各自全新的 `--target-dir`、`cargo build --bin zhimaterm`）：

  | 指标 | 旧栈（libssh2） | 新栈（russh） |
  |---|---|---|
  | debug 全量（首测/复测） | 716.2 s / 734.8 s | 205.1 s |
  | release 全量 | 784.3 s | 293.1 s |
  | debug 增量（改 `session/lib.rs` 后） | 9.22 s | 10.37 s |
  | debug 无改动重跑 | 0.90 s | 1.03 s |
  | crate 数 | 365 | 457 |
  | debug target 体积 | 4.51 GB | 5.12 GB |

  旧栈的首次构建几乎全部是 OpenSSL 的 C 编译：单独构建 `openssl-sys` 一次就要 716 s，
  它是旧构建的唯一关键路径。换栈后原生部分只剩 aws-lc（单独 33.9 s），首建快 3.5 倍；
  代价是 crate 数 +92（多 0.6 GB target）与增量构建约 +1 s（编译单元变多的正常代价）。
- **依赖图**：`Cargo.lock` 的包数从 777 增到 852（RustCrypto 家族与 tokio，按三平台
  合并计数）；原生编译单元从「OpenSSL + libssh2 + zlib」收缩为「aws-lc」。
- **删除**：`transport/poll.rs`、`transport/tests.rs`、`base::wake`、探针二进制
  `zhimaterm-ssh-sftp-probe`（它的使命——验证 libssh2 的可行性——已完成）。
- **用户可见的行为差异**：
  - 监控通道不再占用连接期（见上）；
  - 取消时在途分块有最多 500 ms 的宽限；这一步若已提交成功，终态是「已完成」而不是
    「已取消」（见「传输任务」）；
  - shell 通道上的 stderr 扩展数据并入输出流（原实现不读扩展通道，带 PTY 的会话两者
    实际等价）；
  - `mkdir` 的权限改为先按服务端默认创建、再尽力设为请求的 mode；
  - 远端文件名按原始字节往返（`russh-sftp` 的 `raw-string`）：非 UTF-8 的名字可以正常
    列目录、重命名与增删，名称只在展示时做有损转换。上传时本地文件名同样按原始字节
    当远端名字用（Unix 取字节，Windows 取 WTF-8）。
- **测试**：门控 e2e 与性能验收用例经 `Session` / `SftpHandle` 驱动，作为迁移的回归网。
  迁移期间为让黑洞代理适配两段式主机信任、并按 russh 栈的新基线重测交互延迟，用例本体
  有过调整（黑洞代理改为持续 accept、交互判据先预热首帧冷启动）；性能基线按 russh 栈
  重新记录。
- **两处容易复发的实现约束**（迁移期各踩过一次，代码里都有对应注释）：
  - 运行时的创建、连接期与运行期必须同线程（见「运行时边界」），不能「先建后移交」；
  - 会话终态必须先写进共享状态，再放掉 pump 侧的输出流发送句柄。否则 worker 会先看到
    输出流 EOF，把「远端 Shell 已退出」报成「Shell 输出流已关闭」——这是跨线程竞态，
    单跑一次常常看不出来。

## 验证

见文末「验证记录」。

## 相关

- [ADR-004](004-ssh-session-transport.md)：传输层接缝（接缝不变，pump 实现改写）
- [ADR-005](005-sftp-subsystem-and-session-lifecycle.md)：SFTP 与会话生命周期
- [ADR-006](006-windows-openssl-build.md)：被本决策取代
- [ADR-076](076-downgrade-scope-and-connection-concessions.md)：迁移所依据的范围收缩
- [runbooks/ssh-e2e.md](../runbooks/ssh-e2e.md)（已随 ADR-079 删除）、[runbooks/perf-acceptance.md](../runbooks/perf-acceptance.md)

## 验证记录

迁移完成于 2026-12-24，全部在 Windows 11 + WSL 里的 sshd（`127.0.0.1:2222/2223`，见
[runbooks/ssh-e2e.md](../runbooks/ssh-e2e.md)（已随 ADR-079 删除））上实跑。

**单元测试**（`cargo test -p zhimaterm-session --lib`）：135 passed / 0 failed / 26 ignored。
覆盖 SFTP 任务状态机（冲突、覆盖、提交、清理、10 秒超时、取消宽限）、驱动层（取消时
宽限步完成即认结果、宽限步未完成转清理、会话结束优先、事件流关闭仍清理、单步判死）、
临时文件策略（含非 UTF-8 远端名的原始字节）、`RemotePath` 的 POSIX 拼接与父子边界、
监控与转发、连接预算与 `within` 的超时文案。

**门控 e2e**（`ZHIMATERM_SSH_*`，`--ignored --test-threads=1`）：13 项全绿——
远端 shell 往返与 resize、密码认证、键盘交互、两段式主机信任（未知主机 / 已记录主机
密钥变化，接受与拒绝两条路）、本地 `-L` 转发、SFTP 目录操作、上传下载往返、上传取消、
shell 退出即结束会话（SFTP 随即失效）、丢弃 SFTP 句柄不关 shell。

**性能验收**（`ZHIMATERM_PERF=1 --release`，见
[runbooks/perf-acceptance.md](../archive/ssh-era-perf-acceptance.md) §3.7）：7 项全绿。

- 8 会话并发（4 SSH + 4 本地）：spawn 1.57ms、全部跑完标记命令 2.59s。
- 1 GiB 上传期间另一个会话按键回显：最大 22.5ms（上限 50ms）、取消到终态 44.3ms
  （上限 2s）、稳态吞吐 311.2 MiB/s。
- 连接黑洞后任务失败终态 10.0017s（内部 10 秒规则），会话不被关闭；终态文案带残留
  临时文件路径。
- 100 会话循环：子进程 0 → 0、fd 134 → 134。
- `perf_input_p95_under_flood`：P95 47.1ms（上限 50ms）通过；它测的是**本地会话**
  （不经过 SSH 传输），与本次迁移无关，但同样贴着上限。

**收尾后修订（同日）**：为修掉评审发现的问题，改动了取消语义、SFTP 子系统预算归属、
远端路径类型（`RemotePath`）、通道回执原语、连接期 span、认证与传输的多处结构。
修订之后完整复跑了门控 e2e（13 项全绿）与性能验收（7 项全绿，上面记录的就是本次
数字），单元测试与 `cargo test --workspace` 同样全绿。

**收尾检查**：`cargo fmt`、`cargo clippy --workspace --all-targets`（本仓代码 0 warning）、
`cargo test --workspace` 全绿。

**未验证**：macOS 与 Linux 上的构建与 e2e（本机只有 Windows；`#[cfg(unix)]` 分支按
`cargo check` 的编译结果为准，未经运行验证）。
