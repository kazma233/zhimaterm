//! 字体领域：默认字号、候选家族与终端字体配置。
//!
//! 字体解析、测量与渲染由 UI 层完成；本模块只保留跨层共享的配置值，
//! 不引入任何 UI 框架类型。`FontConfig` 是会话与设置共用的值对象。

/// 默认终端字号。
pub const DEFAULT_FONT_SIZE: f32 = 13.0;

/// 默认界面字号。
pub const DEFAULT_UI_FONT_SIZE: f32 = 13.0;

/// 默认终端行高与字号的比例。
pub const LINE_HEIGHT_RATIO: f32 = 1.35;

/// 系统默认界面字体。
pub const SYSTEM_UI_FONT: &str = "system-ui";

/// 默认等宽字体优先顺序。
pub const FONT_PRIORITY: &[&str] = &[
  "Menlo",
  "SF Mono",
  "Monaco",
  "JetBrains Mono",
  "Fira Code",
  "Hack",
  "DejaVu Sans Mono",
  "Liberation Mono",
  "Noto Sans Mono",
  "Ubuntu Mono",
  "Cascadia Mono",
  "Consolas",
];

/// 终端字体配置：家族、字号与 OpenType 特性。
#[derive(Clone, Debug, PartialEq)]
pub struct FontConfig {
  pub family: String,
  pub size: f32,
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
