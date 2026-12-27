# 跑 SSH 端到端验证

SSH 传输需要一个真实 sshd。这里准备两台**一次性、只监听回环**的测试服务端：

| 端口 | 形态 | 用途 | 认证 |
|---|---|---|---|
| 2222 | 当前用户直接跑 `/usr/sbin/sshd` | 公钥、主机密钥信任 | pubkey（只认临时密钥） |
| 2223 | docker 容器里的 sshd | 密码与键盘交互 | password + keyboard-interactive |

两台都刻意留着不关，方便反复跑门控用例；要清理见文末。

环境形态三选一（都实测过，见 `../archive/ssh-e2e-wsl-tester-verification.md`）：

- Linux/macOS 宿主带 docker：`bash scripts/ssh-e2e-setup-host.sh`
- Windows + WSL（WSL 里装 docker）：WSL 内跑同一条 host 脚本，Windows 侧直连 `127.0.0.1`（镜像回环互通）
- Windows + WSL 无 docker（mirrored 网络）：`bash scripts/ssh-e2e-setup-wsl.sh`，两台 sshd 等价拓扑（宿主 22 被占用、镜像回环与 Linux 侧竞争时 docker 方案跑不了的降级路径）

## 1. 起两台服务端（host 脚本）

```bash
bash scripts/ssh-e2e-setup-host.sh
```

Windows + WSL 无 docker 的机器用等价拓扑（两台 sshd 都在 WSL 内，Windows 侧直连
`127.0.0.1`）：

```powershell
wsl -d <distro> -u root -- bash /mnt/c/path/to/scripts/ssh-e2e-setup-wsl.sh
```

密钥与口令在 WSL 侧 `/tmp/zhimaterm-sshd/` 下（`client_ed25519`、
`password`，均为 600）。Windows 侧引用时把它们复制到本地可读位置：

```powershell
wsl -d <distro> -u root -- bash -lc 'install -m 644 /tmp/zhimaterm-sshd/client_ed25519 /mnt/c/tmp/client_ed25519; install -m 644 /tmp/zhimaterm-sshd/password /mnt/c/tmp/e2e_password'
```

`\\wsl.localhost\<distro>\tmp\zhimaterm-sshd\password` 这类 UNC 路径对 600 权限的文件
会被拒（Windows 侧的访问身份不是 root），所以走复制这一步。

脚本幂等（重跑先停旧实例、重建容器），末尾自检通过即就绪。配置要点：

- 2222 宿主直跑的公钥 sshd：root 环境（WSL 等）放行公钥登录（`prohibit-password`），普通用户宿主保持 `no`；脚本仍保留 `GatewayPorts yes`（历史兼容；远程 `-R` 转发与对应用例已随 ADR-076 退役，当前用例只需要本地 `-L` 转发）。
- 2223 容器不写 `--platform`，跟随本机架构，避免模拟跑 apt。
- 密码服务的口令每次起环境时随机生成，落在 `$D/password`（600 权限），不写死在
  仓库里；重跑脚本会重新生成，旧的 `$D` 目录删掉即失效。

排障时看这里（脚本已处理，理解行为的两个知识点）：

- 宿主机端口是 docker 代理在监听，容器里 sshd 可能还在装包：要等日志出现
  `Server listening` 才算就绪。
- 开启键盘交互必须写进 include 目录：sshd_config 是"先出现的值生效"，
  Debian 默认配置里第 12 行 `Include /etc/ssh/sshd_config.d/*.conf`
  早于第 64 行的 `KbdInteractiveAuthentication no`，追加到文件末尾不生效。

## 2. 跑门控用例

```bash
D=/tmp/zhimaterm-sshd
ZHIMATERM_SSH_HOST=127.0.0.1 \
ZHIMATERM_SSH_PORT=2222 ZHIMATERM_SSH_USER="$(whoami)" ZHIMATERM_SSH_KEY=$D/client_ed25519 \
ZHIMATERM_SSH_PASSWORD_PORT=2223 ZHIMATERM_SSH_PASSWORD_USER=tester \
ZHIMATERM_SSH_PASSWORD="$(cat $D/password)" \
  cargo test -p zhimaterm-session --lib "tests::session_e2e::ssh" -- --ignored --nocapture --test-threads=1
```

密码服务的口令由起环境的脚本随机生成，落在 `$D/password`（600 权限），不写死在
仓库里——仓库里的明文口令会被 secret scanner 当成泄漏。换环境后旧的 `$D`
目录一起删（见 §4），口令即失效。

用例自己把 `ZHIMATERM_CONFIG_DIR` 指到临时目录，不会碰真实的主机密钥记录。

2026-12-24（SSH 栈迁移到 russh 后的复跑，Windows 宿主 + WSL 内两台 sshd）：下表 13 项
一次跑到全绿。迁移没有改动这些用例的驱动面（`Session` / `SftpHandle`），它们就是换栈
的回归网；结果与数字记在 [ADR-077](../decisions/077-ssh-stack-russh.md) 的验证记录。
同日收尾修订（取消语义、`RemotePath`、SFTP 预算归属等）之后又完整复跑过一次，同样
13 项全绿。

2026-12-27（ADR-078 核心能力原生化之后，Windows 宿主 + WSL 内两台 sshd，`--test-threads=1`）：
15 项全绿。新增两项是 ghostty 后端原生事件的全链路——它们只能在这里验证，Windows
本地会话的 ConPTY 不转发程序输出的 OSC（见 `platform-verification.md`）：

| 用例 | 验证点 |
|---|---|
| `ghostty_native_events_reach_the_session_events` | 远端一条 `printf` 发出 OSC 777 / 9;4 / 133 / 22，经 SSH 原样到核心，再由 worker 透传成 `Notify` / `Progress` / `CommandMarks` / `Pointer` 四类控制事件（标题与正文逐字比对） |
| `jump_mark_navigates_prompt_history_through_the_session` | 远端 shell 的 OSC 133 标记到核心后，「上一个提示符」把视口滚回标记行，「下一个」越过最新提示符回到底部 |

覆盖到的行为：

| 用例 | 验证点 |
|---|---|
| `ssh_session_runs_a_remote_shell` | 两段式主机信任：首次确认指纹（关闭首握手→落盘→重新连接）→ 公钥认证 → 远端命令 → resize 传到远端 → 二次连接免确认 |
| `recorded_host_key_change_asks_and_replaces_on_accept` / `…_aborts_when_declined` | 指纹变化弹警示确认：「信任新密钥并连接」才替换记录并重新连接，取消/拒绝则中止 |
| `sftp_directory_operations_work_alongside_the_shell` | realpath/readdir/stat/mkdir/rmdir/unlink 与 shell 在同一会话上交替；rename 目标冲突报错且既有目录不被覆盖 |
| `sftp_upload_and_download_round_trip` | 300 KB 上传（新文件临时文件 + rename 提交）→ 下载逐字节比对；未确认覆盖报冲突；确认覆盖直写目标（ADR-076）；远端临时文件清理干净 |
| `sftp_upload_cancel_reaches_a_terminal_state` | 8 MB 上传取消 → 取消终态，远端不留目标文件 |
| `shell_exit_closes_the_session_and_sftp` | shell 退出即结束整个会话：SFTP 一并关闭、退出归类 ShellExit、句柄立即报「已关闭」（ADR-005） |
| `dropping_the_sftp_handle_keeps_the_shell_alive` | 丢弃全部 SFTP 句柄后 shell 继续可用 |
| `password_authentication_reaches_a_remote_shell` | 「密码」项走键盘交互成功（服务端日志 `Accepted keyboard-interactive/pam`） |
| `wrong_password_lists_every_attempted_method` | 错误口令时键盘交互与 password 各自报原因 |
| `stacked_credentials_fall_through_to_the_key` | 素材叠加：agent+私钥+密码同时提供时按顺序落到可用者（ADR-010） |
| `stacked_failures_report_each_credential` | 叠层全败时逐项报原因，不静默降级 |
| `local_forward_carries_the_remote_banner` | -L 本地转发：经转发端口取回 sshd banner（ADR-011） |

## 3. 手动验证界面

弹窗默认是已保存连接的列表（ADR-048），先进「新建连接」才有表单；认证信息
（agent / 私钥 / 密码）是叠加关系，不互斥（ADR-010）。

- 左侧栏顶部动作行的 SSH 图标 →「新建连接」：主机 `127.0.0.1` / 端口 `2222` / 当前用户名，
  认证信息加私钥文件 `/tmp/zhimaterm-sshd/client_ed25519`，点「保存」回列表，
  再点该行「连接」：应弹主机密钥确认（首次握手被主动关闭后重新连接），确认后进入远端 shell。
  侧栏行标题在无 OSC 标题/工作目录时以来源 `user@127.0.0.1:2222` 兜底；关闭确认的来源行也显示它。
- 同一表单填 `127.0.0.1` / `2223` / `tester` + 密码（`cat /tmp/zhimaterm-sshd/password`），
  保存后回列表点「连接」应直接连上（agent 开关默认开，找不到 agent 时只是失败信息里说明，
  不影响密码路）。只有密码且未记住的条目点「连接」应先弹连接前密码框；认证失败不再在连接期追问。
- 复现「指纹变化」：改掉受管记录（macOS 上是
  `~/Library/Application Support/Zhimaterm/known_hosts`）里那条密钥再连一次，
  应弹警示文案更强的确认浮层（按钮「信任新密钥并连接」）：确认后替换记录并重新连接，
  取消则中止连接。
- 保存表单只应有「认证 / 转发 / 高级」三个 tab；转发页只能编辑本地转发规则；
  旧 `connections.json` 里的跳板、`forward_agent`、`reconnect_attempts` 和远程/动态转发规则
  在加载时直接忽略、保存后不再写出。
- `LANG` / `COLORTERM`（ADR-019/032/076）：连上后 `echo $LANG` / `echo $COLORTERM`。
  容器 sshd 是 Debian 默认的 `AcceptEnv LANG LC_*`，`LANG` 应可见（客户端尽力下发、
  不再展示 applied 角标）；`COLORTERM` 应为空（被拒是预期，连接不受影响），
  若在容器 sshd_config 里追加 `AcceptEnv COLORTERM` 并重启 sshd，再连应为 `truecolor`。

## 4. 清理

```bash
[ -f /tmp/zhimaterm-sshd/sshd.pid ] && kill "$(cat /tmp/zhimaterm-sshd/sshd.pid)"
rm -rf /tmp/zhimaterm-sshd /tmp/zhimaterm-ssh-test-*
docker rm -f zhimaterm-sshd-pw
```

## 已知噪声

- 非 root 用户跑 sshd 时日志里会有 `Attempt to write login records by non-root user (aborting)`，
  不影响会话。
- 容器测试用户与口令（`tester` 与 `$D/password` 里的随机口令）只用于回环上的临时服务端，不要复用到任何真实环境。
