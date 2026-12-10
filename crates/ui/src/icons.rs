//! 应用 `ui` 层的通用单色图标。
//!
//! GUI 目标里图标是绘制出来的 SVG，不用 `?`、`✓`、`▾` 等文字字符或 emoji：
//! 字符随字体变化、与文字基线对不齐，也不跟随图标尺寸与主题色。资产根节点
//! 用 `currentColor`，nsh 的 `svg()` 按元素文字色解析，切换主题不需要另做
//! 染色（ADR-073 §5）。

/// 勾选标记（Checkbox 指示器）。
pub const CHECK: &str = include_str!("../assets/icons/check.svg");
/// 说明提示（表单标签后的帮助按钮）。
pub const HELP: &str = include_str!("../assets/icons/help.svg");
