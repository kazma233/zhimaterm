//! 会话视图归约（GLOSSARY「会话视图归约」）：输入 × 视图状态 → 效果清单。
//!
//! 这里只有纯数据与纯决策：不持有 gpui 实体、句柄或画面帧，也不执行任何
//! 副作用。两种输入：控制事件（worker 侧报告的事）走 `reduce`，视图信号
//! （视图侧发生的事）走 `fold_signal`。SSH 相关状态（主机密钥确认、手动
//! 重连）已随 ADR-079 移除；状态字段只在本模块可写。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use zhimaterm_session::{CommandError, CommandMark, ControlEvent, PointerShape, ProgressState, SessionExit};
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
  /// 要求外壳自动关闭本格：本地 Shell 正常退出时为真（ADR-005/079）。
  pub ended: bool,
  /// 响铃待确认：看过后由视图清掉。
  pub bell_pending: bool,
  /// 本地 shell 的最后工作目录（ADR-039）。
  pub cwd: Option<PathBuf>,
  /// 结束态待把焦点移出输入网格（一次性）：落到格内非输入容器，不是无焦点。
  pub blur_pending: bool,
  /// 最近一次搜索的结果（ADR-015）。
  pub search_outcome: Option<SearchOutcome>,
  /// 侧栏会话行的进度显示（UX-36–38）：None = 无进度。`Remove` 在归约时
  /// 折成 None，会话结束同样清掉。
  pub progress: Option<ProgressState>,
  /// 后台会话的通知标记（UX-33）：前台会话的通知走 toast 不置位；
  /// 用户切到该标签后清除。
  pub notification_pending: bool,
  /// 最近一次 OSC 133 命令标记全量列表（CORE-24）：提示符行启发式
  /// （UX-26）的输入；alacritty 会话恒为空。
  pub command_marks: Arc<[CommandMark]>,
}

impl SessionViewState {
  pub(super) fn new() -> Self {
    Self {
      data: SessionViewStateData {
        status: String::new(),
        title: None,
        pointer: PointerShape::Text,
        exited: false,
        ended: false,
        bell_pending: false,
        cwd: None,
        blur_pending: false,
        search_outcome: None,
        progress: None,
        notification_pending: false,
        command_marks: Arc::from([]),
      },
    }
  }

  /// 状态的只读投影：渲染与裁决从这里读；写入只有折算入口。
  pub(crate) fn data(&self) -> &SessionViewStateData {
    &self.data
  }

  /// 焦点的一次性裁决（渲染时机消费）。
  pub(super) fn take_focus_action(&mut self) -> Option<FocusAction> {
    if self.data.blur_pending {
      self.data.blur_pending = false;
      Some(FocusAction::OffGrid)
    } else {
      None
    }
  }

  /// 测试构造：直接进入已结束态（terminal_keys 死会话裁决的场景）。
  #[cfg(test)]
  pub(crate) fn test_ended() -> Self {
    let mut state = Self::new();
    state.data.exited = true;
    state
  }
}

/// `take_focus_action` 的产物，由视图在渲染时机执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusAction {
  /// 会话结束：焦点离开输入网格，落到格内的非输入容器——不是 blur 到
  /// 无焦点（无焦点时按键派发不经过应用层，死会话的 Esc/Enter 全部
  /// 失灵），也不能留在网格（IME/文本管道活着，字符双发）。
  OffGrid,
}

/// 视图信号：视图侧发生的、要折进会话视图状态的激励。
pub(crate) enum SessionSignal {
  /// 连接中用户 Ctrl+C：立即进入结束态。
  ConnectingCancelled,
  /// 响铃已看过（切到该标签或点进该格）。
  BellSeen,
  /// 后台会话来了通知（UX-33）：侧栏行点亮标记；前台走 toast 不置位。
  NotifyMarked,
  /// 通知标记已看过（切到该标签）：UX-33 的清除半边。
  NotificationSeen,
  /// 搜索上下文变化（打开/关闭/清空）：旧反馈文案作废。
  SearchFeedbackCleared,
  /// 输入通道写失败：命令队列已满或会话已结束。
  CommandRejected(CommandError),
  /// 恢复时预填保存的工作目录（ADR-039）。
  RememberedCwd(Option<PathBuf>),
}

/// 归约产出的副作用：由视图执行（写剪贴板、建实体、调会话句柄等）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionEffect {
  /// 写入系统剪贴板。
  CopyToClipboard(String),
  /// 底栏操作回执（视图转成窗口级 toast）。
  Receipt(String),
  /// 工作目录变化：通知外壳随工作区落盘。
  PersistCwd,
  /// 桌面通知（UX-32–35）：标题与正文只进内存里的这一份载荷，由视图
  /// 按会话可见性决定呈现——前台走窗口级 toast，后台点亮侧栏标记。
  /// 文案不落盘、不进日志（UX-34）。
  Notify { title: String, body: String },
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
    ControlEvent::Failed(status) => {
      connect_aborted(state, status);
      Vec::new()
    }
    // 资源类事件（面板句柄）由视图直接接管，不进状态机
    ControlEvent::ProbeReady(..) | ControlEvent::ForegroundProbeReady(..) | ControlEvent::AgentSession(..) => {
      Vec::new()
    }
    // 通知 / 进度 / 命令标记（ADR-078 CORE-22–24）：呈现归视图（D6），
    // 状态子集在此归约。通知文案只随效果传给视图（toast 或侧栏标记），
    // 不落状态、不落盘、不进日志（UX-34）
    ControlEvent::Notify { title, body } => vec![SessionEffect::Notify { title, body }],
    ControlEvent::Progress(ProgressState::Remove) => {
      state.data.progress = None;
      Vec::new()
    }
    ControlEvent::Progress(state_change) => {
      state.data.progress = Some(state_change);
      Vec::new()
    }
    ControlEvent::CommandMarks(marks) => {
      state.data.command_marks = marks;
      Vec::new()
    }
    // 悬停链接的相对路径半边（UX-10–17）：链接查询结果只进视图的悬停态，
    // 不进会话状态机（无持久语义，画面随帧走）
    ControlEvent::HoveredLink(_) => Vec::new(),
  }
}

/// 把一条视图信号折进状态，返回视图要执行的副作用。
pub(super) fn fold_signal(state: &mut SessionViewState, signal: SessionSignal, _now: Instant) -> Vec<SessionEffect> {
  match signal {
    SessionSignal::ConnectingCancelled => {
      connect_aborted(state, "已取消连接".to_owned());
      Vec::new()
    }
    SessionSignal::BellSeen => {
      state.data.bell_pending = false;
      Vec::new()
    }
    SessionSignal::NotifyMarked => {
      state.data.notification_pending = true;
      Vec::new()
    }
    SessionSignal::NotificationSeen => {
      state.data.notification_pending = false;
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
  }
}

/// 结束态的共同落点：结束、焦点必离输入网格；
/// 侧栏的进度与通知标记一并清掉（UX-38，会话结束清除进度）。
fn enter_ended(state: &mut SessionViewState, status: String) {
  state.data.exited = true;
  state.data.blur_pending = true;
  state.data.status = status;
  state.data.progress = None;
  state.data.notification_pending = false;
}

/// 启动期夭折（用户取消 / 启动失败）。
fn connect_aborted(state: &mut SessionViewState, status: String) {
  enter_ended(state, status);
}

/// 会话终态：结束态、blur；本地 Shell 退出直接关格（ADR-079）。
fn session_ended(state: &mut SessionViewState, exit: SessionExit) -> Vec<SessionEffect> {
  enter_ended(state, exit.description);
  state.data.ended = true;
  Vec::new()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn title_bell_and_pointer_reach_the_state() {
    let mut state = SessionViewState::new();
    reduce(&mut state, ControlEvent::Title("vim".into()), Instant::now());
    assert_eq!(state.data.title.as_deref(), Some("vim"));
    reduce(&mut state, ControlEvent::Bell, Instant::now());
    assert!(state.data.bell_pending);
  }

  #[test]
  fn ending_moves_focus_off_grid() {
    let mut state = SessionViewState::new();
    reduce(
      &mut state,
      ControlEvent::Exited(SessionExit {
        description: "Shell 已退出".into(),
        reason: zhimaterm_session::ExitReason::ShellExit,
      }),
      Instant::now(),
    );
    assert!(state.data.exited);
    assert!(state.data.ended, "本地 Shell 退出直接进入自动关格");
    assert_eq!(state.take_focus_action(), Some(FocusAction::OffGrid));
  }

  /// 侧栏会话行显示进度状态序列（UX-36）：OSC 9;4 的 1;37 → 37%、
  /// 3 → 不确定、4 → 暂停、2;80 → 错误 80%、0 → 清除。状态归约只存
  /// 状态本身，不产生任何效果（UX-37：不弹 toast、不动焦点）。
  #[test]
  fn sidebar_row_shows_progress_states() {
    let mut state = SessionViewState::new();
    let effects = reduce(
      &mut state,
      ControlEvent::Progress(ProgressState::Set { percent: Some(37) }),
      Instant::now(),
    );
    assert_eq!(state.data.progress, Some(ProgressState::Set { percent: Some(37) }));
    assert!(effects.is_empty(), "进度不产生任何副作用（UX-37 不抢焦点）");

    reduce(
      &mut state,
      ControlEvent::Progress(ProgressState::Indefinite),
      Instant::now(),
    );
    assert_eq!(state.data.progress, Some(ProgressState::Indefinite));
    reduce(
      &mut state,
      ControlEvent::Progress(ProgressState::Pause { percent: None }),
      Instant::now(),
    );
    assert_eq!(state.data.progress, Some(ProgressState::Pause { percent: None }));
    reduce(
      &mut state,
      ControlEvent::Progress(ProgressState::Error { percent: Some(80) }),
      Instant::now(),
    );
    assert_eq!(state.data.progress, Some(ProgressState::Error { percent: Some(80) }));

    // 0（Remove）归约成「无进度」
    reduce(
      &mut state,
      ControlEvent::Progress(ProgressState::Remove),
      Instant::now(),
    );
    assert_eq!(state.data.progress, None);
  }

  /// 通知归约只产瞬态效果；会话结束清除进度与通知标记（UX-38）。
  /// 状态与落盘通道不碰文案（UX-34）。
  #[test]
  fn session_exit_clears_progress_and_notification() {
    // 通知文案只随效果走（视图决定 toast 还是侧栏标记），不写会话状态
    let mut state = SessionViewState::new();
    let effects = reduce(
      &mut state,
      ControlEvent::Notify {
        title: "部署".into(),
        body: "完成".into(),
      },
      Instant::now(),
    );
    assert_eq!(
      effects,
      vec![SessionEffect::Notify {
        title: "部署".into(),
        body: "完成".into()
      }]
    );
    assert!(state.data.status.is_empty(), "通知不落会话状态文案");

    // 结束态清除进度与通知标记（UX-38）
    let mut state = SessionViewState::new();
    reduce(
      &mut state,
      ControlEvent::Progress(ProgressState::Set { percent: Some(37) }),
      Instant::now(),
    );
    fold_signal(&mut state, SessionSignal::NotifyMarked, Instant::now());
    assert!(state.data.notification_pending);
    reduce(
      &mut state,
      ControlEvent::Exited(SessionExit {
        description: "Shell 已退出".into(),
        reason: zhimaterm_session::ExitReason::ShellExit,
      }),
      Instant::now(),
    );
    assert!(state.data.exited);
    assert_eq!(state.data.progress, None, "会话结束清除进度（UX-38）");
    assert!(!state.data.notification_pending, "会话结束清除通知标记");
  }

  /// 通知内容不落盘不进日志（UX-34）：`reduce(Notify)` 之后会话状态里
  /// 没有任何字段保存标题或正文（状态文案、标题与侧栏标记都不动），
  /// 文案只随唯一一条 `Notify` 效果走向视图；侧栏标记要由视图按可见性
  /// 显式折入（`fold_signal`），归约不替它决定。
  #[test]
  fn notification_text_never_reaches_logs_or_disk() {
    let mut state = SessionViewState::new();
    let effects = reduce(
      &mut state,
      ControlEvent::Notify {
        title: "部署机密标题".into(),
        body: "机密正文".into(),
      },
      Instant::now(),
    );
    assert_eq!(
      effects,
      vec![SessionEffect::Notify {
        title: "部署机密标题".into(),
        body: "机密正文".into()
      }],
      "文案只随唯一一条效果走"
    );
    let data = state.data();
    assert!(data.status.is_empty(), "状态文案不保存通知正文");
    assert_eq!(data.title, None, "标题槽不保存通知标题");
    assert!(!data.notification_pending, "侧栏标记由视图按可见性折入，归约不置位");
    assert_eq!(data.progress, None);
    assert!(data.command_marks.is_empty());
  }

  /// 通知标记的两态（UX-33）：后台通知点亮、切到该标签清除。
  #[test]
  fn notification_mark_follows_arrival_and_viewing() {
    let mut state = SessionViewState::new();
    fold_signal(&mut state, SessionSignal::NotifyMarked, Instant::now());
    assert!(state.data.notification_pending);
    fold_signal(&mut state, SessionSignal::NotificationSeen, Instant::now());
    assert!(!state.data.notification_pending);
  }
}
