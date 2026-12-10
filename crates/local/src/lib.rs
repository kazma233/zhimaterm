//! 本地终端域：自研 PTY、Shell 候选、工作目录与进程采集。
//!
//! `pty`/`shells`/`cwd`/`wsl`/`probe`/`peb` 是会话内核本地传输的机制组成，
//! 保持叶子地位——可被 `zhimaterm-session` 依赖，自己不引任何上层（ADR-007
//! 修订九起由 Cargo 依赖图强制：本 crate 只依赖 `zhimaterm-base`）；
//! 探针面板视图（ADR-028）住在外壳 `views::probe_panel`（ADR-007 修订十四）。
//! 改本地终端功能只动这里。

pub mod cwd;
pub mod cwd_integration;
pub mod editors;
pub mod probe;
pub mod pty;
pub mod shells;
// 跨进程读 PEB 参数块（cwd/argv 采集）只存在于 Windows 生产路径
#[cfg(windows)]
pub mod peb;
// WSL 域只在 Windows 存在（ADR-021），整文件平台模块（ADR-029 档 3）：
// 编译与单测都在 Windows 实机执行，不在其他平台构建
#[cfg(windows)]
pub mod wsl;
