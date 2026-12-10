//! 基础层：被全仓消费、不反向依赖任何业务，也不依赖任何 UI 框架。
//!
//! 模块按叶子 → 组合排列，依赖方向只允许上层 → 本 crate：
//! - `config_paths` / `diagnostics` / `font` / `format` / `input` / `theme` /
//!   `wake`：零业务依赖的机制与语义
//!
//! 边界由 workspace 的 crate 依赖强制（ADR-007 修订十四）：本 crate 不出现
//! `zhimaterm-terminal` / `zhimaterm-session` / `zhimaterm-ui` 的引用，
//! 也不出现 nsh 等 UI 框架类型。界面组件住在 `crates/ui`。

pub mod config_paths;
pub mod diagnostics;
pub mod font;
pub mod format;
pub mod input;
pub mod theme;
pub mod wake;
