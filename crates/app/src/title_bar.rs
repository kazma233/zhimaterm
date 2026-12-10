//! 窗口顶栏（ADR-057）：nsh 的隐藏系统标题栏 + 应用自绘顶栏。
//!
//! 背景整行标记为窗口拖拽区，按钮自己截断拖拽；macOS 红绿灯与 Windows/Linux
//! 原生窗口按钮的占位由 `title_bar()` 报告（ADR-072）。顶栏内容只读外壳状态，
//! 动作直接派发到 [`AppState`]。

use std::rc::Rc;

use nsh_core::{element::desktop::title_bar, prelude::*};

use crate::icons;
use crate::state::{AppState, Modal};
use zhimaterm_ui::scale::ui_text;
use zhimaterm_ui::widgets::{color, header_icon_svg};

pub const TITLE_BAR_HEIGHT: f32 = 34.0;

#[component]
pub fn AppTitleBar() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let settings_state = state.clone();
  let shortcuts = state.clone();
  let theme_state = state.clone();
  let title = {
    let state = state.clone();
    move || {
      // 标题随聚焦格的会话走：布局重建与格焦点切换都要刷新。
      let _ = state.layout_rev.get();
      let _ = state.focus_rev.get();
      state
        .active_tab()
        .map(|tab| tab.title())
        .unwrap_or_else(|| "ZhimaTerm".to_owned())
    }
  };

  view()
    .test_id("title-bar")
    .flex_none()
    .w_full()
    .h(px(TITLE_BAR_HEIGHT))
    .flex_row()
    .items_center()
    .gap_1()
    .pl(move || title_bar().left)
    .pr(move || title_bar().right)
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
    .border_b_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
    .window_drag(true)
    .child(
      view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .pl(px(6.0))
        .child(
          text(title)
            .number_of_lines(1)
            .text_size(ui_text(12.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        ),
    )
    .child(
      view().window_drag(false).child(
        view()
          .w(px(26.0))
          .h(px(22.0))
          .flex_row()
          .items_center()
          .justify_center()
          .gap(px(2.0))
          .rounded(px(5.0))
          .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
          .role(nsh_core::AccessibilityRole::Button)
          .label("切换主题")
          .on_press(move || {
            theme_state.modal.set(Modal::Theme);
          })
          .child(
            view()
              .size(px(5.0))
              .rounded(px(2.5))
              .bg(move || color(zhimaterm_ui::theme::scheme().background))
              .border_1()
              .border_color(move || color(zhimaterm_ui::theme::tokens().border_control)),
          )
          .child(
            view()
              .size(px(5.0))
              .rounded(px(2.5))
              .bg(move || color(zhimaterm_ui::theme::scheme().foreground)),
          )
          .child(view().size(px(5.0)).rounded(px(2.5)).bg(move || {
            let scheme = zhimaterm_ui::theme::scheme();
            color(scheme.ui_accent.unwrap_or(scheme.cursor))
          })),
      ),
    )
    .child(
      view()
        .window_drag(false)
        .child(header_icon_svg(icons::SHORTCUTS, "快捷键", move || {
          shortcuts.modal.set(Modal::Shortcuts);
        })),
    )
    .child(
      view()
        .window_drag(false)
        .child(header_icon_svg(icons::SETTINGS, "设置", move || {
          settings_state.open_settings();
        })),
    )
}
