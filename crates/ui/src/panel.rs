//! 模态外壳与按钮样式。
//!
//! 自己写的两个通用件：一层遮住下层的半透明背景 + 居中面板，以及面板里的动作按钮。
//! 业务（连什么、连上后做什么）留在调用方。按钮的点击语义统一由 [`clickable`]
//! 基座接管：按下与松开都落在按钮自身盒子内才触发，可点击区域就是按钮的
//! 可见边界——业务只给 id 与回调，不感知按下/松开的判定细节。
//!
//! 模态同时是焦点的作用域：外壳拿一个作用域根（见 [`modal`]），焦点在模态里
//! 归它管，不落到具体某个输入框上。

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{ClickEvent, ElementId, FocusHandle, MouseButton, Role, SharedString, Window, div, px};

use crate::size::{SM, StyledControlSize};
use crate::text;
use crate::theme::UiTokens;
use crate::tooltip;
use crate::{focus_ring, radius, space, ui_rems};

/// 按钮基座：点击语义、键盘焦点与焦点环在这里统一（按下后拖出去松开不触发，
/// 按下在别处拖进来松开也不触发），外观由调用方在返回的元素上继续叠加。
///
/// 鼠标按下不抢焦点：终端应用里点一下工具栏不应把输入从 PTY 拿走。键盘焦点
/// 通过 Tab（模态内）或读屏的 Focus 动作到达；元素聚焦后 GPUI 原生把
/// Enter/Space 映射成 click，语义与鼠标一致。
pub fn clickable(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  div()
    .id(id)
    .focusable()
    .tab_stop(true)
    .capture_any_mouse_down(|_, window, _| window.prevent_default())
    .focus_visible(|style| style.shadow(focus_ring(tokens)))
    .on_click(on_click)
}

/// 带无障碍名称的按钮基座：图标按钮、行内小动作这类没有可见文字的控件用它，
/// 名称是动作而不是图形（例如「刷新」而不是「↻」）。
pub fn clickable_named(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: impl Into<SharedString>,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  clickable(tokens, id, on_click).role(Role::Button).aria_label(label)
}

/// 列表行上的文字按钮（设置里 Agent hooks 的「安装 / 修复 / 卸载」共用）：
/// 无底色无描边，靠文字颜色区分动作的分量，悬停时给底色。`danger=true` 的
/// 销毁类动作平时保持低调色，悬停再转危险色——移上去才露出分量。
pub fn row_action(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  color: u32,
  danger: bool,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  clickable(tokens, id, on_click)
    .px(ui_rems(space::SM))
    .py(ui_rems(space::XXS))
    .rounded(ui_rems(radius::CONTROL))
    .text_size(ui_rems(text::META))
    .text_color(gpui::rgb(color))
    .hover(move |style| {
      let style = style.bg(gpui::rgb(tokens.bg_hover));
      if danger {
        style.text_color(gpui::rgb(tokens.danger_text))
      } else {
        style
      }
    })
    .active(|style| style.bg(gpui::rgb(tokens.bg_pressed)))
    .child(label.to_owned())
}

/// 行卡片按钮的点击动作：目标在装配时绑死（按钮不携带事件细节）。具体类型
/// 而不是泛型——闭包经 `Rc::new` 收敛成统一签名，跨 crate 装配（WSL 管理
/// 列表与 SSH 连接列表）不用各自再声明别名。
pub type RowAction = Rc<dyn Fn(&mut Window, &mut gpui::App)>;

/// 列表行卡片上的描边小按钮（WSL 管理列表与 SSH 连接列表共用）：比区块
/// 按钮小一号、与行卡片同款的描边控件语言。`enabled=false`（列表域有命令
/// 在跑这类）只降视觉不触发动作——守卫在调用方的动作装配里也有，这里
/// 拦一道是让禁用态诚实地无效。
pub fn row_button(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  danger: bool,
  enabled: bool,
  on_click: RowAction,
) -> gpui::Stateful<gpui::Div> {
  clickable_named(tokens, id, label, move |_, window, cx| {
    if enabled {
      on_click(window, cx)
    }
  })
  .when(!enabled, |button| button.aria_description("当前不可用"))
  .px(ui_rems(space::SM))
  .py(ui_rems(space::XXS))
  .rounded(px(radius::CONTROL))
  .text_size(ui_rems(text::CAPTION))
  .border_1()
  .border_color(gpui::rgb(if enabled {
    if danger {
      tokens.border_subtle
    } else {
      tokens.border_default
    }
  } else {
    tokens.border_subtle
  }))
  .text_color(gpui::rgb(match (enabled, danger) {
    (false, _) => tokens.fg_muted,
    (true, false) => tokens.fg_secondary,
    (true, true) => tokens.danger_text,
  }))
  .hover(|style| {
    if enabled {
      style.border_color(gpui::rgb(if danger {
        tokens.danger_text
      } else {
        tokens.border_hover
      }))
    } else {
      style
    }
  })
  .child(label.to_owned())
}

/// 「ⓘ」图标（16×16 viewBox，只用填充路径）：svg 元素按 text_color 整图染色。
const INFO_ICON: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path fill-rule="evenodd" d="M8 1a7 7 0 1 0 0 14A7 7 0 0 0 8 1Zm0 1.4a5.6 5.6 0 1 1 0 11.2A5.6 5.6 0 0 1 8 2.4Z"/><path d="M8 4a1.2 1.2 0 1 1 0 2.4A1.2 1.2 0 0 1 8 4ZM6.9 7.1h2.2V12H6.9Z"/></svg>"#;

/// 说明按钮（见 GLOSSARY）：挂在标签或标题之后，承载该项的静态说明，移上去
/// 立即以限宽 tooltip 展示。`owner` 是它说明的那一项（勾选行的 id、字段的
/// 键），按钮的元素 id 是它的带名子节点（`owner-info`）；`name` 是读屏念出的
/// 名字，`text` 同时进 tooltip 与无障碍描述——读屏用户不靠悬停也能拿到说明；
/// 文案里的换行照原样分行。
///
/// 不是动作：它常落在可点的行里（勾选行），按下自己接住，点击不触发那一行。
pub fn info_hint(
  tokens: &UiTokens,
  owner: impl Into<ElementId>,
  name: impl Into<SharedString>,
  text: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
  let id: ElementId = (owner.into(), "info").into();
  let selector = id.to_string();
  let text = text.into();
  div()
    .id(id)
    .flex_none()
    .flex()
    .items_center()
    .justify_center()
    .w(ui_rems(16.))
    .h(ui_rems(16.))
    .role(Role::Button)
    .aria_label(name)
    .aria_description(text.clone())
    .debug_selector(move || selector.clone())
    // 父行的点击靠「按下落在行内」起算，在冒泡阶段记下；这里先一步截住冒泡，
    // 行就当没按过
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    // 它是特意去悬停的目标，不是路过时顺带触发：不等 gpui 默认的 500ms
    .tooltip_show_delay(Duration::ZERO)
    // 长说明读到一半鼠标挪进 tooltip 不会消失
    .hoverable_tooltip(tooltip::note(text))
    .child(
      gpui::svg()
        .data(INFO_ICON.as_bytes())
        .size(ui_rems(text::BODY))
        .text_color(gpui::rgb(tokens.fg_muted))
        .hover(|style| style.text_color(gpui::rgb(tokens.fg))),
    )
}

/// 弹窗底部动作区的统一布局：操作按钮（确定/提交/开关这类）靠左成组，
/// 取消/关闭靠右。只有一侧时位置不变——按钮落在哪边由语义决定而不是数量：
/// 只有操作 → 左，只有取消 → 右。
///
/// 根必须撑满宽度（`w_full`）：放进 Card 的 actions 区时父容器不拉伸子项，
/// 默认内容宽会让中间弹簧拿不到可分配空间，左右分组失效。
pub fn dialog_actions(
  actions: impl IntoIterator<Item = gpui::AnyElement>,
  cancel: Option<gpui::AnyElement>,
) -> gpui::Div {
  div()
    .w_full()
    .flex()
    .items_center()
    .gap(ui_rems(space::MD))
    .children(actions)
    .child(div().flex_1())
    .children(cancel)
}

/// 模态背景：铺满窗口、遮住下层交互，点空白处触发 `on_dismiss`。
///
/// `scope` 是模态的焦点作用域根：模态打开时焦点落在它身上而不是某个输入框，
/// 点模态里输入框以外的区域也会把焦点收回来——输入框因此可以处于无焦点状态
/// （ADR-043）。
pub fn modal(
  tokens: &UiTokens,
  panel: gpui::Div,
  scope: &FocusHandle,
  on_dismiss: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> gpui::Div {
  div()
    .absolute()
    .inset_0()
    .occlude()
    .flex()
    .items_center()
    .justify_center()
    .bg(gpui::rgba(tokens.overlay))
    .on_mouse_down(MouseButton::Left, move |_, window, cx| on_dismiss(window, cx))
    .child(
      // 面板自己截住点击，别让它穿透到会话；面板同时是焦点作用域根：
      // 点在输入框以外的地方时焦点回到这里
      panel
        .track_focus(scope)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
    )
}

/// 主按钮：强调色底。`shortcut` 是按钮右边那个键位标记（例如回车）。
pub fn primary_button(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  primary_button_enabled(tokens, id, label, shortcut, true, on_click)
}

/// 主按钮的可用态版本：`enabled=false` 时降透明度、悬停与按下不变色、
/// 点击/Enter/Space 都不触发——禁用是按钮自身的顶层能力，调用方不必在
/// 回调里再写守卫。
pub fn primary_button_enabled(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  enabled: bool,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  let button = button(tokens, id, label, shortcut, enabled, on_click)
    .role(Role::Button)
    .aria_label(label.to_owned())
    .bg(gpui::rgb(tokens.bg_accent))
    .border_color(gpui::rgb(tokens.bg_accent))
    // 彩底文字按填充色亮度选绝对深/浅端：主题 accent 从亮青到浅珊瑚都有，
    // 固定用 accent 或 fg 都会在某套主题上失守——取值已固化为主题 token
    // （fg_on_accent，ADR-074），消费方不再现算
    .text_color(gpui::rgb(tokens.fg_on_accent));
  if enabled {
    button
      .hover(|style| {
        style
          .border_color(gpui::rgb(tokens.accent))
          .text_color(gpui::rgb(tokens.fg_on_accent))
      })
      .active(|style| style.border_color(gpui::rgb(tokens.fg_bright)))
  } else {
    button
  }
}

/// 次按钮：描边不填底，与输入框、下拉共用同一控件语言（`border_default`
/// 主边框）；悬停边框与文字各升一档，反馈档位与输入框一致。
pub fn secondary_button(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  secondary_button_enabled(tokens, id, label, shortcut, true, on_click)
}

/// 次按钮的可用态版本（口径同 [`primary_button_enabled`]）。
pub fn secondary_button_enabled(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  enabled: bool,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  let button = button(tokens, id, label, shortcut, enabled, on_click)
    .role(Role::Button)
    .aria_label(label.to_owned())
    .border_color(gpui::rgb(tokens.border_control))
    .text_color(gpui::rgb(tokens.fg_secondary));
  if enabled {
    button
      .hover(|style| {
        style
          .border_color(gpui::rgb(tokens.border_hover))
          .text_color(gpui::rgb(tokens.fg))
      })
      .active(|style| {
        style
          .bg(gpui::rgb(tokens.bg_pressed))
          .border_color(gpui::rgb(tokens.border_focus))
          .text_color(gpui::rgb(tokens.fg))
      })
  } else {
    button
  }
}

/// 危险次按钮：次按钮的描边语言配危险文字（`row_button` 的 danger 同款），
/// 悬停边框跟上。分量介于次按钮与红底 [`danger_button`] 之间——成批或需要
/// 亮明身份、但可恢复的销毁用它，「不可恢复」才用红底。
pub fn secondary_button_danger(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  button(tokens, id, label, shortcut, true, on_click)
    .role(Role::Button)
    .aria_label(label.to_owned())
    .border_color(gpui::rgb(tokens.border_control))
    .text_color(gpui::rgb(tokens.danger_text))
    .hover(|style| style.border_color(gpui::rgb(tokens.danger_text)))
    .active(|style| {
      style
        .bg(gpui::rgb(tokens.bg_pressed))
        .border_color(gpui::rgb(tokens.danger_text))
    })
}

/// 危险主按钮：红底，用于不可恢复的销毁操作（与主按钮同结构，仅皮肤不同）。
pub fn danger_button(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  danger_button_enabled(tokens, id, label, shortcut, true, on_click)
}

/// 危险主按钮的可用态版本（口径同 [`primary_button_enabled`]）。
pub fn danger_button_enabled(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  enabled: bool,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  let button = button(tokens, id, label, shortcut, enabled, on_click)
    .role(Role::Button)
    .aria_label(label.to_owned())
    .bg(gpui::rgb(tokens.bg_danger))
    .border_color(gpui::rgb(tokens.bg_danger))
    // 与主按钮同一口径：红底文字取主题 token（fg_on_danger），浅色主题
    // 的浅红底上同样成立
    .text_color(gpui::rgb(tokens.fg_on_danger));
  if enabled {
    button
      .hover(|style| {
        style
          .border_color(gpui::rgb(tokens.danger_text))
          .text_color(gpui::rgb(tokens.fg_on_danger))
      })
      .active(|style| style.border_color(gpui::rgb(tokens.fg_bright)))
  } else {
    button
  }
}

/// 浮层菜单里的整行动作：整行可点、悬停给底；`enabled=false` 时降透明度、
/// 悬停不变色、点击 no-op；`danger` 用危险色文字；`highlighted` 是键盘高亮
///（与鼠标悬停同底色，右键菜单同款）。与 [`row_button`] 同一口径：禁用是
/// 控件自身的状态，调用方不必在回调里守卫。
///
/// 尺寸与 `ui::menu::context_menu` 的条目同口径（字号、内边距、圆角都走
/// 同一组语义档位），浮层菜单不再出现两套行样式。禁用态同时降透明度并用
/// 无障碍描述说明，读屏不只拿到一个没有状态的按钮。
pub fn menu_item(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  danger: bool,
  enabled: bool,
  highlighted: bool,
  on_click: RowAction,
) -> gpui::Stateful<gpui::Div> {
  let mut item = clickable(tokens, id, move |_, window, cx| {
    if enabled {
      on_click(window, cx);
    }
  })
  .w_full()
  .flex_none()
  .px(ui_rems(space::MD))
  .py(ui_rems(space::XS))
  .rounded(ui_rems(radius::CONTROL))
  .role(Role::MenuItem)
  .aria_label(label.to_owned())
  .when(!enabled, |item| item.aria_description("当前不可用"))
  .text_size(ui_rems(text::META))
  .text_color(gpui::rgb(match (enabled, danger) {
    (false, _) => tokens.fg_muted,
    (true, true) => tokens.danger_text,
    (true, false) => tokens.fg,
  }))
  .when(enabled && highlighted, |item| item.bg(gpui::rgb(tokens.bg_row_hover)))
  .child(label.to_owned());
  if enabled {
    item = item.hover(|style| style.bg(gpui::rgb(tokens.bg_row_hover)));
  } else {
    item = item.opacity(0.55);
  }
  item
}

/// 键位标记：灰底小方块，一眼能看出"按哪个键"。按钮与快捷键参考模态共用。
pub fn key_badge(tokens: &UiTokens, text: &str) -> gpui::Div {
  div()
    .px(ui_rems(space::XS))
    .rounded(ui_rems(radius::BADGE))
    .bg(gpui::rgb(tokens.bg_badge))
    .text_color(gpui::rgb(tokens.fg_badge))
    .text_size(ui_rems(text::CAPTION))
    .child(text.to_owned())
}

/// 分段开关：N 个选项连成一行，选中段高亮，点哪段选哪段（单选语义在
/// 组件内，落值经回调交给调用方）。两档即常见开关，三档以上是档位选择
/// （转发类型的本地/远程/SOCKS）。每段 id 由 `id_base` 与段下标组合，
/// 调用方保证 `id_base` 在兄弟元素间唯一。
pub fn segmented(
  tokens: &UiTokens,
  id_base: impl Into<ElementId> + Clone,
  options: &[&str],
  selected: usize,
  on_select: impl Fn(usize, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Div {
  let base = id_base.into();
  let on_select = Rc::new(on_select);
  div()
    .flex()
    .flex_none()
    .items_center()
    .p(ui_rems(space::XXS))
    .gap(ui_rems(space::XXS))
    .rounded(ui_rems(radius::CONTROL_LG))
    .bg(gpui::rgb(tokens.bg_row))
    .children(options.iter().enumerate().map(|(index, label)| {
      let selected = index == selected;
      let on_select = on_select.clone();
      clickable(tokens, (base.clone(), index.to_string()), move |_, window, cx| {
        on_select(index, window, cx)
      })
      .role(Role::RadioButton)
      .aria_label((*label).to_owned())
      .aria_selected(selected)
      .px(ui_rems(space::MD))
      .py(ui_rems(space::XXS))
      .rounded(ui_rems(radius::CONTROL))
      .text_size(ui_rems(text::META))
      .when(selected, |segment| {
        segment
          .bg(gpui::rgb(tokens.bg_accent))
          .text_color(gpui::rgb(tokens.fg_on_accent))
      })
      .when(!selected, |segment| {
        segment
          .text_color(gpui::rgb(tokens.fg_secondary))
          .hover(|style| style.bg(gpui::rgb(tokens.bg_hover)))
      })
      .child((*label).to_owned())
    }))
}

/// 顶部标签页的一枚（ADR-073）：文字 + 选中底部指示条 + 可选错误点。
/// 容器（TabList、焦点与 ←/→）由调用方装配；本函数只管单枚的语义与外观。
pub fn tab(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  selected: bool,
  has_error: bool,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  clickable(tokens, id, on_click)
    .role(Role::Tab)
    .aria_label(label.to_owned())
    .aria_selected(selected)
    .when(has_error, |tab| tab.aria_description("此页有错误"))
    .relative()
    .flex_none()
    .flex()
    .items_center()
    .gap(ui_rems(space::SM))
    .px(ui_rems(space::MD))
    .py(ui_rems(space::SM))
    .rounded(px(radius::CONTROL))
    .text_size(ui_rems(text::META))
    .text_color(gpui::rgb(if selected { tokens.fg } else { tokens.fg_secondary }))
    .when(!selected, |tab| tab.hover(|style| style.bg(gpui::rgb(tokens.bg_hover))))
    .child(label.to_owned())
    .children(has_error.then(|| crate::icon::dot(5., tokens.danger_text)))
    .children(selected.then(|| {
      div()
        .absolute()
        .left(ui_rems(space::XS))
        .right(ui_rems(space::XS))
        .bottom(px(0.))
        .h(ui_rems(space::XXS))
        .rounded_full()
        .bg(gpui::rgb(tokens.accent))
    }))
}

/// 一行勾选设置：勾选框与标题同行，说明独占一行并与标题对齐，整行可点。
/// 说明文字解释勾与不勾各自的行为（长文案就地换行，不把勾选框挤变形，
/// 也不把标题行撑宽）；不需要说明时传空串，说明行不渲染。
pub fn checkbox(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  title: &str,
  description: &str,
  checked: bool,
  on_toggle: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  let box_style = |box_div: gpui::Div| {
    if checked {
      box_div.bg(gpui::rgb(tokens.bg_accent))
    } else {
      box_div
        .bg(gpui::rgb(tokens.bg_input))
        .border_1()
        .border_color(gpui::rgb(tokens.border_control))
    }
  };
  clickable(tokens, id, on_toggle)
    .role(Role::CheckBox)
    .aria_label(title.to_owned())
    .aria_toggled(checked.into())
    .when(!description.is_empty(), |row| {
      row.aria_description(description.to_owned())
    })
    .flex()
    .flex_col()
    .gap(ui_rems(space::XS))
    .child(
      div()
        .flex()
        .items_center()
        .gap(ui_rems(space::MD))
        .child(
          box_style(div())
            .flex_none()
            .w(ui_rems(text::TITLE))
            .h(ui_rems(text::TITLE))
            .rounded(ui_rems(radius::CONTROL))
            .flex()
            .items_center()
            .justify_center()
            .when(checked, |it| it.child(crate::icon::check(10., tokens.fg_on_accent))),
        )
        .child(
          // 控件标签档（11rem，与各表单开关行的标题一致）——不是卡片标题
          // 档（13rem），勾选框是行内控件，标题不该比正文说明大两档
          div()
            .text_size(ui_rems(text::META))
            .text_color(gpui::rgb(tokens.fg))
            .child(title.to_owned()),
        ),
    )
    // 说明文字与勾选框左缘平齐：占满行宽自然换行，不缩进到标题下方
    .when(!description.is_empty(), |group| {
      group.child(crate::card::label(tokens, description))
    })
}

/// 按钮骨架：基座 + 1px 边框 + 文字 + 可选的键位标记。
///
/// 边框统一画在骨架上，三种皮肤的高度才恒等（同排并排时基线对齐）；
/// 边框色由皮肤给定，filled 皮肤取自己的底色——视觉上不可见，只为把
/// 边缘抗锯齿像素填实，避免在深底上泛出灰边。`enabled` 在这里落地：
/// 禁用时降透明度且点击/键盘触发一律 no-op（皮肤据此不再挂悬停反馈）。
fn button(
  tokens: &UiTokens,
  id: impl Into<ElementId>,
  label: &str,
  shortcut: Option<&str>,
  enabled: bool,
  on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  let mut button = clickable(tokens, id, move |event, window, cx| {
    if enabled {
      on_click(event, window, cx);
    }
  })
  // 尺寸走 SM 束（ADR-074）：内边距/行高/字号/圆角与输入框同源，同排等高
  // 由束定义承担（16 行框 + 2×3 内边距 + 2×边框 = 24）；
  .control_size(SM)
  .control_height(SM)
  .border_1()
  .flex()
  .items_center()
  .gap(ui_rems(SM.gap))
  .when(!enabled, |button| button.opacity(0.55).aria_description("当前不可用"))
  .child(label.to_owned());

  if let Some(shortcut) = shortcut {
    button = button.child(key_badge(tokens, shortcut));
  }
  button
}

/// 错误提示行。
pub fn error_line(tokens: &UiTokens, message: &str) -> gpui::Div {
  div()
    .text_size(ui_rems(text::META))
    .text_color(gpui::rgb(tokens.danger_text))
    .child(message.to_owned())
}

/// 状态 chip 的四种色调。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
  Neutral,
  Success,
  Warn,
  Danger,
}

/// 状态标签 chip：圆角小底色块，一眼可辨的状态（WSL 管理页的运行状态、设置
/// Agent hooks 的安装状态共用）。`Neutral` 用输入框底色——chip 常落在行卡片
/// 的 `bg_row` 上，同底色会隐形；彩底文字按填充色亮度取绝对深/浅端。内边距
/// 5/1 不取 `space` 档位：这是紧贴文字的最小填充块比例，最小档位会把 chip
/// 撑胖一圈。
pub fn status_chip(tokens: &UiTokens, label: &str, tone: StatusTone) -> gpui::Div {
  let (background, foreground) = match tone {
    StatusTone::Neutral => (tokens.bg_input, tokens.fg_secondary),
    StatusTone::Success => (tokens.bg_success, tokens.fg_on_success),
    StatusTone::Warn => (tokens.bg_warn, tokens.fg_on_warn),
    StatusTone::Danger => (tokens.bg_danger, tokens.fg_on_danger),
  };
  div()
    .flex_none()
    .px(px(5.))
    .py(px(1.))
    .rounded(px(radius::BADGE))
    .bg(gpui::rgb(background))
    .text_color(gpui::rgb(foreground))
    .text_size(ui_rems(text::CAPTION))
    .child(label.to_owned())
}

/// 表单小节标题：小节名 + 同行可选说明。说明比标题暗一档，承担语义
/// （可选性、顺序、生效时机），字段标签因此可以只写名字。设置表单与
/// 连接表单共用同一实现，两侧观感不会各自漂移。
pub fn section_header(tokens: &UiTokens, title: &str, note: Option<&str>) -> gpui::Div {
  div()
    .flex()
    .items_center()
    .gap(ui_rems(space::SM))
    .child(
      div()
        .text_size(ui_rems(text::META))
        .text_color(gpui::rgb(tokens.fg_secondary))
        .child(title.to_owned()),
    )
    .children(note.map(|note| {
      div()
        .text_size(ui_rems(text::CAPTION))
        .text_color(gpui::rgb(tokens.fg_faint))
        .child(note.to_owned())
    }))
}

#[cfg(test)]
mod tests {
  use std::cell::Cell;
  use std::rc::Rc;

  use gpui::prelude::*;
  use gpui::{Context, InputEvent, Render, Window, div, px};

  use super::clickable;
  use crate::theme::default_theme;

  struct Harness {
    tokens: crate::theme::UiTokens,
    clicked: Rc<Cell<bool>>,
  }

  impl Render for Harness {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
      div().child(
        clickable(&self.tokens, "test-button", {
          let clicked = self.clicked.clone();
          move |_, _, _| clicked.set(true)
        })
        .debug_selector(|| "test-button".into())
        .px(px(4.))
        .child("执行"),
      )
    }
  }

  /// 按钮是键盘焦点停靠点：Tab 能落到它，Enter 与鼠标点击走同一个回调。
  #[gpui::test]
  fn a_button_is_a_tab_stop_and_enter_activates_it(cx: &mut gpui::TestAppContext) {
    let clicked = Rc::new(Cell::new(false));
    let window = cx.add_window(|_, _| Harness {
      tokens: default_theme().tokens(),
      clicked: clicked.clone(),
    });
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
      .unwrap();

    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| {
      window.focus_next(cx);
      assert!(window.focused(cx).is_some(), "按钮应在 Tab 顺序里");
      // 键盘点击监听在 paint 阶段按“当前是否持焦”注册：聚焦后要再画一帧
      window.draw(cx).clear(cx);
    });
    let os = cx.read(|cx| cx.platform_info().os);
    let keystroke = gpui::Keystroke::parse_with_os("enter", os).expect("测试键位可解析");
    cx.update(|window, cx| {
      window.dispatch_event(
        gpui::KeyDownEvent {
          keystroke: keystroke.clone(),
          is_held: false,
          prefer_character_input: false,
        }
        .to_platform_input(),
        cx,
      );
      window.dispatch_event(gpui::KeyUpEvent { keystroke }.to_platform_input(), cx);
    });
    assert!(clicked.get(), "聚焦按钮后 Enter 应触发点击");
  }

  /// 鼠标点击不把焦点从终端拿走：点击触发回调，焦点仍停留在原处。
  #[gpui::test]
  fn a_mouse_click_activates_without_stealing_focus(cx: &mut gpui::TestAppContext) {
    let clicked = Rc::new(Cell::new(false));
    let window = cx.add_window(|_, _| Harness {
      tokens: default_theme().tokens(),
      clicked: clicked.clone(),
    });
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
      .unwrap();

    let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
    let center = cx.debug_bounds("test-button").expect("按钮要参与布局").center();
    cx.simulate_click(center, gpui::Modifiers::default());
    assert!(clicked.get(), "鼠标点击应触发回调");
    cx.update(|window, cx| {
      assert!(window.focused(cx).is_none(), "点击按钮不应抢走终端焦点");
    });
  }
}
