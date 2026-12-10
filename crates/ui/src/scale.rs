//! 设计尺度：字号、圆角、间距、控件尺寸与动效时长的唯一来源。
//!
//! 组件与页面不再各写像素值：字号走语义角色（`text_caption` …），圆角走
//! 主题的 `radius` token，控件高度与行高走这里的尺寸档位。界面字号设置
//! 仍按 nsh 的 font_scale 口径只缩放文字（ADR-073 §2），控件框与间距保持
//! 设计值。
//!
//! 尺寸档位是紧凑桌面的产品尺度（终端这类数据密集工具）：间距以 4pt 为
//! 步长，控件高 22 / 26 / 30，行高 28 / 34 / 42。新增外观先在这里选档位，
//! 不新造数值；确属 hairline、窗口内衬或位图尺寸的字面量要在调用处说明。

use nsh_base::theme;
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
///
/// 只给 [`text_caption`] 等语义角色使用；页面不要再写任意字号。
fn ui_text(size: f32) -> impl Fn() -> Length + 'static {
  move || {
    let scale = global::<UiFontScale>().get().0;
    px(size * scale).into()
  }
}

/// 说明与徽章字号（设计 10pt）：只用于 keycap、计数与极短状态。
/// 阅读型文字用 [`text_body`]。
pub fn text_caption() -> impl Fn() -> Length + 'static {
  ui_text(10.0)
}

/// 次要信息字号（设计 11pt）：metadata、字段标签、紧凑控件文字。
pub fn text_meta() -> impl Fn() -> Length + 'static {
  ui_text(11.0)
}

/// 正文字号（设计 12pt）：控件与页面默认文字。
pub fn text_body() -> impl Fn() -> Length + 'static {
  ui_text(12.0)
}

/// 标题字号（设计 14pt）：模态标题、页面标题与强调数字。
pub fn text_title() -> impl Fn() -> Length + 'static {
  ui_text(14.0)
}

/// 控件圆角：主题的 `radius` token。
pub fn radius() -> Length {
  px(theme().radius.0).into()
}

/// 小控件与徽章的圆角：主题 `radius-sm` token。
pub fn radius_sm() -> Length {
  px(theme().number("radius-sm").unwrap_or(theme().radius.0 - 2.0)).into()
}

/// 卡片与浮层的圆角：主题 `radius-lg` token。
pub fn radius_lg() -> Length {
  px(theme().number("radius-lg").unwrap_or(theme().radius.0 + 3.0)).into()
}

/// 小控件高度（22pt）：紧凑工具条、文字动作。
pub const CONTROL_XS: f32 = 22.0;
/// 默认控件高度（26pt）：按钮、菜单行。
pub const CONTROL_SM: f32 = 26.0;
/// 输入类控件高度（30pt）：文本输入、下拉触发器。
pub const CONTROL_MD: f32 = 30.0;
/// 紧凑图标按钮边长（24pt）。
pub const ICON_BUTTON: f32 = 24.0;
/// 工具栏图标按钮边长（28pt）。
pub const ICON_BUTTON_LARGE: f32 = 28.0;
/// 行内图标（14pt）。
pub const ICON_SM: f32 = 14.0;
/// 按钮与菜单里的图标（15pt）。
pub const ICON_MD: f32 = 15.0;

/// 紧凑行高（28pt）：SFTP 文件、设置导航。
pub const ROW_COMPACT: f32 = 28.0;
/// 常规行高（34pt）：信息行、设置字段。
pub const ROW: f32 = 34.0;
/// 会话行高（42pt）：两行标题的侧栏会话。
pub const ROW_TALL: f32 = 42.0;

/// 间距刻度（4pt 步长）：`space(0.5)` = 2pt，`space(1)` = 4pt。
pub const SPACE_STEP: f32 = 4.0;
/// 2pt：光学校正与紧凑分隔。
pub const SPACE_0_5: f32 = 2.0;
/// 4pt：同一控件的部件。
pub const SPACE_1: f32 = 4.0;
/// 8pt：相关控件。
pub const SPACE_2: f32 = 8.0;
/// 12pt：同一内容组。
pub const SPACE_3: f32 = 12.0;
/// 16pt：同一 section 的 group。
pub const SPACE_4: f32 = 16.0;
/// 24pt：不同 section。
pub const SPACE_6: f32 = 24.0;
/// 32pt：主要区域边界。
pub const SPACE_8: f32 = 32.0;

/// 动效：hover 与颜色变化（120ms）。
pub const DURATION_INSTANT: f32 = 120.0;
/// 动效：按下与控件状态（180ms）。
pub const DURATION_FAST: f32 = 180.0;
/// 动效：移动到位（240ms）。
pub const DURATION_BASE: f32 = 240.0;
/// 动效：浮层出现等从容变化（360ms）。
pub const DURATION_SLOW: f32 = 360.0;
/// 按下缩放：按钮（0.97）。
pub const PRESS_SCALE: f32 = 0.97;
/// 按下缩放：纯图标按钮（0.95）。
pub const PRESS_SCALE_ICON: f32 = 0.95;

/// 键盘焦点环：画在控件外侧（圆角随之加大），颜色走主题 `ring`。
pub fn focus_ring<S: Styled>(s: S) -> S {
  s.ring(px(2.0))
    .ring_color(super::widgets::color(super::theme::tokens().border_focus))
    .ring_offset(px(1.0))
}

/// 控件统一过渡：颜色、透明度与 transform 用同一时长与缓动。
/// 减少动态效果由 nsh 的 transition 原生处理，不需要调用处判断。
pub trait ControlMotion: Styled + Sized {
  fn control_motion(self) -> Self {
    self.transition().duration(DURATION_FAST).ease_out()
  }
}

impl<T: Styled> ControlMotion for T {}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_type_scale_is_monotonic() {
    let sizes = [10.0, 11.0, 12.0, 14.0];
    assert!(sizes.windows(2).all(|pair| pair[0] < pair[1]));
  }

  #[test]
  fn the_control_scale_is_ordered() {
    const {
      assert!(CONTROL_XS < CONTROL_SM);
      assert!(CONTROL_SM < CONTROL_MD);
      assert!(ROW_COMPACT < ROW);
      assert!(ROW < ROW_TALL);
      assert!(DURATION_INSTANT < DURATION_FAST);
      assert!(DURATION_FAST < DURATION_BASE);
      assert!(DURATION_BASE < DURATION_SLOW);
    }
  }

  #[test]
  fn the_spacing_scale_is_four_point_based() {
    for value in [SPACE_0_5, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_6, SPACE_8] {
      let half_steps = value / (SPACE_STEP / 2.0);
      assert_eq!(half_steps, half_steps.round(), "{value}pt is not a half step");
    }
  }
}
