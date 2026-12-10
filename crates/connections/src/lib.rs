//! SSH 连接管理域：保存的连接、OS 安全凭据与目标解析。
//!
//! 这里是连接的准备与管理（持久化/凭据/目标），**不实现 SSH 协议**——协议
//! 本体（libssh2 会话、认证、pump）在 `zhimaterm-session` 的
//! `transport::ssh`；表单与列表渲染住在 `crates/app`（ADR-072）。
//! 依赖 `zhimaterm-session`（会话目标词汇）与 `zhimaterm-base`。

pub mod connect;
pub mod connections;
pub mod forward_rules;
pub mod keychain;
