//! 字体领域：默认字号、候选家族与终端字体配置。
//!
//! 具体的字体解析、测量与渲染由 UI 框架（nsh）完成：本模块只保留跨层共享的
//! 配置值，不引入任何 UI 框架类型（ADR-072）。`FontConfig` 是会话与设置共用
//! 的值对象，字号语义以它为准。

/// 默认终端字号；用户可在设置里改，改的是所有会话共用的那份。
pub const DEFAULT_FONT_SIZE: f32 = 13.0;

/// 默认界面字号（nsh 组件按 px 排版；设置里作为界面缩放的基准值）。
pub const DEFAULT_UI_FONT_SIZE: f32 = 13.0;

/// 默认终端行高与字号的比例。nsh 的 Terminal 以整数像素行高排版，行距按
/// 字号换算，避免不同平台字体度量把行高算得过窄。
pub const LINE_HEIGHT_RATIO: f32 = 1.35;

/// 系统默认界面字体：设置下拉里用它表示「回到系统默认」。
pub const SYSTEM_UI_FONT: &str = "system-ui";

/// 默认优先顺序：按平台常见程度排序，作为设置页的建议列表。
pub const FONT_PRIORITY: &[&str] = &[
  // macOS
  "Menlo",
  "SF Mono",
  "Monaco",
  // 跨平台常见
  "JetBrains Mono",
  "Fira Code",
  "Hack",
  // Linux
  "DejaVu Sans Mono",
  "Liberation Mono",
  "Noto Sans Mono",
  "Ubuntu Mono",
  // Windows
  "Cascadia Mono",
  "Consolas",
];

/// 终端字体配置：家族、字号与网格渲染用的字体特性。UI 只消费它。
#[derive(Clone, Debug, PartialEq)]
pub struct FontConfig {
  pub family: String,
  pub size: f32,
  /// OpenType 特性（tag, value）对（ADR-059）。nsh 的文本样式不暴露特性
  /// 串，字段先保留在配置与设置文件中，等框架能力到位再接渲染。
  pub features: Vec<(String, u32)>,
}

impl Default for FontConfig {
  fn default() -> Self {
    Self {
      family: String::new(),
      size: DEFAULT_FONT_SIZE,
      features: Vec::new(),
    }
  }
}

/// 字号换算成终端行高（像素）。
pub fn line_height(font_size: f32) -> f32 {
  (font_size * LINE_HEIGHT_RATIO).ceil()
}

#[cfg(test)]
mod tests {
  use super::{DEFAULT_FONT_SIZE, line_height};

  #[test]
  fn line_height_keeps_a_readable_leading() {
    assert_eq!(line_height(DEFAULT_FONT_SIZE), 18.0);
    assert_eq!(line_height(20.0), 27.0);
  }
}
