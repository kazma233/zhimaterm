# ZhimaTerm

用 Rust 写的跨平台（macOS / Linux / Windows）桌面终端。除本地 Shell、SSH 远程会话与多标签分屏外，它把三件事直接做进终端：与 SSH 连接共用的 SFTP、重启后的会话恢复、可切换的多个终端内核（alacritty / ghostty）。

## 快速开始

```sh
cargo run --bin zhimaterm   # 开发运行（Rust ≥ 1.98）
task install                # 构建 release 并安装到当前用户（需 Task）
```

首次构建需要 Zig 0.17.x（PATH 或 `ZIG`）编译 vendored 的 libghostty-vt；Windows 还要 MSVC C++ 生成工具（VS Build Tools）与 NASM（x64；或设 `AWS_LC_SYS_PREBUILT_NASM=1` 改用 crate 内的预编译汇编对象）——SSH 栈的密码学由 vendored 的 aws-lc-sys 编译。不再需要 OpenSSL、Perl 与 CMake。其余细节见[开发指南](docs/context/development.md)。

## 主要功能

**终端**

- 多会话侧栏与标签内二分分屏（每标签最多 8 格）；关闭未结束的会话前二次确认。
- 可切换的终端内核（alacritty / ghostty）：设置决定新会话用哪个，重连沿用原格。
- 完整的 ANSI/VT 渲染与中文输入法组合文本、鼠标选区/上报、滚动历史搜索（⌘F）、超链接与本地路径点击打开。

**会话**

- 三种后端：本地 Shell、WSL 发行版（仅 Windows）、SSH 交互 Shell；每格独立 worker，状态互相隔离。
- WSL 管理页（Windows）：在线安装分发版（可指定安装位置、用户名、磁盘大小）、删除、设默认与终止，调整磁盘、移动分发版，按分组编辑 `wsl.conf`。
- SSH：认证信息叠加、连接前输入密码、本地端口转发（连接时配置）、keepalive 与手动 `R` 重连；跳板机、远程/动态转发与 agent 转发已随 ADR-076 退役。
- 「运行」段显示本地 Shell 的进程树与 LISTEN 端口，可结束占用进程。

**SFTP（与 shell 共用一条 SSH 连接）**

- 目录浏览，单文件上传/下载，重命名、删除（仅文件/空目录）、新建目录；目录树传输与递归删除已随 ADR-076 退役。
- 覆盖先确认（确认后直写目标）；新文件走临时文件 + rename 提交；任务可取消并留操作记录。

**会话恢复与外观**

- 重启后恢复窗口几何、标签/分屏布局，以及本地格的工作目录与回滚历史（SSH 格不恢复）。
- 33 套内嵌主题点击即换肤，可调终端字体/字号/连字与界面缩放、默认 Shell 与工作目录。

各功能的实际行为见[功能行为说明](docs/context/features.md)；文档目录见 [docs/README.md](docs/README.md)。

## 许可

[MIT](LICENSE)
