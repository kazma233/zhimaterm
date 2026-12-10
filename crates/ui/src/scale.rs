//! 界面字号：nsh 0.8 的 standalone 启动没有运行时 rem 根，也没有暴露
//! `AppView::set_font_scale`。这里用全局 signal 记录字号比例，文字调用
//! [`ui_text`] 按比例缩放；控件尺寸与间距保持原样（与 nsh 的 font_scale
//! 语义一致：只让文字和由文字撑开的盒子变化）。

use nsh_core::prelude::*;

#[derive(Clone, Copy, PartialEq)]
struct UiFontScale(f32);

impl Default for UiFontScale {
  fn default() -> Self {
    Self(1.0)
  }
}

/// 设置界面字号（设计字号，13 = 1.0）。超出设置页范围的坏值在这里夹住。
pub fn set_ui_font_size(size: f32) {
  let scale = (size / zhimaterm_base::font::DEFAULT_UI_FONT_SIZE).clamp(0.5, 2.0);
  global::<UiFontScale>().set(UiFontScale(scale));
}

/// 当前界面字号比例（13 = 1.0）。需要按字号缩放间距/行高时读它。
pub fn ui_scale() -> f32 {
  global::<UiFontScale>().get().0
}

/// 设计字号 `size` 按当前界面字号缩放后的长度。返回闭包让文字随设置
/// 响应式重排；`size` 用设计值（13 = 默认界面字号）。
pub fn ui_text(size: f32) -> impl Fn() -> Length + 'static {
  move || {
    let scale = global::<UiFontScale>().get().0;
    px(size * scale).into()
  }
}
