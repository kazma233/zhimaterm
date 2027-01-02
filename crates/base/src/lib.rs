//! 基础层：被全仓消费、不反向依赖任何业务，也不依赖任何 UI 框架（ADR-007 修订十四）。
//!
//! 模块按叶子 → 组合排列，依赖方向只允许上层 → 本 crate：
//! - `config_paths` / `diagnostics` / `input` / `cwd_uri`：零业务依赖的机制与语义
//! - `theme`：配色方案与界面 token 的纯数据（进程级主题状态、字体解析与
//!   通用组件在 `zhimaterm-ui`）
//!
//! 边界由 workspace 的 crate 依赖强制（ADR-007 修订八）：本 crate 不出现
//! `zhimaterm-terminal` / `zhimaterm-session` / `zhimaterm-app` 的引用，
//! UI 框架依赖只允许住在 `zhimaterm-ui` 与 `zhimaterm-app`。

pub mod config_paths;
pub mod cwd_uri;
pub mod diagnostics;
pub mod font;
pub mod format;
pub mod input;
pub mod theme;
