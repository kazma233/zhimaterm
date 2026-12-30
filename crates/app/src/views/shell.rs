//! 应用外壳的框架部件：左侧栏容器、右侧运行面板容器、会话行/列表、关闭确认模态
//! （窗口顶栏在 `views::title_bar`，ADR-057；底栏已由 ADR-067 取消）。
//!
//! 这些部件画的是"围着终端内容转的外壳"——多会话切换、状态与提示，
//! 不是终端网格本身（网格的布局与绘制见 `view`）。全部是无状态的
//! "数据进、Div 出"函数，监听器绑在谁身上由调用方决定。

use gpui::prelude::*;
use gpui::{AnyElement, App, Keystroke, Window, div, px};

use crate::workspace::PaneId;
use zhimaterm_session::{LOCAL_SOURCE_LABEL, ProgressState};
use zhimaterm_ui::WindowAction;
use zhimaterm_ui::icon;
use zhimaterm_ui::overlay::KeyHandling;
use zhimaterm_ui::overlay::overlay_dispatch;
use zhimaterm_ui::panel;
use zhimaterm_ui::text;
use zhimaterm_ui::theme::UiTokens;
use zhimaterm_ui::ui_rems;
use zhimaterm_ui::{radius, space};

/// 快捷键参考模态（ADR-044 接入统一浮层栈）：只读提示，不提供自定义。数据与
/// 实际 keymap 绑定同源（`input::shortcut_reference`），表改了这里自动跟着变；
/// 按生效范围分两组。点遮罩、「关闭」或 Esc 都能关。
pub struct ShortcutsModal;

impl zhimaterm_ui::overlay::ModalView for ShortcutsModal {
  fn species(&self) -> zhimaterm_ui::overlay::Species {
    zhimaterm_ui::overlay::Species::Modal
  }

  fn title(&self) -> Option<gpui::SharedString> {
    Some("快捷键".into())
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    let rows = zhimaterm_ui::keys::shortcut_reference();
    let (app_rows, terminal_rows): (Vec<_>, Vec<_>) = rows
      .into_iter()
      .partition(|row| row.scope == zhimaterm_ui::keys::Scope::App);

    div()
      .flex()
      .flex_col()
      .gap(px(10.))
      .child(shortcut_group(
        &tokens,
        "应用级（任何焦点可用；弹窗开着时不开/关会话）",
        app_rows,
      ))
      .child(shortcut_group(&tokens, "终端级（终端网格持焦时）", terminal_rows))
      .into_any_element()
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let tokens = zhimaterm_ui::theme::tokens(cx);
    panel::dialog_actions(
      [],
      Some(
        panel::secondary_button(&tokens, "shortcuts-close", "关闭", Some("esc"), |_, window, cx| {
          zhimaterm_ui::overlay::overlay_close_top(window, cx)
        })
        .into_any_element(),
      ),
    )
    .into_any_element()
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }

  fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
    self
  }
}

/// 一组快捷键行：小节标题 + 说明与键位标记的两列行。
fn shortcut_group(tokens: &UiTokens, title: &str, rows: Vec<zhimaterm_ui::keys::ShortcutRow>) -> gpui::Div {
  div()
    .flex()
    .flex_col()
    .gap(px(4.))
    .child(
      div()
        .text_size(ui_rems(text::CAPTION))
        .text_color(gpui::rgb(tokens.fg_dim))
        .child(title.to_owned()),
    )
    .children(
      rows
        .into_iter()
        .map(|zhimaterm_ui::keys::ShortcutRow { description, keys, .. }| {
          div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
              div()
                .text_size(ui_rems(text::META))
                .text_color(gpui::rgb(tokens.fg_secondary))
                .child(description.to_owned()),
            )
            .child(panel::key_badge(tokens, &keys))
        }),
    )
}

/// 会话栏宽度：默认值与拖拽可调范围（手柄在右缘）。
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 340.0;
pub const SIDEBAR_MIN_WIDTH: f32 = 240.0;
pub const SIDEBAR_MAX_WIDTH: f32 = 560.0;

/// 右侧运行面板宽度：默认值与拖拽可调范围（手柄在左缘，ADR-080）。
pub const RUN_PANEL_DEFAULT_WIDTH: f32 = 400.0;
pub const RUN_PANEL_MIN_WIDTH: f32 = 240.0;
pub const RUN_PANEL_MAX_WIDTH: f32 = 960.0;
/// 窄窗口下优先给终端保留的最小宽度（ADR-080）：面板有效宽度被夹到
/// 「视口 − 左侧栏 − 这个值」以内，避免把终端挤没。
pub const MIN_TERMINAL_WIDTH: f32 = 240.0;

/// 运行面板在给定视口与侧栏宽度下的最大有效宽度（ADR-080）：给终端保留
/// `MIN_TERMINAL_WIDTH`，再与拖拽上限 `RUN_PANEL_MAX_WIDTH` 取小。
pub fn max_run_panel_width(viewport_width: f32, sidebar_width: f32) -> f32 {
  (viewport_width - sidebar_width - MIN_TERMINAL_WIDTH).clamp(0., RUN_PANEL_MAX_WIDTH)
}

/// 运行面板拖拽换算：手柄在左缘，指针向左偏移即变宽；上限取当前视口允许的
/// 最大宽度（不留「状态涨到 960、画面被夹住」的死区），下限同时不高于上限。
pub fn resize_run_panel_width(start_width: f32, start_x: f32, x: f32, max_width: f32) -> f32 {
  let upper = max_width.clamp(0., RUN_PANEL_MAX_WIDTH);
  let lower = RUN_PANEL_MIN_WIDTH.min(upper);
  (start_width - (x - start_x)).clamp(lower, upper)
}

/// 运行面板的有效渲染宽度：期望宽度不超过「视口 − 左侧栏 − 终端最小宽度」。
/// 期望宽度本身已在拖拽时夹在允许范围内；这里只处理窗口或侧栏变化后的让位。
pub fn effective_run_panel_width(desired: f32, viewport_width: f32, sidebar_width: f32) -> f32 {
  let available = (viewport_width - sidebar_width - MIN_TERMINAL_WIDTH).max(0.);
  desired.min(available)
}

/// 左侧栏在当前视口下的可拖上限（ADR-080）：保证终端至少保留
/// `MIN_TERMINAL_WIDTH`，面板展开时同时给面板留出可用的最小宽度
/// （`RUN_PANEL_MIN_WIDTH`）；收起时只需给终端保底。窗口过窄导致上限低于
/// `SIDEBAR_MIN_WIDTH` 时夹到最小值。
pub fn max_sidebar_width(viewport_width: f32, run_panel_open: bool) -> f32 {
  let reserved = MIN_TERMINAL_WIDTH + if run_panel_open { RUN_PANEL_MIN_WIDTH } else { 0. };
  (viewport_width - reserved).clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
}

/// 侧栏拖拽换算：手柄在右缘，指针向右偏移即变宽，夹在当前允许范围内。
pub fn resize_sidebar_width(start_width: f32, start_x: f32, x: f32, viewport_width: f32, run_panel_open: bool) -> f32 {
  (start_width + x - start_x).clamp(SIDEBAR_MIN_WIDTH, max_sidebar_width(viewport_width, run_panel_open))
}

/// 左侧栏容器（ADR-057 修订，ADR-080）：宽度由调用方传入（可拖拽），顶部
/// 动作行 `header` 与列表内容 `content` 由这里竖向排列。内容自己负责滚动；
/// 右缘 5px 是拖宽手柄。全局入口（设置/快捷键/主题）在窗口顶栏。
pub fn render_sidebar(
  tokens: &UiTokens,
  header: gpui::Div,
  content: gpui::AnyElement,
  width: f32,
  on_resize_start: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Div {
  div()
    .flex_none()
    .relative()
    .w(px(width))
    .h_full()
    .flex()
    .flex_col()
    .border_r_1()
    .border_color(gpui::rgb(tokens.border_subtle))
    .bg(gpui::rgb(tokens.bg_panel))
    .child(header.flex_none())
    .child(div().flex_1().min_h(px(0.)).flex().flex_col().child(content))
    // 最后挂载：盖在内容之上，右缘 5px 是拖宽命中区
    .child(zhimaterm_ui::resize_grip(
      zhimaterm_ui::GripSide::Right,
      on_resize_start,
    ))
}

/// 右侧运行面板容器（ADR-080）：贴终端区右缘的常规 flex 子元素，展开时
/// 终端让宽、PTY 按新列数重排（停靠语义，不是浮层）。左缘 5px 是拖宽手柄；
/// 内容自己负责滚动与面板级弹层。
pub fn render_run_panel(
  tokens: &UiTokens,
  content: gpui::AnyElement,
  width: f32,
  on_resize_start: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Div {
  div()
    .flex_none()
    .relative()
    .w(px(width))
    .h_full()
    .flex()
    .flex_col()
    .overflow_hidden()
    .border_l_1()
    .border_color(gpui::rgb(tokens.border_subtle))
    .bg(gpui::rgb(tokens.bg_panel))
    .child(
      div()
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .flex()
        .flex_col()
        .child(content),
    )
    // 最后挂载：盖在内容之上，左缘 5px 是拖宽命中区
    .child(zhimaterm_ui::resize_grip(zhimaterm_ui::GripSide::Left, on_resize_start))
}

/// 会话段内容：工作区错误行 + 可滚动会话列表。搜索框在侧栏顶部动作行
/// （ADR-080），不再随列表滚动。滚动与列表焦点只在这里存在。
pub fn render_session_list(
  tokens: &UiTokens,
  // 工作区读写失败提示（ADR-037）：显示在列表上方，不弹窗
  error: Option<&str>,
  rows: Vec<gpui::AnyElement>,
  focus: &gpui::FocusHandle,
) -> gpui::Div {
  div()
    .flex_1()
    .min_h(px(0.))
    .flex()
    .flex_col()
    .children(error.map(|message| {
      div()
        .px(ui_rems(space::SM))
        .pt(ui_rems(space::SM))
        .pb(ui_rems(space::SM))
        .child(panel::error_line(tokens, message))
    }))
    // 滚动需要一个稳定的元素 id（滚动位置挂在元素状态上）
    .child(
      div()
        .id("session-list")
        .role(gpui::Role::List)
        .track_focus(focus)
        // 列表持焦只用于键盘浏览，不画焦点边框：整列外缘一圈强调色太重，
        // 选中行本来的高亮已经给出落点
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(ui_rems(space::SM))
        .children(rows),
    )
}

/// 窗口顶栏图标入口共用的外框（装配在 app/render.rs，ADR-057）：固定宽高，
/// 所有入口（SVG 图标）的尺寸与 hover 背景因此完全一致；子元素与渲染色由
/// 调用方装配，外框只负责尺寸、圆角、颜色与 hover。
pub fn header_button(
  tokens: &UiTokens,
  id: impl Into<gpui::ElementId>,
  label: &'static str,
  on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
  panel::clickable_named(tokens, id, label, on_click)
    .w(ui_rems(24.))
    .h(ui_rems(20.))
    .flex()
    .items_center()
    .justify_center()
    .rounded(ui_rems(radius::CONTROL_LG))
    .text_color(gpui::rgb(tokens.fg_secondary))
    .hover(|style| style.bg(gpui::rgb(tokens.bg_hover)))
}

/// 侧栏会话行徽标（M3）：响铃、后台通知（UX-33）与进度（UX-36）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionRowNotice {
  /// 响过铃且未看过（响铃标记，切到该标签清除）。
  pub bell: bool,
  /// 后台会话来了通知（「通知」标记，切到该标签清除，UX-33）。
  pub notification: bool,
  /// 当前进度（UX-36）：None = 不显示。
  pub progress: Option<ProgressBadge>,
}

/// 会话行的进度徽标：文案与色调由状态唯一决定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressBadge {
  /// 文案（如 "37%"、「暂停」）；不确定态为空串（画进行中图标）。
  pub label: String,
  /// 错误态（OSC 9;4 状态 2）：danger 色调。
  pub error: bool,
  /// 暂停态（状态 4）：muted 色调。
  pub paused: bool,
  /// 不确定进度：画进行中样式（spinner 图标），不带文案。
  pub indefinite: bool,
}

/// 进度状态 → 会话行徽标（UX-36，纯函数）：`Remove` 不显示；带百分比的
/// Set / Error / Pause 显示百分比；不带百分比与 Indefinite 都是进行中样式。
pub fn progress_badge(state: ProgressState) -> Option<ProgressBadge> {
  let indefinite = || {
    Some(ProgressBadge {
      label: String::new(),
      error: false,
      paused: false,
      indefinite: true,
    })
  };
  let percent_label = |percent: Option<u8>| percent.map(|value| format!("{value}%")).unwrap_or_default();
  match state {
    ProgressState::Remove => None,
    ProgressState::Indefinite | ProgressState::Set { percent: None } => indefinite(),
    ProgressState::Set { percent } => Some(ProgressBadge {
      label: percent_label(percent),
      error: false,
      paused: false,
      indefinite: false,
    }),
    ProgressState::Error { percent } => {
      let label = match percent {
        Some(value) => format!("错误 {value}%"),
        None => "错误".to_owned(),
      };
      Some(ProgressBadge {
        label,
        error: true,
        paused: false,
        indefinite: false,
      })
    }
    ProgressState::Pause { percent } => {
      let label = match percent {
        Some(value) => format!("暂停 {value}%"),
        None => "暂停".to_owned(),
      };
      Some(ProgressBadge {
        label,
        error: false,
        paused: true,
        indefinite: false,
      })
    }
  }
}

/// 一行会话：行高恒为两行标题文本（单行标题在块内垂直居中，最多两行、
/// 超长末行省略；已结束的会话用暗色区分）。行底三态走专属 token：选中
/// `bg_accent`（强调色暗调，色相差异一眼可辨，与 WSL 管理页激活态同款）、
/// 未选中 `bg_row`、未选中悬停 `bg_row_hover`（选中行悬停不再变化）。
/// 🔔 响铃告警仅以图标内联在标题之前（主题语义色着色，行内垂直居中）。
/// 拖拽排序的落点高亮与幻影在调用侧接线，这里只管一行本身的样子。
pub fn render_sidebar_row(
  tokens: &UiTokens,
  label: &str,
  active: bool,
  exited: bool,
  notice: SessionRowNotice,
) -> gpui::Div {
  let (row_bg, row_hover_bg) = if active {
    (tokens.bg_accent, tokens.bg_accent)
  } else {
    (tokens.bg_row, tokens.bg_row_hover)
  };
  div()
    .w_full()
    .mb(ui_rems(space::XXS))
    .px(ui_rems(space::MD))
    .py(ui_rems(space::XS))
    .rounded(ui_rems(radius::CONTROL_LG))
    .flex()
    .items_center()
    .gap_x(ui_rems(space::SM))
    .bg(gpui::rgb(row_bg))
    .hover(move |style| style.bg(gpui::rgb(row_hover_bg)))
    // 告警在标题之前，仅图标（flex_none 不吃标题宽度）；SVG 跟随主题语义色。
    // 响铃：该格响过铃且用户还没看过（看过即清）；后台通知（UX-33）：
    // 非活动会话来了 OSC 9/777 通知，「通知」图标点亮（切到该标签清除）；
    // 进度（UX-36）：百分比 / 错误 / 暂停文案或进行中图标，不抢焦点
    .children(notice.bell.then(|| icon::bell(11., tokens.warn)))
    .children(notice.notification.then(|| icon::message(11., tokens.accent)))
    .children(notice.progress.map(|badge| progress_chip(tokens, &badge)))
    .child(
      // 行高恒为两行文本：块高与行高都显式标定（2 × 行高），单行在块内
      // 垂直居中，不依赖字体的隐式行框
      div()
        .flex_1()
        .min_w(px(0.))
        .h(ui_rems(28.))
        .flex()
        .flex_col()
        .justify_center()
        .line_height(ui_rems(14.))
        .line_clamp(2)
        .text_size(ui_rems(text::BODY))
        .text_color(gpui::rgb(if exited { tokens.fg_muted } else { tokens.fg_value }))
        .child(label.to_owned()),
    )
}

/// 会话行的进度徽标（UX-36）：不确定画进行中图标，其余画文案（错误
/// danger 色、暂停 muted 色、正常 accent 色）。
fn progress_chip(tokens: &UiTokens, badge: &ProgressBadge) -> gpui::AnyElement {
  if badge.indefinite {
    return icon::spinner(10., tokens.accent).into_any_element();
  }
  let color = if badge.error {
    tokens.danger
  } else if badge.paused {
    tokens.fg_muted
  } else {
    tokens.accent
  };
  div()
    .flex_none()
    .text_size(ui_rems(text::META))
    .text_color(gpui::rgb(color))
    .child(badge.label.clone())
    .into_any_element()
}

/// 待确认的关闭目标：一个格（分屏里的 ⌘W）或整个标签（侧栏 ✕）。
/// 关闭确认模态的数据类型归这里，外壳（app）引用它装配目标。
#[derive(Clone, Copy)]
pub(crate) enum CloseTarget {
  Pane { tab: usize, pane: PaneId },
  Tab(usize),
}

/// 关闭会话的确认浮层（验收需求；ADR-044 起 Dialog 物种，可叠在业务模态上）：
/// 用户显式关掉备用屏全屏程序或本地前台子程序前先弹确认。
/// `sources` 是目标格的来源标签（多格并排时逐个列出；纯本地Shell 不显示——原因
/// 行已经说明是本地会话）。警示皮肤；确认走显式按钮、只接 Esc=取消——销毁性
/// 确认的误触代价不对称。点遮罩等于取消。文案与目标是打开时刻的快照（挂起
/// 期间会话可能自己结束，执行关闭时才按目标现算），由外壳装配
/// （`close_confirm_text` 留在壳里：它读应用状态）。
pub(crate) struct ConfirmCloseModal {
  reason: String,
  sources: Vec<String>,
  /// 确认/取消动作：外壳注入（ADR-007 修订七），视图层不依赖 app。
  confirm: WindowAction,
  cancel: WindowAction,
}

impl ConfirmCloseModal {
  pub(crate) fn new(reason: String, sources: Vec<String>, confirm: WindowAction, cancel: WindowAction) -> Self {
    Self {
      reason,
      sources,
      confirm,
      cancel,
    }
  }

  fn cancel_handling(&self) -> KeyHandling {
    KeyHandling::Action(self.cancel.clone())
  }
}

/// 关闭确认的来源行：纯本地Shell 目标不显示（原因行已经说明是本地会话），
/// 含 WSL 格时把全部来源列出来，含同标签里的本地Shell 格。
fn close_sources_line(sources: &[String]) -> Option<String> {
  sources
    .iter()
    .any(|source| source != LOCAL_SOURCE_LABEL)
    .then(|| format!("将关闭：{}", sources.join("、")))
}

impl zhimaterm_ui::overlay::ModalView for ConfirmCloseModal {
  fn species(&self) -> zhimaterm_ui::overlay::Species {
    zhimaterm_ui::overlay::Species::Dialog
  }

  fn tone(&self) -> zhimaterm_ui::card::Tone {
    zhimaterm_ui::card::Tone::Warn
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = &zhimaterm_ui::theme::tokens(cx);
    let reason = &self.reason;
    let sources = close_sources_line(&self.sources);
    div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .text_size(ui_rems(text::BODY))
      .child(div().text_color(gpui::rgb(tokens.warn)).child("关闭会话？"))
      .child(
        div()
          .text_color(gpui::rgb(tokens.fg_secondary))
          .child(reason.to_owned()),
      )
      .children(sources.map(|sources| div().text_color(gpui::rgb(tokens.fg_secondary)).child(sources)))
      .into_any_element()
  }

  fn actions(&self, cx: &App) -> AnyElement {
    let tokens = &zhimaterm_ui::theme::tokens(cx);
    let confirm = self.confirm.clone();
    panel::dialog_actions(
      [
        panel::primary_button(tokens, "confirm-close", "关闭", None, move |_, window, cx| {
          confirm(window, cx)
        })
        .into_any_element(),
      ],
      Some(
        panel::secondary_button(tokens, "confirm-cancel", "取消", None, {
          let cancel = self.cancel_handling();
          move |_, window, cx| overlay_dispatch(cancel.clone(), window, cx)
        })
        .into_any_element(),
      ),
    )
    .into_any_element()
  }

  fn key_action(&self, key: &Keystroke, _cx: &App) -> KeyHandling {
    if zhimaterm_ui::overlay::bare_key(key) && key.key.eq_ignore_ascii_case("escape") {
      return self.cancel_handling();
    }
    KeyHandling::None
  }

  fn on_dismiss(&self) -> KeyHandling {
    self.cancel_handling()
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }

  fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
    self
  }
}

#[cfg(test)]
mod tests {
  use super::{
    ProgressState, SessionRowNotice, close_sources_line, effective_run_panel_width, max_run_panel_width,
    max_sidebar_width, progress_badge, resize_run_panel_width, resize_sidebar_width,
  };

  /// 进度徽标的状态序列（UX-36）：37% → 不确定 → 暂停 → 错误 80% → 无。
  #[test]
  fn progress_badge_follows_the_reported_states() {
    let badge = |state| progress_badge(state).expect("非 Remove 状态都有徽标");
    assert_eq!(badge(ProgressState::Set { percent: Some(37) }).label, "37%");
    assert!(badge(ProgressState::Indefinite).indefinite);
    assert!(
      badge(ProgressState::Set { percent: None }).indefinite,
      "无百分比的进行中按不确定样式"
    );
    let paused = badge(ProgressState::Pause { percent: None });
    assert_eq!(paused.label, "暂停");
    assert!(paused.paused);
    let error = badge(ProgressState::Error { percent: Some(80) });
    assert_eq!(error.label, "错误 80%");
    assert!(error.error);
    assert_eq!(progress_badge(ProgressState::Remove), None, "清除后不显示");
  }

  /// 运行面板宽度拖拽（ADR-080）：手柄在左缘，向左变宽、向右变窄，
  /// 两端夹在 240–960 与当前视口允许的最大宽度内。
  #[test]
  fn run_panel_drag_widens_left_and_clamps_to_bounds() {
    let max = 960.;
    let width = resize_run_panel_width(400., 800., 700., max);
    assert_eq!(width, 500., "向左 100 变宽 100");
    assert_eq!(resize_run_panel_width(400., 800., 900., max), 300., "向右 100 变窄 100");
    assert_eq!(
      resize_run_panel_width(400., 800., -10_000., max),
      960.,
      "拖出上限夹在最大值"
    );
    assert_eq!(
      resize_run_panel_width(400., 800., 10_000., max),
      240.,
      "拖出下限夹在最小值"
    );
  }

  /// 拖拽上限随视口收紧（ADR-080 平滑性）：不会出现「指针继续走、画面被夹住」
  /// 的死区，超窄窗口下限也不高于上限。
  #[test]
  fn run_panel_drag_clamps_to_the_viewport_max() {
    assert_eq!(max_run_panel_width(1600., 340.), 960., "宽窗口夹在拖拽上限");
    assert_eq!(max_run_panel_width(900., 340.), 320., "900 - 340 - 240 = 320");
    assert_eq!(max_run_panel_width(640., 340.), 60., "最小窗口让位");
    assert_eq!(max_run_panel_width(500., 340.), 0., "不够保留终端时夹到 0");
    // 视口只允许 320：拖到 400 被夹在 320，不会记下 400 形成死区
    assert_eq!(resize_run_panel_width(320., 800., 700., 320.), 320.);
    // 视口允许 0（比最小宽还窄）：下限跟随上限到 0
    assert_eq!(resize_run_panel_width(0., 800., 700., 0.), 0.);
  }

  /// 窄窗口下运行面板有效宽度让位给终端：不超过「视口 − 侧栏 − 终端最小宽」，
  /// 极端窄窗口夹到 0 而不是负数。
  #[test]
  fn run_panel_effective_width_yields_to_the_terminal() {
    assert_eq!(effective_run_panel_width(400., 1600., 340.), 400., "宽窗口保持期望宽度");
    assert_eq!(
      effective_run_panel_width(400., 900., 340.),
      320.,
      "900 - 340 - 240 = 320"
    );
    assert_eq!(effective_run_panel_width(400., 640., 340.), 60., "最小窗口下让位");
    assert_eq!(
      effective_run_panel_width(400., 500., 340.),
      0.,
      "不足以保留终端最小宽时夹到 0"
    );
    assert_eq!(
      effective_run_panel_width(300., 1200., 340.),
      300.,
      "期望宽度小于可用空间时不变"
    );
  }

  /// 侧栏可拖上限保终端（ADR-080）：展开面板时同时留出终端最小宽与面板最小宽；
  /// 收起面板时只留终端；宽窗口夹在 560；极窄窗口夹到侧栏最小宽。
  #[test]
  fn sidebar_max_width_reserves_terminal_and_panel() {
    assert_eq!(max_sidebar_width(1600., true), 560., "宽窗口夹在侧栏上限");
    assert_eq!(max_sidebar_width(640., true), 240., "640 - 240 - 240 = 160 → 夹到 240");
    assert_eq!(max_sidebar_width(900., true), 420., "900 - 240 - 240 = 420");
    assert_eq!(max_sidebar_width(640., false), 400., "面板收起：640 - 240 = 400");
    assert_eq!(max_sidebar_width(500., false), 260., "500 - 240 = 260");
    assert_eq!(max_sidebar_width(300., true), 240., "极窄窗口不低于侧栏最小宽");
  }

  /// 侧栏拖拽换算：右移变宽、左移变窄，上限随视口与面板开合收紧。
  #[test]
  fn sidebar_drag_clamps_to_the_viewport_aware_max() {
    assert_eq!(
      resize_sidebar_width(340., 500., 600., 900., true),
      420.,
      "900 宽展开面板上限 420"
    );
    assert_eq!(
      resize_sidebar_width(340., 500., 300., 900., true),
      240.,
      "左移夹在最小宽"
    );
    assert_eq!(
      resize_sidebar_width(340., 500., 900., 900., true),
      420.,
      "右移夹在当前上限"
    );
    assert_eq!(
      resize_sidebar_width(340., 500., 900., 900., false),
      560.,
      "面板收起后上限放宽到 560"
    );
  }

  /// 行徽标结构默认无任何标记。
  #[test]
  fn session_row_notice_defaults_to_quiet() {
    assert_eq!(
      SessionRowNotice::default(),
      SessionRowNotice {
        bell: false,
        notification: false,
        progress: None
      }
    );
  }

  /// 关闭确认来源行：纯本地Shell 目标没有身份可列，不显示；含 WSL 时
  /// 逐个列出全部来源（包括同标签里的本地Shell 格）。
  #[test]
  fn close_sources_line_hides_pure_local_targets() {
    assert_eq!(close_sources_line(&[]), None);
    assert_eq!(close_sources_line(&["本地Shell".into()]), None);
    assert_eq!(close_sources_line(&["本地Shell".into(), "本地Shell".into()]), None);
    assert_eq!(
      close_sources_line(&["本地Shell".into(), "tester@example.com:22".into()]).as_deref(),
      Some("将关闭：本地Shell、tester@example.com:22")
    );
    assert_eq!(
      close_sources_line(&["WSL · dev".into()]).as_deref(),
      Some("将关闭：WSL · dev")
    );
  }
}
