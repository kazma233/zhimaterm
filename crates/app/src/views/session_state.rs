//! 会话视图归约（GLOSSARY「会话视图归约」）：输入 × 视图状态 → 效果清单。
//!
//! 这里只有纯数据与纯决策：不持有 gpui 实体、句柄或画面帧，也不执行任何
//! 副作用。两种输入：控制事件（worker 侧报告的事）走 `reduce`，视图信号
//! （视图侧发生的事）走 `fold_signal`。自动重连、连接期密码询问与 LANG
//! 状态已随 ADR-076 退役；状态字段只在本模块可写。

use std::path::PathBuf;
use std::time::Instant;

use zhimaterm_session::{CommandError, ControlEvent, PointerShape, SessionExit, SshTarget, TrustRequest};
use zhimaterm_terminal::SearchOutcome;

/// 事件可写、渲染只读的纯数据子集。实体句柄、画面帧与时钟留在视图。
pub(crate) struct SessionViewState {
  data: SessionViewStateData,
}

/// `SessionViewState` 的只读投影：字段公开，但只能经 `data()` 拿共享引用，
/// 写不出去——写入只发生在 session_state 的折算入口。
pub(crate) struct SessionViewStateData {
  /// 会话状态文案（阻塞提示块与结束态读取；回执已改走 toast）。
  pub status: String,
  /// 前台程序设置的标题；None = 用默认标题。
  pub title: Option<String>,
  /// 鼠标指针形状。
  pub pointer: PointerShape,
  /// 会话是否已结束（侧栏据此显示为已完成）。
  pub exited: bool,
  /// 要求外壳自动关闭本格：本地 Shell 正常退出时为真（ADR-005 口径）。
  pub ended: bool,
  /// 响铃待确认：看过后由视图清掉。
  pub bell_pending: bool,
  /// 待用户确认的未知/变化主机密钥（ADR-002）。
  pub trust_request: Option<TrustRequest>,
  /// 本地 shell 的最后工作目录（ADR-039）。
  pub cwd: Option<PathBuf>,
  /// 重连后待把焦点交回终端（一次性）。
  pub terminal_focus_pending: bool,
  /// 结束态待把焦点移出输入网格（一次性）：落到格内非输入容器，不是无焦点。
  pub blur_pending: bool,
  /// 本地格正常退出是否自动关闭（随会话类型定型）。
  pub closes_on_shell_exit: bool,
  /// SSH 目标副本：会话结束后手动 R 原地重连。
  pub reconnect_target: Option<SshTarget>,
  /// 最近一次搜索的结果（ADR-015）。
  pub search_outcome: Option<SearchOutcome>,
}

impl SessionViewState {
  pub(super) fn new(reconnect_target: Option<SshTarget>, closes_on_shell_exit: bool) -> Self {
    Self {
      data: SessionViewStateData {
        status: String::new(),
        title: None,
        pointer: PointerShape::Text,
        exited: false,
        ended: false,
        bell_pending: false,
        trust_request: None,
        cwd: None,
        terminal_focus_pending: false,
        blur_pending: false,
        closes_on_shell_exit,
        reconnect_target,
        search_outcome: None,
      },
    }
  }

  /// 状态的只读投影：渲染与裁决从这里读；写入只有折算入口。
  pub(crate) fn data(&self) -> &SessionViewStateData {
    &self.data
  }

  /// 焦点的一次性裁决（渲染时机消费）。优先级：重连交回终端 > 结束
  /// 离开输入网格。
  pub(super) fn take_focus_action(&mut self) -> Option<FocusAction> {
    if self.data.terminal_focus_pending {
      self.data.terminal_focus_pending = false;
      Some(FocusAction::Terminal)
    } else if self.data.blur_pending {
      self.data.blur_pending = false;
      Some(FocusAction::OffGrid)
    } else {
      None
    }
  }

  /// 测试构造：直接进入已结束态（terminal_keys 死会话裁决的场景）。
  #[cfg(test)]
  pub(crate) fn test_ended(reconnect_target: Option<SshTarget>) -> Self {
    let mut state = Self::new(reconnect_target, false);
    state.data.exited = true;
    state
  }
}

/// `take_focus_action` 的产物，由视图在渲染时机执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusAction {
  /// 重连成功：焦点交回终端网格（活会话要输入）。
  Terminal,
  /// 会话结束：焦点离开输入网格，落到格内的非输入容器——不是 blur 到
  /// 无焦点（无焦点时按键派发不经过应用层，死会话的 Esc/Enter/R 全部
  /// 失灵），也不能留在网格（IME/文本管道活着，R 双发）。
  OffGrid,
}

/// 视图信号：视图侧发生的、要折进会话视图状态的激励。
pub(crate) enum SessionSignal {
  /// 连接中用户 Ctrl+C：立即进入结束态。
  ConnectingCancelled,
  /// 响铃已看过（切到该标签或点进该格）。
  BellSeen,
  /// 信任弹窗已答复（接受或拒绝都算）：等待答复的请求撤下。
  TrustAnswered,
  /// 搜索上下文变化（打开/关闭/清空）：旧反馈文案作废。
  SearchFeedbackCleared,
  /// 输入通道写失败：命令队列已满或会话已结束。
  CommandRejected(CommandError),
  /// 恢复时预填保存的工作目录（ADR-039）。
  RememberedCwd(Option<PathBuf>),
  /// 手动重连建立中：清上一轮事件态，焦点预定交回终端。
  ReconnectStarting,
}

/// 归约产出的副作用：由视图执行（写剪贴板、建实体、调会话句柄等）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionEffect {
  /// 写入系统剪贴板。
  CopyToClipboard(String),
  /// 底栏操作回执（本地格由视图丢弃）。
  Receipt(String),
  /// SFTP 面板进入关闭态（会话结束，面板保留外壳、不可操作）。
  CloseSftpPanel,
  /// 工作目录变化：通知外壳随工作区落盘。
  PersistCwd,
}

/// 把一条控制事件折进状态，返回视图要执行的副作用。
pub(super) fn reduce(state: &mut SessionViewState, event: ControlEvent, _now: Instant) -> Vec<SessionEffect> {
  match event {
    ControlEvent::Started => {
      state.data.status.clear();
      Vec::new()
    }
    ControlEvent::SelectionCopied(text) => match text {
      Some(text) => {
        let characters = text.chars().count();
        vec![
          SessionEffect::CopyToClipboard(text),
          SessionEffect::Receipt(format!("已复制 {characters} 字符")),
        ]
      }
      None => vec![SessionEffect::Receipt("没有选中内容".into())],
    },
    ControlEvent::Title(title) => {
      state.data.title = (!title.is_empty()).then_some(title);
      Vec::new()
    }
    ControlEvent::Bell => {
      state.data.bell_pending = true;
      Vec::new()
    }
    ControlEvent::Pointer(shape) => {
      state.data.pointer = shape;
      Vec::new()
    }
    ControlEvent::TrustRequired(request) => {
      state.data.status = format!("首次连接 {}，需要确认主机密钥", request.host);
      state.data.trust_request = Some(request);
      Vec::new()
    }
    ControlEvent::ClipboardStore(text) => {
      // ADR-002：只允许程序写剪贴板，读取请求在核心配置层已被拒绝
      let characters = text.chars().count();
      vec![
        SessionEffect::CopyToClipboard(text),
        SessionEffect::Receipt(format!("程序写入了剪贴板（{characters} 字符）")),
      ]
    }
    ControlEvent::SearchResult(outcome) => {
      state.data.search_outcome = Some(outcome);
      Vec::new()
    }
    ControlEvent::CwdChanged(cwd) => {
      if state.data.cwd.as_deref() == Some(cwd.as_path()) {
        return Vec::new();
      }
      state.data.cwd = Some(cwd);
      vec![SessionEffect::PersistCwd]
    }
    ControlEvent::Exited(exit) => session_ended(state, exit),
    ControlEvent::Failed(status) => connect_aborted(state, status),
    // 资源类事件（面板句柄、状态流）由视图直接接管，不进状态机
    ControlEvent::SftpReady(..)
    | ControlEvent::MonitorReady(..)
    | ControlEvent::ProbeReady(..)
    | ControlEvent::ForegroundProbeReady(..)
    | ControlEvent::ForwardReady(..)
    | ControlEvent::AgentSession(..) => Vec::new(),
  }
}

/// 把一条视图信号折进状态，返回视图要执行的副作用。
pub(super) fn fold_signal(state: &mut SessionViewState, signal: SessionSignal, _now: Instant) -> Vec<SessionEffect> {
  match signal {
    SessionSignal::ConnectingCancelled => connect_aborted(state, "已取消连接".to_owned()),
    SessionSignal::BellSeen => {
      state.data.bell_pending = false;
      Vec::new()
    }
    SessionSignal::TrustAnswered => {
      state.data.trust_request = None;
      Vec::new()
    }
    SessionSignal::SearchFeedbackCleared => {
      state.data.search_outcome = None;
      Vec::new()
    }
    SessionSignal::CommandRejected(error) => {
      state.data.status = match error {
        CommandError::QueueFull => "命令队列已满，这次输入被丢弃".to_owned(),
        CommandError::Closed => "会话已结束，无法再输入".to_owned(),
      };
      Vec::new()
    }
    SessionSignal::RememberedCwd(cwd) => {
      state.data.cwd = cwd;
      Vec::new()
    }
    SessionSignal::ReconnectStarting => {
      begin_reconnect(state);
      Vec::new()
    }
  }
}

/// 结束态的共同落点：结束、焦点必离输入网格、一次性聚焦标志作废。
fn enter_ended(state: &mut SessionViewState, status: String) {
  state.data.exited = true;
  state.data.terminal_focus_pending = false;
  state.data.blur_pending = true;
  state.data.status = status;
}

/// 连接期夭折（用户取消 / 连接失败）。
fn connect_aborted(state: &mut SessionViewState, status: String) -> Vec<SessionEffect> {
  enter_ended(state, status);
  vec![SessionEffect::CloseSftpPanel]
}

/// 会话终态：结束态、blur、SFTP 面板关闭；不自动重连。
fn session_ended(state: &mut SessionViewState, exit: SessionExit) -> Vec<SessionEffect> {
  enter_ended(state, exit.description);
  if state.data.closes_on_shell_exit {
    state.data.ended = true;
  }
  vec![SessionEffect::CloseSftpPanel]
}

/// 手动重连开始：清掉上一轮的事件态，焦点交回终端。
fn begin_reconnect(state: &mut SessionViewState) {
  let data = &mut state.data;
  data.exited = false;
  data.ended = false;
  data.title = None;
  data.trust_request = None;
  data.terminal_focus_pending = true;
  data.blur_pending = false;
  data.status.clear();
}

#[cfg(test)]
mod tests {
  use super::*;

  fn no_store(_: &str) -> Option<String> {
    None
  }

  #[test]
  fn title_bell_and_pointer_reach_the_state() {
    let mut state = SessionViewState::new(None, false);
    reduce(&mut state, ControlEvent::Title("vim".into()), Instant::now());
    assert_eq!(state.data.title.as_deref(), Some("vim"));
    reduce(&mut state, ControlEvent::Bell, Instant::now());
    assert!(state.data.bell_pending);
    let _ = no_store;
  }

  #[test]
  fn ending_moves_focus_off_grid_and_closes_sftp() {
    let mut state = SessionViewState::new(None, false);
    let effects = reduce(
      &mut state,
      ControlEvent::Exited(SessionExit {
        description: "远端 Shell 已退出".into(),
        reason: zhimaterm_session::ExitReason::ShellExit,
      }),
      Instant::now(),
    );
    assert!(state.data.exited);
    assert_eq!(effects, vec![SessionEffect::CloseSftpPanel]);
    assert_eq!(state.take_focus_action(), Some(FocusAction::OffGrid));
  }

  #[test]
  fn trust_required_is_cleared_by_answer() {
    let mut state = SessionViewState::new(None, false);
    reduce(
      &mut state,
      ControlEvent::TrustRequired(TrustRequest {
        host: "a.example.com".into(),
        port: 22,
        algorithm: "ssh-ed25519".into(),
        fingerprint: "SHA256:x".into(),
        changed: false,
      }),
      Instant::now(),
    );
    assert!(state.data.trust_request.is_some());
    fold_signal(&mut state, SessionSignal::TrustAnswered, Instant::now());
    assert!(state.data.trust_request.is_none());
  }

  #[test]
  fn manual_reconnect_clears_the_previous_round() {
    let mut state = SessionViewState::new(None, true);
    reduce(&mut state, ControlEvent::Failed("连接失败".into()), Instant::now());
    assert!(state.data.exited);
    fold_signal(&mut state, SessionSignal::ReconnectStarting, Instant::now());
    assert!(!state.data.exited);
    assert!(state.data.status.is_empty());
    assert_eq!(state.take_focus_action(), Some(FocusAction::Terminal));
  }
}
