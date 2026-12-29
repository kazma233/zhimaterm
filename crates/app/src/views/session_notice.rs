//! 会话阻塞提示：连接中与已结束。
//!
//! 这些状态出现时终端不可用，提示块挂在终端网格下方（同格 flex 子元素），
//! 不盖住回滚内容；启动成功后块消失、网格恢复全高。非阻塞状态在侧栏
//! 「运行」段，动作回执走窗口级 toast。

use gpui::prelude::*;
use gpui::{App, Window, div};

use zhimaterm_ui::WindowAction;
use zhimaterm_ui::text;
use zhimaterm_ui::theme::UiTokens;
use zhimaterm_ui::{panel, space, ui_rems};

/// 结束态的动作回调。关闭由外壳定位视图所在格后执行。
pub struct EndedActions {
  pub close: WindowAction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
  Normal,
  Warn,
}

fn block(tokens: &UiTokens, tone: Tone) -> gpui::Div {
  let (border, background) = match tone {
    Tone::Normal => (tokens.border_subtle, tokens.bg_panel),
    Tone::Warn => (tokens.border_warn, tokens.bg_alert),
  };
  div()
    .flex_none()
    .w_full()
    .border_t_1()
    .border_color(gpui::rgb(border))
    .bg(gpui::rgb(background))
    .px(ui_rems(space::LG))
    .py(ui_rems(space::MD))
    .flex()
    .flex_col()
    .gap(ui_rems(space::MD))
    .whitespace_normal()
    .text_size(ui_rems(text::BODY))
    .text_color(gpui::rgb(tokens.fg))
}

fn title(tokens: &UiTokens, text: &str) -> gpui::Div {
  div()
    .w_full()
    .font_weight(gpui::FontWeight::SEMIBOLD)
    .text_color(gpui::rgb(tokens.fg_value))
    .child(text.to_owned())
}

fn body(tokens: &UiTokens, text: &str) -> gpui::Div {
  div()
    .w_full()
    .text_color(gpui::rgb(tokens.fg_secondary))
    .child(text.to_owned())
}

fn actions_row() -> gpui::Div {
  div().w_full().flex().items_center().flex_wrap().gap(ui_rems(space::MD))
}

/// 本地 Shell 启动中：没有按钮，等首帧或失败。
pub fn local_starting(tokens: &UiTokens) -> gpui::Div {
  block(tokens, Tone::Normal).child(
    div()
      .w_full()
      .text_color(gpui::rgb(tokens.fg_status))
      .child("正在启动本地 Shell…"),
  )
}

/// 已结束 / 本地启动失败。关闭按钮始终在最后。
pub fn ended(tokens: &UiTokens, heading: &str, status: &str, actions: EndedActions) -> gpui::Div {
  let mut notice = block(tokens, Tone::Normal);
  if !heading.is_empty() {
    notice = notice.child(title(tokens, heading));
  }
  if !status.is_empty() {
    notice = notice.child(body(tokens, status));
  }

  let close = actions.close;
  let buttons = actions_row().child(panel::secondary_button(
    tokens,
    "session-close",
    "关闭",
    Some("Enter"),
    move |_, window, cx| close(window, cx),
  ));
  notice.child(buttons)
}

/// 重启后恢复 Agent 会话（ADR-069）：只给鼠标动作，不挂 Enter/Esc——
/// 恢复会执行外部程序，必须由用户明确点一次；不自动执行。
pub fn agent_resume(
  tokens: &UiTokens,
  record: &zhimaterm_session::AgentSessionRecord,
  can_resume: bool,
  on_resume: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
  on_dismiss: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Div {
  let id = record.session_id.as_deref().unwrap_or("未知会话");
  let mut notice = block(tokens, Tone::Normal)
    .child(title(tokens, "恢复上次的 Agent 会话"))
    .child(body(
      tokens,
      &format!("{} · {} · {id}", record.tool_label(), record.cwd.display()),
    ));
  if can_resume {
    notice = notice.child(body(tokens, "确认后会在这个 shell 里执行恢复命令；不会自动运行。"));
    notice = notice.child(
      actions_row()
        .child(panel::primary_button(
          tokens,
          "agent-session-resume",
          "恢复",
          None,
          on_resume,
        ))
        .child(panel::secondary_button(
          tokens,
          "agent-session-dismiss",
          "忽略",
          None,
          on_dismiss,
        )),
    );
  } else {
    notice = notice
      .child(body(
        tokens,
        "该会话带自定义启动参数，暂不支持自动恢复；请手动重新打开。",
      ))
      .child(actions_row().child(panel::secondary_button(
        tokens,
        "agent-session-dismiss",
        "忽略",
        None,
        on_dismiss,
      )));
  }
  notice
}

/// 终端不可写入：会话还在但输入通道已失效，只给关闭动作（Enter 没有接手处，
/// 不挂键位标记）。
pub fn write_error(tokens: &UiTokens, status: &str, close: WindowAction) -> gpui::Div {
  block(tokens, Tone::Warn)
    .child(title(tokens, "终端不可写入"))
    .child(body(tokens, status))
    .child(actions_row().child(panel::secondary_button(
      tokens,
      "session-close",
      "关闭",
      None,
      move |_, window, cx| close(window, cx),
    )))
}
