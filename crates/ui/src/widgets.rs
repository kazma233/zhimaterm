//! 应用级通用组件：按钮、徽章、卡片、弹层与表单行。
//!
//! 这些组件只认 [`super::theme`] 的 token 与 [`super::scale`] 的尺寸档位，
//! 不认识任何业务类型（ADR-072）；业务视图在 `crates/app` 里组合它们。
//! 可交互控件统一走 `nsh/base` 的语义元素（Button、Checkbox、Tab），焦点、
//! 键盘激活与无障碍状态由元素本身拥有；这里只加外观与动效。

use nsh_base::{button, checkbox, hover_card, menu_item, tab, tabs, tooltip};
use nsh_core::{
  element::{AccessibilityRole, AccessibilityState, AnyElement, ImageSrc, Svg, input},
  prelude::*,
};

use super::icons;
use super::scale::{
  CONTROL_MD, CONTROL_SM, CONTROL_XS, ControlMotion, ICON_BUTTON, ICON_BUTTON_LARGE, ICON_MD, ICON_SM, PRESS_SCALE,
  PRESS_SCALE_ICON, ROW_COMPACT, ROW_TALL, SPACE_0_5, SPACE_1, SPACE_2, SPACE_3, SPACE_4, focus_ring, radius,
  radius_lg, radius_sm, text_body, text_caption, text_meta, text_title,
};
use super::theme::tokens;
use zhimaterm_base::theme::ColorScheme;

/// `0xRRGGBB` → 不随明暗改变的颜色（内置主题是固定观感）。
pub fn color(rgb: u32) -> AdaptiveColor {
  AdaptiveColor::from(nsh_core::color::rgb(rgb))
}

/// `0xRRGGBBAA` → 带透明度的颜色（alpha 在低字节）。
pub fn alpha(rgba: u32) -> AdaptiveColor {
  AdaptiveColor::from(nsh_core::color::rgba(rgba))
}

/// `ui` 层的图标：单色 SVG，颜色跟随元素文字色。图标是装饰性的：
/// 语义由所在控件的 role/label 提供，读屏不重复朗读图形。
pub fn icon(markup: &'static str, size: f32) -> Svg {
  svg(ImageSrc::svg_markup(markup))
    .size(px(size))
    .flex_none()
    .pointer_events(PointerEvents::None)
    .accessibility_elements_hidden(true)
}

/// 主按钮：应用强调色底、可读前景色。
pub fn primary_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  button()
    .h(px(CONTROL_SM))
    .px(px(SPACE_3))
    .items_center()
    .justify_center()
    .rounded(radius())
    .bg(move || color(tokens().bg_accent))
    .hover(|s| s.opacity(0.9))
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(text_body())
        .text_color(move || color(zhimaterm_base::theme::readable_on(tokens().bg_accent))),
    )
}

/// 次按钮：面板底与描边。
pub fn secondary_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  button()
    .h(px(CONTROL_SM))
    .px(px(SPACE_3))
    .items_center()
    .justify_center()
    .rounded(radius())
    .border_1()
    .border_color(move || color(tokens().border_control))
    .hover(|s| s.bg(move || color(tokens().bg_row_hover)))
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(text_body())
        .text_color(move || color(tokens().fg)),
    )
}

/// 危险按钮：与 [`primary_button`] 同形，底色与文字走 danger 档；文字
/// 用 `readable_on` 保证在彩底上的对比（`danger_text` 是对面板底调的）。
pub fn danger_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  button()
    .h(px(CONTROL_SM))
    .px(px(SPACE_3))
    .items_center()
    .justify_center()
    .rounded(radius())
    .bg(move || color(tokens().bg_danger))
    .hover(|s| s.opacity(0.9))
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(text_body())
        .text_color(move || color(zhimaterm_base::theme::readable_on(tokens().bg_danger))),
    )
}

/// 小片按钮：工具栏里的紧凑动作（h24，设置 Hooks 页、钩子行）。
pub fn chip_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  button()
    .h(px(ICON_BUTTON))
    .px(px(SPACE_2))
    .items_center()
    .justify_center()
    .gap(px(SPACE_1))
    .rounded(radius_sm())
    .bg(move || color(tokens().bg_row))
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(text_meta())
        .text_color(move || color(tokens().fg)),
    )
}

/// 主题行：配色三色预览 + 名称，选中态是条目自身的表面。
pub fn theme_option(
  name: &'static str,
  scheme: ColorScheme,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  let hover_selected = selected.clone();
  let text_selected = selected.clone();
  let bg_selected = selected.clone();
  button()
    .h(px(ROW_COMPACT))
    .w_full()
    .flex_none()
    .flex_row()
    .items_center()
    .gap(px(SPACE_2))
    .px(px(SPACE_2))
    .rounded(radius_sm())
    .bg(move || {
      if bg_selected() {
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
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .selected(selected)
    .on_press(on_press)
    .child(
      view()
        .w(px(24.0))
        .h(px(14.0))
        .flex_none()
        .flex_row()
        .overflow_hidden()
        .rounded(radius_sm())
        .border_1()
        .border_color(move || color(tokens().border_control))
        .child(view().flex_1().h_full().bg(move || color(scheme.background)))
        .child(view().flex_1().h_full().bg(move || color(scheme.foreground)))
        .child(
          view()
            .flex_1()
            .h_full()
            .bg(move || color(scheme.ui_accent.unwrap_or(scheme.cursor))),
        ),
    )
    .child(text(name).flex_1().text_size(text_meta()).text_color(move || {
      if text_selected() {
        color(zhimaterm_base::theme::readable_on(tokens().bg_accent))
      } else {
        color(tokens().fg)
      }
    }))
}

/// 开关型小片按钮：选中时用 accent 底，状态同时暴露给读屏。
pub fn chip_toggle(
  label: impl IntoReactive<SharedString>,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  let hover_selected = selected.clone();
  let bg_selected = selected.clone();
  button()
    .h(px(ICON_BUTTON))
    .px(px(SPACE_2))
    .items_center()
    .justify_center()
    .rounded(radius_sm())
    .bg(move || {
      if bg_selected() {
        color(tokens().bg_accent)
      } else {
        color(tokens().bg_row)
      }
    })
    .hover(move |s| {
      if hover_selected() {
        s
      } else {
        s.bg(move || color(tokens().bg_hover))
      }
    })
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .selected(selected)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(text_meta())
        .text_color(move || color(tokens().fg)),
    )
}

/// 行内文字动作：低强调按钮（连接行的连接/编辑/删除、「清空搜索」）。
/// `tint` 由调用方给（accent/danger 等语义色），悬停与按压反馈与其他按钮一致。
pub fn text_action(
  label: impl IntoReactive<SharedString>,
  tint: impl Fn() -> AdaptiveColor + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  button()
    .h(px(CONTROL_XS))
    .px(px(SPACE_2))
    .items_center()
    .justify_center()
    .rounded(radius_sm())
    .hover(|s| s.bg(move || color(tokens().bg_row_hover)))
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(text(label).text_size(text_meta()).text_color(tint))
}

/// 键值信息行：左标签右值，值截断保行高（信任指纹、SFTP 源路径、运行信息）。
pub fn kv_row(label: impl IntoReactive<SharedString>, value: impl IntoReactive<SharedString>) -> impl IntoElement {
  view()
    .flex_row()
    .gap_2()
    .items_start()
    .child(
      text(label)
        .w(px(64.0))
        .flex_none()
        .text_size(text_meta())
        .text_color(move || color(tokens().fg_muted)),
    )
    .child(
      text(value)
        .flex_1()
        .min_w(px(0.0))
        .truncate()
        .text_size(text_meta())
        .text_color(move || color(tokens().fg_secondary)),
    )
}

/// 内联错误文字（表单校验、远端操作失败）。
pub fn error_text(message: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(message)
    .text_size(text_body())
    .text_color(move || color(tokens().danger_text))
}

/// 分段切换容器：内衬底 + 内边距，子项是 [`segment`]。
pub fn segment_bar(children: impl IntoElement) -> impl IntoElement {
  tabs()
    .flex_row()
    .gap(px(SPACE_0_5))
    .p(px(SPACE_0_5))
    .rounded(radius())
    .bg(move || color(tokens().bg_row))
    .child(children)
}

/// 标签后的说明按钮：小圆形帮助图标，悬停展开带底色的说明卡。
/// 说明卡走 HoverCard 的 popup 外观，长文本限宽；nsh 的 hint tooltip 在
/// 桌面端不画背景，长说明会叠在表单上（ADR-071 修订）。
pub fn info_hint(label: impl Into<SharedString>, hint: impl Into<SharedString>) -> AnyElement {
  let label: SharedString = label.into();
  let hint: SharedString = hint.into();
  let hint_label = hint.clone();
  hover_card()
    .open_delay(0.0)
    .close_delay(0.0)
    .popup_style(|s| s.max_w(px(320.0)))
    .trigger(
      button()
        .size(px(16.0))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(radius_sm())
        .border_1()
        .border_color(move || color(tokens().border_control))
        .focus_visible(focus_ring)
        .role(AccessibilityRole::Button)
        .accessibility_label(move || label.clone())
        .accessibility_description(move || hint_label.clone())
        .child(icon(icons::HELP, 12.0).text_color(move || color(tokens().fg_muted))),
    )
    .child(
      view()
        .w(px(280.0))
        .p_2()
        .rounded(radius_sm())
        .border_1()
        .border_color(move || color(tokens().border_default))
        .bg(move || color(tokens().bg_root))
        .shadow_md()
        .child(
          text(move || hint.clone())
            .text_size(text_meta())
            .text_color(move || color(tokens().fg_secondary)),
        ),
    )
    .into_element()
}

/// 复选框行：勾选框 + 标签 + 可选说明。勾选态走 accent 底、对勾用
/// `readable_on` 保对比；无障碍暴露 checked 状态。
pub fn check_row(
  label: &'static str,
  checked: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
  hint: Option<SharedString>,
) -> AnyElement {
  let checked_prop = checked.clone();
  let checked_mark = checked;
  checkbox()
    .checked(checked_prop)
    .on_change(move |_: &bool| on_press())
    .flex_row()
    .items_center()
    .gap_2()
    .py(px(SPACE_1))
    .indicator_style(|s| {
      s.size(px(16.0))
        .items_center()
        .justify_center()
        .rounded(radius_sm())
        .border_1()
        .border_color(color(tokens().border_control))
        .bg(color(tokens().bg_input))
        .checked(|s| s.border_color(color(tokens().bg_accent)).bg(color(tokens().bg_accent)))
    })
    // 勾住官方 Checkbox 的 checked 投影，由信号决定出现/消失。
    .indicator(when(checked_mark, move || {
      icon(icons::CHECK, 12.0)
        .test_id("checkbox-check")
        .text_color(move || color(zhimaterm_base::theme::readable_on(tokens().bg_accent)))
    }))
    .child(
      text(label)
        .text_size(text_meta())
        .text_color(move || color(tokens().fg)),
    )
    .children(hint.map(|hint| info_hint(format!("「{label}」的说明"), hint)))
    .into_element()
}

/// 竖分隔线（工具栏里分组动作）。
pub fn v_divider() -> impl IntoElement {
  view()
    .w(px(1.0))
    .h(px(20.0))
    .flex_none()
    .bg(move || color(tokens().border_subtle))
    .into_element()
}

/// 横分隔线。
pub fn h_divider() -> impl IntoElement {
  view()
    .w_full()
    .h(px(1.0))
    .flex_none()
    .bg(move || color(tokens().border_subtle))
    .into_element()
}

/// 悬浮提示气泡：nsh 的 `.tooltip(..)` 只把内容原样画出来，不给底色；
/// 这里统一用面板底 + 前景色 + 描边，避免黑底黑字。
pub fn tooltip_bubble(label: impl IntoReactive<SharedString>) -> AnyElement {
  view()
    .px(px(SPACE_2))
    .py(px(SPACE_1))
    .rounded(radius_sm())
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .shadow_md()
    .child(
      text(label)
        .text_size(text_meta())
        .text_color(move || color(tokens().fg)),
    )
    .into_element()
}

/// 工具栏 SVG 图标按钮（28×28）：外框与 [`header_icon_svg`] 相同，
/// 图标用 `currentColor` 跟随主题。
pub fn icon_svg(markup: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  icon_svg_sized(markup, label, ICON_BUTTON_LARGE, ICON_MD, on_press, false)
}

/// 工具栏 SVG 图标按钮，可用强调色（WSL 入口与本地入口同图形、靠颜色区分）。
pub fn icon_svg_accent(markup: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  icon_svg_sized(markup, label, ICON_BUTTON_LARGE, ICON_MD, on_press, true)
}

/// 官方 Menu/ContextMenu 的弹层外观：底色、描边、圆角、内衬与投影。
pub fn menu_popup_style<S: Styled>(s: S) -> S {
  s.p(px(SPACE_1))
    .rounded(radius_lg())
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .shadow_md()
}

/// 官方菜单的一项：保留我们的 26px 行高、主题色与 danger 文字。
pub fn menu_action(label: impl Into<SharedString>, danger: bool, on_select: impl Fn() + 'static) -> impl IntoElement {
  let label: SharedString = label.into();
  menu_item()
    .destructive(danger)
    .on_select(on_select)
    .h(px(CONTROL_SM))
    .px(px(SPACE_2))
    .flex_row()
    .items_center()
    .rounded(radius_sm())
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .focus_visible(|s| s.bg(move || color(tokens().bg_hover)))
    .child(
      text(label)
        .text_size(text_meta())
        .text_color(move || color(if danger { tokens().danger_text } else { tokens().fg })),
    )
}

/// 浮动卡片基座：锚定浮层（搜索条、toast、转发浮层、进程详情、主题面板）
/// 共用的圆角/描边/底色/投影。调用方继续 `.absolute()/.w()/.child()` 摆位。
pub fn floating_card() -> View {
  view()
    .rounded(radius_lg())
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .shadow_md()
}

/// nsh Select 默认无外观：浮层补底色/描边/圆角（ADR-073 §2）。
pub fn select_popup_style<S: Styled>(s: S) -> S {
  s.p(px(SPACE_1))
    .rounded(radius_lg())
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .shadow_md()
}

/// [`select_popup_style`] 配套的条目样式：固定行高，候选字体预览不改变
/// 虚拟列表的行高（字体度量差异会让复用单元格跳动）；条目圆角与浮层同心
/// （浮层 radius-lg − 边框 1 − 内衬 4 ≈ radius-sm）。
pub const SELECT_ITEM_CLASS: &str =
  "flex h-6 items-center px-2 rounded-(--radius-sm) focus:bg-accent selected:bg-accent";

/// [`select_popup_style`] 配套的列表高度：nsh 的下拉只受窗口可用空间约束，
/// 字体这类长列表会铺满整窗；这里按常规菜单高度封顶，其余行走列表滚动。
pub const SELECT_LIST_CLASS: &str = "max-h-80";

/// 顶栏/侧栏动作行的 SVG 图标按钮：24×24，图标用 `currentColor`。
pub fn header_icon_svg(markup: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  icon_svg_sized(markup, label, ICON_BUTTON, ICON_SM, on_press, false)
}

/// [`header_icon_svg`] 的强调色版：图标用主题 accent（WSL 入口与本地入口
/// 同图形、靠颜色区分，GPUI 基线口径）。
pub fn header_icon_svg_accent(
  markup: &'static str,
  label: &'static str,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  icon_svg_sized(markup, label, ICON_BUTTON, ICON_SM, on_press, true)
}

fn icon_svg_sized(
  markup: &'static str,
  label: &'static str,
  box_size: f32,
  icon_size: f32,
  on_press: impl Fn() + 'static,
  accent: bool,
) -> impl IntoElement {
  button()
    .size(px(box_size))
    .items_center()
    .justify_center()
    .rounded(radius())
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .active(|s| s.scale(PRESS_SCALE_ICON))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .accessibility_label(label)
    .tooltip(tooltip().child(tooltip_bubble(label)))
    .on_press(on_press)
    .child(icon(markup, icon_size).text_color(move || {
      color(if accent {
        tokens().bg_accent
      } else {
        tokens().fg_secondary
      })
    }))
}

/// 分段切换里的一个选项；圆角与 [`segment_bar`] 容器同心。
pub fn segment(
  label: impl IntoReactive<SharedString>,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  segment_with_badge(label, selected, on_press, || false)
}

/// [`segment`] 带告警徽点（ADR-067 §2）：6px warn 圆点，亮着表示这一段
/// 里有「需要看的事」（转发失败 / 未读历史），与选中态无关。
pub fn segment_with_badge(
  label: impl IntoReactive<SharedString>,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
  badge: impl Fn() -> bool + Clone + 'static,
) -> impl IntoElement {
  let selected_text = selected.clone();
  let selected_bg = selected.clone();
  let selected_hover = selected;
  tab()
    .selected(selected_text.clone())
    .on_press(on_press)
    .flex_none()
    .h(px(22.0))
    .px(px(SPACE_2))
    .items_center()
    .justify_center()
    .gap(px(SPACE_1))
    .rounded(radius_sm())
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
    .focus_visible(focus_ring)
    .control_motion()
    .child(text(label).text_size(text_meta()).text_color(move || {
      if selected_text() {
        color(zhimaterm_base::theme::readable_on(tokens().bg_accent))
      } else {
        color(tokens().fg_muted)
      }
    }))
    .child(when(badge, move || {
      view()
        .flex_none()
        .w(px(6.0))
        .h(px(6.0))
        .rounded_full()
        .bg(move || color(tokens().warn))
    }))
}

/// 小节标题。
pub fn section_label(label: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(label)
    .text_size(text_meta())
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(move || color(tokens().fg_dim))
}

/// 次要说明文字。
pub fn note(label: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(label)
    .text_size(text_meta())
    .text_color(move || color(tokens().fg_muted))
}

/// 键位徽章。
pub fn key_badge(keys: impl IntoReactive<SharedString>) -> impl IntoElement {
  view()
    .h(px(18.0))
    .px(px(SPACE_1))
    .items_center()
    .justify_center()
    .rounded(radius_sm())
    .bg(move || color(tokens().bg_badge))
    .child(
      text(keys)
        .text_size(text_caption())
        .text_color(move || color(tokens().fg_badge)),
    )
}

/// 横幅提示（错误/警告/普通）。
pub fn banner(message: impl IntoReactive<SharedString>, danger: bool) -> impl IntoElement {
  view()
    .w_full()
    .px_3()
    .py_2()
    .rounded(radius())
    .bg(move || {
      if danger {
        color(tokens().bg_danger)
      } else {
        color(tokens().bg_warn)
      }
    })
    .child(text(message).text_size(text_meta()).text_color(move || {
      // 彩底上的文字走 readable_on：danger_text/warn 是对面板底调的，
      // 直接叠在同色系底上没有对比保证。
      if danger {
        color(zhimaterm_base::theme::readable_on(tokens().bg_danger))
      } else {
        color(zhimaterm_base::theme::readable_on(tokens().bg_warn))
      }
    }))
}

/// 输入框的统一外观：h30 与下拉触发器同高，控件族只有这一档。
pub fn text_input(placeholder: impl IntoReactive<String>) -> Input {
  input()
    .h(px(CONTROL_MD))
    .px(px(SPACE_2))
    .rounded(radius())
    .border_1()
    .border_color(move || color(tokens().border_control))
    .bg(move || color(tokens().bg_input))
    .text_size(text_body())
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
) -> View {
  modal_card_sized(px(560.0).into(), title, content, actions)
}

/// 指定宽度的模态卡片（连接弹窗按窗口比例定宽）。高度由调用方在外层
/// `.h/.min_h/.max_h` 约束；内容区纵向伸展，供内部滚动容器吃满剩余高度。
pub fn modal_card_sized(
  width: Length,
  title: impl IntoReactive<SharedString>,
  content: impl IntoElement,
  actions: impl IntoElement,
) -> View {
  view()
    .w(width)
    .max_w(Percentage(92.0))
    .max_h(Percentage(86.0))
    .flex_col()
    .rounded(radius_lg())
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
            .text_size(text_title())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || color(tokens().fg)),
        ),
    )
    .child(
      view()
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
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

/// 全屏遮罩 + 居中内容；点遮罩触发 `on_press`（通常是关闭）。内容层单独
/// 消费按压，卡片里的空白处不会冒泡到遮罩——只有点卡片外才关闭。
pub fn backdrop(on_press: impl Fn() + 'static, content: impl IntoElement) -> impl IntoElement {
  view()
    .test_id("modal-backdrop")
    .absolute()
    .top_0()
    .bottom_0()
    .left_0()
    .right_0()
    .items_center()
    .justify_center()
    .bg(move || alpha(tokens().overlay))
    .on_press(on_press)
    .child(view().on_press(|| {}).child(content))
}

/// 侧栏/设置分类导航项：选中态是条目自身的表面，键盘可达。
pub fn nav_item(
  label: impl IntoReactive<SharedString>,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  let hover_selected = selected.clone();
  let text_selected = selected.clone();
  let bg_selected = selected.clone();
  button()
    .h(px(ROW_COMPACT))
    .w_full()
    .flex_none()
    .flex_row()
    .items_center()
    .px(px(SPACE_2))
    .rounded(radius())
    .bg(move || {
      if bg_selected() {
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
    .active(|s| s.scale(PRESS_SCALE))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .selected(selected)
    .on_press(on_press)
    .child(text(label).text_size(text_body()).text_color(move || {
      if text_selected() {
        color(zhimaterm_base::theme::readable_on(tokens().bg_accent))
      } else {
        color(tokens().fg_secondary)
      }
    }))
}

/// 主题切换按钮：三个色点预览当前终端配色；键盘可达、带无障碍名称。
pub fn theme_swatch(on_press: impl Fn() + 'static) -> impl IntoElement {
  button()
    .size(px(ICON_BUTTON))
    .flex_row()
    .items_center()
    .justify_center()
    .gap(px(SPACE_0_5))
    .rounded(radius())
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .active(|s| s.scale(PRESS_SCALE_ICON))
    .focus_visible(focus_ring)
    .control_motion()
    .role(AccessibilityRole::Button)
    .accessibility_label("切换主题")
    .tooltip(tooltip().child(tooltip_bubble("切换主题")))
    .on_press(on_press)
    .child(
      view()
        .size(px(5.0))
        .rounded_full()
        .bg(move || color(super::theme::scheme().background))
        .border_1()
        .border_color(move || color(tokens().border_control)),
    )
    .child(
      view()
        .size(px(5.0))
        .rounded_full()
        .bg(move || color(super::theme::scheme().foreground)),
    )
    .child(view().size(px(5.0)).rounded_full().bg(move || {
      let scheme = super::theme::scheme();
      color(scheme.ui_accent.unwrap_or(scheme.cursor))
    }))
}

/// 一行列表项的外层样式（选中/悬停/按下）。
pub fn row_surface(selected: impl Fn() -> bool + Clone + 'static, on_press: impl Fn() + 'static) -> View {
  let hover_selected = selected.clone();
  let selected_state = selected.clone();
  view()
    .h(px(ROW_TALL))
    .mb(px(SPACE_0_5))
    .px(px(SPACE_2))
    .py(px(SPACE_1))
    .flex_row()
    .items_center()
    .gap_2()
    .rounded(radius())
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
    .active(|s| s.bg(move || color(tokens().bg_hover)))
    .control_motion()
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
    .h(px(ROW_COMPACT))
    .w_full()
    .px(px(SPACE_2))
    .flex_row()
    .items_center()
    .gap_1()
    .rounded(radius_sm())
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
    .active(|s| s.bg(move || color(tokens().bg_hover)))
    .control_motion()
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

/// 空状态（面板形）：占据剩余空间居中，标题 + 说明。需要局部空态时由
/// 调用方给外层容器限高（min_h）或留白（py），面板本身只负责居中与排版。
pub fn empty_state_panel(
  title: impl IntoReactive<SharedString>,
  note: impl IntoReactive<SharedString>,
) -> impl IntoElement {
  view()
    .flex_1()
    .items_center()
    .justify_center()
    .p(px(SPACE_4))
    .gap_2()
    .child(
      text(title)
        .text_size(text_body())
        .text_color(move || color(tokens().fg_secondary)),
    )
    .child(
      text(note)
        .text_size(text_meta())
        .text_color(move || color(tokens().fg_muted)),
    )
    .into_element()
}
