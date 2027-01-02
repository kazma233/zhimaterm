//! 应用级通用组件：按钮、徽章、卡片、弹层与表单行。
//!
//! 这些组件只认 [`super::theme`] 的 token 与 [`super::scale`] 的尺寸档位，
//! 不认识任何业务类型（ADR-072）；业务视图在 `crates/app` 里组合它们。
//! 可交互控件统一走 `nsh/base` 的语义元素（Button、Checkbox、Tab），焦点、
//! 键盘激活与无障碍状态由元素本身拥有；这里只加外观与动效。

use nsh_base::menu_item;
use nsh_core::{
  EllipsizeMode,
  element::{AccessibilityRole, AccessibilityState, AnyElement, ImageSrc, IntoTooltip, Svg},
  geometry::Axis,
  prelude::*,
};
pub use nsh_ui::BadgeVariant;
use nsh_ui::{
  AlertVariant, BadgeElement, ButtonElement, ButtonVariant, CardElement, DropdownMenuEvent, IconName, InputElement,
  MenuItemVariant, PressEvent, Size, SwitchElement, ToggleVariant, alert, alert_description, badge as nsh_ui_badge,
  button as nsh_ui_button, card, card_action, card_content, card_footer, card_header, card_title, checkbox,
  description_details, description_item, description_term, dropdown_menu, dropdown_menu_item, dropdown_menu_separator,
  empty, empty_description, empty_header, empty_title, hover_card, icon as nsh_ui_icon, input, kbd,
  scroll_area as nsh_scroll_area, separator, switch as nsh_ui_switch, toggle, tooltip,
};
use std::rc::Rc;

use super::icons;
use super::scale::{
  CONTROL_SM, ControlMotion, ICON_BUTTON, ICON_BUTTON_LARGE, ICON_MD, ICON_SM, ROW_COMPACT, ROW_TALL, SPACE_0_5,
  SPACE_1, SPACE_2, radius, radius_lg, radius_sm, text_body, text_meta,
};
use super::theme::tokens;
use zhimaterm_base::theme::ColorScheme;

pub type TextInput = InputElement;

/// 单行文本在宽度不足时保留首尾、从中间省略；适合会话名、路径与命令。
pub fn middle_ellipsis(content: impl IntoReactive<SharedString>) -> Text {
  text(content).number_of_lines(1).text_overflow(EllipsizeMode::Middle)
}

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
  let label = label.into_reactive();
  nsh_ui_button()
    .variant(ButtonVariant::Default)
    .size(Size::Sm)
    .on_press(move |_: &PressEvent| on_press())
    .child(text(label))
}

/// 次按钮：面板底与描边。
pub fn secondary_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  let label = label.into_reactive();
  nsh_ui_button()
    .variant(ButtonVariant::Outline)
    .size(Size::Sm)
    .on_press(move |_: &PressEvent| on_press())
    .child(text(label))
}

/// 危险按钮：与 [`primary_button`] 同形；底色与文字由 nsh-ui 的
/// `destructive` / `destructive-foreground` 映射到 `bg_danger` /
/// `fg_on_danger`，对比度由主题桥统一守门。
pub fn danger_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  let label = label.into_reactive();
  nsh_ui_button()
    .variant(ButtonVariant::Destructive)
    .size(Size::Sm)
    .on_press(move |_: &PressEvent| on_press())
    .child(text(label))
}

/// 小片按钮：工具栏里的紧凑动作（XS，设置 Hooks 页、钩子行）。
pub fn chip_button(label: impl IntoReactive<SharedString>, on_press: impl Fn() + 'static) -> impl IntoElement {
  let label = label.into_reactive();
  nsh_ui_button()
    .variant(ButtonVariant::Secondary)
    .size(Size::Xs)
    .on_press(move |_: &PressEvent| on_press())
    .child(text(label))
}

/// 动作按钮的语义档：nsh-ui 的 Default / Outline / Destructive 三种 variant。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionTone {
  Primary,
  Secondary,
  Danger,
}

/// 带启用态的标准动作按钮：SM 用于对话框动作区，XS 用于紧凑行操作。
pub fn action_button(
  label: &'static str,
  tone: ActionTone,
  compact: bool,
  enabled: bool,
  on_press: impl Fn() + 'static,
) -> ButtonElement {
  let variant = match tone {
    ActionTone::Primary => ButtonVariant::Default,
    ActionTone::Secondary => ButtonVariant::Outline,
    ActionTone::Danger => ButtonVariant::Destructive,
  };
  nsh_ui_button()
    .variant(variant)
    .size(if compact { Size::Xs } else { Size::Sm })
    .flex_none()
    .disabled(!enabled)
    .accessibility_label(label)
    .on_press(move |_: &PressEvent| on_press())
    .child(text(label))
}

/// 状态徽标：nsh-ui Badge 的薄包装，只接文案与官方变体。
pub fn badge(label: impl IntoReactive<SharedString>, variant: BadgeVariant) -> BadgeElement {
  let label = label.into_reactive();
  nsh_ui_badge().variant(variant).child(text(label))
}

/// 开关：nsh-ui Switch 的薄包装；值由调用方持有，变更后回传下一态。
pub fn switch_toggle(checked: bool, label: &'static str, on_change: impl Fn(bool) + 'static) -> SwitchElement {
  nsh_ui_switch()
    .checked(checked)
    .size(Size::Sm)
    .accessibility_label(label)
    .on_change(move |next: &bool| on_change(*next))
}

/// 主题行：配色三色预览 + 名称，选中态是条目自身的表面。
pub fn theme_option(
  name: &'static str,
  scheme: ColorScheme,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> ButtonElement {
  let row_id = format!("theme-option:{name}");
  let swatch_id = format!("theme-swatch:{name}");
  nsh_ui_button()
    .variant(ButtonVariant::Ghost)
    .size(Size::Sm)
    .test_id(&row_id)
    .h(px(ROW_COMPACT))
    .w_full()
    .items_center()
    .justify_start()
    .gap(px(SPACE_2))
    .px(px(SPACE_2))
    .selected(selected)
    .on_press(move |_: &PressEvent| on_press())
    .child(
      view()
        .test_id(&swatch_id)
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
    .child(text(name).flex_1().text_color(move || color(tokens().fg)))
}

/// 标题行动作菜单的一项：领域层只描述语义，官方 DropdownMenu 负责弹层、
/// 焦点与键盘。
pub struct OverflowMenuItem {
  label: SharedString,
  danger: bool,
  enabled: bool,
  on_select: Rc<dyn Fn()>,
}

impl OverflowMenuItem {
  pub fn new(label: impl Into<SharedString>, danger: bool, enabled: bool, on_select: impl Fn() + 'static) -> Self {
    Self {
      label: label.into(),
      danger,
      enabled,
      on_select: Rc::new(on_select),
    }
  }
}

/// 标题行右上角的 `…` 菜单：由官方 DropdownMenu 承载，`footer` 放在分隔线
/// 之后（版本信息一类的只读补充）。返回元素由调用方放进 CardAction。
pub fn overflow_menu(
  trigger_label: &'static str,
  open: Signal<bool>,
  items: Vec<OverflowMenuItem>,
  footer: Option<AnyElement>,
) -> AnyElement {
  let mut menu = dropdown_menu()
    .trigger(
      nsh_ui_button()
        .variant(ButtonVariant::Ghost)
        .size(Size::Xs)
        .icon_only(true)
        .accessibility_label(trigger_label)
        .child(nsh_ui_icon().name(IconName::Ellipsis)),
    )
    .align(nsh_core::overlay::Align::End)
    .open(move || Some(open.get()))
    .on_open_change(move |event: &DropdownMenuEvent| {
      if let DropdownMenuEvent::OpenChange(next, _) = event {
        open.set(*next);
      }
    })
    .children(items.into_iter().map(|item| {
      let on_select = item.on_select;
      dropdown_menu_item()
        .variant(if item.danger {
          MenuItemVariant::Destructive
        } else {
          MenuItemVariant::Default
        })
        .disabled(!item.enabled)
        .on_select(move || on_select())
        .child(text(item.label))
    }));
  if let Some(footer) = footer {
    menu = menu.child(dropdown_menu_separator()).child(footer);
  }
  menu.into_element()
}

/// 开关型小片按钮：选中时用 accent 底，状态同时暴露给读屏。
pub fn chip_toggle(
  label: impl IntoReactive<SharedString>,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  toggle()
    .pressed(selected)
    .variant(ToggleVariant::Outline)
    .size(Size::Sm)
    .on_change(move |_: &bool| on_press())
    .child(text(label))
}

/// 行内文字动作：低强调按钮（侧栏行内动作、「清空搜索」）。
/// `tint` 由调用方给（accent/danger 等语义色），悬停与按压反馈与其他按钮一致。
pub fn text_action(
  label: impl IntoReactive<SharedString>,
  tint: impl Fn() -> AdaptiveColor + 'static,
  on_press: impl Fn() + 'static,
) -> impl IntoElement {
  nsh_ui_button()
    .variant(ButtonVariant::Ghost)
    .size(Size::Xs)
    .on_press(move |_: &PressEvent| on_press())
    .child(text(label).text_size(text_meta()).text_color(tint))
}

/// 键值信息行：左标签右值，值截断保行高（探测结果、版本与运行信息）。
pub fn kv_row(label: impl IntoReactive<SharedString>, value: impl IntoReactive<SharedString>) -> impl IntoElement {
  description_item()
    .child(description_term().child(text(label)))
    .child(description_details().child(text(value).min_w(px(0.0)).truncate()))
}

/// 内联错误文字（表单校验、设置保存失败）。
pub fn error_text(message: impl IntoReactive<SharedString>) -> impl IntoElement {
  text(message)
    .text_size(text_body())
    .text_color(move || color(tokens().danger_text))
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
    .trigger(
      nsh_ui_button()
        .variant(ButtonVariant::Ghost)
        .size(Size::Xs)
        .w(px(16.0))
        .h(px(16.0))
        .min_w(px(0.0))
        .min_h(px(0.0))
        .p_0()
        .flex_none()
        .items_center()
        .justify_center()
        .accessibility_label(move || label.clone())
        .accessibility_hint(move || hint_label.clone())
        .child(icon(icons::HELP, 12.0).text_color(move || color(tokens().fg_muted))),
    )
    .child(
      text(move || hint.clone())
        .text_size(text_meta())
        .text_color(move || color(tokens().fg_secondary)),
    )
    .into_element()
}

/// 复选框行：勾选框 + 标签 + 可选说明。勾选态走 accent 底与
/// `fg_on_accent` 对勾；无障碍暴露 checked 状态。
pub fn check_row(
  label: &'static str,
  checked: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
  hint: Option<SharedString>,
) -> AnyElement {
  let checked_marker = checked.clone();
  let checkbox_label = view()
    .flex_row()
    .items_center()
    .gap_2()
    .child(text(label).flex_1().min_w(px(0.0)))
    .children(hint.map(|hint| info_hint(format!("「{label}」的说明"), hint)));
  checkbox()
    .checked(checked)
    .size(Size::Sm)
    .on_change(move |_: &bool| on_press())
    .child(checkbox_label)
    // 官方 Checkbox 内部勾形没有 testID；留一个零尺寸标记守住
    // 「勾选态随信号出现/消失」的无头测试契约。
    .child(when(checked_marker, || {
      view().test_id("checkbox-check").w(px(0.0)).h(px(0.0))
    }))
    .into_element()
}

/// 竖分隔线（工具栏里分组动作）。
pub fn v_divider() -> impl IntoElement {
  separator().orientation(Axis::Vertical).h(px(20.0)).self_center()
}

/// 横分隔线。
pub fn h_divider() -> impl IntoElement {
  separator()
}

/// 悬浮提示：直接用 nsh-ui 的 Tooltip 外观与定位，不再自绘气泡。
pub fn tooltip_bubble(label: impl IntoReactive<SharedString>) -> impl IntoTooltip {
  tooltip().child(text(label))
}

/// 工具栏 SVG 图标按钮（MD 档正方形）：外框与 [`header_icon_svg`] 相同，
/// 图标用 `currentColor` 跟随主题。
pub fn icon_svg(markup: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  icon_svg_sized(markup, label, ICON_BUTTON_LARGE, ICON_MD, on_press, false)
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

/// 浮动卡片基座：锚定浮层（搜索条、toast、进程详情、主题面板）
/// 共用的圆角/描边/底色/投影。调用方继续 `.absolute()/.w()/.child()` 摆位。
pub fn floating_card() -> CardElement {
  card().py(px(0.0))
}

/// nsh Select 默认无外观：浮层补底色/描边/圆角。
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

/// 顶栏/侧栏动作行的 SVG 图标按钮：SM 档正方形，图标用 `currentColor`。
pub fn header_icon_svg(markup: &'static str, label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
  icon_svg_sized(markup, label, ICON_BUTTON, ICON_SM, on_press, false)
}

/// [`header_icon_svg`] 的强调色版：图标用主题 accent（WSL 入口与本地入口
/// 同图形、靠颜色区分）。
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
) -> ButtonElement {
  nsh_ui_button()
    .variant(ButtonVariant::Ghost)
    .size(Size::Sm)
    .icon_only(true)
    .h(px(box_size))
    .w(px(box_size))
    .items_center()
    .justify_center()
    .accessibility_label(label)
    .tooltip(tooltip_bubble(label))
    .on_press(move |_: &PressEvent| on_press())
    .child(icon(markup, icon_size).text_color(move || {
      color(if accent {
        tokens().bg_accent
      } else {
        tokens().fg_secondary
      })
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
  kbd().child(text(keys))
}

/// 横幅提示（错误/警告/普通）。
pub fn banner(message: impl IntoReactive<SharedString>, danger: bool) -> impl IntoElement {
  alert()
    .w_full()
    .variant(if danger {
      AlertVariant::Destructive
    } else {
      AlertVariant::Warning
    })
    .role(AccessibilityRole::None)
    .child(alert_description().child(text(message)))
}

/// 输入框的统一外观：MD 档高度，与下拉触发器共享同一尺寸束。
pub fn text_input(placeholder: impl IntoReactive<SharedString>) -> TextInput {
  let placeholder = placeholder.into_reactive();
  input().size(Size::Md).placeholder(move || Some(placeholder.get()))
}

/// 带读屏名称的文本输入。可见字段标签不能替代无障碍名称，设置页用真实字段名。
pub fn text_input_labeled(
  placeholder: impl IntoReactive<SharedString>,
  accessibility_label: impl IntoReactive<SharedString>,
) -> TextInput {
  let accessibility_label = accessibility_label.into_reactive();
  text_input(placeholder).accessibility_label(move || Some(accessibility_label.get()))
}

/// 模态卡片：标题、内容、动作区。调用方负责遮罩与关闭。
pub fn modal_card(
  title: impl IntoReactive<SharedString>,
  content: impl IntoElement,
  actions: impl IntoElement,
) -> CardElement {
  modal_card_sized(px(560.0).into(), title, content, actions)
}

/// 指定宽度的模态卡片（大型表单模态按窗口比例定宽）。高度由调用方在外层
/// `.h/.min_h/.max_h` 约束；内容区纵向伸展，供内部滚动容器吃满剩余高度。
pub fn modal_card_sized(
  width: Length,
  title: impl IntoReactive<SharedString>,
  content: impl IntoElement,
  actions: impl IntoElement,
) -> CardElement {
  modal_card_sized_with_action(width, title, None, content, actions)
}

/// 带标题行动作的模态卡片（例如右上角 `…` 菜单）；其余布局与
/// [`modal_card_sized`] 相同。
pub fn modal_card_sized_with_action(
  width: Length,
  title: impl IntoReactive<SharedString>,
  header_action: Option<AnyElement>,
  content: impl IntoElement,
  actions: impl IntoElement,
) -> CardElement {
  card()
    .py(px(0.0))
    .gap(px(0.0))
    .w(width)
    .max_w(Percentage(92.0))
    .max_h(Percentage(86.0))
    .overflow_hidden()
    .child(
      card_header()
        .px_4()
        .py_3()
        .border_b_1()
        .border_color(move || color(tokens().border_subtle))
        .child(card_title().child(text(title)))
        .children(header_action.map(|action| card_action().child(action))),
    )
    .child(
      card_content()
        // `flex_1` 的 flex-basis 是 0；卡片高度自适应时内容区会被压成 0，
        // 列表随 overflow 一起消失。`flex_auto` 以内容高度为基准，固定
        // 高度的卡片仍会 grow 吃满剩余空间。
        .flex_auto()
        .w_full()
        .flex_col()
        .min_h(px(0.0))
        .overflow_hidden()
        .px_4()
        .py_3()
        .child(content),
    )
    .child(
      card_footer()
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

/// 侧栏/设置分类导航项：选中态是条目自身的表面，键盘可达。
pub fn nav_item(
  label: impl IntoReactive<SharedString>,
  selected: impl Fn() -> bool + Clone + 'static,
  on_press: impl Fn() + 'static,
) -> ButtonElement {
  nsh_ui_button()
    .variant(ButtonVariant::Ghost)
    .size(Size::Sm)
    .h(px(ROW_COMPACT))
    .w_full()
    .items_center()
    .justify_start()
    .px(px(SPACE_2))
    .selected(selected)
    .on_press(move |_: &PressEvent| on_press())
    .child(text(label).text_color(move || color(tokens().fg_secondary)))
}

/// 主题切换按钮：三个色点预览当前终端配色；键盘可达、带无障碍名称。
pub fn theme_swatch(on_press: impl Fn() + 'static) -> ButtonElement {
  nsh_ui_button()
    .variant(ButtonVariant::Ghost)
    .size(Size::Sm)
    .icon_only(true)
    .h(px(ICON_BUTTON))
    .w(px(ICON_BUTTON))
    .flex_row()
    .items_center()
    .justify_center()
    .gap(px(SPACE_0_5))
    .accessibility_label("切换主题")
    .tooltip(tooltip_bubble("切换主题"))
    .on_press(move |_: &PressEvent| on_press())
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

/// 把任意元素包成定宽/可滚动的容器内容。
pub fn scroll_area(content: impl IntoElement) -> impl IntoElement {
  nsh_scroll_area().flex_1().min_h(px(0.0)).child(content)
}

/// 空状态（面板形）：占据剩余空间居中，标题 + 说明。需要局部空态时由
/// 调用方给外层容器限高（min_h）或留白（py），面板本身只负责居中与排版。
pub fn empty_state_panel(
  title: impl IntoReactive<SharedString>,
  note: impl IntoReactive<SharedString>,
) -> impl IntoElement {
  empty().flex_1().child(
    empty_header()
      .child(empty_title().child(text(title)))
      .child(empty_description().child(text(note))),
  )
}
