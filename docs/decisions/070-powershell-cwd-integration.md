# ADR-070：PowerShell 工作目录同步（OSC 7）

状态：已接受（2026-12-04）。修订 ADR-039 §B 的 PowerShell 边界；不改变
其他平台/其他 shell 的 PEB 采集路线。

## 背景

ADR-039 选择宿主侧读进程 cwd：Linux `/proc`、macOS `lsof`、Windows PEB。
Windows PowerShell 的 `Set-Location` 只改 runspace 的 `$PWD`，不改进程
CurrentDirectory；之后启动外部程序也不回写。因此 PEB 对 PowerShell 会话
只能读到启动目录，`cd` 后退出无法恢复。

业内（Windows Terminal、VS Code 终端、WezTerm/kitty 的 OSC 7）都用
**shell 自己上报当前目录**解决：PowerShell 可以包装 `prompt`，每次提示符
前发 `OSC 7;file://...`。本仓不引入 shell 配置修改，改为会话级注入。

`cmd.exe` 的 `cd` 会更新进程 CurrentDirectory，PEB 采集本来就能读到；
它不需要、也不会加载本集成脚本。其他 shell 同理保持 ADR-039 的路线。

## 决策

1. **默认开启、仅 Windows 可视**：设置「新会话 → PowerShell 工作目录同步」
   （`powershell_cwd_integration`）默认开，用户可显式关闭；只影响新开的
   本地会话。默认开是产品取舍：PowerShell 的 cwd 恢复只有这一条可用通道，
   而集成不修改 profile、只影响会话启动目录。
2. **不修改 `$PROFILE`**：本地 PowerShell 启动时追加
   `-NoExit -ExecutionPolicy Bypass -File <config>/shell-integration/powershell-cwd.ps1`；
   脚本只包装当前 `prompt`，保留用户原有提示符函数。脚本内容 ASCII，
   因为 Windows PowerShell 5.1 读取无 BOM UTF-8 时按 ANSI 解析。
3. **只上报 FileSystem provider**：脚本在非文件系统 location（Registry 等）
   不发 OSC 7；URI 由 .NET `Uri.AbsoluteUri` 生成，空格/非 ASCII 自动百分号
   编码。
4. **终端侧接收**：worker 只在本轮设置开启且为本地会话时启用 OSC 7 扫描
   （WSL 会话属于本地会话：不注入脚本，但程序自己上报、且解析出的宿主侧
   绝对目录存在时同样生效；**WSL 的 Linux 路径不会因此持久化或恢复，WSL
   cwd 仍固定从 `--cd ~` 启动，边界见 ADR-039 2026-12-05 修订**）；在 VT
   核心前剥掉序列，解析 `file://` URL（兼容空 host/localhost/UNC），
   只接受存在的绝对目录。收到任一合法 OSC 7 后该会话的 cwd 以 OSC 7 为准，
   停止 PEB 采样，避免 PowerShell 启动目录把真实目录覆盖回去。
5. **信任边界**：OSC 7 未鉴权，任何前台程序都能伪造；因此只用于本地会话，
   且仅影响「重启后 shell 的启动目录」，不执行任何命令。默认开启意味着
   用户接受这一低风险通道；设置关闭时扫描器不启用，序列按未知 OSC 交给
   VT 核心忽略。

## 后果

- 默认开启后，Windows PowerShell 的 `cd → 退出 → 重启` 能恢复目录；用户
  关闭或使用其他 shell 时仍按 ADR-039 的进程 cwd，行为不变。
- 每个会话多一个静态脚本文件和启动参数；脚本内容相同不重写。应用卸载后
  残留脚本无害，可手动删除。
- `-ExecutionPolicy Bypass` 是该 PowerShell 子进程范围，不是机器策略；
  这是运行本地生成的集成脚本所必需，若组策略禁止则集成不可用。
- 仍不覆盖 PowerShell 内 `cd` 到非文件系统 provider 的目录、tmux/嵌套
  shell 内的目录变化。

## 验证

- `cargo test -p zhimaterm-session osc7`：分片、BEL/ST、file URI、百分号
  解码、非法/相对路径、超长丢弃。
- `cargo test -p zhimaterm-local cwd_integration`：脚本含 OSC 7、不改
  profile、ASCII、幂等写入。
- `cargo test -p zhimaterm-session osc7_cwd_is_authoritative...`：OSC 7
  覆盖 PEB 并去重。
- 手工：Win + PowerShell 5.1 / 7，设置开启 → 开新本地会话 → `cd` 到另一
  目录 → 退出应用 → 重启，目录恢复；设置关闭时行为保持旧状。

## 修订（2026-12-26）：设置语义收窄为「是否注入提示符包装」（ADR-078）

ghostty 核心原生解析 OSC 7（PWD 回调上报），ghostty 会话收到的 OSC 7
一律进核心、由 `CwdChanged` 路径上报，与本设置的开关无关（
[CORE-21b](../context/bdd-core-native.md)）；OSC 7 前置剥离与代解析只对
alacritty 会话生效且受本设置门控。设置项改名之外的键位与默认值不变，
语义从「是否启用 cwd 集成」收窄为「是否注入 PowerShell 提示符包装」。
