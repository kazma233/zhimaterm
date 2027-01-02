# ZhimaTerm

用 Rust 写的跨平台（macOS / Linux / Windows）桌面终端。本地 Shell（Windows 含 WSL 分发版会话）与多标签分屏，把三件事直接做进终端：重启后的会话恢复、可切换的多个终端内核（alacritty / ghostty）、本地进程与端口探针。

## 平台支持

| 平台 | 最低版本 |
| --- | --- |
| macOS | 14+ |
| Windows | 10 1809+ |
| Linux | GTK 4.14+ |

低于以上版本不属于受支持目标。当前三平台构建、安装与人工验收状态见
[平台验证现状](docs/context/platform-verification.md)。

## 快速开始

```sh
cargo run --bin zhimaterm   # 开发运行（Rust ≥ 1.98）
task install                # nsh package 打包并安装到当前用户（需 Task 与 nsh 0.12 CLI）
```

首次构建需要 Zig 0.17.x（PATH 或 `ZIG`）编译 vendored 的 libghostty-vt。其余细节见[开发指南](docs/context/development.md)。

## 主要功能

**终端**

- 多会话侧栏与标签内二分分屏（每标签最多 8 格）；关闭有程序在跑的会话前二次确认。
- 可切换的终端内核（alacritty / ghostty）：设置决定新会话用哪个。
- 完整的 ANSI/VT 渲染与中文输入法组合文本、鼠标选区/上报、滚动历史搜索（⌘F）、超链接与本地路径点击打开。

**会话**

- 本地 Shell（Shell 与工作目录可在设置中配置）与 WSL 分发版会话（仅 Windows）；每格独立 worker，状态互相隔离。
- WSL 管理页（Windows）：在线安装分发版（可指定安装位置、用户名、磁盘大小）、删除、设默认与终止，调整磁盘、移动分发版，按分组编辑 `wsl.conf`。
- 右侧运行面板（默认展开）显示当前聚焦终端（分屏时跟随焦点格）的本地 Shell 进程树与 LISTEN 端口，可结束占用进程；`Ctrl + /` 开合。

**会话恢复与外观**

- 重启后恢复标签/分屏布局，以及本地格的工作目录与回滚历史。
- 33 套内嵌主题点击即换肤，可调终端字体/字号/连字与界面缩放、默认 Shell 与工作目录。

各功能的实际行为见[功能行为说明](docs/context/features.md)；文档目录见 [docs/README.md](docs/README.md)。

## 许可

[MIT](LICENSE)
