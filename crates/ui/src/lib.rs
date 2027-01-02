//! ZhimaTerm 的界面层：nsh 之上的应用设计系统与通用组件。
//!
//! 分层（ADR-072）：
//! - `zhimaterm-base` / 领域 crate：零 UI 框架；
//! - 本 crate：nsh 设计 token、通用按钮/卡片/弹层/表单行；不引用业务域；
//! - `zhimaterm-app`：外壳、终端、侧栏、设置与连接视图。
//!
//! 依赖方向 `app -> ui -> nsh + base`，反向引用由 Cargo 依赖图拒绝。

pub mod fonts;
pub mod icons;
pub mod scale;
pub mod theme;
pub mod widgets;

pub use widgets::*;
