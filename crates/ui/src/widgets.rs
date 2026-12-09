//! 应用级通用组件：按钮、徽章、卡片、弹层与表单行。
//!
//! 这些组件只认 [`super::theme`] 的 token，不认识任何业务类型（ADR-072）；
//! 业务视图在 `crates/app` 里组合它们。

use nsh_core::{
  element::{AccessibilityRole, AnyElement, input},
  prelude::*,
};

use super::theme::tokens;

/// `0xRRGGBB` → 不随明暗改变的颜色（内置主题是固定观感）。
pub fn color(rgb: u32) -> AdaptiveColor {
  AdaptiveColor::from(nsh_core::color::rgb(rgb))
}

/// `0xRRGGBBAA` → 带透明度的颜色（alpha 在低字节）。
pub fn alpha(rgba: u32) -> AdaptiveColor {
  AdaptiveColor::from(nsh_core::color::rgba(rgba))
}

/// 主按钮：应用强调色底、可读前景色。
pub fn primary_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .h(px(26.0))
    .px(px(10.0))
    .items_center()
    .justify_center()
    .rounded(px(5.0))
    .bg(move || color(tokens().bg_accent))
    .hover(|s| s.opacity(0.9))
    .active(|s| s.opacity(0.75))
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(px(12.0))
        .text_color(move || color(zhimaterm_base::theme::readable_on(tokens().bg_accent))),
    )
}

/// 次按钮：面板底与描边。
pub fn secondary_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .h(px(26.0))
    .px(px(10.0))
    .items_center()
    .justify_center()
    .rounded(px(5.0))
    .border_1()
    .border_color(move || color(tokens().border_control))
    .hover(|s| s.bg(move || color(tokens().bg_row_hover)))
    .active(|s| s.opacity(0.8))
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(text(label).text_size(px(12.0)).text_color(move || color(tokens().fg)))
}

/// 图标按钮：方形、无文字，悬停有底色。
pub fn icon_button(glyph: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .size(px(28.0))
    .items_center()
    .justify_center()
    .rounded(px(5.0))
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .active(|s| s.opacity(0.7))
    .role(AccessibilityRole::Button)
    .label(label)
    .tooltip(text(label))
    .on_press(on_press)
    .child(
      text(glyph)
        .text_size(px(13.0))
        .text_color(move || color(tokens().fg_secondary)),
    )
}

/// 顶栏/侧栏动作行的小图标按钮（26×22，ADR-057 的统一外框）。
pub fn header_icon_button(glyph: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .w(px(26.0))
    .h(px(22.0))
    .items_center()
    .justify_center()
    .rounded(px(5.0))
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .active(|s| s.opacity(0.7))
    .role(AccessibilityRole::Button)
    .label(label)
    .tooltip(text(label))
    .on_press(on_press)
    .child(
      text(glyph)
        .text_size(px(11.0))
        .text_color(move || color(tokens().fg_secondary)),
    )
}

/// 分段切换里的一个选项。
pub fn segment(
  label: impl IntoReactive<SharedString>,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  let selected_state = selected.clone();
  let selected_text = selected.clone();
  let selected_bg = selected.clone();
  let selected_hover = selected.clone();
  view()
    .flex_none()
    .h(px(22.0))
    .px(px(8.0))
    .items_center()
    .justify_center()
    .rounded(px(4.0))
    .bg(move || {
      if selected_bg() {
        color(tokens().bg_accent)
      } else {
        AdaptiveColor::TRANSPARENT
      }
    })
    .hover(move |s| {
      s.bg(move || {
        if selected_hover() {
          color(tokens().bg_accent)
        } else {
          color(tokens().bg_hover)
        }
      })
    })
    .role(AccessibilityRole::Button)
    .accessibility_state(move || AccessibilityState {
      selected: selected_state(),
      ..AccessibilityState::default()
    })
    .on_press(on_press)
    .child(text(label).text_size(px(11.0)).text_color(move || {
      if selected_text() {
        color(zhimaterm_base::theme::readable_on(tokens().bg_accent))
      } else {
        color(tokens().fg_muted)
      }
    }))
}

/// 小节标题。
pub fn section_label(label: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(label)
    .text_size(px(10.0))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(move || color(tokens().fg_dim))
}

/// 次要说明文字。
pub fn note(label: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(label)
    .text_size(px(11.0))
    .text_color(move || color(tokens().fg_muted))
}

/// 键位徽章。
pub fn key_badge(keys: impl IntoReactive<SharedString>) -> impl IntoElement {
  view()
    .h(px(18.0))
    .px(px(5.0))
    .items_center()
    .justify_center()
    .rounded(px(4.0))
    .bg(move || color(tokens().bg_badge))
    .child(
      text(keys)
        .text_size(px(10.0))
        .text_color(move || color(tokens().fg_badge)),
    )
}

/// 状态圆点。
pub fn status_dot(rgb: u32) -> impl IntoElement {
  view().size(px(7.0)).rounded(px(3.5)).bg(move || color(rgb))
}

/// 横幅提示（错误/警告/普通）。
pub fn banner(message: impl IntoReactive<SharedString>, danger: bool) -> impl IntoElement {
  view()
    .w_full()
    .px_3()
    .py_2()
    .rounded(px(5.0))
    .bg(move || {
      if danger {
        color(tokens().bg_danger)
      } else {
        color(tokens().bg_warn)
      }
    })
    .child(text(message).text_size(px(11.0)).text_color(move || {
      if danger {
        color(tokens().danger_text)
      } else {
        color(tokens().warn)
      }
    }))
}

/// 表单行：左侧标签，右侧控件或说明。
pub fn field_row(label: impl IntoReactive<SharedString>, control: impl IntoElement) -> impl IntoElement {
  view()
    .w_full()
    .flex_row()
    .items_center()
    .gap_3()
    .py(px(5.0))
    .child(
      view().w(px(150.0)).flex_none().child(
        text(label)
          .text_size(px(11.0))
          .text_color(move || color(tokens().fg_secondary)),
      ),
    )
    .child(view().flex_1().min_w(px(0.0)).child(control))
}

/// 输入框的统一外观。
pub fn text_input(placeholder: impl IntoReactive<String>) -> Input {
  input()
    .h(px(28.0))
    .px_2()
    .rounded(px(5.0))
    .border_1()
    .border_color(move || color(tokens().border_control))
    .bg(move || color(tokens().bg_input))
    .text_size(px(12.0))
    .text_color(move || color(tokens().fg))
    .selection_color(move || Hsla::from(nsh_core::color::rgba(tokens().input_selection)))
    .caret_color(move || Hsla::from(nsh_core::color::rgb(tokens().accent)))
    .placeholder(placeholder)
    .placeholder_color(move || Hsla::from(nsh_core::color::rgb(tokens().fg_faint)))
}

/// 模态卡片：标题、内容、动作区。调用方负责遮罩与关闭。
pub fn modal_card(
  title: impl IntoReactive<SharedString>,
  content: impl IntoElement,
  actions: impl IntoElement,
) -> impl IntoElement {
  view()
    .w(px(560.0))
    .max_w(Percentage(92.0))
    .max_h(Percentage(86.0))
    .flex_col()
    .rounded(px(8.0))
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .child(
      view()
        .flex_none()
        .px_4()
        .py_3()
        .border_b_1()
        .border_color(move || color(tokens().border_subtle))
        .child(
          text(title)
            .text_size(px(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || color(tokens().fg)),
        ),
    )
    .child(
      view()
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .px_4()
        .py_3()
        .child(content),
    )
    .child(
      view()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_end()
        .gap_2()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(move || color(tokens().border_subtle))
        .child(actions),
    )
}

/// 全屏遮罩；点遮罩关闭。
pub fn backdrop(on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .absolute()
    .top_0()
    .bottom_0()
    .left_0()
    .right_0()
    .items_center()
    .justify_center()
    .bg(move || alpha(tokens().overlay))
    .on_press(on_press)
}

/// 一行列表项的外层样式（选中/悬停/按下）。
pub fn row_surface(selected: impl Fn() -> bool + Clone + 'static, on_press: impl Fn() + 'static) -> View {
  let hover_selected = selected.clone();
  let selected_state = selected.clone();
  view()
    .h(px(42.0))
    .mb(px(2.0))
    .px(px(8.0))
    .py(px(6.0))
    .flex_row()
    .items_center()
    .gap_2()
    .rounded(px(5.0))
    .bg(move || {
      if selected() {
        color(tokens().bg_accent)
      } else {
        color(tokens().bg_row)
      }
    })
    .hover(|s| {
      s.bg(move || {
        if hover_selected() {
          color(tokens().bg_accent)
        } else {
          color(tokens().bg_row_hover)
        }
      })
    })
    .active(|s| s.opacity(0.75))
    .role(AccessibilityRole::Button)
    .accessibility_state(move || AccessibilityState {
      selected: selected_state(),
      ..AccessibilityState::default()
    })
    .on_press(on_press)
}

/// 紧凑列表行：SFTP 文件这类高密度列表用，避免 42px 会话行高度。
pub fn compact_row(selected: impl Fn() -> bool + Clone + 'static, on_press: impl Fn() + 'static) -> View {
  let hover_selected = selected.clone();
  let selected_state = selected.clone();
  view()
    .h(px(28.0))
    .w_full()
    .px(px(6.0))
    .py(px(2.0))
    .flex_row()
    .items_center()
    .gap_1()
    .rounded(px(4.0))
    .bg(move || {
      if selected() {
        color(tokens().bg_accent)
      } else {
        AdaptiveColor::TRANSPARENT
      }
    })
    .hover(move |s| {
      s.bg(move || {
        if hover_selected() {
          color(tokens().bg_accent)
        } else {
          color(tokens().bg_hover)
        }
      })
    })
    .active(|s| s.opacity(0.75))
    .role(AccessibilityRole::Button)
    .accessibility_state(move || AccessibilityState {
      selected: selected_state(),
      ..AccessibilityState::default()
    })
    .on_press(on_press)
}

/// 把任意元素包成定宽/可滚动的容器内容。
pub fn scroll_area(content: impl IntoElement) -> impl IntoElement {
  scroll().flex_1().min_h(px(0.0)).child(content)
}

/// 空状态：标题 + 说明。
pub fn empty_state(title: impl IntoReactive<SharedString>, note: impl IntoReactive<SharedString>) -> impl IntoElement {
  view()
    .flex_1()
    .items_center()
    .justify_center()
    .gap_2()
    .child(
      text(title)
        .text_size(px(12.0))
        .text_color(move || color(tokens().fg_secondary)),
    )
    .child(
      text(note)
        .text_size(px(11.0))
        .text_color(move || color(tokens().fg_muted)),
    )
}

/// 将一个元素包装为 `AnyElement`（组合视图时方便）。
pub fn any(element: impl IntoElement) -> AnyElement {
  element.into_element()
}
