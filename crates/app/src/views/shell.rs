//! 应用外壳的框架部件：左侧栏容器、会话行/列表、关闭确认模态
//! （窗口顶栏在 `views::title_bar`，ADR-057；底栏已由 ADR-067 取消）。
//!
//! 这些部件画的是"围着终端内容转的外壳"——多会话切换、状态与提示，
//! 不是终端网格本身（网格的布局与绘制见 `view`）。全部是无状态的
//! "数据进、Div 出"函数，监听器绑在谁身上由调用方决定。

use gpui::prelude::*;
use gpui::{AnyElement, App, Keystroke, Window, div, px};

use crate::workspace::PaneId;
use zhimaterm_base::theme::UiTokens;
use zhimaterm_base::ui::WindowAction;
use zhimaterm_base::ui::overlay::KeyHandling;
use zhimaterm_base::ui::overlay::overlay_dispatch;
use zhimaterm_base::ui::panel;
use zhimaterm_base::ui::ui_rems;
use zhimaterm_session::LOCAL_SOURCE_LABEL;

/// 快捷键参考模态（ADR-044 接入统一浮层栈）：只读提示，不提供自定义。数据与
/// 实际 keymap 绑定同源（`input::shortcut_reference`），表改了这里自动跟着变；
/// 按生效范围分两组。点遮罩、「关闭」或 Esc 都能关。
pub struct ShortcutsModal;

impl zhimaterm_base::ui::overlay::ModalView for ShortcutsModal {
  fn species(&self) -> zhimaterm_base::ui::overlay::Species {
    zhimaterm_base::ui::overlay::Species::Modal
  }

  fn title(&self) -> Option<String> {
    Some("快捷键".into())
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = zhimaterm_base::theme::tokens(cx);
    let rows = zhimaterm_base::input::shortcut_reference();
    let (app_rows, terminal_rows): (Vec<_>, Vec<_>) = rows
      .into_iter()
      .partition(|row| row.scope == zhimaterm_base::input::Scope::App);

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
    let tokens = zhimaterm_base::theme::tokens(cx);
    panel::dialog_actions(
      [],
      Some(
        panel::secondary_button(&tokens, "shortcuts-close", "关闭", Some("esc"), |_, window, cx| {
          zhimaterm_base::ui::overlay::overlay_close_top(window, cx)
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
fn shortcut_group(tokens: &UiTokens, title: &str, rows: Vec<zhimaterm_base::input::ShortcutRow>) -> gpui::Div {
  div()
    .flex()
    .flex_col()
    .gap(px(4.))
    .child(
      div()
        .text_size(ui_rems(10.))
        .text_color(gpui::rgb(tokens.fg_dim))
        .child(title.to_owned()),
    )
    .children(
      rows
        .into_iter()
        .map(|zhimaterm_base::input::ShortcutRow { description, keys, .. }| {
          div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
              div()
                .text_size(ui_rems(11.))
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

/// 左侧栏容器（ADR-057 修订）：宽度由调用方传入（可拖拽），顶部段切换行
/// `header` 与当前段内容 `content` 由这里竖向排列。内容自己负责滚动；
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
    .child(zhimaterm_base::ui::resize_grip(
      zhimaterm_base::ui::GripSide::Right,
      on_resize_start,
    ))
}

/// 会话段内容：搜索框 + 工作区错误行 + 可滚动会话列表。滚动与列表焦点
/// 只在会话段存在，运行/SFTP 段各自管理内容。
pub fn render_session_list(
  tokens: &UiTokens,
  search: gpui::AnyElement,
  // 工作区读写失败提示（ADR-037）：显示在搜索行下方，不弹窗
  error: Option<&str>,
  rows: Vec<gpui::AnyElement>,
  focus: &gpui::FocusHandle,
) -> gpui::Div {
  div()
    .flex_1()
    .min_h(px(0.))
    .flex()
    .flex_col()
    .child(div().px(px(6.)).pt(px(8.)).pb(px(6.)).child(search))
    .children(error.map(|message| div().px(px(6.)).pb(px(6.)).child(panel::error_line(tokens, message))))
    // 滚动需要一个稳定的元素 id（滚动位置挂在元素状态上）
    .child(
      div()
        .id("session-list")
        .role(gpui::Role::List)
        .track_focus(focus)
        // 常驻 1px 透明边框，聚焦时染成强调色：键盘浏览会话时有明确的
        // 焦点落点，且不因边框出现/消失抖动布局
        .border_1()
        .border_color(gpui::rgba(0x00000000))
        .focus(|style| style.border_color(gpui::rgb(tokens.border_focus)))
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(px(6.))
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
  panel::clickable_named(id, label, on_click)
    .w(px(26.))
    .h(px(22.))
    .flex()
    .items_center()
    .justify_center()
    .rounded(px(5.))
    .text_color(gpui::rgb(tokens.fg_secondary))
    .hover(|style| style.bg(gpui::rgb(tokens.bg_hover)))
}

/// 一行会话：行高恒为两行标题文本（单行标题在块内垂直居中，最多两行、
/// 超长末行省略；已结束的会话用暗色区分）。行底三态走专属 token：选中
/// `bg_accent`（强调色暗调，色相差异一眼可辨，与 WSL 管理页激活态同款）、
/// 未选中 `bg_row`、未选中悬停 `bg_row_hover`（选中行悬停不再变化）。
/// 🔔 响铃告警仅以图标内联在标题之前（主题语义色着色，行内垂直居中）。
/// 拖拽排序的落点高亮与幻影在调用侧接线，这里只管一行本身的样子。
pub fn render_sidebar_row(tokens: &UiTokens, label: &str, active: bool, exited: bool, bell: bool) -> gpui::Div {
  let (row_bg, row_hover_bg) = if active {
    (tokens.bg_accent, tokens.bg_accent)
  } else {
    (tokens.bg_row, tokens.bg_row_hover)
  };
  div()
    .w_full()
    .mb(px(2.))
    .px(px(8.))
    .py(px(6.))
    .rounded(px(5.))
    .flex()
    .items_center()
    .gap_x(px(6.))
    .bg(gpui::rgb(row_bg))
    .hover(move |style| style.bg(gpui::rgb(row_hover_bg)))
    // 告警在标题之前，仅图标（flex_none 不吃标题宽度）。🔔 是 emoji 字形，
    // 恒彩色、text_color 不生效
    // 响铃通知：该格响过铃且用户还没看过（看过即清）
    .children(bell.then(|| {
      div()
        .flex_none()
        .text_size(ui_rems(11.))
        .text_color(gpui::rgb(tokens.warn))
        .child("🔔")
    }))
    .child(
      // 行高恒为两行文本：块高与行高都显式标定（2 × 行高），单行在块内
      // 垂直居中，不依赖字体的隐式行框
      div()
        .flex_1()
        .min_w(px(0.))
        .h(ui_rems(30.))
        .flex()
        .flex_col()
        .justify_center()
        .line_height(ui_rems(15.))
        .line_clamp(2)
        .text_size(ui_rems(12.))
        .text_color(gpui::rgb(if exited { tokens.fg_muted } else { tokens.fg_value }))
        .child(label.to_owned()),
    )
}

/// 待确认的关闭目标：一个格（分屏里的 ⌘W）或整个标签（侧栏 ✕）。
/// 关闭确认模态的数据类型归这里，外壳（app）引用它装配目标。
#[derive(Clone, Copy)]
pub(crate) enum CloseTarget {
  Pane { tab: usize, pane: PaneId },
  Tab(usize),
}

/// 关闭会话的确认浮层（验收需求；ADR-044 起 Dialog 物种，可叠在业务模态上）：
/// 用户显式关掉未结束的 SSH、备用屏全屏程序或本地前台子程序前先弹确认。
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
/// 只要有一格是 SSH/WSL 就把全部来源列出来，含同标签里的本地Shell 格。
fn close_sources_line(sources: &[String]) -> Option<String> {
  sources
    .iter()
    .any(|source| source != LOCAL_SOURCE_LABEL)
    .then(|| format!("将关闭：{}", sources.join("、")))
}

impl zhimaterm_base::ui::overlay::ModalView for ConfirmCloseModal {
  fn species(&self) -> zhimaterm_base::ui::overlay::Species {
    zhimaterm_base::ui::overlay::Species::Dialog
  }

  fn tone(&self) -> zhimaterm_base::ui::card::Tone {
    zhimaterm_base::ui::card::Tone::Warn
  }

  fn content(&self, _window: &Window, cx: &App) -> AnyElement {
    let tokens = &zhimaterm_base::theme::tokens(cx);
    let reason = &self.reason;
    let sources = close_sources_line(&self.sources);
    div()
      .flex()
      .flex_col()
      .gap(px(8.))
      .text_size(ui_rems(12.))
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
    let tokens = &zhimaterm_base::theme::tokens(cx);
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
    if zhimaterm_base::ui::overlay::bare_key(key) && key.key.eq_ignore_ascii_case("escape") {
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
  use super::close_sources_line;

  /// 关闭确认来源行：纯本地Shell 目标没有身份可列，不显示；含 SSH/WSL 时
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
