//! 会话阻塞提示：连接中、主机密钥确认与已结束（仅手动重连）。
//!
//! 这些状态出现时终端不可用，提示块挂在终端网格下方（同格 flex 子元素），
//! 不盖住回滚内容；连接成功后块消失、网格恢复全高。非阻塞状态（监控不可用、
//! 转发失败）在侧栏「运行」段，动作回执走窗口级 toast。

use gpui::prelude::*;
use gpui::{App, Window, div};

use zhimaterm_session::TrustRequest;
use zhimaterm_ui::WindowAction;
use zhimaterm_ui::text;
use zhimaterm_ui::theme::UiTokens;
use zhimaterm_ui::{panel, space, ui_rems};

/// 结束态的动作回调。关闭由外壳定位视图所在格后执行。
pub struct EndedActions {
  pub reconnect: WindowAction,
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

/// 连接中：来源与已等待秒数。长主机名换行，不省略。
pub fn connecting(tokens: &UiTokens, source: &str, elapsed_seconds: u64) -> gpui::Div {
  block(tokens, Tone::Normal).child(
    div()
      .w_full()
      .text_color(gpui::rgb(tokens.fg_status))
      .child(format!("正在连接 {source}…（{elapsed_seconds}s）")),
  )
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

/// 已结束 / 本地启动失败。`can_reconnect` 决定是否出重连按钮；
/// 关闭按钮始终在最后。
pub fn ended(tokens: &UiTokens, heading: &str, status: &str, can_reconnect: bool, actions: EndedActions) -> gpui::Div {
  let mut notice = block(tokens, Tone::Normal);
  if !heading.is_empty() {
    notice = notice.child(title(tokens, heading));
  }
  if !status.is_empty() {
    notice = notice.child(body(tokens, status));
  }

  let reconnect = actions.reconnect;
  let close = actions.close;
  let mut buttons = actions_row();
  if can_reconnect {
    buttons = buttons.child(panel::primary_button(
      tokens,
      "session-reconnect",
      "重连",
      Some("R"),
      {
        let reconnect = reconnect.clone();
        move |_, window, cx| reconnect(window, cx)
      },
    ));
  }
  buttons = buttons.child(panel::secondary_button(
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

/// 主机密钥确认：首次连接与密钥变化共用外观，变化时警示更强。
pub fn trust(
  tokens: &UiTokens,
  request: &TrustRequest,
  on_answer: impl Fn(bool, &mut App) + Clone + 'static,
) -> gpui::Div {
  let accept = on_answer.clone();
  let cancel = on_answer;
  let heading = if request.changed {
    format!("{}:{} 的主机密钥已变化", request.host, request.port)
  } else {
    format!("首次连接到 {}:{}", request.host, request.port)
  };
  let accept_label = if request.changed {
    "信任新密钥并连接"
  } else {
    "信任并连接"
  };
  // 密钥变化是高风险确认，不挂 Enter：必须用鼠标明确点一次。
  let accept_shortcut = if request.changed { None } else { Some("Enter") };
  let warning = if request.changed {
    "若服务器没有重装或更换过密钥，请先停下核实：密钥变化也可能是中间人攻击的信号。请在可信渠道核对下方新指纹后再信任。"
  } else {
    "请核对下方指纹与服务器提供的一致，再信任并连接。"
  };
  block(tokens, Tone::Warn)
    .child(title(tokens, &heading))
    .child(body(tokens, warning))
    .child(body(tokens, &format!("主机密钥算法：{}", request.algorithm)))
    .child(body(
      tokens,
      &format!("指纹：{}", grouped_fingerprint(&request.fingerprint)),
    ))
    .child(
      actions_row()
        .child(panel::primary_button(
          tokens,
          "session-trust-accept",
          accept_label,
          accept_shortcut,
          move |_, _, cx| accept(true, cx),
        ))
        .child(panel::secondary_button(
          tokens,
          "session-trust-cancel",
          "取消",
          Some("Esc"),
          move |_, _, cx| cancel(false, cx),
        )),
    )
}

/// 指纹按 4 字符分组：长串在窄格里有断行位置，不靠省略号。
fn grouped_fingerprint(fingerprint: &str) -> String {
  let (prefix, value) = fingerprint
    .split_once(':')
    .map(|(prefix, value)| (format!("{prefix}:"), value))
    .unwrap_or_else(|| (String::new(), fingerprint));
  let mut grouped = String::with_capacity(fingerprint.len() + value.len() / 4);
  for (index, chunk) in value.as_bytes().chunks(4).enumerate() {
    if index > 0 {
      grouped.push(' ');
    }
    grouped.push_str(&String::from_utf8_lossy(chunk));
  }
  format!("{prefix}{grouped}")
}

#[cfg(test)]
mod tests {
  use super::grouped_fingerprint;

  #[test]
  fn fingerprint_is_grouped_without_losing_the_prefix() {
    assert_eq!(
      grouped_fingerprint("SHA256:abcdefghijklmnop"),
      "SHA256:abcd efgh ijkl mnop"
    );
  }

  #[test]
  fn fingerprint_without_prefix_is_still_grouped() {
    assert_eq!(grouped_fingerprint("abcdefgh"), "abcd efgh");
  }
}
