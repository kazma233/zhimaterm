//! 设计尺度：字号、圆角、间距、控件尺寸与动效时长的唯一来源。
//!
//! 组件与页面不再各写像素值：字号走语义角色（`text_caption` …），圆角走
//! 主题的 `radius` token，控件高度与行高走这里的尺寸档位。界面字号设置
//! 只交给 nsh 的 `font_scale`：官方组件与自建文字一起缩放（ADR-081），
//! 控件框与间距保持设计值。
//!
//! 尺寸档位是紧凑桌面的产品尺度（终端这类数据密集工具）：间距以 4pt 为
//! 步长，单行控件高 20 / 24 / 28，行高 28 / 34 / 42。新增外观先在这里选档位，
//! 不新造数值；确属 hairline、窗口内衬或位图尺寸的字面量要在调用处说明。

use nsh_base::theme;
use nsh_core::{element::set_font_scale, prelude::*};

const MIN_UI_FONT_SCALE: f32 = 0.5;
const MAX_UI_FONT_SCALE: f32 = 2.0;

#[derive(Clone, Copy, PartialEq)]
struct UiFontScale(f32);

impl Default for UiFontScale {
  fn default() -> Self {
    Self(1.0)
  }
}

fn ui_font_scale(size: f32) -> f32 {
  if !size.is_finite() {
    return 1.0;
  }
  (size / zhimaterm_base::font::DEFAULT_UI_FONT_SIZE).clamp(MIN_UI_FONT_SCALE, MAX_UI_FONT_SCALE)
}

/// 设置界面字号（设计字号，13 = 1.0）。同一比例同时写进本 crate 的尺度
/// 状态与 nsh 的 `font_scale`；文字只由 nsh 缩放，避免自建文字被乘两次。
pub fn set_ui_font_size(size: f32) {
  let scale = ui_font_scale(size);
  global::<UiFontScale>().set(UiFontScale(scale));
  set_font_scale(Some(scale));
}

/// 当前界面字号比例（13 = 1.0）。用于查询设置状态；实际文字缩放由 nsh
/// 执行，控件框与间距不缩放。
pub fn ui_scale() -> f32 {
  global::<UiFontScale>().get().0
}

/// 设计字号 `size` 的响应式闭包。实际缩放由 nsh 的 `font_scale` 统一完成；
/// 这里保持设计值，避免与官方组件叠加出双重缩放。
fn ui_text(size: f32) -> impl Fn() -> Length + 'static {
  move || px(size).into()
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

/// 小控件高度（20pt）：有行兜底的行内动作与小按钮。
pub const CONTROL_XS: f32 = 20.0;
/// 默认控件高度（24pt）：按钮与菜单行。
pub const CONTROL_SM: f32 = 24.0;
/// 主表单控件高度（28pt）：文本输入、下拉触发器与大空间动作。
pub const CONTROL_MD: f32 = 28.0;
/// 紧凑图标按钮边长：跟随默认控件 SM。
pub const ICON_BUTTON: f32 = CONTROL_SM;
/// 工具栏图标按钮边长：跟随主表单控件 MD。
pub const ICON_BUTTON_LARGE: f32 = CONTROL_MD;
/// 行内图标（14pt）。
pub const ICON_SM: f32 = 14.0;
/// 按钮与菜单里的图标（15pt）。
pub const ICON_MD: f32 = 15.0;

/// 紧凑行高（28pt）：高密度文件列表、设置导航。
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
  fn compact_size_bundles_are_adr_values() {
    assert_eq!([CONTROL_XS, CONTROL_SM, CONTROL_MD], [20.0, 24.0, 28.0]);
    assert_eq!(ICON_BUTTON, CONTROL_SM);
    assert_eq!(ICON_BUTTON_LARGE, CONTROL_MD);
  }

  #[test]
  fn the_spacing_scale_is_four_point_based() {
    for value in [SPACE_0_5, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_6, SPACE_8] {
      let half_steps = value / (SPACE_STEP / 2.0);
      assert_eq!(half_steps, half_steps.round(), "{value}pt is not a half step");
    }
  }

  #[test]
  fn ui_font_size_maps_to_a_bounded_nsh_font_scale() {
    use zhimaterm_base::font::DEFAULT_UI_FONT_SIZE;

    assert_eq!(ui_font_scale(DEFAULT_UI_FONT_SIZE), 1.0);
    assert_eq!(ui_font_scale(DEFAULT_UI_FONT_SIZE * 1.25), 1.25);
    assert_eq!(ui_font_scale(0.0), MIN_UI_FONT_SCALE);
    assert_eq!(ui_font_scale(f32::MAX), MAX_UI_FONT_SCALE);
    assert_eq!(ui_font_scale(f32::NAN), 1.0);
    assert_eq!(ui_font_scale(f32::INFINITY), 1.0);
  }

  #[test]
  fn the_same_ui_font_size_has_the_same_scale_and_does_not_scale_text_twice() {
    use zhimaterm_base::font::DEFAULT_UI_FONT_SIZE;

    let size = DEFAULT_UI_FONT_SIZE * 1.5;
    let first = ui_font_scale(size);
    assert_eq!(first, 1.5);
    assert_eq!(ui_font_scale(size), first);
    assert_eq!(ui_text(12.0)(), nsh_core::geometry::px(12.0).into());
  }
}
