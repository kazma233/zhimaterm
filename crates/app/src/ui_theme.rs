//! 设置 ↔ nsh 主题的适配：把字体与主题名一起交给 `zhimaterm-ui`。
//!
//! 主题切换的唯一写入方仍是 `zhimaterm_ui::theme::apply`；这里只负责从
//! `Settings` 取字体并选择默认值，避免 UI 组件直接读设置文件（ADR-072）。

use crate::settings::Settings;

pub fn apply_from_settings(settings: &Settings) {
  let name = settings
    .theme
    .as_deref()
    .unwrap_or(zhimaterm_base::theme::DEFAULT_THEME_NAME);
  apply_with(name, settings);
}

pub fn apply_with(name: &str, settings: &Settings) {
  zhimaterm_ui::theme::apply(
    name,
    settings.font_family.as_deref(),
    settings.ui_font_family.as_deref(),
  );
}
