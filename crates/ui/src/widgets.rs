//! 应用级通用组件：按钮、徽章、卡片、弹层与表单行。
//!
//! 这些组件只认 [`super::theme`] 的 token，不认识任何业务类型（ADR-072）；
//! 业务视图在 `crates/app` 里组合它们。

use std::rc::Rc;

use nsh_base::hover_card;
use nsh_core::{
  element::{AccessibilityRole, AnyElement, ImageSrc, input},
  prelude::*,
};

use super::scale::ui_text;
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
        .text_size(ui_text(12.0))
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
    .child(
      text(label)
        .text_size(ui_text(12.0))
        .text_color(move || color(tokens().fg)),
    )
}

/// 危险按钮：与 [`primary_button`] 同形，底色与文字走 danger 档；文字
/// 用 `readable_on` 保证在彩底上的对比（`danger_text` 是对面板底调的）。
pub fn danger_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .h(px(26.0))
    .px(px(10.0))
    .items_center()
    .justify_center()
    .rounded(px(5.0))
    .bg(move || color(tokens().bg_danger))
    .hover(|s| s.opacity(0.9))
    .active(|s| s.opacity(0.75))
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(ui_text(12.0))
        .text_color(move || color(zhimaterm_base::theme::readable_on(tokens().bg_danger))),
    )
}

/// 小片按钮：工具栏里的紧凑动作（h24，设置 Hooks 页、钩子行）。
pub fn chip_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .h(px(24.0))
    .px(px(8.0))
    .items_center()
    .justify_center()
    .gap(px(4.0))
    .rounded(px(4.0))
    .bg(move || color(tokens().bg_row))
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .active(|s| s.opacity(0.8))
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(
      text(label)
        .text_size(ui_text(10.0))
        .text_color(move || color(tokens().fg)),
    )
}

/// 行内文字动作：链接式按钮（连接行的连接/编辑/删除、「清空搜索」）。
/// `tint` 由调用方给（accent/danger 等语义色），悬停与按压反馈与其他按钮一致。
pub fn text_action(
  label: impl IntoReactive<SharedString>,
  tint: impl Fn() -> AdaptiveColor + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  view()
    .h(px(22.0))
    .px(px(6.0))
    .items_center()
    .justify_center()
    .rounded(px(4.0))
    .hover(|s| s.bg(move || color(tokens().bg_row_hover)))
    .active(|s| s.opacity(0.75))
    .role(AccessibilityRole::Button)
    .on_press(on_press)
    .child(text(label).text_size(ui_text(10.0)).text_color(tint))
}

/// 键值信息行：左标签右值，值截断保行高（信任指纹、SFTP 源路径、运行信息）。
pub fn kv_row(label: impl IntoReactive<SharedString>, value: impl IntoReactive<SharedString>) -> impl IntoElement {
  view()
    .flex_row()
    .gap_2()
    .items_start()
    .child(
      text(label)
        .w(px(68.0))
        .flex_none()
        .text_size(ui_text(10.0))
        .text_color(move || color(tokens().fg_muted)),
    )
    .child(
      text(value)
        .flex_1()
        .min_w(px(0.0))
        .truncate()
        .text_size(ui_text(10.0))
        .text_color(move || color(tokens().fg_secondary)),
    )
}

/// 内联错误文字（表单校验、远端操作失败）。
pub fn error_text(message: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(message)
    .text_size(ui_text(10.0))
    .text_color(move || color(tokens().danger_text))
}

/// 分段切换容器：内衬底 + 内边距，子项是 [`segment`]。
/// 内段圆角 3px 与容器同心（容器 rounded 5 − 内衬 2）。
pub fn segment_bar(children: impl IntoElement) -> impl IntoElement {
  view()
    .flex_row()
    .gap(px(2.0))
    .p(px(2.0))
    .rounded(px(5.0))
    .bg(move || color(tokens().bg_row))
    .child(children)
}

/// 标签后的说明按钮：小圆问号，悬停展开带底色的说明卡（ADR-071 修订）。
/// 说明卡走 HoverCard 的 popup 外观，长文本限宽；nsh 的 hint tooltip 在
/// 桌面端不画背景，长说明会叠在表单上。
pub fn info_hint(label: impl Into<SharedString>, hint: impl Into<SharedString>) -> AnyElement {
  let label: SharedString = label.into();
  let hint: SharedString = hint.into();
  hover_card()
    .open_delay(0.0)
    .close_delay(0.0)
    .popup_style(|s| s.max_w(px(320.0)))
    .trigger(
      view()
        .size(px(14.0))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(7.0))
        .border_1()
        .border_color(move || color(tokens().border_control))
        .focusable(true)
        .role(AccessibilityRole::Button)
        .label(move || label.clone())
        .child(
          text("?")
            .text_size(ui_text(9.0))
            .text_color(move || color(tokens().fg_muted)),
        ),
    )
    .child(
      view()
        .w(px(280.0))
        .p_2()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || color(tokens().border_default))
        .bg(move || color(tokens().bg_root))
        .shadow_md()
        .child(
          text(move || hint.clone())
            .text_size(ui_text(11.0))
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
  let checked_state = checked.clone();
  let checked_border = checked.clone();
  let checked_bg = checked.clone();
  let checked_mark = checked.clone();
  view()
    .flex_row()
    .items_center()
    .gap_2()
    .py(px(4.0))
    .role(AccessibilityRole::Checkbox)
    .accessibility_state(move || nsh_core::AccessibilityState {
      checked: Some(if checked_state() {
        nsh_core::Checked::True
      } else {
        nsh_core::Checked::False
      }),
      ..nsh_core::AccessibilityState::default()
    })
    .on_press(on_press)
    .child(
      view()
        .size(px(14.0))
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(move || {
          if checked_border() {
            color(tokens().bg_accent)
          } else {
            color(tokens().border_control)
          }
        })
        .bg(move || {
          if checked_bg() {
            color(tokens().bg_accent)
          } else {
            color(tokens().bg_input)
          }
        })
        .children(checked_mark().then(|| {
          text("✓")
            .text_size(ui_text(9.0))
            .text_color(move || color(zhimaterm_base::theme::readable_on(tokens().bg_accent)))
            .into_element()
        })),
    )
    .child(
      text(label)
        .text_size(ui_text(11.0))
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
    .px(px(8.0))
    .py(px(4.0))
    .rounded(px(5.0))
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .shadow_md()
    .child(
      text(label)
        .text_size(ui_text(10.0))
        .text_color(move || color(tokens().fg)),
    )
    .into_element()
}

/// 28×28 SVG 图标按钮：工具栏动作（SFTP 的上级/刷新/历史/传输），外框与
/// [`icon_button`] 相同，图标用 `currentColor` 跟随主题。
pub fn icon_svg(markup: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .size(px(28.0))
    .items_center()
    .justify_center()
    .rounded(px(5.0))
    .hover(|s| s.bg(move || color(tokens().bg_hover)))
    .active(|s| s.opacity(0.7))
    .role(AccessibilityRole::Button)
    .label(label)
    .tooltip(tooltip_bubble(label))
    .on_press(on_press)
    .child(
      svg(ImageSrc::svg_markup(markup))
        .size(px(15.0))
        .pointer_events(PointerEvents::None)
        .text_color(move || color(tokens().fg_secondary)),
    )
}

/// 右键菜单的一项：动作或分隔线。动作回调自行负责收菜单与派发业务。
pub enum ContextMenuPart {
  Action {
    label: SharedString,
    danger: bool,
    on_press: Rc<dyn Fn()>,
  },
  Separator,
}

impl ContextMenuPart {
  pub fn action(label: impl Into<SharedString>, on_press: impl Fn() + 'static) -> Self {
    Self::Action {
      label: label.into(),
      danger: false,
      on_press: Rc::new(on_press),
    }
  }

  pub fn danger(label: impl Into<SharedString>, on_press: impl Fn() + 'static) -> Self {
    Self::Action {
      label: label.into(),
      danger: true,
      on_press: Rc::new(on_press),
    }
  }

  pub fn separator() -> Self {
    Self::Separator
  }
}

/// 指针处锚定的右键菜单卡片：调用方放进全窗遮罩并按指针位置摆位。
/// 条目强制单行居中，避免文字落在行顶；卡片自己吃掉按压，点空白不关菜单。
pub fn context_menu(x: f32, y: f32, parts: Vec<ContextMenuPart>) -> AnyElement {
  // 指针靠近窗口边缘时向内收，菜单不能被窗口裁掉（尤其底边的删除项）。
  const MENU_WIDTH: f32 = 120.0;
  const MENU_MARGIN: f32 = 6.0;
  let menu_height = 8.0
    + parts
      .iter()
      .map(|part| match part {
        ContextMenuPart::Action { .. } => 26.0,
        ContextMenuPart::Separator => 9.0,
      })
      .sum::<f32>()
    + 2.0;
  let surface = window();
  let x = x.clamp(
    MENU_MARGIN,
    (surface.width.0 - MENU_WIDTH - MENU_MARGIN).max(MENU_MARGIN),
  );
  let y = y.clamp(
    MENU_MARGIN,
    (surface.height.0 - menu_height - MENU_MARGIN).max(MENU_MARGIN),
  );
  view()
    .test_id("context-menu")
    .absolute()
    .left(px(x))
    .top(px(y))
    .w(px(MENU_WIDTH))
    .p(px(4.0))
    .flex_col()
    .rounded(px(8.0))
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .shadow_md()
    .on_press(|| {})
    .children(parts.into_iter().map(|part| {
      match part {
        ContextMenuPart::Separator => view()
          .h(px(1.0))
          .mx(px(4.0))
          .my(px(4.0))
          .bg(move || color(tokens().border_subtle))
          .into_element(),
        ContextMenuPart::Action {
          label,
          danger,
          on_press,
        } => view()
          .h(px(26.0))
          .px(px(8.0))
          .flex_row()
          .items_center()
          .rounded(px(4.0))
          .role(AccessibilityRole::Button)
          .hover(|s| s.bg(move || color(tokens().bg_hover)))
          .active(|s| s.opacity(0.75))
          .on_press(move || on_press())
          .child(
            text(label)
              .text_size(ui_text(11.0))
              .text_color(move || color(if danger { tokens().danger_text } else { tokens().fg })),
          )
          .into_element(),
      }
    }))
    .into_element()
}

/// 浮动卡片基座：锚定浮层（搜索条、toast、转发浮层、进程详情、主题面板）
/// 共用的圆角/描边/底色/投影。调用方继续 `.absolute()/.w()/.child()` 摆位。
pub fn floating_card() -> View {
  view()
    .rounded(px(8.0))
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
    .shadow_md()
}

/// nsh Select 默认无外观：浮层补底色/描边/圆角（ADR-073 §2）。
pub fn select_popup_style<S: Styled>(s: S) -> S {
  s.p(px(4.0))
    .rounded(px(6.0))
    .border_1()
    .border_color(move || color(tokens().border_default))
    .bg(move || color(tokens().bg_panel))
}

/// [`select_popup_style`] 配套的条目样式：条目圆角与浮层同心
/// （浮层 rounded 6 − 边框 1 − 内衬 4 ≈ 2px）。
pub const SELECT_ITEM_CLASS: &str = "px-2 py-1 rounded-xs focus:bg-accent selected:bg-accent";

/// [`select_popup_style`] 配套的列表高度：nsh 的下拉只受窗口可用空间约束，
/// 字体这类长列表会铺满整窗；这里按常规菜单高度封顶，其余行走列表滚动。
pub const SELECT_LIST_CLASS: &str = "max-h-80";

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
    .tooltip(tooltip_bubble(label))
    .on_press(on_press)
    .child(
      text(glyph)
        .text_size(ui_text(13.0))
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
    .tooltip(tooltip_bubble(label))
    .on_press(on_press)
    .child(
      text(glyph)
        .text_size(ui_text(11.0))
        .text_color(move || color(tokens().fg_secondary)),
    )
}

/// 顶栏/侧栏动作行的 SVG 图标按钮：外框与 [`header_icon_button`] 相同，
/// 图标用 `currentColor` 跟随主题（SVG 由调用方用 `include_str!` 提供）。
pub fn header_icon_svg(markup: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  header_icon_svg_impl(markup, label, on_press, false)
}

/// [`header_icon_svg`] 的强调色版：图标用主题 accent（WSL 入口与本地入口
/// 同图形、靠颜色区分，GPUI 基线口径）。
pub fn header_icon_svg_accent(
  markup: &'static str,
  label: &'static str,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  header_icon_svg_impl(markup, label, on_press, true)
}

fn header_icon_svg_impl(
  markup: &'static str,
  label: &'static str,
  on_press: impl Fn() + 'static,
  accent: bool,
) -> impl IntoElement {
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
    .tooltip(tooltip_bubble(label))
    .on_press(on_press)
    .child(
      svg(ImageSrc::svg_markup(markup))
        .size(px(14.0))
        .pointer_events(PointerEvents::None)
        .text_color(move || {
          color(if accent {
            tokens().bg_accent
          } else {
            tokens().fg_secondary
          })
        }),
    )
}

/// 分段切换里的一个选项；圆角 3px 与 [`segment_bar`] 容器同心
/// （容器 rounded 5 − 内衬 2）。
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
    .gap(px(4.0))
    .rounded(px(3.0))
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
    .child(text(label).text_size(ui_text(11.0)).text_color(move || {
      if selected_text() {
        color(zhimaterm_base::theme::readable_on(tokens().bg_accent))
      } else {
        color(tokens().fg_muted)
      }
    }))
    .children(badge().then(|| {
      view()
        .flex_none()
        .w(px(6.0))
        .h(px(6.0))
        .rounded(px(3.0))
        .bg(move || color(tokens().warn))
        .into_element()
    }))
}

/// 小节标题。
pub fn section_label(label: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(label)
    .text_size(ui_text(10.0))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(move || color(tokens().fg_dim))
}

/// 次要说明文字。
pub fn note(label: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(label)
    .text_size(ui_text(11.0))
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
        .text_size(ui_text(10.0))
        .text_color(move || color(tokens().fg_badge)),
    )
}
/// 状态圆点。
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
    .child(text(message).text_size(ui_text(11.0)).text_color(move || {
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
    .h(px(30.0))
    .px_2()
    .rounded(px(5.0))
    .border_1()
    .border_color(move || color(tokens().border_control))
    .bg(move || color(tokens().bg_input))
    .text_size(ui_text(12.0))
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
            .text_size(ui_text(13.0))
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
    .p_4()
    .gap_2()
    .child(
      text(title)
        .text_size(ui_text(12.0))
        .text_color(move || color(tokens().fg_secondary)),
    )
    .child(
      text(note)
        .text_size(ui_text(11.0))
        .text_color(move || color(tokens().fg_muted)),
    )
    .into_element()
}
