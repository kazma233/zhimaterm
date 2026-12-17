//! 界面层基础（ADR-007 修订十四）：进程级主题状态、字体解析、通用组件与按键桥。
//!
//! 与终端无关、可被任何界面复用的部分住在这里：输入框、模态外壳、下拉、
//! 浮层栈、canvas 注册辅助、设计尺度 token。终端会话的渲染（run 画法、格
//! 尺寸）与会话业务不进来，保持这层不依赖终端模块，也不认识任何业务类型。
//!
//! gpui 只出现在本 crate 与 app 两个 crate（ADR-007 修订十四）：
//! - [`theme`]：进程级主题状态（gpui Global）与主题纯数据的 UI 侧门面；
//! - [`font`]：终端字体领域（候选、回退链、`FontConfig`、`CellMetrics`）；
//! - [`keys`]：gpui 事件 → 终端输入语义的桥，与应用快捷键表（keymap 绑定
//!   与设置页参考表同源）。纯终端输入语义类型仍在 [`zhimaterm_base::input`]，
//!   worker 与会话域只依赖那份纯数据。

pub mod canvas;
pub mod card;
pub mod dialog;
pub mod font;
pub mod icon;
pub mod input;
pub mod keys;
pub mod menu;
pub mod motion;
pub mod overlay;
pub mod panel;
pub mod scrollbar;
pub mod select;
pub mod size;
pub mod theme;
pub mod toast;
pub mod tooltip;

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{App, Rems, Window, div, px, rems};

use crate::theme::UiTokens;

/// 间距尺度（设计单位，随界面字号缩放）。界面代码用档位而不是就地写字面量：
/// NSH 的对齐与分组规则要求相邻关系用同一套步长表达，尺度之外的数值必须
/// 是经过记录的物理/几何例外（hairline、终端格宽、像素级对齐）。
///
/// 档位的语义关系（NSH spatial grammar 的紧凑变体，套关系换数值）：
/// `XXS`=视觉修正/紧凑分隔，`XS`=同一控件部件间，`SM`=紧密相关部件与行内件，
/// `MD`=同组控件间，`LG`=一个内容组/模态与卡片的 inset，`XL`=同区组间，
/// `XXL`=不同 section 间。垂直节奏表达分组：标题↔说明用 `XS`，
/// 说明↔下一组至少 `MD`。组件的 padding 属于组件，组件之间的 gap 归父级，
/// 已带 padding 的容器不再给卡片再包一层完整 inset（不双重 padding）。
pub mod space {
  pub const XXS: f32 = 2.0;
  pub const XS: f32 = 4.0;
  pub const SM: f32 = 6.0;
  pub const MD: f32 = 8.0;
  pub const LG: f32 = 12.0;
  pub const XL: f32 = 16.0;
  pub const XXL: f32 = 24.0;
}

/// 圆角尺度（设计单位）：控件 < 浮层/表面 < 大容器；小部件用更紧的档位。
pub mod radius {
  pub const BADGE: f32 = 3.0;
  pub const CONTROL: f32 = 4.0;
  pub const CONTROL_LG: f32 = 5.0;
  pub const SURFACE: f32 = 8.0;
}

/// 界面文字的语义字号档位（设计 px，经 [`ui_rems`] 随根字号缩放）。
/// 界面代码用角色而不是就地写数值：同一语义在所有页面必须同字号，
/// 尺度之外的数值（终端网格 px、逐帧测量的行框）是记录在案的例外。
///
/// 档位与 nsh 设计指南的四档语义角色对齐（NSH 原文的紧凑变体，见
/// ADR-072/ADR-074），但保持本产品既定的紧凑密度，不照搬 nsh 桌面默认档位。
pub mod text {
  /// 旁注/说明小字（弱色、斜体说明、时间戳）。
  pub const CAPTION: f32 = 10.0;
  /// 次要信息（列表副行、标签、元数据）。
  pub const META: f32 = 11.0;
  /// 正文（默认界面文字；即根字号基准 [`super::DEFAULT_UI_FONT_SIZE`]）。
  pub const BODY: f32 = 12.0;
  /// 区头/模态标题。
  pub const TITLE: f32 = 14.0;
}

/// 表单类界面的回调动作：需要窗口上下文（关浮层、还焦点）的动作统一签名，
/// 由外壳注入实现。不需要窗口的用各模块自有的 `AppAction` 类别名。
pub type WindowAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// 界面文字的默认根字号（rem 基准）：界面字号设置改的是窗口 rem 根，
/// 全部界面文字用 rem 标定，整体按比例缩放。终端网格文字用显式 px，不受影响。
pub const DEFAULT_UI_FONT_SIZE: f32 = 12.0;

/// 界面文字的设计字号（按默认根字号标定的 px 值）换算成 rem。
/// 界面代码统一用它而不是 `px(N)`，根字号一改全部界面文字跟着缩放。
pub fn ui_rems(size: f32) -> Rems {
  rems(size / DEFAULT_UI_FONT_SIZE)
}

/// 单行控件等高契约由 `size::ControlSize` 束承担（ADR-074）：同排并立的
/// 输入框、下拉触发器用同一档尺寸时必然等高，不再靠一根高度常量维系数值巧合。
/// 侧栏底部动作行入口（会话按钮与主题色板入口）仍是一根等高线：文字行框与
/// 色板高度各由自己的内容决定，自然高度对不齐，hover 高亮框因此一高一矮，
/// 只能显式等高。取值与 `size::SM.height` 同为 24（动作行不是控件束的消费者，
/// 语义是「动作行的统一入口高度」）。
pub const ACTION_ENTRY_HEIGHT: f32 = 24.0;

/// 链接光标：只有会离开应用上下文的外部资源（URL、文件路径、Email）用它。
/// 按钮、菜单项、标签页与行使用平台默认光标——手形是“跳转”的语义，不是
/// “可点”的装饰。
pub const LINK_CURSOR: gpui::CursorStyle = gpui::CursorStyle::PointingHand;

/// 键盘焦点环：内嵌 1px 强调色，不改变布局（外描边在紧凑控件里会被
/// 祖先裁剪，也与 24–32pt 的控件高度不兼容）。`focus_visible` 只在键盘
/// 导航时生效，鼠标点击不显示焦点环。
pub fn focus_ring(tokens: &UiTokens) -> Vec<gpui::BoxShadow> {
  vec![
    gpui::BoxShadow::new(px(0.), px(0.), gpui::rgb(tokens.border_focus).into())
      .spread_radius(px(1.))
      .inset(),
  ]
}

/// 横向排列的两组元素之间的竖线。高度固定不随容器拉伸：它只是一条分组提示，
/// 跟文字一样高就够，跟着按钮长满会看起来像分割线。
pub fn vertical_divider(tokens: &UiTokens) -> gpui::Div {
  div()
    .flex_none()
    .w(px(1.))
    .h(px(14.))
    .bg(gpui::rgb(tokens.border_subtle))
}

/// 上下两组设置之间的横向分组线：占满宽度，上下留一点呼吸。
pub fn horizontal_divider(tokens: &UiTokens) -> gpui::Div {
  div().w_full().h(px(1.)).my(px(2.)).bg(gpui::rgb(tokens.border_subtle))
}

/// 浮层落影：右键菜单、下拉浮层这类悬浮小面板共用的投影。悬浮面板盖在
/// 内容上，靠影子读出层级；颜色走 `shadow_popover` token，深浅主题各自推导。
pub fn popover_shadow(tokens: &UiTokens) -> Vec<gpui::BoxShadow> {
  vec![
    gpui::BoxShadow::new(px(0.), px(6.), gpui::rgba(tokens.shadow_popover).into())
      .blur_radius(px(16.))
      .spread_radius(px(-4.)),
  ]
}

/// 宽度拖拽手柄贴容器哪一边。
pub enum GripSide {
  Left,
  Right,
}

/// 宽度拖拽手柄：贴容器左/右边缘的竖向命中条，光标为左右拉伸。
/// 按下只回调 `on_down`（由挂载方记录按下位置与当时宽度）；拖拽期间的移动与
/// 松开由挂载方挂 [`canvas::mouse_listener_canvas`] 处理。
pub fn resize_grip(
  side: GripSide,
  on_down: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Div {
  let grip = div()
    .absolute()
    .top_0()
    .bottom_0()
    .w(px(5.))
    .flex_none()
    .cursor(gpui::CursorStyle::ResizeLeftRight)
    .on_mouse_down(gpui::MouseButton::Left, on_down);
  match side {
    GripSide::Left => grip.left_0(),
    GripSide::Right => grip.right_0(),
  }
}

/// 按 1024 进位缩放并给出档位下标。两个展示函数共用同一实现，
/// 进位口径只在一处维护。
fn scaled_1024(mut value: f64, unit_count: usize) -> (f64, usize) {
  let mut unit = 0;
  while value >= 1024. && unit + 1 < unit_count {
    value /= 1024.;
    unit += 1;
  }
  (value, unit)
}

/// 字节数的紧凑展示：按 1024 进位，B 以上保留一位小数。
/// 底栏指标（`views::shell`）与探针面板（`views::probe_panel`，ADR-028）共用这一口径。
pub fn human_bytes(bytes: u64) -> String {
  const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
  let (value, unit) = scaled_1024(bytes as f64, UNITS.len());
  if unit == 0 {
    format!("{bytes} B")
  } else {
    format!("{value:.1} {}", UNITS[unit])
  }
}

/// 速率的紧凑展示：口径与 [`human_bytes`] 一致，尾部带 /s。
pub fn human_rate(bytes_per_sec: f64) -> String {
  const UNITS: [&str; 6] = ["B/s", "KB/s", "MB/s", "GB/s", "TB/s", "PB/s"];
  let (value, unit) = scaled_1024(bytes_per_sec.max(0.), UNITS.len());
  if unit == 0 {
    format!("{value:.0} B/s")
  } else {
    format!("{value:.1} {}", UNITS[unit])
  }
}

#[cfg(test)]
mod tests {
  use super::{DEFAULT_UI_FONT_SIZE, human_bytes, human_rate, space, text, ui_rems};

  #[test]
  fn bytes_scale_by_1024_with_one_decimal() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(512), "512 B");
    assert_eq!(human_bytes(1024), "1.0 KB");
    assert_eq!(human_bytes(1536), "1.5 KB");
    assert_eq!(human_bytes(5 * 1024 * 1024 * 1024), "5.0 GB");
  }

  #[test]
  fn rates_carry_the_per_second_suffix() {
    assert_eq!(human_rate(0.), "0 B/s");
    assert_eq!(human_rate(340. * 1024.), "340.0 KB/s");
    assert_eq!(human_rate(-5.), "0 B/s");
  }

  /// 间距档位严格递增且互不相同（2/4/6/8/12/16/24）：档位之间必须可
  /// 分辨，否则归一就没有意义。
  #[test]
  fn spacing_tiers_are_ascending_and_distinct() {
    let tiers = [
      space::XXS,
      space::XS,
      space::SM,
      space::MD,
      space::LG,
      space::XL,
      space::XXL,
    ];
    for pair in tiers.windows(2) {
      assert!(pair[0] < pair[1], "间距档位必须严格递增：{pair:?}");
    }
  }

  /// 字号档位严格递增且互不相同（10/11/12/14）：语义角色要能被眼睛区分。
  #[test]
  fn text_tiers_are_ascending_and_distinct() {
    let tiers = [text::CAPTION, text::META, text::BODY, text::TITLE];
    for pair in tiers.windows(2) {
      assert!(pair[0] < pair[1], "字号档位必须严格递增：{pair:?}");
    }
  }

  /// 正文档就是根字号基准：`ui_rems(BODY)` 恒等于 1rem，界面字号缩放
  /// 才能以正文为锚整体生效。
  #[test]
  fn body_text_maps_to_one_rem() {
    assert_eq!(ui_rems(text::BODY).0, 1.0);
    assert_eq!(text::BODY, DEFAULT_UI_FONT_SIZE);
  }
}
